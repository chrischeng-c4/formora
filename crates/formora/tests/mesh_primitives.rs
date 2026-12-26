//! End-to-end tests for issue #134: procedural mesh primitive operations.
use formora::mesh::topology::{AttributeType, Domain, Mesh, Value as TopoValue};
use formora::scene::{EntityKind, Geometry, Scene};
use formora_mesh::check::FindingKind;
use formora_mesh::triangulate;
use glam::DVec3;
use serde_json::{Value, json};
use std::f64::consts::PI;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const PROJECT: &str = "chair.formora";

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-mesh-primitives-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn init() -> Self {
        let ws = Self::new();
        ws.ok(&["project", "init", "--project", PROJECT]);
        ws
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run_cli(&self, args: &[&str], stdin_bytes: &[u8]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || stdin.write_all(stdin_bytes));
            child.wait_with_output().unwrap()
        })
    }

    #[track_caller]
    fn answer(&self, args: &[&str], stdin_bytes: &[u8], exit: i32) -> Value {
        let output = self.run_cli(args, stdin_bytes);
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("stdout must be one JSON document")
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> Value {
        let doc = self.answer(args, b"", 0);
        assert_eq!(doc["ok"], true, "{doc}");
        doc
    }

    #[track_caller]
    fn op_ok(&self, op: &str, input: &Value) -> Value {
        let args = ["ops", "run", op, "--project", PROJECT, "--input", "-"];
        let doc = self.answer(&args, input.to_string().as_bytes(), 0);
        assert_eq!(doc["ok"], true, "{doc}");
        doc
    }

    #[track_caller]
    fn op_error(&self, op: &str, input: &Value, code: &str, path: &str) -> Value {
        let before = fs::read(self.path(PROJECT).join("project.json")).unwrap();
        let args = ["ops", "run", op, "--project", PROJECT, "--input", "-"];
        let doc = self.answer(&args, input.to_string().as_bytes(), 1);
        assert_eq!(doc["ok"], false, "{doc}");
        assert_eq!(doc["error"]["code"], code, "{doc}");
        assert_eq!(doc["error"]["path"], path, "{doc}");
        let after = fs::read(self.path(PROJECT).join("project.json")).unwrap();
        assert_eq!(before, after, "failed call must not change project.json");
        doc
    }

    fn with_scene<T>(&self, f: impl FnMut(&Scene) -> formora::operation::Result<T>) -> T {
        let (_, out) = formora::project::read(&self.path(PROJECT), f).unwrap();
        out
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn signed_volume(mesh: &Mesh) -> f64 {
    let tri = triangulate(mesh);
    assert!(
        tri.diagnostics.is_empty(),
        "unexpected triangulation diagnostics: {:?}",
        tri.diagnostics
    );
    let mut sum = 0.0;
    for [c0, c1, c2] in tri.triangles {
        let a = DVec3::from_array(mesh.position(mesh.corner_vertex(c0)));
        let b = DVec3::from_array(mesh.position(mesh.corner_vertex(c1)));
        let c = DVec3::from_array(mesh.position(mesh.corner_vertex(c2)));
        sum += a.dot(b.cross(c)) / 6.0;
    }
    sum
}

fn assert_has_valid_uv_layer(mesh: &Mesh) {
    let layer = mesh
        .layers()
        .into_iter()
        .find(|l| l.name == "uv")
        .expect("mesh must have a default 'uv' layer");
    assert_eq!(layer.domain, Domain::Corner);
    assert_eq!(layer.kind, AttributeType::Vec2);
    for face in mesh.faces() {
        for corner in mesh.face_corners(face) {
            match mesh.value("uv", corner).unwrap() {
                TopoValue::Vec2([u, v]) => {
                    assert!(u.is_finite() && v.is_finite(), "non-finite uv [{u}, {v}]");
                    assert!(
                        (-1e-12..=1.0 + 1e-12).contains(&u) && (-1e-12..=1.0 + 1e-12).contains(&v),
                        "uv out of [0,1]: [{u}, {v}]"
                    );
                }
                other => panic!("unexpected uv value: {other:?}"),
            }
        }
    }
}

fn assert_no_non_manifold_and_positive_volume(mesh: &Mesh, label: &str) {
    let report = formora_mesh::check::validate(mesh, 100);
    let non_manifold = report
        .findings
        .iter()
        .filter(|f| f.kind == FindingKind::NonManifoldEdge)
        .count();
    assert_eq!(non_manifold, 0, "{label}: non-manifold edges: {report:?}");
    assert!(report.passed(), "{label}: validate failed: {report:?}");
    let vol = signed_volume(mesh);
    assert!(vol > 0.0, "{label}: signed volume must be > 0, got {vol}");
}

// ---- Acceptance Criterion 1: cylinder segments=32 -> V=64, E=96, F=34 ----
#[test]
fn ac1_cylinder_segments_32_topology() {
    let ws = Workspace::init();
    let res = ws.op_ok(
        "mesh.primitive_cylinder",
        &json!({"mesh": "cyl", "radius": 1.0, "height": 2.0, "segments": 32}),
    );
    assert_eq!(res["result"]["mesh"], "cyl");
    assert_eq!(res["result"]["entity"], "cyl");
    assert_eq!(res["result"]["vertices"], 64);
    assert_eq!(res["result"]["edges"], 96);
    assert_eq!(res["result"]["faces"], 34);
    assert_eq!(res["result"]["euler_characteristic"], 2);
}

// ---- Acceptance Criterion 2: uv_sphere 32x16 -> V=482, F=512, Euler=2 ----
#[test]
fn ac2_uv_sphere_32x16_topology() {
    let ws = Workspace::init();
    let res = ws.op_ok(
        "mesh.primitive_uv_sphere",
        &json!({"mesh": "ball", "radius": 1.0, "segments": 32, "rings": 16}),
    );
    assert_eq!(res["result"]["vertices"], 482);
    assert_eq!(res["result"]["faces"], 512);
    assert_eq!(res["result"]["euler_characteristic"], 2);
}

// ---- Acceptance Criterion 3: ico_sphere level=3 -> V=162, F=320, radius exact ----
#[test]
fn ac3_ico_sphere_levels_and_radius() {
    let ws = Workspace::init();
    let l1 = ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "ico1", "radius": 0.5, "level": 1}),
    );
    assert_eq!(l1["result"]["vertices"], 12);
    assert_eq!(l1["result"]["faces"], 20);

    let l2 = ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "ico2", "radius": 0.5, "level": 2}),
    );
    assert_eq!(l2["result"]["vertices"], 42);
    assert_eq!(l2["result"]["faces"], 80);

    let r = 0.3;
    let l3 = ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "ico3", "radius": r, "level": 3}),
    );
    assert_eq!(l3["result"]["vertices"], 162);
    assert_eq!(l3["result"]["faces"], 320);

    ws.with_scene(|scene| {
        let (mesh, _) = scene.mesh_assets["ico3"].topology().unwrap();
        for v in mesh.vertices() {
            let p = mesh.position(v);
            let dist = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
            assert!(
                (dist - r).abs() < 1e-12,
                "vertex {} distance {dist} != {r}",
                mesh.id(v)
            );
        }
        Ok(())
    });
}

