//! Integration and acceptance tests for issue #157: TAA, bloom, depth of field, motion blur.
use formora::postfx::{
    BloomSettings, CameraLens, DofSettings, MotionBlurSettings, TaaSettings,
};
use formora::render_postfx::{
    bloom::apply_bloom,
    dof::{apply_dof, coc_diameter_px},
    motion_blur::apply_motion_blur,
    taa::{accumulate_taa, halton_jitter},
};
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
            "formora-postfx-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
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

fn build_camera_cube_project(dir: &TempDir) -> PathBuf {
    let proj = dir.project("scene.formora");
    let batch = json!({
        "operations": [
            {"operation": "scene.create", "input": {"id": "cube", "kind": "cube"}},
            {"operation": "scene.create", "input": {
                "id": "main",
                "kind": "camera",
                "translation": [0.0, -4.0, 0.0],
                "rotation": [1.5707963267948966, 0.0, 0.0]
            }},
            {"operation": "scene.set_active_camera", "input": {"id": "main"}}
        ]
    });
    run_ok(&["project", "new", "--project", proj.to_str().unwrap()]);
    let batch_path = dir.path().join("batch.json");
    fs::write(&batch_path, serde_json::to_string(&batch).unwrap()).unwrap();
    run_ok(&[
        "batch",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        batch_path.to_str().unwrap(),
    ]);
    proj
}

