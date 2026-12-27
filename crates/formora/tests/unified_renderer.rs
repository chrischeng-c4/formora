//! Acceptance tests for issue #147 (0.3-01): unified wgpu rendering core.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formora-unified-render-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn project(&self, name: &str) -> PathBuf {
        let dir = self.path(name);
        let out = run_cli(&["project", "init", "--project", dir.to_str().unwrap()]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        dir
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .output()
        .expect("run formora binary")
}

fn run_ok(args: &[&str]) -> Value {
    let out = run_cli(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "expected exit 0 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    doc
}

fn run_err(args: &[&str], expected_code: &str) -> Value {
    let out = run_cli(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit 1 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], false, "{doc}");
    assert_eq!(doc["error"]["code"], expected_code, "{doc}");
    doc
}

fn build_unit_cube_project(dir: &TempDir) -> PathBuf {
    let proj = dir.project("cube.formora");
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "cube",
        "--kind",
        "cube",
        "--size",
        "1,1,1",
    ]);
    proj
}

fn decode_rgba_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

fn walk_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// AC2: Only formora-render calls create_render_pipeline, and legacy preview/material shaders are deleted.
#[test]
fn ac2_only_formora_render_creates_pipelines_and_old_shaders_are_deleted() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert!(
        !root
            .join("crates/formora-render/src/preview/shader.wgsl")
            .exists(),
        "legacy preview/shader.wgsl must be deleted"
    );
    assert!(
        !root
            .join("crates/formora-render/src/material_renderer/shader.wgsl")
            .exists(),
        "legacy material_renderer/shader.wgsl must be deleted"
    );

    let mut rs_files = Vec::new();
    walk_rs_files(&root.join("crates"), &mut rs_files);
    walk_rs_files(&root.join("consumers"), &mut rs_files);

    let mut hits = Vec::new();
    for file in rs_files {
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel.starts_with("crates/formora-render/")
            || rel == "crates/formora/tests/unified_renderer.rs"
        {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        if text.contains("create_render_pipeline") {
            hits.push(rel);
        }
    }
    assert!(
        hits.is_empty(),
        "create_render_pipeline found outside formora-render: {hits:?}"
    );
}

/// AC6: --width 5000 succeeds (<= 8192) and --width 9000 returns exit 1 render.size_limit without creating output file.
#[test]
fn ac6_width_9000_fails_with_render_size_limit_without_output_file() {
    let dir = TempDir::new("ac6");
    let proj = build_unit_cube_project(&dir);
    let ok_out = dir.path("wide_ok.png");
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--width",
        "5000",
        "--height",
        "16",
        "--engine",
        "cpu",
        "--output",
        ok_out.to_str().unwrap(),
    ]);
    assert!(ok_out.exists());

    let out = dir.path("too_wide.png");
    run_err(
        &[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--width",
            "9000",
            "--height",
            "128",
            "--engine",
            "cpu",
            "--output",
            out.to_str().unwrap(),
        ],
        "render.size_limit",
    );
    assert!(!out.exists(), "output file must not be created on error");
}

/// Missing camera returns camera.not_found.
#[test]
fn missing_camera_returns_camera_not_found() {
    let dir = TempDir::new("cam_missing");
    let proj = build_unit_cube_project(&dir);
    let out = dir.path("cam.png");
    run_err(
        &[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--view",
            "camera:main",
            "--engine",
            "cpu",
            "--output",
            out.to_str().unwrap(),
        ],
        "camera.not_found",
    );
    assert!(!out.exists());
}

/// render.info succeeds without a project and reports adapters, limits, hdr_format, and passes.
#[test]
fn render_info_works_without_project() {
    let doc = run_ok(&["render", "info"]);
    let res = &doc["result"];
    assert!(res["adapters"].is_array(), "{doc}");
    assert_eq!(res["max_image_side"], 8192, "{doc}");
    assert_eq!(res["hdr_format"], "Rgba16Float", "{doc}");
    let passes = res["passes"].as_array().unwrap();
    assert!(passes.iter().any(|p| p == "unlit"), "{doc}");
    assert!(passes.iter().any(|p| p == "color"), "{doc}");
}

