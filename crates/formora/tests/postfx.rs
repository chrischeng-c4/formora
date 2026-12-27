//! Integration and acceptance tests for issue #157: TAA, bloom, depth of field, motion blur.
use formora::postfx::{BloomSettings, CameraLens, DofSettings, MotionBlurSettings, TaaSettings};
use formora::render_postfx::{
    bloom::apply_bloom,
    dof::{apply_dof, coc_diameter_px},
    motion_blur::apply_motion_blur,
    taa::{accumulate_taa, halton_jitter},
};
use serde_json::Value;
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
    run_ok(&["project", "init", "--project", proj.to_str().unwrap()]);
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"id":"cube","kind":"cube"}"#,
    ]);
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"id":"main","kind":"camera","translation":[0.0,-4.0,0.0],"rotation":[0.7071067811865476,0.0,0.0,0.7071067811865476]}"#,
    ]);
    run_ok(&[
        "scene",
        "set-active-camera",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"id":"main"}"#,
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

fn decode_rgba_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

/// Review #161: render.image with TAA enabled differs from disabled and is deterministic.
#[test]
fn review_render_image_taa_runs_and_is_deterministic() {
    let dir = TempDir::new("rev_taa");
    let proj = build_camera_cube_project(&dir);
    let no_taa = dir.path().join("no_taa.png");
    let taa1 = dir.path().join("taa1.png");
    let taa2 = dir.path().join("taa2.png");

    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "iso",
        "--width",
        "64",
        "--height",
        "64",
        "--engine",
        "cpu",
        "--output",
        no_taa.to_str().unwrap(),
    ]);
    run_ok(&[
        "render",
        "settings",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"taa":{"enabled":true,"samples":16}}"#,
    ]);
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "iso",
        "--width",
        "64",
        "--height",
        "64",
        "--engine",
        "cpu",
        "--output",
        taa1.to_str().unwrap(),
    ]);
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "iso",
        "--width",
        "64",
        "--height",
        "64",
        "--engine",
        "cpu",
        "--output",
        taa2.to_str().unwrap(),
    ]);
    let b0 = fs::read(&no_taa).unwrap();
    let b1 = fs::read(&taa1).unwrap();
    let b2 = fs::read(&taa2).unwrap();
    assert_eq!(
        b1, b2,
        "TAA render.image must be byte-identical across runs"
    );
    assert_ne!(
        b0, b1,
        "TAA enabled must actually run and change edge pixels"
    );
}

/// Review #161: render.image with DoF enabled + camera.set blurs an out-of-focus cube.
#[test]
fn review_render_image_dof_blurs_out_of_focus_object() {
    let dir = TempDir::new("rev_dof");
    let proj = build_camera_cube_project(&dir);
    let sharp = dir.path().join("sharp.png");
    let blurred = dir.path().join("blurred.png");

    run_ok(&[
        "camera",
        "set",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "main",
        "--input",
        r#"{"focal_mm":50,"f_stop":1.4,"focus_m":1.0,"shutter_degrees":180}"#,
    ]);
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "camera:main",
        "--width",
        "128",
        "--height",
        "128",
        "--engine",
        "cpu",
        "--output",
        sharp.to_str().unwrap(),
    ]);
    run_ok(&[
        "render",
        "settings",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"dof":{"enabled":true}}"#,
    ]);
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "camera:main",
        "--width",
        "128",
        "--height",
        "128",
        "--engine",
        "cpu",
        "--output",
        blurred.to_str().unwrap(),
    ]);
    let (_, _, p_sharp) = decode_rgba_png(&sharp);
    let (_, _, p_blur) = decode_rgba_png(&blurred);
    assert_ne!(
        p_sharp, p_blur,
        "DoF enabled on out-of-focus object must visibly blur the rendered image"
    );
}