/// AC1: 50 mm, f/2, focus 2 m, object at 4 m, width 1920 => bokeh disc diameter 17.1 px +- 2 px.
#[test]
fn ac1_dof_bokeh_diameter_matches_thin_lens() {
    let lens = CameraLens {
        focal_mm: 50.0,
        f_stop: 2.0,
        focus_m: 2.0,
        shutter_degrees: 180.0,
        sensor_width_mm: 36.0,
    };
    let expected = (2500.0 / 3900.0) * 0.5 * (1920.0 / 36.0);
    let actual = coc_diameter_px(4.0, &lens, 1920);
    assert!(
        (actual - expected).abs() < 1e-6,
        "coc_diameter_px mismatch: got {actual}, expected {expected}"
    );
    assert!((actual - 17.1).abs() < 0.05, "got {actual}");

    // Render a single bright point light pixel at depth 4.0 m on a dark background.
    // Use a narrow height strip containing the center to keep the test fast.
    let width = 1920_u32;
    let height = 64_u32;
    let cx = width / 2;
    let cy = height / 2;
    let len = (width * height) as usize;
    let mut color = vec![[0.0_f32, 0.0, 0.0, 1.0]; len];
    let mut depth = vec![f32::INFINITY; len];
    let idx = (cy * width + cx) as usize;
    color[idx] = [500.0, 500.0, 500.0, 1.0];
    depth[idx] = 4.0;

    let out = apply_dof(&color, &depth, width, height, &lens);
    let mut min_x = width;
    let mut max_x = 0_u32;
    let mut min_y = height;
    let mut max_y = 0_u32;
    for y in 0..height {
        for x in 0..width {
            let p = out[(y * width + x) as usize];
            if p[0] > 0.01 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    let diam_x = (max_x - min_x + 1) as f64;
    let diam_y = (max_y - min_y + 1) as f64;
    assert!(
        (diam_x - 17.1).abs() <= 2.0,
        "horizontal bokeh diameter {diam_x} not within 17.1 +- 2.0 px"
    );
    assert!(
        (diam_y - 17.1).abs() <= 2.0,
        "vertical bokeh diameter {diam_y} not within 17.1 +- 2.0 px"
    );

    // Verify camera.set CLI and render.settings dof wiring.
    let dir = TempDir::new("ac1");
    let proj = build_camera_cube_project(&dir);
    let res = run_ok(&[
        "camera",
        "set",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "main",
        "--input",
        r#"{"focal_mm":50,"f_stop":2,"focus_m":2,"shutter_degrees":180}"#,
    ]);
    assert_eq!(res["result"]["focal_mm"], 50.0);
    assert_eq!(res["result"]["f_stop"], 2.0);
    assert_eq!(res["result"]["focus_m"], 2.0);
    assert_eq!(res["result"]["shutter_degrees"], 180.0);
    assert_eq!(res["result"]["sensor_width_mm"], 36.0);

    let rs = run_ok(&[
        "render",
        "settings",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"dof":{"enabled":true}}"#,
    ]);
    assert_eq!(rs["result"]["dof"]["enabled"], true);
}

/// AC2: cube moving 100 px/frame, shutter 180 deg => blur streak length 50 +- 3 px.
#[test]
fn ac2_motion_blur_streak_length() {
    let width = 320_u32;
    let height = 64_u32;
    let len = (width * height) as usize;
    let mut color = vec![[0.0_f32, 0.0, 0.0, 1.0]; len];
    let mut velocity = vec![[0.0_f32, 0.0]; len];
    // Thin vertical bar representing a moving edge at x = 160 moving +100 px/frame.
    let bar_x = 160_u32;
    for y in 20..44 {
        let idx = (y * width + bar_x) as usize;
        color[idx] = [1.0, 1.0, 1.0, 1.0];
        velocity[idx] = [100.0, 0.0];
    }

    let blurred = apply_motion_blur(&color, &velocity, width, height, 180.0, false);
    let row = 32_usize;
    let mut min_x = width;
    let mut max_x = 0_u32;
    for x in 0..width {
        if blurred[row * width as usize + x as usize][0] > 0.001 {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
        }
    }
    let streak_len = (max_x - min_x + 1) as f64;
    assert!(
        (streak_len - 50.0).abs() <= 3.0,
        "streak length {streak_len} not within 50 +- 3 px (min_x={min_x}, max_x={max_x})"
    );

    // Offline subframe accumulation flag disables motion blur.
    let disabled = apply_motion_blur(&color, &velocity, width, height, 180.0, true);
    assert_eq!(disabled, color);

    // Zero velocity applies no blur.
    let zero_vel = vec![[0.0_f32, 0.0]; len];
    let no_blur = apply_motion_blur(&color, &zero_vel, width, height, 180.0, false);
    assert_eq!(no_blur, color);
}

/// AC3: slanted black/white edge, TAA 16 samples vs 256x supersampled reference has RMSE <= 50% of no-TAA.
#[test]
fn ac3_taa_halton_reduces_slanted_edge_rmse() {
    let w = 64_u32;
    let h = 64_u32;
    // Slanted edge: white if x*cos(theta) + y*sin(theta) > c else black.
    let eval_edge = |px: f64, py: f64| -> f32 {
        let theta = 0.37_f64;
        let d = px * theta.cos() + py * theta.sin() - 32.0;
        if d > 0.0 { 1.0 } else { 0.0 }
    };
    let render_with_jitter = |jx: f64, jy: f64| -> Vec<[f32; 4]> {
        let mut buf = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = eval_edge(f64::from(x) + 0.5 + jx, f64::from(y) + 0.5 + jy);
                buf.push([v, v, v, 1.0]);
            }
        }
        buf
    };

    // 256x supersampled reference (16x16 regular grid).
    let mut reference = vec![[0.0_f32; 4]; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0.0_f64;
            for sy in 0..16 {
                for sx in 0..16 {
                    let jx = (f64::from(sx) + 0.5) / 16.0 - 0.5;
                    let jy = (f64::from(sy) + 0.5) / 16.0 - 0.5;
                    sum += f64::from(eval_edge(f64::from(x) + 0.5 + jx, f64::from(y) + 0.5 + jy));
                }
            }
            let v = (sum / 256.0) as f32;
            reference[(y * w + x) as usize] = [v, v, v, 1.0];
        }
    }

    let no_taa = render_with_jitter(0.0, 0.0);
    let samples: Vec<Vec<[f32; 4]>> = (0..16)
        .map(|i| {
            let (jx, jy) = halton_jitter(i);
            render_with_jitter(jx, jy)
        })
        .collect();
    let taa = accumulate_taa(&samples);
    let taa_again = accumulate_taa(&samples);
    assert_eq!(taa, taa_again, "TAA must be deterministic");

    let rmse = |img: &[[f32; 4]]| -> f64 {
        let sum: f64 = img
            .iter()
            .zip(reference.iter())
            .map(|(a, b)| {
                let d = f64::from(a[0]) - f64::from(b[0]);
                d * d
            })
            .sum();
        (sum / img.len() as f64).sqrt()
    };

    let no_taa_rmse = rmse(&no_taa);
    let taa_rmse = rmse(&taa);
    assert!(
        no_taa_rmse > 0.01,
        "reference edge should alias without TAA, got {no_taa_rmse}"
    );
    assert!(
        taa_rmse <= 0.5 * no_taa_rmse,
        "TAA RMSE {taa_rmse} must be <= 50% of no-TAA RMSE {no_taa_rmse}"
    );
}

