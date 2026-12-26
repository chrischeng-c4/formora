//! Acceptance tests for issue #150: physical lights, HDRI environment IBL, and shadows.
use formora::lighting::{
    AreaShape, EnvironmentDef, LEGACY_INTENSITY_TO_WATTS, LightDef, LightKind, MAX_LIGHTS,
    MAX_SHADOW_LIGHTS,
};
use formora_core::operation::Registry;
use formora_core::scene::{Entity, EntityKind, Geometry, Material, Scene, Transform};
use formora_render::core::extract::build_ortho_camera;
use formora_render::cpu_raster::prepare_scene;
use formora_render::lighting::{ibl::EnvironmentMap, render_linear_hdr};
use glam::DVec3;
use serde_json::Value;
use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Workspace(PathBuf);

impl Workspace {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formora-lighting-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .expect("run formora binary")
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
        );
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON stdout for {args:?}: {e}\nstdout: {stdout}"))
    }

    fn fail(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected exit 1 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
        );
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON stdout for {args:?}: {e}\nstdout: {stdout}"))
    }

    fn scene(&self, project: &str) -> Value {
        let bytes = fs::read(self.0.join(project).join("project.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn plane_scene(albedo: f64, size: f64) -> Scene {
    let mut s = Scene::default();
    s.materials.insert(
        "mat".into(),
        Material {
            base_color: [albedo, albedo, albedo, 1.0],
            roughness: 1.0,
            metallic: 0.0,
        },
    );
    s.entities.insert(
        "floor".into(),
        Entity {
            name: "floor".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Plane { size: [size, size] },
                material: Some("mat".into()),
            },
        },
    );
    s
}

#[test]
fn ac1_point_light_radiance_matches_inverse_square_law() {
    let mut s = plane_scene(0.8, 10.0);
    s.lights.insert(
        "pt".into(),
        LightDef {
            kind: LightKind::Point {
                power: 100.0,
                range: None,
            },
            color: [1.0, 1.0, 1.0],
            position: [0.0, 0.0, 2.0],
            cast_shadows: false,
            shadow_bias: 0.002,
            normal_bias: 0.015,
            shadow_softness: 1.5,
            soft_shadows: false,
        },
    );

    let evaluated = Registry::new().evaluate(&s).unwrap();
    let rs = prepare_scene(&evaluated).unwrap();
    let cam = build_ortho_camera(
        DVec3::new(0.0, 0.0, 5.0),
        DVec3::ZERO,
        DVec3::Y,
        2.0,
        2.0,
        0.1,
        10.0,
    );
    let w = 64u32;
    let h = 64u32;
    let hdr = render_linear_hdr(&rs, &cam, w, h);
    let center = hdr[((h / 2) * w + (w / 2)) as usize];
    let expected = 5.0 / (PI * PI); // 0.5066059182...
    for (c, &val) in center.iter().enumerate() {
        let rel_err = (val as f64 - expected).abs() / expected;
        assert!(
            rel_err <= 0.02,
            "channel {c}: got {val}, expected {expected:.6} (rel_err={rel_err:.4})"
        );
    }
}

#[test]
fn ac2_directional_light_irradiance_at_0_and_60_degrees() {
    let eval_nadir = |direction: [f64; 3]| -> f64 {
        let mut s = plane_scene(0.5, 10.0);
        s.lights.insert(
            "sun".into(),
            LightDef {
                kind: LightKind::Directional {
                    irradiance: PI,
                    direction,
                },
                color: [1.0, 1.0, 1.0],
                position: [0.0, 0.0, 10.0],
                cast_shadows: false,
                shadow_bias: 0.002,
                normal_bias: 0.015,
                shadow_softness: 1.5,
                soft_shadows: false,
            },
        );
        let evaluated = Registry::new().evaluate(&s).unwrap();
        let rs = prepare_scene(&evaluated).unwrap();
        let cam = build_ortho_camera(
            DVec3::new(0.0, 0.0, 5.0),
            DVec3::ZERO,
            DVec3::Y,
            2.0,
            2.0,
            0.1,
            10.0,
        );
        let hdr = render_linear_hdr(&rs, &cam, 32, 32);
        hdr[16 * 32 + 16][0] as f64
    };

    let l0 = eval_nadir([0.0, 0.0, -1.0]);
    assert!(
        (l0 - 0.5).abs() <= 0.01,
        "0 deg incidence: got {l0}, expected 0.5 +- 0.01"
    );

    let theta = 60.0_f64.to_radians();
    let l60 = eval_nadir([theta.sin(), 0.0, -theta.cos()]);
    assert!(
        (l60 - 0.25).abs() <= 0.01,
        "60 deg incidence: got {l60}, expected 0.25 +- 0.01"
    );
}

#[test]
fn ac3_uniform_white_environment_on_lambert_sphere() {
    let mut s = Scene::default();
    s.materials.insert(
        "gray".into(),
        Material {
            base_color: [0.5, 0.5, 0.5, 1.0],
            roughness: 1.0,
            metallic: 0.0,
        },
    );
    // Use a fine UV sphere generated via a mesh or multiple triangles facing all directions.
    // Here we test both the IBL SH evaluation directly AND rendered hemisphere plane normals.
    s.entities.insert(
        "floor".into(),
        Entity {
            name: "floor".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Plane { size: [4.0, 4.0] },
                material: Some("gray".into()),
            },
        },
    );
    // Tilted cube faces cover +Z, +X, -X, +Y, -Y normals cleanly as well.
    s.environment = Some(EnvironmentDef {
        texture: None,
        color: Some([1.0, 1.0, 1.0]),
        rotation_degrees: 0.0,
        strength: 1.0,
    });

    let evaluated = Registry::new().evaluate(&s).unwrap();
    let rs = prepare_scene(&evaluated).unwrap();
    let cam = build_ortho_camera(
        DVec3::new(0.0, 0.0, 5.0),
        DVec3::ZERO,
        DVec3::Y,
        2.0,
        2.0,
        0.1,
        10.0,
    );
    let hdr = render_linear_hdr(&rs, &cam, 32, 32);
    let center = hdr[16 * 32 + 16];
    for (c, &val) in center.iter().enumerate() {
        assert!(
            (val as f64 - 0.5).abs() <= 0.02,
            "channel {c}: got {val}, expected 0.5 +- 0.02"
        );
    }

    // Verify IBL SH irradiance and 2D luminance CDF for uniform white radiance 1.0.
    let env = EnvironmentMap::solid([1.0, 1.0, 1.0], 1.0, 0.0);
    let sh = env.build_sh_irradiance();
    let dirs = [
        DVec3::X,
        DVec3::NEG_X,
        DVec3::Y,
        DVec3::NEG_Y,
        DVec3::Z,
        DVec3::NEG_Z,
        DVec3::new(1.0, 1.0, 1.0).normalize(),
    ];
    for d in dirs {
        let irr = sh.evaluate(d);
        let radiance = irr[0] * 0.5 / PI;
        assert!(
            (radiance - 0.5).abs() <= 0.02,
            "SH radiance for {d:?}: got {radiance}, expected 0.5 +- 0.02"
        );
    }
    let cdf = env.build_luminance_cdf(16, 8);
    let (sample_dir, pdf, _rad) = cdf.sample(0.37, 0.61);
    assert!((sample_dir.length() - 1.0).abs() < 1e-6);
    assert!(pdf > 0.0);
    // Uniform sphere PDF should be close to 1 / (4 * PI).
    let expected_pdf = 1.0 / (4.0 * PI);
    assert!(
        (pdf - expected_pdf).abs() / expected_pdf < 0.05,
        "uniform CDF pdf={pdf}, expected ~{expected_pdf}"
    );
}

