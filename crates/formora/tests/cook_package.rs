//! End-to-end tests for issue #200: `cook.build`, `package.build`, `package.verify`, `package.run`.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-cook-pkg-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    fn run_bin(&self, bin: &Path, cwd: &Path, args: &[&str]) -> Output {
        Command::new(bin)
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap()
    }

    #[track_caller]
    fn json(&self, args: &[&str], expected_exit: i32) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "args: {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("stdout must be a single JSON document")
    }

    fn init(&self, name: &str) -> PathBuf {
        let dir = self.path(name);
        let ans = self.json(&["project", "init", "--project", name], 0);
        assert_eq!(ans["ok"], true);
        dir
    }

    fn batch(&self, project: &str, ops: Value) {
        let payload = json!({ "operations": ops }).to_string();
        let ans = self.json(
            &[
                "ops",
                "run",
                "batch.run",
                "--project",
                project,
                "--input",
                &payload,
            ],
            0,
        );
        assert_eq!(ans["ok"], true);
    }

    fn doc(&self, name: &str) -> Value {
        let bytes = fs::read(self.path(name).join("project.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn build_playable_scene(&self, name: &str) {
        self.init(name);
        self.batch(
            name,
            json!([
                {"operation": "scene.create", "input": {"id": "floor", "kind": "plane", "size": [10.0, 10.0], "translation": [0.0, 0.0, 0.0]}},
                {"operation": "scene.create", "input": {"id": "crate", "kind": "cube", "size": [1.0, 1.0, 1.0], "translation": [0.0, 0.0, 0.5]}},
                {"operation": "scene.create", "input": {"id": "cam", "kind": "camera", "translation": [4.0, -4.0, 3.0]}},
                {"operation": "scene.create", "input": {"id": "sun", "kind": "light", "translation": [3.0, -3.0, 6.0], "intensity": 3.0}},
                {"operation": "game.set_component", "input": {"entity": "crate", "component": "velocity", "value": {"linear": [0.5, 0.0, 0.0]}}},
                {"operation": "game.set_component", "input": {"entity": "crate", "component": "random", "value": {"stream_id": "loot", "min": 0.0, "max": 10.0, "variable": "roll"}}}
            ]),
        );
    }

    fn add_mesh_asset(&self, project: &str, mesh_id: &str, size: f64) {
        let payload = json!({
            "mesh": mesh_id,
            "positions": [[0.0, 0.0, 0.0], [size, 0.0, 0.0], [0.0, size, 0.0]],
            "faces": [[0, 1, 2]]
        })
        .to_string();
        let ans = self.json(
            &[
                "ops",
                "run",
                "mesh.create",
                "--project",
                project,
                "--input",
                &payload,
            ],
            0,
        );
        assert_eq!(ans["ok"], true);
    }
}

fn host_target() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "macos-x86_64"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "windows-x86_64"
    } else {
        panic!("unsupported test host")
    }
}

fn other_target() -> &'static str {
    if host_target() == "linux-x86_64" {
        "windows-x86_64"
    } else {
        "linux-x86_64"
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn tree_hashes(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, sha256_hex(&fs::read(&path).unwrap()));
            }
        }
    }
    out
}

fn png_non_background_pixels(path: &Path) -> usize {
    let bytes = fs::read(path).unwrap();
    assert!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "not a PNG: {path:?}"
    );
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let stride = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        other => panic!("unexpected color type: {other:?}"),
    };
    let data = &buf[..info.buffer_size()];
    let bg = &data[..stride];
    data.chunks_exact(stride).filter(|px| *px != bg).count()
}

// AC 1: Cooking the same project twice produces identical SHA-256 for every file.
#[test]
fn ac1_cook_is_byte_for_byte_deterministic() {
    let ws = Workspace::new();
    ws.build_playable_scene("game.formora");
    ws.add_mesh_asset("game.formora", "used_mesh", 1.0);
    ws.batch(
        "game.formora",
        json!([
            {"operation": "scene.create", "input": {"id": "mesh_obj", "kind": "mesh", "mesh": "used_mesh"}}
        ]),
    );
    let target = host_target();
    let r1 = ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            target,
            "--output",
            "cooked_a",
        ],
        0,
    );
    let r2 = ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            target,
            "--output",
            "cooked_b",
        ],
        0,
    );
    assert_eq!(r1["ok"], true);
    assert_eq!(r2["ok"], true);
    let h1 = tree_hashes(&ws.path("cooked_a"));
    let h2 = tree_hashes(&ws.path("cooked_b"));
    assert!(!h1.is_empty());
    assert_eq!(h1, h2);
    assert_eq!(
        r1["result"]["manifest_sha256"],
        r2["result"]["manifest_sha256"]
    );
}

