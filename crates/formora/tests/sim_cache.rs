//! End-to-end CLI tests for `sim.*` operations, `render.image --cache/--frame`, and all
//! acceptance criteria of #172.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-sim-cache-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ws = Self(dir);
        let init = ws.run(&["project", "init", "--project", "scene.formora"]);
        assert_eq!(init.0, 0, "project init failed: {}", init.1);
        ws
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run formora");
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
        let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json (exit {code}): {e}\nstdout: {stdout}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, json)
    }

    fn op(&self, name: &str, input: Value) -> (i32, Value) {
        let input_str = serde_json::to_string(&input).unwrap();
        self.run(&[
            "ops",
            "run",
            name,
            "--project",
            "scene.formora",
            "--input",
            &input_str,
        ])
    }

    fn ok(&self, name: &str, input: Value) -> Value {
        let (code, body) = self.op(name, input);
        assert_eq!(code, 0, "{name} failed (exit {code}): {body}");
        assert_eq!(body["ok"], true, "{name} not ok: {body}");
        body
    }

    fn setup_falling_cube(&self) {
        // Static floor below Z = 0.
        self.ok(
            "scene.create",
            json!({"id": "floor", "kind": "cube", "translation": [0.0, 0.0, -0.5], "scale": [10.0, 10.0, 1.0]}),
        );
        self.ok(
            "physics.body_set",
            json!({"entity": "floor", "kind": "static"}),
        );
        self.ok(
            "physics.collider_set",
            json!({"entity": "floor", "shape": {"type": "box", "half_extents": [5.0, 5.0, 0.5]}}),
        );
        // Dynamic unit cube starting at Z = 3.0.
        self.ok(
            "scene.create",
            json!({"id": "cube", "kind": "cube", "translation": [0.0, 0.0, 3.0]}),
        );
        self.ok(
            "physics.body_set",
            json!({"entity": "cube", "kind": "dynamic", "mass": 1.0}),
        );
        self.ok(
            "physics.collider_set",
            json!({"entity": "cube", "shape": {"type": "box", "half_extents": [0.5, 0.5, 0.5]}}),
        );
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn obj_signed_volume(path: &Path) -> f64 {
    let text = fs::read_to_string(path).expect("read obj");
    let mut verts: Vec<[f64; 3]> = Vec::new();
    let mut faces: Vec<Vec<usize>> = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.first().copied() {
            Some("v") if parts.len() >= 4 => {
                let x: f64 = parts[1].parse().unwrap();
                let y: f64 = parts[2].parse().unwrap();
                let z: f64 = parts[3].parse().unwrap();
                verts.push([x, y, z]);
            }
            Some("f") if parts.len() >= 4 => {
                let idxs = parts[1..]
                    .iter()
                    .map(|s| s.split('/').next().unwrap().parse::<usize>().unwrap() - 1)
                    .collect();
                faces.push(idxs);
            }
            _ => {}
        }
    }
    let mut vol = 0.0_f64;
    for face in faces {
        let v0 = verts[face[0]];
        for pair in face[1..].windows(2) {
            let v1 = verts[pair[0]];
            let v2 = verts[pair[1]];
            let cross = [
                v1[1] * v2[2] - v1[2] * v2[1],
                v1[2] * v2[0] - v1[0] * v2[2],
                v1[0] * v2[1] - v1[1] * v2[0],
            ];
            vol += (v0[0] * cross[0] + v0[1] * cross[1] + v0[2] * cross[2]) / 6.0;
        }
    }
    vol
}