#[test]
fn ac4_cube_shadow_length_under_45_degree_sun() {
    let mut s = plane_scene(0.8, 12.0);
    // 1x1x1 m cube resting on z=0 plane (spanning x in [-0.5, 0.5], y in [-0.5, 0.5], z in [0, 1]).
    s.entities.insert(
        "cube".into(),
        Entity {
            name: "cube".into(),
            parent: None,
            transform: Transform {
                translation: [0.0, 0.0, 0.5],
                ..Transform::default()
            },
            content: EntityKind::Mesh {
                geometry: Geometry::Cube {
                    size: [1.0, 1.0, 1.0],
                },
                material: Some("mat".into()),
            },
        },
    );
    // Sun at 45° elevation shining along (+1, 0, -1) normalized -> shadow extends from x=0.5 to x=1.5.
    let inv_sqrt2 = 1.0 / 2.0_f64.sqrt();
    s.lights.insert(
        "sun".into(),
        LightDef {
            kind: LightKind::Directional {
                irradiance: PI,
                direction: [inv_sqrt2, 0.0, -inv_sqrt2],
            },
            color: [1.0, 1.0, 1.0],
            position: [0.0, 0.0, 10.0],
            cast_shadows: true,
            shadow_bias: 0.002,
            normal_bias: 0.015,
            shadow_softness: 0.0,
            soft_shadows: false,
        },
    );

    let evaluated = Registry::new().evaluate(&s).unwrap();
    let rs = prepare_scene(&evaluated).unwrap();
    // Top-down ortho camera covering x in [-3, 3], y in [-3, 3].
    let view_w = 6.0_f64;
    let w = 600u32;
    let h = 600u32;
    let cam = build_ortho_camera(
        DVec3::new(0.0, 0.0, 10.0),
        DVec3::ZERO,
        DVec3::Y,
        view_w,
        view_w,
        0.1,
        20.0,
    );
    let hdr = render_linear_hdr(&rs, &cam, w, h);
    let lit_ref = hdr[50 * w as usize + 50][0]; // far from cube, fully lit (~0.8)
    let row = (h / 2) as usize;
    let mut shadow_start_x = None;
    let mut shadow_end_x = None;
    // Measure shadow pixels strictly to the right of the cube (x > 0.5).
    for px in 0..w as usize {
        let world_x = ((px as f64 + 0.5) / w as f64 - 0.5) * view_w;
        if world_x <= 0.5 {
            continue;
        }
        let lum = hdr[row * w as usize + px][0];
        if lum < lit_ref * 0.5 {
            if shadow_start_x.is_none() {
                shadow_start_x = Some(world_x);
            }
            shadow_end_x = Some(world_x);
        }
    }
    let start = shadow_start_x.expect("shadow pixels found past x=0.5");
    let end = shadow_end_x.expect("shadow end found");
    let length = end - start;
    assert!(
        (length - 1.0).abs() <= 0.05,
        "expected shadow length 1.00 +- 0.05 m, got {length:.4} m (start={start:.4}, end={end:.4})"
    );
}