// ---- Acceptance Criterion 4: torus 48x24 -> V=1152, F=1152, Euler=0 ----
#[test]
fn ac4_torus_48x24_topology() {
    let ws = Workspace::init();
    let res = ws.op_ok(
        "mesh.primitive_torus",
        &json!({
            "mesh": "torus",
            "major_radius": 1.0,
            "minor_radius": 0.25,
            "major_segments": 48,
            "minor_segments": 24
        }),
    );
    assert_eq!(res["result"]["vertices"], 1152);
    assert_eq!(res["result"]["faces"], 1152);
    assert_eq!(res["result"]["euler_characteristic"], 0);
}

// ---- Acceptance Criterion 5: cylinder r=1 h=2 n=32 volume == 32*sin(pi/16) ----
#[test]
fn ac5_cylinder_volume_exact() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_cylinder",
        &json!({"mesh": "cyl", "radius": 1.0, "height": 2.0, "segments": 32}),
    );
    ws.with_scene(|scene| {
        let (mesh, _) = scene.mesh_assets["cyl"].topology().unwrap();
        let expected = 32.0 * (PI / 16.0).sin() * 2.0 / 2.0;
        let actual = signed_volume(mesh);
        assert!(
            (actual - expected).abs() < 1e-9,
            "volume {actual} != expected {expected}"
        );
        Ok(())
    });
}