/// Criterion 1: Baking twice with identical input and seed = 42 passes `sim.compare --tolerance 0` with exit code 0.
#[test]
fn bake_twice_identical_compare_exit_zero() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    ws.ok(
        "sim.bake",
        json!({"cache": "main", "start": 1, "end": 60, "seed": 42}),
    );
    ws.ok(
        "sim.bake",
        json!({"cache": "rerun", "start": 1, "end": 60, "seed": 42}),
    );

    let (code, body) = ws.run(&[
        "sim",
        "compare",
        "--project",
        "scene.formora",
        "--a",
        "main",
        "--b",
        "rerun",
        "--tolerance",
        "0",
    ]);
    assert_eq!(code, 0, "compare failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["passed"], true);
    assert_eq!(body["result"]["max_error"], 0.0);

    // Mismatching tolerance with different gravity or seed returns exit code 2.
    ws.ok(
        "sim.bake",
        json!({"cache": "other", "start": 1, "end": 60, "seed": 42, "gravity": [0.0, 0.0, -2.0]}),
    );
    let (code, body) = ws.run(&[
        "sim",
        "compare",
        "--project",
        "scene.formora",
        "--a",
        "main",
        "--b",
        "other",
        "--tolerance",
        "0",
    ]);
    assert_eq!(code, 2, "expected exit code 2 for mismatch: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["passed"], false);
}

/// Criterion 2: Stopping at frame 60 and resuming 61..=120 produces bit-identical cache data to baking 1..=120 in one run.
#[test]
fn interrupt_and_resume_is_bit_identical() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    ws.ok(
        "sim.bake",
        json!({"cache": "full", "start": 1, "end": 120, "seed": 42}),
    );
    ws.ok(
        "sim.bake",
        json!({"cache": "split", "start": 1, "end": 60, "seed": 42}),
    );
    let resumed = ws.ok(
        "sim.bake",
        json!({"cache": "split", "start": 61, "end": 120, "seed": 42}),
    );
    assert_eq!(resumed["result"]["resumed_from"], 60);

    let (code, body) = ws.op(
        "sim.compare",
        json!({"a": "full", "b": "split", "tolerance": 0.0}),
    );
    assert_eq!(code, 0, "compare after resume failed: {body}");
    assert_eq!(body["result"]["passed"], true);
    assert_eq!(body["result"]["max_error"], 0.0);

    // Also verify raw asset hashes match identically for frames 1, 60, 61, 120.
    for frame in [1, 60, 61, 120] {
        let a = ws.ok(
            "sim.frame_get",
            json!({"cache": "full", "frame": frame, "entity": "cube"}),
        );
        let b = ws.ok(
            "sim.frame_get",
            json!({"cache": "split", "frame": frame, "entity": "cube"}),
        );
        assert_eq!(
            a["result"]["hash"], b["result"]["hash"],
            "frame {frame} asset hash differs after resume"
        );
    }
}

/// Criterion 3: Reopening project in a fresh process returns identical `sim.frame_get` hashes as right after baking.
#[test]
fn reopen_preserves_frame_get_hash() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    ws.ok(
        "sim.bake",
        json!({"cache": "main", "start": 1, "end": 30, "seed": 7}),
    );
    let first = ws.ok(
        "sim.frame_get",
        json!({"cache": "main", "frame": 15, "entity": "cube"}),
    );
    let second = ws.ok(
        "sim.frame_get",
        json!({"cache": "main", "frame": 15, "entity": "cube"}),
    );
    assert_eq!(first["result"]["hash"], second["result"]["hash"]);
    assert!(first["result"]["hash"].as_str().unwrap().len() == 64);

    // Missing frame returns sim.frame_missing.
    let (code, missing) = ws.op("sim.frame_get", json!({"cache": "main", "frame": 99}));
    assert_eq!(code, 1);
    assert_eq!(missing["error"]["code"], "sim.frame_missing");
}

/// Criterion 4: Modifying any rigid body's mass makes `sim.status` report `stale = true` and `sim.frame_get` fail with `sim.cache_stale`.
#[test]
fn mass_change_marks_cache_stale() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    ws.ok(
        "sim.bake",
        json!({"cache": "main", "start": 1, "end": 20, "seed": 42}),
    );
    let status_fresh = ws.ok("sim.status", json!({}));
    assert_eq!(status_fresh["result"]["caches"][0]["stale"], false);

    // Change mass of cube.
    ws.ok(
        "physics.body_set",
        json!({"entity": "cube", "kind": "dynamic", "mass": 5.0}),
    );

    let status_stale = ws.ok("sim.status", json!({}));
    assert_eq!(status_stale["result"]["caches"][0]["stale"], true);

    let (code, err) = ws.op(
        "sim.frame_get",
        json!({"cache": "main", "frame": 10, "entity": "cube"}),
    );
    assert_eq!(code, 1);
    assert_eq!(err["error"]["code"], "sim.cache_stale");

    // allow_stale = true succeeds.
    let allowed = ws.ok(
        "sim.frame_get",
        json!({"cache": "main", "frame": 10, "entity": "cube", "allow_stale": true}),
    );
    assert_eq!(allowed["result"]["stale"], true);
}

/// Criterion 5: Truncating a cache asset file by 1 byte returns `sim.cache_corrupt` without panicking.
#[test]
fn truncated_cache_asset_returns_corrupt() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    ws.ok(
        "sim.bake",
        json!({"cache": "main", "start": 1, "end": 10, "seed": 42}),
    );
    let frame = ws.ok(
        "sim.frame_get",
        json!({"cache": "main", "frame": 5, "entity": "cube"}),
    );
    let hash = frame["result"]["hash"].as_str().unwrap();
    let asset_path = ws.path(&format!("scene.formora/assets/{hash}"));
    let mut bytes = fs::read(&asset_path).expect("read cache asset");
    bytes.pop();
    fs::write(&asset_path, bytes).expect("write truncated asset");

    let (code, err) = ws.op(
        "sim.frame_get",
        json!({"cache": "main", "frame": 5, "entity": "cube"}),
    );
    assert_eq!(code, 1);
    assert_eq!(err["error"]["code"], "sim.cache_corrupt");
}

