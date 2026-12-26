//! Integration and acceptance tests for issue #189 (0.8-01):
//! timeline sequences, camera cuts, action bindings, sub-sequence shots, rigs, and evaluation.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "formora-sequence-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn project(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn formora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .output()
        .expect("run formora")
}

fn run_ok(args: &[&str]) -> Value {
    let out = formora(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected exit 0 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let doc: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    doc
}

fn run_ok_raw(args: &[&str]) -> (Vec<u8>, Value) {
    let out = formora(args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected exit 0 for {args:?}\nstdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    (out.stdout, doc)
}

fn run_err(args: &[&str], expected_code: &str) -> Value {
    let out = formora(args);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit 1 for {args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], false, "{doc}");
    assert_eq!(doc["error"]["code"], expected_code, "{doc}");
    doc
}

fn setup_film_project(dir: &TempDir) -> PathBuf {
    let proj = dir.project("film.formora");
    let p = proj.to_str().unwrap();
    run_ok(&["project", "init", "--project", p]);
    let batch = json!({
        "operations": [
            {"operation": "scene.create", "input": {"id": "ground", "kind": "plane", "size": [10.0, 10.0]}},
            {"operation": "scene.create", "input": {"id": "cube", "kind": "cube", "size": [1.0, 1.0, 1.0], "translation": [0.0, 0.0, 0.5]}},
            {"operation": "scene.create", "input": {"id": "key", "kind": "light", "translation": [3.0, -3.0, 5.0]}},
            {"operation": "scene.create", "input": {"id": "cam_a", "kind": "camera", "translation": [0.0, -5.0, 2.0]}},
            {"operation": "scene.create", "input": {"id": "cam_b", "kind": "camera", "translation": [5.0, -3.0, 3.0]}}
        ]
    });
    run_ok(&[
        "ops",
        "run",
        "batch.run",
        "--project",
        p,
        "--input",
        &batch.to_string(),
    ]);
    run_ok(&["validate", "--project", p]);
    proj
}

fn read_revision(proj: &Path) -> u64 {
    let text = fs::read_to_string(proj.join("project.json")).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    doc["revision"].as_u64().unwrap()
}

/// AC 1 + Epic #9 Steps 2–3: 24 fps, 96 frames, cuts at 0 (cam_a) and 48 (cam_b).
#[test]
fn ac1_camera_cuts_switch_at_exact_frame() {
    let dir = TempDir::new("ac1");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "96",
    ]);
    // Unsorted cuts input must be sorted by frame.
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","cuts":[{"frame":48,"camera":"cam_b"},{"frame":0,"camera":"cam_a"}]}"#,
    ]);

    let f47 = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "47",
    ]);
    assert_eq!(f47["result"]["camera"], "cam_a", "{f47}");

    let f48 = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "48",
    ]);
    assert_eq!(f48["result"]["camera"], "cam_b", "{f48}");

    // Non-camera entity in cuts returns camera.not_found.
    run_err(
        &[
            "ops",
            "run",
            "sequence.set_cuts",
            "--project",
            p,
            "--input",
            r#"{"sequence":"main","cuts":[{"frame":0,"camera":"cube"}]}"#,
        ],
        "camera.not_found",
    );
    // Out-of-range frame evaluation returns sequence.invalid_range.
    run_err(
        &[
            "sequence",
            "evaluate",
            "--project",
            p,
            "--sequence",
            "main",
            "--frame",
            "96",
        ],
        "sequence.invalid_range",
    );
}

/// AC 2: focal_mm = 35, aspect 16:9 -> vertical FOV matches 2 * atan(20.25 / 70) within < 1e-9 rad.
#[test]
fn ac2_focal_length_computes_exact_vertical_fov() {
    let dir = TempDir::new("ac2");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "ops",
        "run",
        "camera.set",
        "--project",
        p,
        "--input",
        r#"{"id":"cam_a","focal_mm":35.0}"#,
    ]);
    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "96",
    ]);
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","cuts":[{"frame":0,"camera":"cam_a"}]}"#,
    ]);

    let eval = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "0",
        "--width",
        "1920",
        "--height",
        "1080",
    ]);
    let expected = 2.0 * (20.25_f64 / 70.0_f64).atan();
    let got = eval["result"]["vertical_fov_radians"].as_f64().unwrap();
    assert!(
        (got - expected).abs() < 1e-9,
        "expected {expected}, got {got}, diff {}",
        (got - expected).abs()
    );
    assert_eq!(eval["result"]["focal_mm"], 35.0, "{eval}");
}