// ---- Acceptance Criterion 6: all closed shapes have volume > 0, 0 non-manifold edges, valid UV ----
#[test]
fn ac6_all_closed_shapes_manifold_positive_volume_and_uv() {
    let ws = Workspace::init();
    let cases = [
        ("cube", "mesh.primitive_cube", json!({"mesh": "cube"})),
        (
            "cylinder",
            "mesh.primitive_cylinder",
            json!({"mesh": "cylinder"}),
        ),
        (
            "cylinder_big",
            "mesh.primitive_cylinder",
            json!({"mesh": "cylinder_big", "segments": 1025}),
        ),
        (
            "cone_apex",
            "mesh.primitive_cone",
            json!({"mesh": "cone_apex", "radius": 1.0, "top_radius": 0.0, "height": 2.0}),
        ),
        (
            "cone_inv",
            "mesh.primitive_cone",
            json!({"mesh": "cone_inv", "radius": 0.0, "top_radius": 1.0, "height": 2.0}),
        ),
        (
            "cone_frustum",
            "mesh.primitive_cone",
            json!({"mesh": "cone_frustum", "radius": 1.0, "top_radius": 0.5, "height": 2.0}),
        ),
        (
            "cone_big",
            "mesh.primitive_cone",
            json!({"mesh": "cone_big", "radius": 1.0, "top_radius": 0.5, "height": 2.0, "segments": 1025}),
        ),
        (
            "uv_sphere",
            "mesh.primitive_uv_sphere",
            json!({"mesh": "uv_sphere"}),
        ),
        (
            "ico_sphere",
            "mesh.primitive_ico_sphere",
            json!({"mesh": "ico_sphere"}),
        ),
        ("torus", "mesh.primitive_torus", json!({"mesh": "torus"})),
    ];
    for (id, op, input) in &cases {
        ws.op_ok(op, input);
        let val = ws.op_ok("mesh.validate", &json!({"mesh": id}));
        assert_eq!(val["result"]["passed"], true, "{id}: {val}");
    }
    ws.with_scene(|scene| {
        for (id, _, _) in &cases {
            let (mesh, _) = scene.mesh_assets[*id].topology().unwrap();
            assert_no_non_manifold_and_positive_volume(mesh, id);
            assert_has_valid_uv_layer(mesh);
            // Conversion to legacy MeshAsset must succeed (bare "uv" corner layer).
            scene.mesh_assets[*id]
                .get()
                .unwrap_or_else(|e| panic!("{id}: MeshHandle::get() failed: {e}"));
        }
        Ok(())
    });
}