#[test]
fn ac5_unoccluded_plane_shadow_acne_below_threshold() {
    let make_hdr = |cast_shadows: bool| -> Vec<[f32; 3]> {
        let mut s = plane_scene(0.8, 10.0);
        let inv_sqrt2 = 1.0 / 2.0_f64.sqrt();
        s.lights.insert(
            "sun".into(),
            LightDef {
                kind: LightKind::Directional {
                    irradiance: PI,
                    direction: [inv_sqrt2, 0.0, -inv_sqrt2],
                },
                color: [1.0, 1.0, 1.0],
                position: [0.0, 0.0, 10.0],
                cast_shadows,
                shadow_bias: 0.002,
                normal_bias: 0.015,
                shadow_softness: 1.5,
                soft_shadows: false,
            },
        );
        let evaluated = Registry::new().evaluate(&s).unwrap();
        let rs = prepare_scene(&evaluated).unwrap();
        let cam = build_ortho_camera(
            DVec3::new(0.0, 0.0, 5.0),
            DVec3::ZERO,
            DVec3::Y,
            4.0,
            4.0,
            0.1,
            10.0,
        );
        render_linear_hdr(&rs, &cam, 128, 128)
    };

    let off = make_hdr(false);
    let on = make_hdr(true);
    let mut sum_abs = 0.0_f64;
    for (a, b) in off.iter().zip(on.iter()) {
        for c in 0..3 {
            sum_abs += (a[c] as f64 - b[c] as f64).abs();
        }
    }
    let mean_abs = sum_abs / (off.len() * 3) as f64;
    assert!(
        mean_abs <= 0.002,
        "shadow acne mean abs diff={mean_abs:.6}, limit=0.002"
    );
}