/// AC 3: 24 fps, linear 0->10 over 0..1s bound at frame 48 -> frame 60 value == 5.0 within 1e-12.
#[test]
fn ac3_bound_action_evaluates_with_exact_frame_to_seconds_offset() {
    let dir = TempDir::new("ac3");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "ops",
        "run",
        "anim.action_create",
        "--project",
        p,
        "--input",
        r#"{"action":"cam_move","fps":24,"start":0,"end":1,"loop":false}"#,
    ]);
    run_ok(&[
        "ops",
        "run",
        "anim.key_set",
        "--project",
        p,
        "--input",
        r#"{
            "action":"cam_move",
            "target":"/entities/cam_b/translation/0",
            "keys":[
                {"time":0.0,"value":0.0,"interpolation":"linear"},
                {"time":1.0,"value":10.0,"interpolation":"linear"}
            ]
        }"#,
    ]);
    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "96",
    ]);
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","cuts":[{"frame":0,"camera":"cam_b"}]}"#,
    ]);
    run_ok(&[
        "sequence",
        "bind-action",
        "--project",
        p,
        "--sequence",
        "main",
        "--action",
        "cam_move",
        "--at",
        "48",
    ]);

    let f60 = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "60",
    ]);
    let val = f60["result"]["action_values"]["/entities/cam_b/translation/0"]
        .as_f64()
        .unwrap();
    assert!((val - 5.0).abs() < 1e-12, "expected 5.0, got {val}");
    let pos_x = f60["result"]["position"][0].as_f64().unwrap();
    assert!(
        (pos_x - 5.0).abs() < 1e-12,
        "expected camera x == 5.0, got {pos_x}"
    );

    // Before binding start frame (frame 12 < 48), binding is inactive.
    let f12 = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "12",
    ]);
    assert!(
        f12["result"]["action_values"]
            .get("/entities/cam_b/translation/0")
            .is_none(),
        "{f12}"
    );
}

/// AC 4: look_at aligns camera forward vector (-Z local) with normalize(target - cam_pos) within < 1e-9 rad.
#[test]
fn ac4_camera_look_at_aligns_forward_vector() {
    let dir = TempDir::new("ac4");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "96",
    ]);
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","cuts":[{"frame":0,"camera":"cam_b"}]}"#,
    ]);
    run_ok(&[
        "ops",
        "run",
        "camera.set_rig",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","camera":"cam_b","look_at":"cube"}"#,
    ]);

    let eval = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "10",
    ]);
    let pos = [
        eval["result"]["position"][0].as_f64().unwrap(),
        eval["result"]["position"][1].as_f64().unwrap(),
        eval["result"]["position"][2].as_f64().unwrap(),
    ];
    let fwd = [
        eval["result"]["forward"][0].as_f64().unwrap(),
        eval["result"]["forward"][1].as_f64().unwrap(),
        eval["result"]["forward"][2].as_f64().unwrap(),
    ];
    let target = [0.0_f64, 0.0, 0.5];
    let d = [target[0] - pos[0], target[1] - pos[1], target[2] - pos[2]];
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let expected = [d[0] / len, d[1] / len, d[2] / len];
    let dot = (fwd[0] * expected[0] + fwd[1] * expected[1] + fwd[2] * expected[2]).clamp(-1.0, 1.0);
    let angle = dot.acos();
    assert!(
        angle < 1e-9,
        "look_at angle error {angle} rad (fwd={fwd:?}, expected={expected:?})"
    );
    // Verify world_matrix third column negated matches forward vector (-Z local).
    let wm = eval["result"]["world_matrix"].as_array().unwrap();
    let neg_z = [
        -wm[0][2].as_f64().unwrap(),
        -wm[1][2].as_f64().unwrap(),
        -wm[2][2].as_f64().unwrap(),
    ];
    for i in 0..3 {
        assert!(
            (neg_z[i] - fwd[i]).abs() < 1e-9,
            "matrix -Z mismatch axis {i}: {neg_z:?} vs {fwd:?}"
        );
    }
}

/// AC 5: shake is pure deterministic function of (seconds, seed), order-independent,
/// and bounded per axis by [-amplitude_m, +amplitude_m].
#[test]
fn ac5_deterministic_shake_is_order_independent_and_bounded() {
    let dir = TempDir::new("ac5");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "96",
    ]);
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","cuts":[{"frame":0,"camera":"cam_b"}]}"#,
    ]);
    let amp = 0.02_f64;
    run_ok(&[
        "ops",
        "run",
        "camera.set_rig",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","camera":"cam_b","look_at":"cube","shake":{"amplitude_m":0.02,"frequency_hz":2.0,"seed":7}}"#,
    ]);

    // Order 1: frame 90 then frame 3.
    let (raw90_a, val90_a) = run_ok_raw(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "90",
    ]);
    let (raw3_a, val3_a) = run_ok_raw(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "3",
    ]);

    // Order 2: frame 3 then frame 90.
    let (raw3_b, _) = run_ok_raw(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "3",
    ]);
    let (raw90_b, _) = run_ok_raw(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "90",
    ]);

    assert_eq!(raw3_a, raw3_b, "frame 3 JSON must be byte-identical");
    assert_eq!(raw90_a, raw90_b, "frame 90 JSON must be byte-identical");

    let base_pos = [5.0_f64, -3.0, 3.0];
    let mut moved = false;
    for doc in [&val3_a, &val90_a] {
        for (i, &b) in base_pos.iter().enumerate() {
            let delta = (doc["result"]["position"][i].as_f64().unwrap() - b).abs();
            assert!(
                delta <= amp + 1e-15,
                "axis {i} shake delta {delta} exceeded amplitude {amp}"
            );
            if delta > 1e-9 {
                moved = true;
            }
        }
    }
    assert!(moved, "shake with non-zero amplitude must displace camera");
}