// ---- Acceptance Criterion 7: segments=2 returns mesh.invalid_parameter at /segments ----
#[test]
fn ac7_invalid_parameters_and_existing_ids() {
    let ws = Workspace::init();
    ws.op_error(
        "mesh.primitive_cylinder",
        &json!({"mesh": "bad", "segments": 2}),
        "mesh.invalid_parameter",
        "/segments",
    );
    ws.op_error(
        "mesh.primitive_circle",
        &json!({"mesh": "bad", "segments": 2}),
        "mesh.invalid_parameter",
        "/segments",
    );
    ws.op_error(
        "mesh.primitive_circle",
        &json!({"mesh": "bad", "segments": 1025, "fill": "ngon"}),
        "mesh.invalid_parameter",
        "/segments",
    );
    ws.op_error(
        "mesh.primitive_uv_sphere",
        &json!({"mesh": "bad", "rings": 1}),
        "mesh.invalid_parameter",
        "/rings",
    );
    ws.op_error(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "bad", "level": 0}),
        "mesh.invalid_parameter",
        "/level",
    );
    ws.op_error(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "bad", "level": 9}),
        "mesh.invalid_parameter",
        "/level",
    );
    ws.op_error(
        "mesh.primitive_cube",
        &json!({"mesh": "bad", "size": [1.0, 0.0, 1.0]}),
        "mesh.invalid_parameter",
        "/size",
    );
    ws.op_error(
        "mesh.primitive_plane",
        &json!({"mesh": "bad", "cuts": [2001, 0]}),
        "mesh.invalid_parameter",
        "/cuts",
    );
    ws.op_error(
        "mesh.primitive_plane",
        &json!({"mesh": "bad", "size": [1.0, -2.0]}),
        "mesh.invalid_parameter",
        "/size",
    );
    ws.op_error(
        "mesh.primitive_cone",
        &json!({"mesh": "bad", "radius": 0.0, "top_radius": 0.0}),
        "mesh.invalid_parameter",
        "/radius",
    );
    ws.op_error(
        "mesh.primitive_cube",
        &json!({"mesh": "bad", "translation": [0.0, 0.0, "nan"]}),
        "input.invalid",
        "/translation/2",
    );
    ws.op_error(
        "mesh.primitive_cone",
        &json!({"mesh": "bad", "height": 0.0}),
        "mesh.invalid_parameter",
        "/height",
    );
    ws.op_error(
        "mesh.primitive_cone",
        &json!({"mesh": "bad", "top_radius": -0.5}),
        "mesh.invalid_parameter",
        "/top_radius",
    );
    ws.op_error(
        "mesh.primitive_torus",
        &json!({"mesh": "bad", "major_radius": 0.0}),
        "mesh.invalid_parameter",
        "/major_radius",
    );
    ws.op_error(
        "mesh.primitive_torus",
        &json!({"mesh": "bad", "minor_radius": -0.1}),
        "mesh.invalid_parameter",
        "/minor_radius",
    );
    ws.op_error(
        "mesh.primitive_torus",
        &json!({"mesh": "bad", "major_segments": 2}),
        "mesh.invalid_parameter",
        "/major_segments",
    );
    ws.op_error(
        "mesh.primitive_torus",
        &json!({"mesh": "bad", "minor_segments": 4097}),
        "mesh.invalid_parameter",
        "/minor_segments",
    );

    // Duplicate mesh ID -> mesh.already_exists at /mesh.
    ws.op_ok("mesh.primitive_cube", &json!({"mesh": "seat"}));
    ws.op_error(
        "mesh.primitive_cube",
        &json!({"mesh": "seat"}),
        "mesh.already_exists",
        "/mesh",
    );
    // Existing entity ID (without mesh asset) -> entity.exists at /mesh.
    ws.op_ok("scene.create", &json!({"id": "taken", "kind": "empty"}));
    ws.op_error(
        "mesh.primitive_cube",
        &json!({"mesh": "taken"}),
        "entity.exists",
        "/mesh",
    );
}

// ---- Acceptance Criterion 8: translation + measure bounds center exact ----
#[test]
fn ac8_cube_translation_and_measure_bounds() {
    let ws = Workspace::init();
    ws.ok(&[
        "mesh",
        "primitive-cube",
        "--project",
        PROJECT,
        "--mesh",
        "lifted",
        "--translation",
        "0,0,1.5",
    ]);
    let bounds = ws.ok(&["measure", "bounds", "--project", PROJECT, "--ids", "lifted"]);
    let center = bounds["result"]["center"].as_array().expect("center array");
    let [cx, cy, cz] = [
        center[0].as_f64().unwrap(),
        center[1].as_f64().unwrap(),
        center[2].as_f64().unwrap(),
    ];
    assert!(cx.abs() < 1e-12, "cx = {cx}");
    assert!(cy.abs() < 1e-12, "cy = {cy}");
    assert!((cz - 1.5).abs() < 1e-12, "cz = {cz}");

    ws.with_scene(|scene| {
        let entity = &scene.entities["lifted"];
        assert_eq!(entity.transform.translation, [0.0, 0.0, 1.5]);
        assert_eq!(
            entity.content,
            EntityKind::Mesh {
                geometry: Geometry::Asset {
                    id: "lifted".into()
                },
                material: None
            }
        );
        Ok(())
    });
}