/// render.settings stores settings in project, supports undo, and preserves dry-run purity.
#[test]
fn render_settings_persists_supports_dry_run_and_undo() {
    let dir = TempDir::new("settings");
    let proj = build_unit_cube_project(&dir);
    let project_json = proj.join("project.json");
    let before = fs::read(&project_json).unwrap();

    // Dry-run does not modify project.json.
    let dry = run_ok(&[
        "ops",
        "run",
        "render.settings",
        "--project",
        proj.to_str().unwrap(),
        "--dry-run",
        "--input",
        r#"{"quality":"high","exposure":-0.5,"ssao":true,"shadows":true}"#,
    ]);
    assert_eq!(dry["result"]["quality"], "high");
    assert_eq!(fs::read(&project_json).unwrap(), before);

    // Apply settings.
    let applied = run_ok(&[
        "ops",
        "run",
        "render.settings",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"quality":"high","exposure":-0.5,"ssao":false,"shadows":true}"#,
    ]);
    assert_eq!(applied["result"]["quality"], "high");
    assert_eq!(applied["result"]["ssao"], false);
    let stored: Value = serde_json::from_slice(&fs::read(&project_json).unwrap()).unwrap();
    assert_eq!(stored["render_settings"]["quality"], "high");
    assert_eq!(stored["render_settings"]["exposure"], -0.5);
    assert_eq!(stored["render_settings"]["ssao"], false);

    // Invalid exposure rejected.
    run_err(
        &[
            "ops",
            "run",
            "render.settings",
            "--project",
            proj.to_str().unwrap(),
            "--input",
            r#"{"exposure":99.0}"#,
        ],
        "input.invalid",
    );

    // Undo restores previous document without render_settings.
    run_ok(&["undo", "--project", proj.to_str().unwrap()]);
    let undone: Value = serde_json::from_slice(&fs::read(&project_json).unwrap()).unwrap();
    assert!(undone.get("render_settings").is_none(), "{undone}");
}

/// --passes unlit works on CPU (and contact-sheet) without lighting or tone mapping.
#[test]
fn unlit_pass_renders_flat_linear_to_srgb_color() {
    let dir = TempDir::new("unlit_cpu");
    let proj = dir.project("unlit.formora");
    let batch = json!({
        "operations": [
            {"operation": "material.set", "input": {"id": "half_red", "base_color": [0.5, 0.0, 0.0, 1.0], "roughness": 0.5, "metallic": 0.0}},
            {"operation": "scene.create", "input": {"id": "cube", "kind": "cube", "size": [1, 1, 1], "material": "half_red"}}
        ]
    });
    let batch_path = dir.path("batch.json");
    fs::write(&batch_path, batch.to_string()).unwrap();
    run_ok(&[
        "batch",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        batch_path.to_str().unwrap(),
    ]);

    let out = dir.path("unlit.png");
    let doc = run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "front",
        "--passes",
        "unlit",
        "--engine",
        "cpu",
        "--width",
        "64",
        "--height",
        "64",
        "--output",
        out.to_str().unwrap(),
    ]);
    assert_eq!(doc["result"]["pass"], "unlit");
    let (w, h, rgba) = decode_rgba_png(&out);
    let idx = ((h / 2) * w + (w / 2)) as usize * 4;
    // Linear 0.5 -> sRGB 188 (matches protocols/material-render-v1.json red-half case).
    assert!(
        rgba[idx].abs_diff(188) <= 1 && rgba[idx + 1] <= 1 && rgba[idx + 2] <= 1,
        "center pixel={:?}",
        &rgba[idx..idx + 4]
    );
}

/// AC5: Same machine + same adapter renders byte-identical RGBA8 PNG twice.
#[test]
fn ac5_same_adapter_renders_byte_identical_rgba8_png() {
    let dir = TempDir::new("ac5");
    let proj = build_unit_cube_project(&dir);
    let out1 = dir.path("run1.png");
    let out2 = dir.path("run2.png");
    let r1 = run_cli(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "iso",
        "--passes",
        "color",
        "--engine",
        "gpu",
        "--width",
        "128",
        "--height",
        "128",
        "--output",
        out1.to_str().unwrap(),
    ]);
    if r1.status.code() != Some(0) {
        let doc: Value = serde_json::from_slice(&r1.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "render.no_adapter", "{doc}");
        if formora::adapter::require_gpu_enabled() {
            panic!(
                "render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping GPU determinism test"
            );
        }
        eprintln!("skipped GPU determinism test: no adapter");
        return;
    }
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "iso",
        "--passes",
        "color",
        "--engine",
        "gpu",
        "--width",
        "128",
        "--height",
        "128",
        "--output",
        out2.to_str().unwrap(),
    ]);
    assert_eq!(fs::read(&out1).unwrap(), fs::read(&out2).unwrap());
}