/// AC 6: 30000/1001 fps at frame 30000 returns seconds == 1001.0 exact.
#[test]
fn ac6_ntsc_rational_time_is_exact() {
    let dir = TempDir::new("ac6");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "ntsc",
        "--fps-num",
        "30000",
        "--fps-den",
        "1001",
        "--frames",
        "30001",
    ]);
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"ntsc","cuts":[{"frame":0,"camera":"cam_a"}]}"#,
    ]);

    let eval = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "ntsc",
        "--frame",
        "30000",
    ]);
    assert_eq!(eval["result"]["seconds"].as_f64(), Some(1001.0), "{eval}");
}

/// AC 7: duplicate cut frame returns sequence.duplicate_cut, exit 1, revision unchanged.
#[test]
fn ac7_duplicate_cut_fails_atomically_without_changing_revision() {
    let dir = TempDir::new("ac7");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "96",
    ]);
    let rev_before = read_revision(&proj);

    run_err(
        &[
            "ops",
            "run",
            "sequence.set_cuts",
            "--project",
            p,
            "--input",
            r#"{"sequence":"main","cuts":[{"frame":48,"camera":"cam_a"},{"frame":48,"camera":"cam_b"}]}"#,
        ],
        "sequence.duplicate_cut",
    );
    assert_eq!(
        read_revision(&proj),
        rev_before,
        "revision must not change on duplicate_cut"
    );
}

/// Sub-sequence shot nesting: 1 level allowed, depth > 1 or cycle rejected with sequence.nesting_too_deep.
#[test]
fn shot_nesting_enforces_single_level_and_invalid_ranges() {
    let dir = TempDir::new("shots");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    // Invalid fps and frame count checks.
    run_err(
        &[
            "sequence",
            "create",
            "--project",
            p,
            "--id",
            "bad_fps",
            "--fps-num",
            "1001",
            "--fps-den",
            "1",
            "--frames",
            "10",
        ],
        "sequence.invalid_range",
    );
    run_err(
        &[
            "sequence",
            "create",
            "--project",
            p,
            "--id",
            "bad_frames",
            "--fps-num",
            "24",
            "--fps-den",
            "1",
            "--frames",
            "1000001",
        ],
        "sequence.invalid_range",
    );
    run_err(
        &[
            "sequence",
            "create",
            "--project",
            p,
            "--id",
            "zero_den",
            "--fps-num",
            "24",
            "--fps-den",
            "0",
            "--frames",
            "10",
        ],
        "sequence.invalid_range",
    );

    // Build root -> intro -> leaf; only root -> intro is allowed.
    for id in ["root", "intro", "leaf"] {
        run_ok(&[
            "sequence",
            "create",
            "--project",
            p,
            "--id",
            id,
            "--fps-num",
            "24",
            "--fps-den",
            "1",
            "--frames",
            "96",
        ]);
    }
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"intro","cuts":[{"frame":0,"camera":"cam_a"},{"frame":24,"camera":"cam_b"}]}"#,
    ]);
    run_ok(&[
        "sequence",
        "add-shot",
        "--project",
        p,
        "--sequence",
        "root",
        "--source",
        "intro",
        "--at",
        "10",
        "--source-start",
        "0",
        "--frames",
        "48",
    ]);

    // Evaluating root at frame 10 -> intro frame 0 (cam_a), frame 34 -> intro frame 24 (cam_b).
    let s0 = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "root",
        "--frame",
        "10",
    ]);
    assert_eq!(s0["result"]["camera"], "cam_a", "{s0}");
    let s24 = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "root",
        "--frame",
        "34",
    ]);
    assert_eq!(s24["result"]["camera"], "cam_b", "{s24}");

    // Self-reference rejected.
    run_err(
        &[
            "sequence",
            "add-shot",
            "--project",
            p,
            "--sequence",
            "leaf",
            "--source",
            "leaf",
            "--at",
            "0",
            "--source-start",
            "0",
            "--frames",
            "10",
        ],
        "sequence.nesting_too_deep",
    );
    // Adding a shot to `intro` (already used as a child of `root`) creates depth 2 -> rejected.
    run_err(
        &[
            "sequence",
            "add-shot",
            "--project",
            p,
            "--sequence",
            "intro",
            "--source",
            "leaf",
            "--at",
            "0",
            "--source-start",
            "0",
            "--frames",
            "10",
        ],
        "sequence.nesting_too_deep",
    );
    // Adding `root` (which already contains a shot) into `leaf` creates depth 2 -> rejected.
    run_err(
        &[
            "sequence",
            "add-shot",
            "--project",
            p,
            "--sequence",
            "leaf",
            "--source",
            "root",
            "--at",
            "0",
            "--source-start",
            "0",
            "--frames",
            "10",
        ],
        "sequence.nesting_too_deep",
    );
}