/// AC4: bloom intensity=0 OR threshold > max pixel value is byte-identical to bloom disabled.
#[test]
fn ac4_bloom_byte_identical_when_noop() {
    let dir = TempDir::new("ac4");
    let proj = build_camera_cube_project(&dir);
    let disabled_png = dir.path().join("disabled.png");
    let zero_intensity_png = dir.path().join("zero_intensity.png");
    let high_threshold_png = dir.path().join("high_threshold.png");

    // Disabled (default).
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "front",
        "--width",
        "64",
        "--height",
        "64",
        "--engine",
        "cpu",
        "--output",
        disabled_png.to_str().unwrap(),
    ]);
    let baseline = fs::read(&disabled_png).unwrap();

    // Enabled with intensity = 0.
    run_ok(&[
        "render",
        "settings",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"bloom":{"enabled":true,"intensity":0.0,"threshold":0.5}}"#,
    ]);
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "front",
        "--width",
        "64",
        "--height",
        "64",
        "--engine",
        "cpu",
        "--output",
        zero_intensity_png.to_str().unwrap(),
    ]);
    assert_eq!(fs::read(&zero_intensity_png).unwrap(), baseline);

    // Enabled with intensity > 0 and threshold higher than max pixel value.
    run_ok(&[
        "render",
        "settings",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"bloom":{"enabled":true,"intensity":0.5,"threshold":100.0}}"#,
    ]);
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "front",
        "--width",
        "64",
        "--height",
        "64",
        "--engine",
        "cpu",
        "--output",
        high_threshold_png.to_str().unwrap(),
    ]);
    assert_eq!(fs::read(&high_threshold_png).unwrap(), baseline);

    // Unit-level guarantee: apply_bloom returns None for no-op cases.
    let img = vec![[0.5_f32, 0.4, 0.3, 1.0]; 16 * 16];
    assert!(
        apply_bloom(
            &img,
            16,
            16,
            &BloomSettings {
                enabled: true,
                intensity: 0.0,
                threshold: 0.1,
            }
        )
        .is_none()
    );
    assert!(
        apply_bloom(
            &img,
            16,
            16,
            &BloomSettings {
                enabled: true,
                intensity: 0.5,
                threshold: 1.0,
            }
        )
        .is_none()
    );
    assert!(
        apply_bloom(
            &img,
            16,
            16,
            &BloomSettings {
                enabled: true,
                intensity: 0.5,
                threshold: 0.2,
            }
        )
        .is_some()
    );

    // Sanity check default settings are all disabled.
    assert!(!TaaSettings::default().enabled);
    assert!(!BloomSettings::default().enabled);
    assert!(!DofSettings::default().enabled);
    assert!(!MotionBlurSettings::default().enabled);
}

/// AC5: camera.set with f_stop=0 fails with render.invalid_setting, exit 1, revision unchanged.
#[test]
fn ac5_invalid_settings_rejected_without_revision_change() {
    let dir = TempDir::new("ac5");
    let proj = build_camera_cube_project(&dir);
    let project_json = proj.join("project.json");
    let before = fs::read(&project_json).unwrap();
    let before_doc: Value = serde_json::from_slice(&before).unwrap();
    let rev_before = before_doc["revision"].as_u64().unwrap();

    run_err(
        &[
            "camera",
            "set",
            "--project",
            proj.to_str().unwrap(),
            "--id",
            "main",
            "--input",
            r#"{"f_stop":0}"#,
        ],
        "render.invalid_setting",
    );
    let after: Value = serde_json::from_slice(&fs::read(&project_json).unwrap()).unwrap();
    assert_eq!(after["revision"].as_u64().unwrap(), rev_before);
    assert_eq!(fs::read(&project_json).unwrap(), before);

    // Invalid focal_mm, focus_m <= focal_m, shutter_degrees out of range.
    for bad in [
        r#"{"focal_mm":0}"#,
        r#"{"focal_mm":-50}"#,
        r#"{"focal_mm":50,"focus_m":0.05}"#,
        r#"{"shutter_degrees":-1}"#,
        r#"{"shutter_degrees":361}"#,
        r#"{"sensor_width_mm":0}"#,
    ] {
        run_err(
            &[
                "camera",
                "set",
                "--project",
                proj.to_str().unwrap(),
                "--id",
                "main",
                "--input",
                bad,
            ],
            "render.invalid_setting",
        );
    }

    // Invalid render.settings postfx parameters.
    for bad in [
        r#"{"taa":{"samples":0}}"#,
        r#"{"taa":{"samples":257}}"#,
        r#"{"bloom":{"intensity":-0.1}}"#,
        r#"{"bloom":{"threshold":-1.0}}"#,
    ] {
        run_err(
            &[
                "render",
                "settings",
                "--project",
                proj.to_str().unwrap(),
                "--input",
                bad,
            ],
            "render.invalid_setting",
        );
    }
}