/// Review #161: render_image_bytes with motion_blur enabled blurs along EvaluatedScene previous_world.
#[test]
fn review_render_image_motion_blur_uses_evaluated_velocity() {
    use formora::evaluated::{Evaluator, Stage};
    use formora::operation::Registry;
    use formora::scene::{Entity, EntityKind, Geometry, Scene, Transform};

    fn shift_prev(
        _scene: &Scene,
        evaluated: &mut formora::evaluated::EvaluatedScene,
    ) -> formora::operation::Result<()> {
        if let Some(el) = evaluated.elements.get_mut("cube") {
            let mut prev = el.world;
            prev[0][3] -= 0.5;
            el.previous_world = Some(prev);
        }
        Ok(())
    }

    let mut reg = Registry::new();
    reg.add_evaluator(Evaluator {
        stage: Stage::SimulationCache,
        name: "test_prev_world",
        run: shift_prev,
    })
    .unwrap();

    let mut scene = Scene::default();
    scene.entities.insert(
        "cube".into(),
        Entity {
            name: "cube".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Cube {
                    size: [1.0, 1.0, 1.0],
                },
                material: None,
            },
        },
    );

    let req = formora_render::operations::ImageBytesRequest {
        width: Some(96),
        height: Some(96),
        view: Some("front".into()),
        passes: vec![formora_render::cpu_raster::RenderPass::Color],
        engine: formora_render::cpu_raster::RenderEngine::Cpu,
        cluster_lod: false,
        pixel_error: 1.0,
        occlusion_culling: true,
        adapter: None,
    };

    let still = formora_render::operations::render_image_bytes(&reg, &scene, &req, 96, 8192)
        .unwrap()
        .png;

    scene.render_settings = Some(formora::scene::RenderSettings {
        motion_blur: Some(MotionBlurSettings { enabled: true }),
        ..formora::scene::RenderSettings::default()
    });
    let blurred = formora_render::operations::render_image_bytes(&reg, &scene, &req, 96, 8192)
        .unwrap()
        .png;

    assert_ne!(
        still, blurred,
        "motion_blur must blur moving element using EvaluatedScene::previous_world"
    );
}

/// Review #161: HDR bloom with threshold=1.0 triggers on bright HDR lights (> 1.0) in render.image.
#[test]
fn review_render_image_bloom_hdr_halo_above_threshold_one() {
    let dir = TempDir::new("rev_bloom");
    let proj = build_camera_cube_project(&dir);
    // Add a strong point light near the cube so linear HDR shading exceeds 1.0.
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"id":"key","kind":"light","translation":[0.0,-1.5,0.5],"color":[1.0,1.0,1.0],"intensity":500.0}"#,
    ]);
    let no_bloom = dir.path().join("no_bloom.png");
    let with_bloom = dir.path().join("with_bloom.png");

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
        no_bloom.to_str().unwrap(),
    ]);
    run_ok(&[
        "render",
        "settings",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"bloom":{"enabled":true,"intensity":0.5,"threshold":1.0}}"#,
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
        with_bloom.to_str().unwrap(),
    ]);
    assert_ne!(
        fs::read(&no_bloom).unwrap(),
        fs::read(&with_bloom).unwrap(),
        "bloom threshold=1.0 must trigger on linear HDR values > 1.0"
    );
}

/// Review #161: renaming or deleting a camera that has camera.set applied keeps scene valid.
#[test]
fn review_camera_rename_and_delete_keep_scene_valid() {
    let dir = TempDir::new("rev_cam");
    let proj = build_camera_cube_project(&dir);
    run_ok(&[
        "camera",
        "set",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "main",
        "--input",
        r#"{"focal_mm":35,"f_stop":2.8,"focus_m":3.0,"shutter_degrees":180}"#,
    ]);
    // Rename main -> hero.
    run_ok(&[
        "scene",
        "rename",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"id":"main","new_id":"hero"}"#,
    ]);
    let doc: Value = serde_json::from_slice(&fs::read(proj.join("project.json")).unwrap()).unwrap();
    assert!(doc["camera_lens"].get("main").is_none(), "{doc}");
    assert_eq!(doc["camera_lens"]["hero"]["focal_mm"], 35.0, "{doc}");

    // Clear active_camera before deleting hero camera cleanly.
    run_ok(&[
        "scene",
        "set-active-camera",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"id":null}"#,
    ]);
    run_ok(&[
        "scene",
        "delete",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        r#"{"id":"hero"}"#,
    ]);
    let doc2: Value =
        serde_json::from_slice(&fs::read(proj.join("project.json")).unwrap()).unwrap();
    assert!(doc2.get("camera_lens").is_none(), "{doc2}");
}