#[test]
fn sequence_references_block_delete_and_follow_rename() {
    let dir = TempDir::new("refs");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "48",
    ]);
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","cuts":[{"frame":0,"camera":"cam_a"}]}"#,
    ]);
    run_ok(&[
        "ops",
        "run",
        "camera.set_rig",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","camera":"cam_a","look_at":"cube"}"#,
    ]);

    // Deleting cam_a or cube fails with scene.in_use.
    let del_cam = run_err(
        &["scene", "delete", "--project", p, "--id", "cam_a"],
        "scene.in_use",
    );
    assert!(
        del_cam["error"]["details"]["referenced_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "sequence/main"),
        "{del_cam}"
    );
    run_err(
        &["scene", "delete", "--project", p, "--id", "cube"],
        "scene.in_use",
    );

    // Renaming cam_a updates cuts and camera_rigs.
    run_ok(&[
        "scene",
        "rename",
        "--project",
        p,
        "--id",
        "cam_a",
        "--new-id",
        "hero_cam",
    ]);
    let eval = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "0",
    ]);
    assert_eq!(eval["result"]["camera"], "hero_cam", "{eval}");
}

#[test]
fn path_points_and_animated_focal_mm_and_focus_distance_work() {
    let dir = TempDir::new("path_lens");
    let proj = setup_film_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "sequence",
        "create",
        "--project",
        p,
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "11",
    ]);
    run_ok(&[
        "ops",
        "run",
        "sequence.set_cuts",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","cuts":[{"frame":0,"camera":"cam_a"}]}"#,
    ]);
    run_ok(&[
        "ops",
        "run",
        "camera.set_rig",
        "--project",
        p,
        "--input",
        r#"{"sequence":"main","camera":"cam_a","follow_path":"dolly","path_points":[[0,0,0],[10,0,0]]}"#,
    ]);
    run_ok(&[
        "ops",
        "run",
        "anim.action_create",
        "--project",
        p,
        "--input",
        r#"{"action":"lens_pull","fps":24,"start":0,"end":1,"loop":false}"#,
    ]);
    run_ok(&[
        "ops",
        "run",
        "anim.key_set",
        "--project",
        p,
        "--input",
        r#"{
            "action":"lens_pull",
            "target":"/entities/cam_a/focal_mm",
            "keys":[
                {"time":0.0,"value":24.0,"interpolation":"linear"},
                {"time":1.0,"value":48.0,"interpolation":"linear"}
            ]
        }"#,
    ]);
    run_ok(&[
        "ops",
        "run",
        "anim.key_set",
        "--project",
        p,
        "--input",
        r#"{
            "action":"lens_pull",
            "target":"/entities/cam_a/focus_distance_m",
            "keys":[
                {"time":0.0,"value":2.0,"interpolation":"linear"},
                {"time":1.0,"value":6.0,"interpolation":"linear"}
            ]
        }"#,
    ]);
    run_ok(&[
        "sequence",
        "bind-action",
        "--project",
        p,
        "--sequence",
        "main",
        "--action",
        "lens_pull",
        "--at",
        "0",
    ]);

    let mid = run_ok(&[
        "sequence",
        "evaluate",
        "--project",
        p,
        "--sequence",
        "main",
        "--frame",
        "5",
    ]);
    assert!(
        (mid["result"]["position"][0].as_f64().unwrap() - 5.0).abs() < 1e-12,
        "{mid}"
    );
    let focal = mid["result"]["focal_mm"].as_f64().unwrap();
    let expected_focal = 24.0 + (48.0 - 24.0) * (5.0 / 24.0);
    assert!((focal - expected_focal).abs() < 1e-12, "{mid}");
    let focus = mid["result"]["focus_distance_m"].as_f64().unwrap();
    let expected_focus = 2.0 + (6.0 - 2.0) * (5.0 / 24.0);
    assert!((focus - expected_focus).abs() < 1e-12, "{mid}");
}