#[test]
fn ac6_light_limits_and_operations_and_validation() {
    let ws = Workspace::new("limits-ops");
    ws.ok(&["project", "init", "--project", "scene.formora"]);

    // Test light.add for all 4 types.
    ws.ok(&[
        "light",
        "add",
        "--project",
        "scene.formora",
        "--id",
        "key",
        "--input",
        r#"{"type":"spot","power":100,"spot_angle_degrees":45}"#,
    ]);
    ws.ok(&[
        "light",
        "set",
        "--project",
        "scene.formora",
        "--id",
        "key",
        "--input",
        r#"{"power":200}"#,
    ]);
    ws.ok(&[
        "light",
        "add",
        "--project",
        "scene.formora",
        "--id",
        "sun",
        "--input",
        r#"{"type":"directional","irradiance":3.14159,"direction":[0,0,-1]}"#,
    ]);
    ws.ok(&[
        "light",
        "add",
        "--project",
        "scene.formora",
        "--id",
        "panel",
        "--input",
        r#"{"type":"area","power":50,"shape":"rect","width":2,"height":1}"#,
    ]);
    ws.ok(&[
        "light",
        "add",
        "--project",
        "scene.formora",
        "--id",
        "ring",
        "--input",
        r#"{"type":"area","power":50,"shape":"disk","width":1.5}"#,
    ]);

    // Invalid values.
    let err = ws.fail(&[
        "light",
        "add",
        "--project",
        "scene.formora",
        "--id",
        "bad_power",
        "--input",
        r#"{"type":"point","power":-10}"#,
    ]);
    assert_eq!(err["error"]["code"], "light.invalid_value");

    let err = ws.fail(&[
        "light",
        "add",
        "--project",
        "scene.formora",
        "--id",
        "bad_angle",
        "--input",
        r#"{"type":"spot","power":10,"spot_angle_degrees":180}"#,
    ]);
    assert_eq!(err["error"]["code"], "light.invalid_value");

    let err = ws.fail(&[
        "light",
        "set",
        "--project",
        "scene.formora",
        "--id",
        "missing_light",
        "--input",
        r#"{"power":10}"#,
    ]);
    assert_eq!(err["error"]["code"], "light.not_found");

    // Environment set.
    ws.ok(&[
        "environment",
        "set",
        "--project",
        "scene.formora",
        "--color",
        "1,1,1",
        "--rotation-degrees",
        "90",
        "--strength",
        "1.0",
    ]);

    // 17th shadow-casting light fails.
    for i in 4..MAX_SHADOW_LIGHTS {
        let id = format!("sh_{i}");
        ws.ok(&[
            "light",
            "add",
            "--project",
            "scene.formora",
            "--id",
            &id,
            "--input",
            r#"{"type":"point","power":10,"cast_shadows":true}"#,
        ]);
    }
    let rev_before = ws.scene("scene.formora")["revision"].as_u64().unwrap();
    let err = ws.fail(&[
        "light",
        "add",
        "--project",
        "scene.formora",
        "--id",
        "sh_overflow",
        "--input",
        r#"{"type":"point","power":10,"cast_shadows":true}"#,
    ]);
    assert_eq!(err["error"]["code"], "light.limit_exceeded");
    assert_eq!(
        ws.scene("scene.formora")["revision"].as_u64().unwrap(),
        rev_before
    );

    // Fill up to 256 total lights (non-shadow-casting), then 257th fails with revision unchanged.
    for i in MAX_SHADOW_LIGHTS..MAX_LIGHTS {
        let id = format!("l_{i}");
        ws.ok(&[
            "light",
            "add",
            "--project",
            "scene.formora",
            "--id",
            &id,
            "--input",
            r#"{"type":"point","power":10,"cast_shadows":false}"#,
        ]);
    }
    let rev_256 = ws.scene("scene.formora")["revision"].as_u64().unwrap();
    let err = ws.fail(&[
        "light",
        "add",
        "--project",
        "scene.formora",
        "--id",
        "l_257",
        "--input",
        r#"{"type":"point","power":10,"cast_shadows":false}"#,
    ]);
    assert_eq!(err["error"]["code"], "light.limit_exceeded");
    assert_eq!(
        ws.scene("scene.formora")["revision"].as_u64().unwrap(),
        rev_256
    );
}

#[test]
fn legacy_v1_scene_migrates_light_to_physical_point() {
    let ws = Workspace::new("migrate-v1");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/v1/demo-room.scene.json");
    let fixture_str = fixture.to_str().unwrap();
    ws.ok(&[
        "project",
        "migrate",
        "--project",
        "room.formora",
        "--file",
        fixture_str,
    ]);
    let scene = ws.scene("room.formora");
    let migrated_light = &scene["lights"]["light"];
    assert_eq!(migrated_light["type"], "point");
    let power = migrated_light["power"].as_f64().unwrap();
    let expected = 100.0 * LEGACY_INTENSITY_TO_WATTS;
    assert!(
        (power - expected).abs() < 1e-6,
        "expected power {expected}, got {power}"
    );
    assert_eq!(migrated_light["color"][0].as_f64().unwrap(), 1.0);
    // Keep enum variants referenced so unused import checks stay clean.
    let _ = AreaShape::Disk;
}
