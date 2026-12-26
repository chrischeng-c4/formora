//! End-to-end tests for issue #156: `image.compare` and `render.suite`.
use formora_render::exr_io::{LinearImage, write_exr_f32};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

fn formora_bin() -> &'static str {
    env!("CARGO_BIN_EXE_formora")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "formora-render-suite-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_cli(args: &[&str]) -> (i32, Value) {
    let out = Command::new(formora_bin()).args(args).output().unwrap();
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(out.stdout).unwrap();
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}):\nstdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, parsed)
}

fn run_cli_env(args: &[&str], env_key: &str, env_val: &str) -> (i32, Value) {
    let out = Command::new(formora_bin())
        .args(args)
        .env(env_key, env_val)
        .output()
        .unwrap();
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(out.stdout).unwrap();
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}):\nstdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, parsed)
}

fn uniform_exr(path: &Path, width: u32, height: u32, rgb: [f32; 3]) {
    let count = (width as usize) * (height as usize);
    let mut data = Vec::with_capacity(count * 4);
    for _ in 0..count {
        data.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 1.0]);
    }
    let img = LinearImage {
        width,
        height,
        data,
    };
    write_exr_f32(path, &img).unwrap();
}

/// AC1: Identical image comparison yields rmse=0, max_abs=0, ssim=1.0 (within 1e-12), exit 0.
#[test]
fn image_compare_identical_exr_and_diff_png() {
    let dir = temp_dir("ac1");
    let a = dir.join("a.exr");
    let diff = dir.join("diff.png");
    uniform_exr(&a, 16, 16, [0.42, 0.25, 0.78]);

    let (code, body) = run_cli(&[
        "image",
        "compare",
        "--a",
        a.to_str().unwrap(),
        "--b",
        a.to_str().unwrap(),
        "--metric",
        "ssim",
        "--min",
        "0.999",
        "--diff",
        diff.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "body={body}");
    assert_eq!(body["ok"], true);
    let res = &body["result"];
    assert_eq!(res["passed"], true);
    assert!(res["rmse"].as_f64().unwrap().abs() < 1e-12);
    assert!(res["max_abs"].as_f64().unwrap().abs() < 1e-12);
    assert!(res["mean_rel"].as_f64().unwrap().abs() < 1e-12);
    assert!((res["ssim"].as_f64().unwrap() - 1.0).abs() < 1e-12);
    assert!(diff.is_file(), "diff.png should be written");
    let _ = std::fs::remove_dir_all(&dir);
}

/// AC2: Uniform 0.5 vs uniform 0.6 gives rmse=0.1, max_abs=0.1 (within 1e-6).
#[test]
fn image_compare_uniform_delta_and_threshold_exit_2() {
    let dir = temp_dir("ac2");
    let a = dir.join("half.exr");
    let b = dir.join("six_tenths.exr");
    uniform_exr(&a, 16, 16, [0.5, 0.5, 0.5]);
    uniform_exr(&b, 16, 16, [0.6, 0.6, 0.6]);

    let (code, body) = run_cli(&[
        "image",
        "compare",
        "--a",
        a.to_str().unwrap(),
        "--b",
        b.to_str().unwrap(),
        "--metric",
        "rmse",
        "--max",
        "0.05",
    ]);
    assert_eq!(code, 2, "threshold exceeded must exit 2: body={body}");
    assert_eq!(body["ok"], true);
    let res = &body["result"];
    assert_eq!(res["passed"], false);
    assert!((res["rmse"].as_f64().unwrap() - 0.1).abs() < 1e-6);
    assert!((res["max_abs"].as_f64().unwrap() - 0.1).abs() < 1e-6);
    let expected_mean_rel = 0.1 / (0.6 + 1e-3);
    assert!((res["mean_rel"].as_f64().unwrap() - expected_mean_rel).abs() < 1e-5);
    let _ = std::fs::remove_dir_all(&dir);
}

/// AC3: Different dimensions return image.size_mismatch with exit code 1.
#[test]
fn image_compare_size_mismatch_exit_1() {
    let dir = temp_dir("ac3");
    let a = dir.join("small.exr");
    let b = dir.join("big.exr");
    uniform_exr(&a, 16, 16, [0.2, 0.2, 0.2]);
    uniform_exr(&b, 32, 16, [0.2, 0.2, 0.2]);

    let (code, body) = run_cli(&[
        "image",
        "compare",
        "--a",
        a.to_str().unwrap(),
        "--b",
        b.to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "body={body}");
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"], "image.size_mismatch");
    let _ = std::fs::remove_dir_all(&dir);
}

/// AC4: Perturbing one case's base_color by 0.1 makes render.suite exit 2 and name the case.
#[test]
fn render_suite_detects_material_perturbation() {
    let dir = temp_dir("ac4");
    let manifest_path = dir.join("suite.json");
    let report_path = dir.join("report.json");
    let refs_dir = dir.join("references");
    std::fs::create_dir_all(&refs_dir).unwrap();

    let manifest = json!({
        "version": 1,
        "cases": [
            {
                "name": "red_box",
                "operations": [
                    {"operation": "material.set", "input": {"id": "mat_a", "base_color": [0.7, 0.2, 0.2, 1.0], "roughness": 0.5, "metallic": 0.0}},
                    {"operation": "scene.create", "input": {"id": "box", "kind": "cube", "material": "mat_a"}}
                ],
                "engine": "cpu",
                "width": 64,
                "height": 64,
                "view": "iso",
                "passes": ["color"],
                "seed": 0,
                "metric": "rmse",
                "max": 0.01,
                "reference": "references/red_box.png"
            }
        ]
    });
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let (up_code, up_body) = run_cli(&[
        "render",
        "suite",
        "--manifest",
        manifest_path.to_str().unwrap(),
        "--update-reference",
    ]);
    assert_eq!(up_code, 0, "update failed: {up_body}");

    let perturbed = json!({
        "version": 1,
        "cases": [
            {
                "name": "red_box",
                "operations": [
                    {"operation": "material.set", "input": {"id": "mat_a", "base_color": [0.8, 0.2, 0.2, 1.0], "roughness": 0.5, "metallic": 0.0}},
                    {"operation": "scene.create", "input": {"id": "box", "kind": "cube", "material": "mat_a"}}
                ],
                "engine": "cpu",
                "width": 64,
                "height": 64,
                "view": "iso",
                "passes": ["color"],
                "seed": 0,
                "metric": "rmse",
                "max": 0.01,
                "reference": "references/red_box.png"
            }
        ]
    });
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&perturbed).unwrap(),
    )
    .unwrap();

    let (code, body) = run_cli(&[
        "render",
        "suite",
        "--manifest",
        manifest_path.to_str().unwrap(),
        "--report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 2, "perturbed suite must exit 2: body={body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["passed"], false);
    assert_eq!(body["result"]["failed"], 1);
    let case = &body["result"]["cases"][0];
    assert_eq!(case["name"], "red_box");
    assert_eq!(case["status"], "failed");
    assert!(report_path.is_file(), "report.json should be written");
    let _ = std::fs::remove_dir_all(&dir);
}

/// AC5: Without a GPU adapter, skipped == gpu_case_count and passed excludes them.
#[test]
fn render_suite_skips_gpu_cases_without_adapter() {
    let manifest = repo_root().join("tests/render/suite.json");
    let (code, body) = run_cli_env(
        &["render", "suite", "--manifest", manifest.to_str().unwrap()],
        "FORMORA_DISABLE_GPU",
        "1",
    );
    assert_eq!(code, 0, "body={body}");
    let res = &body["result"];
    assert_eq!(res["passed"], true);
    let cases = res["cases"].as_array().unwrap();
    let gpu_cases = cases.iter().filter(|c| c["engine"] == "gpu").count();
    let cpu_cases = cases.iter().filter(|c| c["engine"] == "cpu").count();
    assert!(gpu_cases >= 1, "expected at least 1 gpu case in manifest");
    assert!(cpu_cases >= 4, "expected at least 4 cpu cases in manifest");
    assert_eq!(res["skipped"].as_u64().unwrap() as usize, gpu_cases);
    assert_eq!(
        res["counts"]["passed"].as_u64().unwrap() as usize,
        cpu_cases
    );
}

/// AC6: Clean checkout runs tests/render/suite.json with >= 4 passing cases and <= 5 MiB refs.
#[test]
fn render_suite_repo_manifest_passes_within_budget() {
    let manifest = repo_root().join("tests/render/suite.json");
    let manifest_dir = manifest.parent().unwrap();
    let manifest_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    for case in manifest_json["cases"].as_array().unwrap() {
        let rel = case["reference"].as_str().unwrap();
        let ref_path = manifest_dir.join(rel);
        assert!(
            ref_path.is_file(),
            "manifest case {:?} reference missing on disk: {}",
            case["name"],
            ref_path.display()
        );
    }
    let (code, body) = run_cli(&["render", "suite", "--manifest", manifest.to_str().unwrap()]);
    assert_eq!(code, 0, "body={body}");
    let res = &body["result"];
    assert_eq!(res["passed"], true);
    assert!(res["counts"]["passed"].as_u64().unwrap() >= 4);
    assert!(res["reference_bytes"].as_u64().unwrap() <= 5 * 1024 * 1024);
}

/// Review #109 regression: NaN/Inf EXR pixels and invalid thresholds must be rejected, not pass.
#[test]
fn image_compare_rejects_non_finite_pixels_and_bad_thresholds() {
    let dir = temp_dir("review109-nonfinite");
    let valid = dir.join("valid.exr");
    let nan_img = dir.join("nan.exr");
    let inf_img = dir.join("inf.exr");
    uniform_exr(&valid, 16, 16, [0.5, 0.5, 0.5]);
    uniform_exr(&nan_img, 16, 16, [f32::NAN, 0.5, 0.5]);
    uniform_exr(&inf_img, 16, 16, [f32::INFINITY, 0.5, 0.5]);

    let (code, body) = run_cli(&[
        "image",
        "compare",
        "--a",
        nan_img.to_str().unwrap(),
        "--b",
        valid.to_str().unwrap(),
        "--metric",
        "max_abs",
        "--max",
        "0.0",
    ]);
    assert_eq!(code, 1, "NaN EXR must fail with exit 1: body={body}");
    assert_eq!(body["error"]["code"], "image.invalid");

    let (code, body) = run_cli(&[
        "image",
        "compare",
        "--a",
        inf_img.to_str().unwrap(),
        "--b",
        valid.to_str().unwrap(),
        "--metric",
        "rmse",
        "--max",
        "0.1",
    ]);
    assert_eq!(code, 1, "Inf EXR must fail with exit 1: body={body}");
    assert_eq!(body["error"]["code"], "image.invalid");

    let (code, body) = run_cli(&[
        "image",
        "compare",
        "--a",
        valid.to_str().unwrap(),
        "--b",
        valid.to_str().unwrap(),
        "--metric",
        "rmse",
        "--min",
        "0.5",
        "--max",
        "0.1",
    ]);
    assert_eq!(code, 1, "min > max must fail with exit 1: body={body}");
    assert_eq!(body["error"]["code"], "input.invalid");
    let _ = std::fs::remove_dir_all(&dir);
}