/// Criterion 6: `max_bytes = 1024` fails with `sim.cache_budget_exceeded` while keeping `project.json` readable and valid.
#[test]
fn max_bytes_exceeded_keeps_project_valid() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    let (code, err) = ws.op(
        "sim.bake",
        json!({"cache": "tiny", "start": 1, "end": 10, "seed": 42, "max_bytes": 1024}),
    );
    assert_eq!(code, 1, "expected budget error: {err}");
    assert_eq!(err["error"]["code"], "sim.cache_budget_exceeded");

    // project.json must still be valid and readable via operations.
    let status = ws.ok("sim.status", json!({}));
    assert!(status["result"]["caches"].is_array());
    let project_json = fs::read_to_string(ws.path("scene.formora/project.json")).unwrap();
    let _: Value = serde_json::from_str(&project_json).expect("project.json must stay valid JSON");
}

/// Criterion 7: Exporting a rigid-body unit cube frame to OBJ produces a mesh with volume 1.0 within 1e-6.
#[test]
fn export_unit_cube_obj_has_unit_volume() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    ws.ok(
        "sim.bake",
        json!({"cache": "main", "start": 1, "end": 30, "seed": 42}),
    );
    ws.ok(
        "sim.export",
        json!({"cache": "main", "frame": 15, "format": "obj", "output": "out/", "entity": "cube"}),
    );

    let obj_path = ws.path("out/cube.obj");
    assert!(obj_path.exists(), "expected {}", obj_path.display());
    let vol = obj_signed_volume(&obj_path);
    assert!(
        (vol - 1.0).abs() < 1e-6,
        "expected unit cube volume 1.0 within 1e-6, got {vol}"
    );
}

/// Extra coverage: `sim.free` removes a cache reference and `render.image --cache --frame` renders PNG.
#[test]
fn render_cached_frame_and_free() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    ws.ok(
        "sim.bake",
        json!({"cache": "main", "start": 1, "end": 20, "seed": 42}),
    );
    ws.ok(
        "render.image",
        json!({
            "output": "f10.png",
            "view": "iso",
            "width": 64,
            "height": 64,
            "engine": "cpu",
            "cache": "main",
            "frame": 10
        }),
    );
    let png = fs::read(ws.path("f10.png")).expect("read rendered png");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

    ws.ok("sim.free", json!({"cache": "main"}));
    let (code, err) = ws.op("sim.status", json!({"cache": "main"}));
    assert_eq!(code, 1);
    assert_eq!(err["error"]["code"], "sim.cache_not_found");
}

#[test]
fn bake_dry_run_leaves_project_and_assets_untouched() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    let before_doc = fs::read(ws.path("scene.formora/project.json")).unwrap();
    let before_assets: Vec<_> = fs::read_dir(ws.path("scene.formora/assets"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();

    let (code, body) = ws.run(&[
        "ops",
        "run",
        "sim.bake",
        "--project",
        "scene.formora",
        "--dry-run",
        "--input",
        r#"{"cache":"dry","start":1,"end":5,"seed":42}"#,
    ]);
    assert_eq!(code, 0, "dry-run failed: {body}");
    assert_eq!(body["ok"], true);

    let after_doc = fs::read(ws.path("scene.formora/project.json")).unwrap();
    let after_assets: Vec<_> = fs::read_dir(ws.path("scene.formora/assets"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert_eq!(before_doc, after_doc, "dry-run modified project.json");
    assert_eq!(before_assets, after_assets, "dry-run wrote into assets/");
}

#[test]
fn compare_different_frame_ranges_omits_non_finite_errors_and_export_missing_entity_fails() {
    let ws = Workspace::new();
    ws.setup_falling_cube();

    ws.ok(
        "sim.bake",
        json!({"cache": "short", "start": 1, "end": 3, "seed": 42}),
    );
    ws.ok(
        "sim.bake",
        json!({"cache": "long", "start": 1, "end": 5, "seed": 42}),
    );

    let (code, body) = ws.op(
        "sim.compare",
        json!({"a": "short", "b": "long", "tolerance": 0.0}),
    );
    assert_eq!(code, 2, "expected exit code 2: {body}");
    assert_eq!(body["result"]["passed"], false);
    assert!(
        !body["result"]
            .as_object()
            .unwrap()
            .contains_key("max_error"),
        "max_error must be omitted (not null) when non-finite: {body}"
    );
    let first_diff = &body["result"]["differences"][0];
    assert!(
        !first_diff.as_object().unwrap().contains_key("error"),
        "diff error must be omitted (not null) when non-finite: {body}"
    );

    let (exp_code, exp_err) = ws.op(
        "sim.export",
        json!({"cache": "short", "frame": 1, "format": "obj", "output": "missing.obj", "entity": "does_not_exist"}),
    );
    assert_eq!(exp_code, 1, "expected error for missing entity: {exp_err}");
    assert_eq!(exp_err["error"]["path"], "/entity");
}