// AC 2: Project with 3 used meshes and 2 unused meshes -> cooked manifest/scene list ONLY 3.
#[test]
fn ac2_cook_prunes_unused_meshes() {
    let ws = Workspace::new();
    ws.init("game.formora");
    for (id, sz) in [
        ("m1", 1.0),
        ("m2", 1.2),
        ("m3", 1.4),
        ("unused_1", 1.6),
        ("unused_2", 1.8),
    ] {
        ws.add_mesh_asset("game.formora", id, sz);
    }
    ws.batch(
        "game.formora",
        json!([
            {"operation": "scene.create", "input": {"id": "e1", "kind": "mesh", "mesh": "m1"}},
            {"operation": "scene.create", "input": {"id": "e2", "kind": "mesh", "mesh": "m2"}},
            {"operation": "scene.create", "input": {"id": "e3", "kind": "mesh", "mesh": "m3"}}
        ]),
    );
    let res = ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "cooked",
        ],
        0,
    );
    assert_eq!(res["ok"], true);
    assert_eq!(res["result"]["pruned_meshes"], 2);

    let cooked_doc: Value =
        serde_json::from_slice(&fs::read(ws.path("cooked/project.json")).unwrap()).unwrap();
    let mesh_map = cooked_doc["mesh_assets"].as_object().unwrap();
    assert_eq!(mesh_map.len(), 3);
    assert!(mesh_map.contains_key("m1"));
    assert!(mesh_map.contains_key("m2"));
    assert!(mesh_map.contains_key("m3"));
    assert!(!mesh_map.contains_key("unused_1"));
    assert!(!mesh_map.contains_key("unused_2"));

    let orig_doc = ws.doc("game.formora");
    let manifest: Value =
        serde_json::from_slice(&fs::read(ws.path("cooked/manifest.json")).unwrap()).unwrap();
    let listed: Vec<&str> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    let asset_files: Vec<&str> = listed
        .iter()
        .copied()
        .filter(|p| p.starts_with("assets/"))
        .collect();
    assert_eq!(asset_files.len(), 3);
    for used in ["m1", "m2", "m3"] {
        let sha = orig_doc["mesh_assets"][used]["asset"].as_str().unwrap();
        assert!(listed.contains(&format!("assets/{sha}").as_str()));
    }
    for unused in ["unused_1", "unused_2"] {
        let sha = orig_doc["mesh_assets"][unused]["asset"].as_str().unwrap();
        assert!(!listed.contains(&format!("assets/{sha}").as_str()));
    }
}

// AC 3: After moving/deleting the original project, package.run 600 ticks exits 0
// and matches play.run's final_state_sha256 identically.
#[test]
fn ac3_package_run_matches_play_run_after_project_removed() {
    let ws = Workspace::new();
    ws.build_playable_scene("game.formora");
    let play = ws.json(
        &[
            "play",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "600",
            "--seed",
            "42",
        ],
        0,
    );
    let expected_hash = play["result"]["final_state_sha256"].as_str().unwrap();

    let pkg = ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "pkg",
        ],
        0,
    );
    assert_eq!(pkg["ok"], true);
    let ver = ws.json(&["package", "verify", "--dir", "pkg"], 0);
    assert_eq!(ver["result"]["passed"], true);

    // Delete original project completely.
    fs::remove_dir_all(ws.path("game.formora")).unwrap();
    assert!(!ws.path("game.formora").exists());

    let run = ws.json(
        &[
            "package", "run", "--dir", "pkg", "--ticks", "600", "--seed", "42",
        ],
        0,
    );
    assert_eq!(run["ok"], true);
    assert_eq!(run["result"]["completed_ticks"], 600);
    assert_eq!(run["result"]["state_sha256"], expected_hash);
}