// ---- Open shapes (plane, circle variants) + exact CLI invocations from #134 ----
#[test]
fn open_shapes_and_issue_cli_commands() {
    let ws = Workspace::init();
    let seat = ws.ok(&[
        "mesh",
        "primitive-cube",
        "--project",
        PROJECT,
        "--mesh",
        "seat",
        "--size",
        "0.45,0.45,0.05",
    ]);
    assert_eq!(seat["result"]["vertices"], 8);
    assert_eq!(seat["result"]["edges"], 12);
    assert_eq!(seat["result"]["faces"], 6);

    let floor = ws.ok(&[
        "mesh",
        "primitive-plane",
        "--project",
        PROJECT,
        "--mesh",
        "floor",
        "--size",
        "2,2",
        "--cuts",
        "4,4",
    ]);
    assert_eq!(floor["result"]["vertices"], 36);
    assert_eq!(floor["result"]["faces"], 25);

    let ring = ws.ok(&[
        "mesh",
        "primitive-circle",
        "--project",
        PROJECT,
        "--mesh",
        "ring",
        "--radius",
        "1",
        "--segments",
        "32",
        "--fill",
        "ngon",
    ]);
    assert_eq!(ring["result"]["vertices"], 32);
    assert_eq!(ring["result"]["faces"], 1);

    let fan = ws.op_ok(
        "mesh.primitive_circle",
        &json!({"mesh": "fan", "radius": 1.0, "segments": 16, "fill": "triangle_fan"}),
    );
    assert_eq!(fan["result"]["vertices"], 17);
    assert_eq!(fan["result"]["faces"], 16);

    let wire = ws.op_ok(
        "mesh.primitive_circle",
        &json!({"mesh": "wire", "radius": 1.0, "segments": 16, "fill": "none"}),
    );
    assert_eq!(wire["result"]["vertices"], 16);
    assert_eq!(wire["result"]["edges"], 16);
    assert_eq!(wire["result"]["faces"], 0);

    ws.with_scene(|scene| {
        for id in ["seat", "floor", "ring", "fan", "wire"] {
            let (mesh, _) = scene.mesh_assets[id].topology().unwrap();
            assert_has_valid_uv_layer(mesh);
            scene.mesh_assets[id].get().unwrap();
        }
        Ok(())
    });
    // Render check: bare "uv" layer and asset conversion must work in render.image.
    let png = ws.path("chair.png");
    let rendered = ws.ok(&[
        "render",
        "image",
        "--project",
        PROJECT,
        "--output",
        png.to_str().unwrap(),
        "--engine",
        "cpu",
        "--width",
        "64",
        "--height",
        "64",
    ]);
    assert_eq!(rendered["ok"], true);
    assert!(png.exists());
}

// ---- Regression: O(1) topology limit pre-checks before allocating ----
#[test]
fn limit_exceeded_rejected_before_large_allocation() {
    let ws = Workspace::init();
    ws.op_error(
        "mesh.primitive_plane",
        &json!({"mesh": "huge_plane", "cuts": [2000, 2000]}),
        "mesh.limit_exceeded",
        "/mesh",
    );
    ws.op_error(
        "mesh.primitive_uv_sphere",
        &json!({"mesh": "huge_uv", "segments": 4096, "rings": 4096}),
        "mesh.limit_exceeded",
        "/mesh",
    );
    ws.op_error(
        "mesh.primitive_torus",
        &json!({"mesh": "huge_torus", "major_segments": 4096, "minor_segments": 4096}),
        "mesh.limit_exceeded",
        "/mesh",
    );
}

// ---- Regression: icosphere subdivision avoids overflow/underflow at extreme radii ----
#[test]
fn ico_sphere_extreme_radius_preserves_unit_direction() {
    let ws = Workspace::init();
    for (id, r) in [("ico_huge", 1e200_f64), ("ico_tiny", 1e-200_f64)] {
        let res = ws.op_ok(
            "mesh.primitive_ico_sphere",
            &json!({"mesh": id, "radius": r, "level": 2}),
        );
        assert_eq!(res["result"]["vertices"], 42);
        assert_eq!(res["result"]["faces"], 80);
        ws.with_scene(|scene| {
            let (mesh, _) = scene.mesh_assets[id].topology().unwrap();
            for v in mesh.vertices() {
                let p = mesh.position(v);
                assert!(
                    p[0].is_finite() && p[1].is_finite() && p[2].is_finite(),
                    "{id} vertex {} non-finite: {p:?}",
                    mesh.id(v)
                );
                let scaled = [p[0] / r, p[1] / r, p[2] / r];
                let unit_len =
                    (scaled[0] * scaled[0] + scaled[1] * scaled[1] + scaled[2] * scaled[2]).sqrt();
                assert!(
                    (unit_len - 1.0).abs() < 1e-12,
                    "{id} vertex {} unit length {unit_len} != 1.0 (pos={p:?})",
                    mesh.id(v)
                );
            }
            Ok(())
        });
    }
}
