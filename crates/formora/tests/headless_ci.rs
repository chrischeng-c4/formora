//! Acceptance tests for issue #202 (0.9-08): 3-platform headless CI, system.info, and adapter selection.
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formora-headless-ci-{tag}-{}-{id}",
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
        let doc = run_ok(&["project", "init", "--project", dir.to_str().unwrap()]);
        assert_eq!(doc["ok"], true);
        dir
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli_env(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_formora"));
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("run formora binary")
}

fn run_ok(args: &[&str]) -> Value {
    run_ok_env(args, &[])
}

fn run_ok_env(args: &[&str], envs: &[(&str, &str)]) -> Value {
    let out = run_cli_env(args, envs);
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

fn run_err_env(args: &[&str], envs: &[(&str, &str)], expected_code: &str) -> Value {
    let out = run_cli_env(args, envs);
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
    let batch = json!({
        "operations": [
            {"operation": "scene.create", "input": {"id": "cube", "kind": "cube", "size": [1, 1, 1]}}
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
    proj
}

fn expected_target() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else {
        ""
    }
}

#[test]
fn system_info_reports_version_target_features_and_nonempty_adapters() {
    let doc = run_ok(&["system", "info"]);
    assert_eq!(doc["operation"], "system.info");
    let res = &doc["result"];
    assert_eq!(res["version"], env!("CARGO_PKG_VERSION"), "{doc}");
    let target = expected_target();
    if !target.is_empty() {
        assert_eq!(res["target"], target, "{doc}");
    }
    assert!(res["os"].is_string(), "{doc}");
    assert!(res["arch"].is_string(), "{doc}");
    assert!(res["features"].is_array(), "{doc}");
    let adapters = res["adapters"].as_array().expect("adapters array");
    assert!(!adapters.is_empty(), "expected >= 1 adapter: {doc}");
    assert!(
        adapters
            .iter()
            .any(|a| a["name"] == "cpu" && a["kind"] == "cpu_rasterizer" && a["is_software"] == true),
        "expected built-in cpu rasterizer entry: {doc}"
    );
}

#[test]
fn render_info_reports_adapter_selection_and_rejects_nonexistent_adapter() {
    let doc = run_ok(&["render", "info"]);
    let res = &doc["result"];
    assert_eq!(res["requested_adapter"], "auto", "{doc}");
    assert!(res["available_adapters"].is_array(), "{doc}");
    assert_eq!(res["max_image_side"], 8192, "{doc}");
    assert_eq!(res["hdr_format"], "Rgba16Float", "{doc}");

    // AC5: nonexistent adapter via CLI flag returns render.no_adapter, exit 1.
    let err_flag = run_err_env(
        &["render", "info", "--adapter", "nonexistent_gpu"],
        &[],
        "render.no_adapter",
    );
    assert!(err_flag["error"]["message"].is_string());

    // AC5: nonexistent adapter via FORMORA_ADAPTER env var returns render.no_adapter, exit 1.
    run_err_env(
        &["render", "info"],
        &[("FORMORA_ADAPTER", "nonexistent_gpu")],
        "render.no_adapter",
    );

    // Empty explicit adapter also fails with render.no_adapter, exit 1.
    run_err_env(
        &["render", "info", "--adapter", ""],
        &[],
        "render.no_adapter",
    );
}

#[test]
fn render_image_and_contact_sheet_reject_nonexistent_adapter_with_exit_1() {
    let dir = TempDir::new("bad_adapter");
    let proj = build_unit_cube_project(&dir);
    let out = dir.path("out.png");
    let sheet = dir.path("sheet.png");

    // engine=auto with nonexistent --adapter must NOT silently fall back to CPU.
    run_err_env(
        &[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
            "--width",
            "64",
            "--height",
            "64",
            "--engine",
            "auto",
            "--adapter",
            "nonexistent_gpu",
        ],
        &[],
        "render.no_adapter",
    );
    assert!(!out.exists());

    // engine=auto with FORMORA_ADAPTER=nonexistent_gpu must fail with render.no_adapter, exit 1.
    run_err_env(
        &[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
            "--width",
            "64",
            "--height",
            "64",
            "--engine",
            "auto",
        ],
        &[("FORMORA_ADAPTER", "nonexistent_gpu")],
        "render.no_adapter",
    );
    assert!(!out.exists());

    // render.contact_sheet with nonexistent --adapter returns render.no_adapter, exit 1.
    run_err_env(
        &[
            "render",
            "contact-sheet",
            "--project",
            proj.to_str().unwrap(),
            "--output",
            sheet.to_str().unwrap(),
            "--cell-size",
            "64",
            "--adapter",
            "nonexistent_gpu",
        ],
        &[],
        "render.no_adapter",
    );
    assert!(!sheet.exists());

    // Explicit invalid --adapter on engine=cpu also returns render.no_adapter, exit 1.
    run_err_env(
        &[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
            "--width",
            "64",
            "--height",
            "64",
            "--engine",
            "cpu",
            "--adapter",
            "nonexistent_gpu",
        ],
        &[],
        "render.no_adapter",
    );
    assert!(!out.exists());

    // FORMORA_ADAPTER=software should not break explicit --engine cpu rendering.
    let cpu_ok = run_ok_env(
        &[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
            "--width",
            "64",
            "--height",
            "64",
            "--engine",
            "cpu",
        ],
        &[("FORMORA_ADAPTER", "software")],
    );
    assert_eq!(cpu_ok["result"]["engine"], "cpu");
    assert!(out.exists());
}

#[cfg(feature = "preview")]
#[test]
fn adapter_selection_hardware_and_software_behavior_matches_host() {
    let dir = TempDir::new("host_adapter");
    let proj = build_unit_cube_project(&dir);
    let info = run_ok(&["render", "info"]);
    let adapters = info["result"]["adapters"].as_array().unwrap();
    let has_hw = adapters.iter().any(|a| a["is_software"] == false);
    let has_sw = adapters.iter().any(|a| a["is_software"] == true);

    if has_hw {
        let hw_info = run_ok(&["render", "info", "--adapter", "hardware"]);
        assert_eq!(hw_info["result"]["requested_adapter"], "hardware");
        assert_eq!(hw_info["result"]["selected_adapter"]["is_software"], false);

        let hw_out = dir.path("hw.png");
        let hw_render = run_ok(&[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--output",
            hw_out.to_str().unwrap(),
            "--width",
            "64",
            "--height",
            "64",
            "--engine",
            "gpu",
            "--adapter",
            "hardware",
        ]);
        assert_eq!(hw_render["result"]["engine"], "gpu");
        assert!(hw_out.exists());
    } else {
        run_err_env(
            &["render", "info", "--adapter", "hardware"],
            &[],
            "render.no_adapter",
        );
    }

    if has_sw {
        let sw_info = run_ok(&["render", "info", "--adapter", "software"]);
        assert_eq!(sw_info["result"]["requested_adapter"], "software");
        assert_eq!(sw_info["result"]["selected_adapter"]["is_software"], true);
    } else {
        run_err_env(
            &["render", "info", "--adapter", "software"],
            &[],
            "render.no_adapter",
        );
        let sw_out = dir.path("sw.png");
        run_err_env(
            &[
                "render",
                "image",
                "--project",
                proj.to_str().unwrap(),
                "--output",
                sw_out.to_str().unwrap(),
                "--width",
                "64",
                "--height",
                "64",
                "--engine",
                "gpu",
                "--adapter",
                "software",
            ],
            &[],
            "render.no_adapter",
        );
        assert!(!sw_out.exists());
    }

    if std::env::var("FORMORA_REQUIRE_GPU").as_deref() == Ok("1") {
        assert!(
            !adapters.is_empty(),
            "render.no_adapter: FORMORA_REQUIRE_GPU=1 requires at least one GPU adapter"
        );
    }
}