// AC 4: Tampering 1 byte causes package.verify exit 2 (ok=true, passed=false, package.corrupt)
// and package.run exit 1 (ok=false, error.code=package.corrupt).
#[test]
fn ac4_tampered_byte_caught_by_verify_and_run() {
    let ws = Workspace::new();
    ws.build_playable_scene("game.formora");
    ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "pkg",
        ],
        0,
    );

    let proj_file = ws.path("pkg/project.json");
    let mut bytes = fs::read(&proj_file).unwrap();
    let idx = bytes
        .iter()
        .position(|&b| b == b'5')
        .expect("digit present");
    bytes[idx] = b'6';
    fs::write(&proj_file, bytes).unwrap();

    let ver = ws.json(&["package", "verify", "--dir", "pkg"], 2);
    assert_eq!(ver["ok"], true);
    assert_eq!(ver["result"]["passed"], false);
    assert!(
        ver["result"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "package.corrupt"),
        "verify issues: {ver}"
    );

    let run = ws.json(&["package", "run", "--dir", "pkg", "--ticks", "10"], 1);
    assert_eq!(run["ok"], false);
    assert_eq!(run["error"]["code"], "package.corrupt");
}

// AC 5: Deleting a referenced asset returns cook.missing_asset with reference chain
// and leaves NO output folder behind.
#[test]
fn ac5_missing_referenced_asset_leaves_no_output() {
    let ws = Workspace::new();
    ws.init("game.formora");
    ws.add_mesh_asset("game.formora", "chair_mesh", 1.0);
    ws.batch(
        "game.formora",
        json!([
            {"operation": "scene.create", "input": {"id": "chair", "kind": "mesh", "mesh": "chair_mesh"}}
        ]),
    );
    let doc = ws.doc("game.formora");
    let sha = doc["mesh_assets"]["chair_mesh"]["asset"].as_str().unwrap();
    fs::remove_file(ws.path("game.formora/assets").join(sha)).unwrap();

    let out_dir = ws.path("cooked_fail");
    let res = ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "cooked_fail",
        ],
        1,
    );
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], "cook.missing_asset");
    let msg = res["error"]["message"].as_str().unwrap();
    assert!(
        msg.contains("chair") && msg.contains("chair_mesh") && msg.contains(sha),
        "expected reference chain in message, got: {msg}"
    );
    assert!(!out_dir.exists(), "output folder must not be left behind");
}

// AC 6: Zero occurrences of source project absolute path in manifest and all cooked files.
#[test]
fn ac6_no_host_absolute_paths_in_manifest_or_cooked_files() {
    let ws = Workspace::new();
    ws.build_playable_scene("game.formora");
    ws.add_mesh_asset("game.formora", "crate_mesh", 1.0);
    ws.batch(
        "game.formora",
        json!([
            {"operation": "scene.create", "input": {"id": "crate2", "kind": "mesh", "mesh": "crate_mesh"}}
        ]),
    );
    let abs_proj = fs::canonicalize(ws.path("game.formora"))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let raw_proj = ws.path("game.formora").to_string_lossy().into_owned();

    // Inject authoring_context with host path to verify cook strips it.
    let mut doc = ws.doc("game.formora");
    doc["authoring_context"] = json!({"source_path": abs_proj});
    fs::write(
        ws.path("game.formora/project.json"),
        serde_json::to_string_pretty(&doc).unwrap() + "\n",
    )
    .unwrap();

    ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "cooked",
        ],
        0,
    );

    let cooked = ws.path("cooked");
    for rel in tree_hashes(&cooked).keys() {
        let content = fs::read(cooked.join(rel)).unwrap();
        let text = String::from_utf8_lossy(&content);
        assert!(
            !text.contains(&abs_proj) && !text.contains(&raw_proj),
            "absolute path leaked in {rel}"
        );
    }
}

// AC 7 + Epic #10 Steps 10–11: --render-every 300 over 600 ticks writes exactly 2 PNGs
// with non-background pixels > 0; --render-every 600 writes exactly 1 PNG.
#[test]
fn ac7_render_every_produces_exact_pngs_with_visible_pixels() {
    let ws = Workspace::new();
    ws.build_playable_scene("game.formora");
    ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "pkg",
        ],
        0,
    );
    ws.json(&["package", "verify", "--dir", "pkg"], 0);
    fs::remove_dir_all(ws.path("game.formora")).unwrap();

    let run2 = ws.json(
        &[
            "package",
            "run",
            "--dir",
            "pkg",
            "--ticks",
            "600",
            "--seed",
            "1",
            "--render-every",
            "300",
            "--output",
            "shots2",
        ],
        0,
    );
    assert_eq!(run2["result"]["completed_ticks"], 600);
    let mut pngs2: Vec<String> = fs::read_dir(ws.path("shots2"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    pngs2.sort();
    assert_eq!(pngs2, vec!["000300.png", "000600.png"]);
    for f in &pngs2 {
        assert!(
            png_non_background_pixels(&ws.path("shots2").join(f)) > 0,
            "{f} has no visible non-background pixels"
        );
    }

    // Epic #10 Step 11: 600 ticks with --render-every 600 -> 1 PNG.
    let run1 = ws.json(
        &[
            "package",
            "run",
            "--dir",
            "pkg",
            "--ticks",
            "600",
            "--seed",
            "1",
            "--render-every",
            "600",
            "--output",
            "shots1",
        ],
        0,
    );
    assert_eq!(run1["result"]["completed_ticks"], 600);
    let pngs1: Vec<String> = fs::read_dir(ws.path("shots1"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(pngs1, vec!["000600.png"]);
    assert!(png_non_background_pixels(&ws.path("shots1/000600.png")) > 0);
}

#[test]
fn target_validation_runner_required_and_cross_target_runner_name() {
    let ws = Workspace::new();
    ws.build_playable_scene("game.formora");

    let bad = ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            "android-arm64",
            "--output",
            "out_bad",
        ],
        1,
    );
    assert_eq!(bad["error"]["code"], "cook.unsupported_target");
    assert!(!ws.path("out_bad").exists());

    let missing_runner = ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            other_target(),
            "--output",
            "out_cross",
        ],
        1,
    );
    assert_eq!(missing_runner["error"]["code"], "package.runner_required");
    assert!(!ws.path("out_cross").exists());

    // Provide dummy runner for windows-x86_64 -> produces formora.exe.
    let dummy = ws.path("dummy_runner.exe");
    fs::write(&dummy, b"MZ-dummy-runner").unwrap();
    let cross = ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            "windows-x86_64",
            "--runner",
            dummy.to_str().unwrap(),
            "--output",
            "out_win",
        ],
        0,
    );
    assert_eq!(cross["result"]["runner"], "formora.exe");
    assert!(ws.path("out_win/formora.exe").exists());
}

#[test]
fn unresolved_merge_conflict_blocks_cook() {
    let ws = Workspace::new();
    ws.build_playable_scene("game.formora");
    let mut doc = ws.doc("game.formora");
    doc["conflicts"] = json!({
        "/entities/crate/transform/translation": {
            "path": "/entities/crate/transform/translation",
            "kind": "modify_modify",
            "base": [0.0, 0.0, 0.5],
            "ours": [1.0, 0.0, 0.5],
            "theirs": [2.0, 0.0, 0.5]
        }
    });
    fs::write(
        ws.path("game.formora/project.json"),
        serde_json::to_string_pretty(&doc).unwrap() + "\n",
    )
    .unwrap();

    let res = ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "cooked_conflict",
        ],
        1,
    );
    assert_eq!(res["error"]["code"], "merge.unresolved");
    assert!(!ws.path("cooked_conflict").exists());
}

#[test]
fn overwrite_safety_and_version_mismatch_and_adjacent_launch() {
    let ws = Workspace::new();
    ws.build_playable_scene("game.formora");

    // Arbitrary non-empty directory must never be wiped, even with --overwrite true.
    fs::create_dir_all(ws.path("user_dir")).unwrap();
    fs::write(ws.path("user_dir/important.txt"), b"keep me").unwrap();
    let refused = ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "user_dir",
            "--overwrite",
            "true",
        ],
        1,
    );
    assert_eq!(refused["error"]["code"], "cook.output_not_empty");
    assert_eq!(
        fs::read(ws.path("user_dir/important.txt")).unwrap(),
        b"keep me"
    );

    // Build package, then refuse overwrite without flag, then succeed with --overwrite true.
    ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "pkg",
        ],
        0,
    );
    let refused_pkg = ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "pkg",
        ],
        1,
    );
    assert_eq!(refused_pkg["error"]["code"], "cook.output_not_empty");
    let ok_overwrite = ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "pkg",
            "--overwrite",
            "true",
        ],
        0,
    );
    assert_eq!(ok_overwrite["ok"], true);

    // Direct adjacent launch (packaged runner finds manifest.json beside itself).
    let runner_name = if cfg!(windows) {
        "formora.exe"
    } else {
        "formora"
    };
    let pkg_runner = ws.path("pkg").join(runner_name);
    let out = ws.run_bin(&pkg_runner, &ws.0, &["package", "run", "--ticks", "10"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let adj: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(adj["result"]["completed_ticks"], 10);

    // Version mismatch in manifest.json -> verify exit 2, run exit 1.
    let mpath = ws.path("pkg/manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&mpath).unwrap()).unwrap();
    manifest["runtime_version"] = json!("99.0.0");
    fs::write(
        &mpath,
        serde_json::to_string_pretty(&manifest).unwrap() + "\n",
    )
    .unwrap();

    let ver_mm = ws.json(&["package", "verify", "--dir", "pkg"], 2);
    assert_eq!(ver_mm["ok"], true);
    assert_eq!(ver_mm["result"]["passed"], false);
    assert!(
        ver_mm["result"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "package.version_mismatch"),
        "verify issues: {ver_mm}"
    );
    let run_mm = ws.json(&["package", "run", "--dir", "pkg", "--ticks", "10"], 1);
    assert_eq!(run_mm["ok"], false);
    assert_eq!(run_mm["error"]["code"], "package.version_mismatch");
}

#[test]
fn regression_373_package_build_example_is_platform_independent() {
    let ws = Workspace::new();
    let desc = ws.json(&["ops", "describe", "package.build"], 0);
    let examples = desc["result"]["examples"].as_array().unwrap();
    assert!(!examples.is_empty());
    assert_eq!(
        examples[0]["input"]["target"], "linux-x86_64",
        "package.build example must use fixed OS-independent target, got: {}",
        examples[0]["input"]
    );
}

#[test]
fn regression_373_action_material_reference_survives_cook_and_validates() {
    let ws = Workspace::new();
    ws.init("game.formora");
    ws.batch(
        "game.formora",
        json!([
            {"operation": "scene.create", "input": {"id": "box", "kind": "cube"}},
            {"operation": "material.create", "input": {"id": "anim_mat", "model": "layered"}},
            {"operation": "material.create", "input": {"id": "unused_mat", "model": "layered"}},
            {
                "operation": "anim.action_create",
                "input": {"action": "fade", "fps": 30, "start": 0, "end": 1, "loop": false}
            },
            {
                "operation": "anim.key_set",
                "input": {
                    "action": "fade",
                    "target": "/materials/anim_mat/roughness",
                    "keys": [{"time": 0, "value": 0.2}]
                }
            }
        ]),
    );
    ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "pkg",
        ],
        0,
    );
    let cooked_doc: Value =
        serde_json::from_slice(&fs::read(ws.path("pkg/project.json")).unwrap()).unwrap();
    assert!(
        cooked_doc["materials"].get("anim_mat").is_some(),
        "material referenced by action must not be pruned"
    );
    assert!(
        cooked_doc["materials"].get("unused_mat").is_none(),
        "unreferenced material should still be pruned"
    );
    let run = ws.json(&["package", "run", "--dir", "pkg", "--ticks", "5"], 0);
    assert_eq!(run["ok"], true);
}

#[cfg(unix)]
#[test]
fn regression_373_intermediate_assets_dir_symlink_rejected() {
    let ws = Workspace::new();
    ws.init("game.formora");
    ws.add_mesh_asset("game.formora", "m1", 1.0);
    ws.batch(
        "game.formora",
        json!([
            {"operation": "scene.create", "input": {"id": "e1", "kind": "mesh", "mesh": "m1"}}
        ]),
    );
    ws.json(
        &[
            "package",
            "build",
            "--project",
            "game.formora",
            "--target",
            host_target(),
            "--output",
            "pkg",
        ],
        0,
    );
    // Replace pkg/assets directory with a symlink pointing outside pkg.
    let external_assets = ws.path("external_assets");
    fs::rename(ws.path("pkg/assets"), &external_assets).unwrap();
    std::os::unix::fs::symlink(&external_assets, ws.path("pkg/assets")).unwrap();

    let ver = ws.json(&["package", "verify", "--dir", "pkg"], 2);
    assert_eq!(ver["ok"], true);
    assert_eq!(ver["result"]["passed"], false);
    assert!(
        ver["result"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "package.corrupt"),
        "expected package.corrupt for symlinked assets dir, got: {ver}"
    );
    let run = ws.json(&["package", "run", "--dir", "pkg", "--ticks", "1"], 1);
    assert_eq!(run["error"]["code"], "package.corrupt");
}

