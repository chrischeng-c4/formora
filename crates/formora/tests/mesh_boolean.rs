//! End-to-end acceptance tests for issue #139: `mesh.boolean` and `mesh.self_union`.
use formora::mesh::topology::{Domain, Mesh, Value as TopoValue};
use formora::scene::Scene;
use formora_mesh::check::FindingKind;
use formora_mesh::triangulate;
use glam::DVec3;
use serde_json::{Value, json};
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const PROJECT: &str = "bool.formora";

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-mesh-boolean-{}-{}",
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

    fn run_cli(&self, args: &[&str], stdin_bytes: &[u8], envs: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_formora"));
        cmd.args(args)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || stdin.write_all(stdin_bytes));
            child.wait_with_output().unwrap()
        })
    }

    #[track_caller]
    fn answer(&self, args: &[&str], stdin_bytes: &[u8], exit: i32, envs: &[(&str, &str)]) -> Value {
        let output = self.run_cli(args, stdin_bytes, envs);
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
        let doc = self.answer(args, b"", 0, &[]);
        assert_eq!(doc["ok"], true, "{doc}");
        doc
    }

    #[track_caller]
    fn op_ok(&self, op: &str, input: &Value) -> Value {
        self.op_ok_env(op, input, &[])
    }

    #[track_caller]
    fn op_ok_env(&self, op: &str, input: &Value, envs: &[(&str, &str)]) -> Value {
        let args = ["ops", "run", op, "--project", PROJECT, "--input", "-"];
        let doc = self.answer(&args, input.to_string().as_bytes(), 0, envs);
        assert_eq!(doc["ok"], true, "{doc}");
        doc
    }

    #[track_caller]
    fn op_error(&self, op: &str, input: &Value, code: &str, path: &str) -> Value {
        let before = fs::read(self.path(PROJECT).join("project.json")).unwrap();
        let args = ["ops", "run", op, "--project", PROJECT, "--input", "-"];
        let doc = self.answer(&args, input.to_string().as_bytes(), 1, &[]);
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

    fn mesh(&self, id: &str) -> Mesh {
        self.with_scene(|scene| {
            let (topo, _) = scene.mesh_assets[id].topology()?;
            Ok(topo.clone())
        })
    }

    fn add_cube(&self, id: &str, size: [f64; 3], translation: [f64; 3]) {
        self.op_ok(
            "mesh.primitive_cube",
            &json!({"mesh": id, "size": size, "translation": translation}),
        );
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

fn euler(mesh: &Mesh) -> i64 {
    mesh.count(Domain::Vertex) as i64 - mesh.count(Domain::Edge) as i64
        + mesh.count(Domain::Face) as i64
}

fn has_warning(doc: &Value, code: &str) -> bool {
    doc["warnings"]
        .as_array()
        .is_some_and(|list| list.iter().any(|w| w["code"] == code))
}

fn assert_approx(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected}, got {actual} (diff {}, tol {tol})",
        (actual - expected).abs()
    );
}

#[test]
fn unit_cubes_offset_x_half_union_diff_intersect() {
    for (mode, expected_vol) in [("union", 1.5), ("difference", 0.5), ("intersect", 0.5)] {
        let ws = Workspace::init();
        ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
        ws.add_cube("b", [1.0, 1.0, 1.0], [0.5, 0.0, 0.0]);
        let doc = ws.op_ok(
            "mesh.boolean",
            &json!({"mesh": "a", "tool": "b", "mode": mode}),
        );
        let mesh = ws.mesh("a");
        let vol = signed_volume(&mesh);
        assert_approx(vol, expected_vol, 1e-9, &format!("offset x=0.5 {mode}"));
        assert_approx(
            doc["result"]["volume"].as_f64().unwrap(),
            expected_vol,
            1e-9,
            &format!("result.volume {mode}"),
        );
        assert_eq!(doc["result"]["non_manifold_edges"], 0);
        assert_eq!(euler(&mesh), 2, "mode {mode} should have Euler 2");
        assert!(
            formora_mesh::check::validate(&mesh, 16).passed(),
            "mode {mode} should pass validation"
        );
    }
}

#[test]
fn unit_cubes_offset_diagonal_half_union() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [0.5, 0.5, 0.5]);
    let doc = ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
    );
    let mesh = ws.mesh("a");
    assert_approx(signed_volume(&mesh), 1.875, 1e-9, "diagonal offset union");
    assert_eq!(euler(&mesh), 2);
    assert_eq!(doc["result"]["euler_characteristic"], 2);
    assert_eq!(doc["result"]["non_manifold_edges"], 0);
    assert!(formora_mesh::check::validate(&mesh, 16).passed());
}

#[test]
fn identical_overlapping_cubes() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    let doc_u = ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
    );
    let mesh_u = ws.mesh("a");
    assert_approx(signed_volume(&mesh_u), 1.0, 1e-9, "identical union");
    assert_eq!(doc_u["result"]["non_manifold_edges"], 0);
    assert!(formora_mesh::check::validate(&mesh_u, 16).passed());

    let ws2 = Workspace::init();
    ws2.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws2.add_cube("b", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    let doc_d = ws2.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "difference"}),
    );
    let mesh_d = ws2.mesh("a");
    assert_eq!(mesh_d.count(Domain::Face), 0);
    assert_eq!(doc_d["result"]["faces"], 0);
    assert!(
        has_warning(&doc_d, "mesh.boolean_empty"),
        "expected mesh.boolean_empty warning: {doc_d}"
    );
}

#[test]
fn cube_minus_through_cylinder_has_euler_zero_and_no_non_manifold_edges() {
    let ws = Workspace::init();
    ws.add_cube("block", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    ws.op_ok(
        "mesh.primitive_cylinder",
        &json!({"mesh": "hole", "radius": 0.4, "height": 4.0, "segments": 24}),
    );
    let doc = ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "block", "tool": "hole", "mode": "difference"}),
    );
    let mesh = ws.mesh("block");
    let cyl = ws.mesh("hole");
    let expected_vol = 8.0 - signed_volume(&cyl) * 0.5;
    assert_approx(
        signed_volume(&mesh),
        expected_vol,
        1e-7,
        "cube minus through-cylinder volume",
    );
    assert_eq!(euler(&mesh), 0, "through-hole must have Euler 0");
    assert_eq!(doc["result"]["euler_characteristic"], 0);
    assert_eq!(doc["result"]["non_manifold_edges"], 0);
    assert_eq!(doc["result"]["non_manifold_vertices"], 0);
    assert!(formora_mesh::check::validate(&mesh, 16).passed());
}

#[test]
fn hundred_random_cuboids_satisfy_inclusion_exclusion() {
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            // SplitMix64 deterministic PRNG
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
        fn f64(&mut self, lo: f64, hi: f64) -> f64 {
            let t = (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64);
            lo + (hi - lo) * t
        }
    }

    let mut rng = Rng(0x5EED_0139_CAFE_BABE);
    for i in 0..100 {
        let sa = [rng.f64(0.3, 2.0), rng.f64(0.3, 2.0), rng.f64(0.3, 2.0)];
        let sb = [rng.f64(0.3, 2.0), rng.f64(0.3, 2.0), rng.f64(0.3, 2.0)];
        let ta = [rng.f64(-1.0, 1.0), rng.f64(-1.0, 1.0), rng.f64(-1.0, 1.0)];
        let tb = [rng.f64(-1.0, 1.0), rng.f64(-1.0, 1.0), rng.f64(-1.0, 1.0)];

        let vol_a = sa[0] * sa[1] * sa[2];
        let vol_b = sb[0] * sb[1] * sb[2];

        let mesh_a = make_box_mesh(sa, ta);
        let mesh_b = make_box_mesh(sb, tb);

        let u =
            formora_mesh::boolean::boolean(&mesh_a, &mesh_b, formora_mesh::boolean::Mode::Union)
                .unwrap_or_else(|e| panic!("case {i} union failed: {e}"));
        let n = formora_mesh::boolean::boolean(
            &mesh_a,
            &mesh_b,
            formora_mesh::boolean::Mode::Intersect,
        )
        .unwrap_or_else(|e| panic!("case {i} intersect failed: {e}"));

        let vol_u = signed_volume(&u.mesh);
        let vol_n = signed_volume(&n.mesh);
        assert_approx(
            vol_u,
            vol_a + vol_b - vol_n,
            1e-7,
            &format!("case {i} inclusion-exclusion"),
        );
    }
}

fn make_box_mesh(size: [f64; 3], center: [f64; 3]) -> Mesh {
    let hx = size[0] * 0.5;
    let hy = size[1] * 0.5;
    let hz = size[2] * 0.5;
    let [cx, cy, cz] = center;
    let pos = [
        [cx - hx, cy - hy, cz - hz],
        [cx + hx, cy - hy, cz - hz],
        [cx + hx, cy + hy, cz - hz],
        [cx - hx, cy + hy, cz - hz],
        [cx - hx, cy - hy, cz + hz],
        [cx + hx, cy - hy, cz + hz],
        [cx + hx, cy + hy, cz + hz],
        [cx - hx, cy + hy, cz + hz],
    ];
    let faces = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [0, 4, 7, 3],
        [1, 2, 6, 5],
    ];
    Mesh::from_faces(&pos, &faces).unwrap()
}

#[test]
fn open_mesh_fails_with_boolean_not_closed_and_keeps_revision() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "open", "size": [1.0, 1.0]}),
    );
    ws.add_cube("solid", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    let err = ws.op_error(
        "mesh.boolean",
        &json!({"mesh": "open", "tool": "solid", "mode": "union"}),
        "mesh.boolean_not_closed",
        "/mesh",
    );
    let edges = err["error"]["details"]["edges"]
        .as_array()
        .expect("details.edges must list offending boundary edges");
    assert!(!edges.is_empty(), "must list at least one boundary edge");

    let err_tool = ws.op_error(
        "mesh.boolean",
        &json!({"mesh": "solid", "tool": "open", "mode": "difference"}),
        "mesh.boolean_not_closed",
        "/tool",
    );
    assert!(
        !err_tool["error"]["details"]["edges"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn repeated_runs_with_different_thread_counts_are_bit_identical() {
    let run = |threads: &str| {
        let ws = Workspace::init();
        ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
        ws.op_ok(
            "mesh.primitive_cylinder",
            &json!({"mesh": "b", "radius": 0.35, "height": 2.0, "segments": 16}),
        );
        let doc = ws.op_ok_env(
            "mesh.boolean",
            &json!({"mesh": "a", "tool": "b", "mode": "difference"}),
            &[("RAYON_NUM_THREADS", threads)],
        );
        doc["result"]["asset"].as_str().unwrap().to_owned()
    };
    let h1 = run("1");
    let h2 = run("4");
    assert_eq!(h1, h2, "SHA-256 must be identical across thread counts");
}

#[test]
fn self_union_resolves_overlapping_shells() {
    let ws = Workspace::init();
    // Single mesh containing two overlapping unit cubes offset by 0.5 along X.
    let pos = [
        // Cube 1: [-0.5, 0.5]^3
        [-0.5, -0.5, -0.5],
        [0.5, -0.5, -0.5],
        [0.5, 0.5, -0.5],
        [-0.5, 0.5, -0.5],
        [-0.5, -0.5, 0.5],
        [0.5, -0.5, 0.5],
        [0.5, 0.5, 0.5],
        [-0.5, 0.5, 0.5],
        // Cube 2: [0.0, 1.0] x [-0.5, 0.5]^2
        [0.0, -0.5, -0.5],
        [1.0, -0.5, -0.5],
        [1.0, 0.5, -0.5],
        [0.0, 0.5, -0.5],
        [0.0, -0.5, 0.5],
        [1.0, -0.5, 0.5],
        [1.0, 0.5, 0.5],
        [0.0, 0.5, 0.5],
    ];
    let faces = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [0, 4, 7, 3],
        [1, 2, 6, 5],
        [8, 11, 10, 9],
        [12, 13, 14, 15],
        [8, 9, 13, 12],
        [10, 11, 15, 14],
        [8, 12, 15, 11],
        [9, 10, 14, 13],
    ];
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "blob", "positions": pos, "faces": faces}),
    );
    let doc = ws.op_ok("mesh.self_union", &json!({"mesh": "blob"}));
    let mesh = ws.mesh("blob");
    assert_approx(signed_volume(&mesh), 1.5, 1e-9, "self_union volume");
    assert_eq!(euler(&mesh), 2);
    assert_eq!(doc["result"]["non_manifold_edges"], 0);
    assert!(formora_mesh::check::validate(&mesh, 16).passed());
}

#[test]
fn touching_cubes_along_edge_emits_non_manifold_warning() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [1.0, 1.0, 0.0]);
    let doc = ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
    );
    let mesh = ws.mesh("a");
    assert_approx(
        signed_volume(&mesh),
        2.0,
        1e-9,
        "edge-touching union volume",
    );
    assert!(
        has_warning(&doc, "mesh.non_manifold"),
        "expected mesh.non_manifold warning: {doc}"
    );
    let report = formora_mesh::check::validate(&mesh, 16);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::NonManifoldEdge)
    );
}

#[test]
fn coplanar_face_to_face_cubes() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [1.0, 0.0, 0.0]);
    let doc_u = ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
    );
    assert_approx(
        signed_volume(&ws.mesh("a")),
        2.0,
        1e-9,
        "face-to-face union",
    );
    assert_eq!(doc_u["result"]["non_manifold_edges"], 0);
    assert!(formora_mesh::check::validate(&ws.mesh("a"), 16).passed());

    let ws2 = Workspace::init();
    ws2.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws2.add_cube("b", [1.0, 1.0, 1.0], [1.0, 0.0, 0.0]);
    let doc_i = ws2.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "intersect"}),
    );
    assert_eq!(ws2.mesh("a").count(Domain::Face), 0);
    assert!(has_warning(&doc_i, "mesh.boolean_empty"));
}

#[test]
fn interpolates_material_slot_and_corner_uv() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [0.5, 0.0, 0.0]);
    let face_vals_a: serde_json::Map<String, Value> =
        (0..6).map(|i| (format!("f{i}"), json!(1))).collect();
    let face_vals_b: serde_json::Map<String, Value> =
        (0..6).map(|i| (format!("f{i}"), json!(2))).collect();
    ws.op_ok(
        "mesh.attribute_set",
        &json!({
            "mesh": "a",
            "name": "material_slot",
            "domain": "face",
            "type": "i64",
            "values": face_vals_a
        }),
    );
    ws.op_ok(
        "mesh.attribute_set",
        &json!({
            "mesh": "b",
            "name": "material_slot",
            "domain": "face",
            "type": "i64",
            "values": face_vals_b
        }),
    );
    ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
    );
    let mesh = ws.mesh("a");
    let mut saw_1 = false;
    let mut saw_2 = false;
    for face in mesh.faces() {
        match mesh.value("material_slot", face).unwrap() {
            TopoValue::I64(1) => saw_1 = true,
            TopoValue::I64(2) => saw_2 = true,
            other => panic!("unexpected material_slot {other:?}"),
        }
        for corner in mesh.face_corners(face) {
            match mesh.value("uv", corner).unwrap() {
                TopoValue::Vec2([u, v]) => {
                    assert!(u.is_finite() && v.is_finite());
                }
                other => panic!("unexpected uv {other:?}"),
            }
        }
    }
    assert!(
        saw_1 && saw_2,
        "union must preserve material_slot from both operands"
    );
}

#[test]
fn cli_subcommand_alias_works() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [0.5, 0.0, 0.0]);
    let doc = ws.ok(&[
        "mesh",
        "boolean",
        "--project",
        PROJECT,
        "--mesh",
        "a",
        "--tool",
        "b",
        "--mode",
        "union",
    ]);
    assert_approx(
        doc["result"]["volume"].as_f64().unwrap(),
        1.5,
        1e-9,
        "cli alias",
    );
}

#[test]
fn aligns_by_world_transform_and_writes_in_target_local_space() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [2.0, 3.0, 4.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [2.5, 3.0, 4.0]);
    ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
    );
    let mesh = ws.mesh("a");
    assert_approx(signed_volume(&mesh), 1.5, 1e-9, "world-aligned union");
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    for v in mesh.vertices() {
        let p = mesh.position(v);
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
    }
    assert_approx(min_x, -0.5, 1e-9, "target local min_x");
    assert_approx(max_x, 1.0, 1e-9, "target local max_x");
}

#[test]
fn touching_cubes_at_vertex_emits_non_manifold_warning() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [1.0, 1.0, 1.0]);
    let doc = ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
    );
    let mesh = ws.mesh("a");
    assert_approx(
        signed_volume(&mesh),
        2.0,
        1e-9,
        "vertex-touching union volume",
    );
    assert!(
        has_warning(&doc, "mesh.non_manifold"),
        "expected mesh.non_manifold warning: {doc}"
    );
}

#[test]
fn cube_minus_two_parallel_cylinders_has_euler_minus_two() {
    let ws = Workspace::init();
    ws.add_cube("block", [4.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    ws.op_ok(
        "mesh.primitive_cylinder",
        &json!({"mesh": "h1", "radius": 0.4, "height": 4.0, "segments": 16, "translation": [-1.0, 0.0, 0.0]}),
    );
    ws.op_ok(
        "mesh.primitive_cylinder",
        &json!({"mesh": "h2", "radius": 0.4, "height": 4.0, "segments": 16, "translation": [1.0, 0.0, 0.0]}),
    );
    ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "block", "tool": "h1", "mode": "difference"}),
    );
    let doc = ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "block", "tool": "h2", "mode": "difference"}),
    );
    let mesh = ws.mesh("block");
    let cyl_vol = signed_volume(&ws.mesh("h1"));
    assert_approx(
        signed_volume(&mesh),
        16.0 - cyl_vol,
        1e-7,
        "two-hole cube volume",
    );
    assert_eq!(euler(&mesh), -2, "genus-2 block must have Euler -2");
    assert_eq!(doc["result"]["non_manifold_edges"], 0);
    assert_eq!(doc["result"]["non_manifold_vertices"], 0);
    assert!(formora_mesh::check::validate(&mesh, 16).passed());
}

#[test]
fn rotated_cube_inclusion_exclusion_and_mirror_transform() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [0.3, 0.2, 0.1]);
    ws.op_ok(
        "scene.set_transform",
        &json!({
            "id": "b",
            "rotation_euler_degrees": [25.0, 35.0, 45.0],
            "scale": [-1.0, 1.0, 1.0]
        }),
    );
    let u_ws = Workspace::init();
    u_ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    u_ws.add_cube("b", [1.0, 1.0, 1.0], [0.3, 0.2, 0.1]);
    u_ws.op_ok(
        "scene.set_transform",
        &json!({
            "id": "b",
            "rotation_euler_degrees": [25.0, 35.0, 45.0],
            "scale": [-1.0, 1.0, 1.0]
        }),
    );
    ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "intersect"}),
    );
    u_ws.op_ok(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
    );
    let vol_n = signed_volume(&ws.mesh("a"));
    let vol_u = signed_volume(&u_ws.mesh("a"));
    assert!(
        vol_n > 0.0,
        "mirrored tool must keep positive intersection volume"
    );
    assert_approx(
        vol_u,
        2.0 - vol_n,
        1e-7,
        "rotated+mirrored inclusion-exclusion",
    );
    assert!(formora_mesh::check::validate(&ws.mesh("a"), 16).passed());
    assert!(formora_mesh::check::validate(&u_ws.mesh("a"), 16).passed());
}

#[test]
fn non_manifold_and_inconsistent_winding_inputs_fail_clearly() {
    // Non-manifold edge: 3 triangles sharing edge (0, 1).
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "nm",
            "positions": [[0,0,0],[1,0,0],[0,1,0],[0,0,1],[0,-1,0]],
            "faces": [[0,1,2],[0,1,3],[0,1,4]]
        }),
    );
    ws.add_cube("b", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    let err = ws.op_error(
        "mesh.boolean",
        &json!({"mesh": "nm", "tool": "b", "mode": "union"}),
        "mesh.boolean_not_closed",
        "/mesh",
    );
    assert!(
        !err["error"]["details"]["edges"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Closed tetrahedron with one flipped face -> inconsistent winding.
    let ws2 = Workspace::init();
    ws2.op_ok(
        "mesh.create",
        &json!({
            "mesh": "bad_wind",
            "positions": [[0,0,0],[1,0,0],[0,1,0],[0,0,1]],
            "faces": [[0,2,1],[0,1,3],[1,2,3],[0,2,3]]
        }),
    );
    ws2.add_cube("b", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    let err2 = ws2.op_error(
        "mesh.boolean",
        &json!({"mesh": "bad_wind", "tool": "b", "mode": "union"}),
        "mesh.boolean_not_closed",
        "/mesh",
    );
    assert_eq!(
        err2["error"]["details"]["edges"].as_array().unwrap().len(),
        3
    );
}

#[test]
fn face_limit_exceeded_fails_upfront() {
    // 500,001 tiny disjoint triangles exceed MAX_INPUT_FACES (500,000).
    let mut positions = Vec::with_capacity(500_001 * 3);
    let mut faces = Vec::with_capacity(500_001);
    for i in 0..500_001u32 {
        let base = i * 3;
        let x = (i % 1000) as f64;
        let y = (i / 1000) as f64;
        positions.push([x, y, 0.0]);
        positions.push([x + 0.5, y, 0.0]);
        positions.push([x, y + 0.5, 0.0]);
        faces.push([base, base + 1, base + 2]);
    }
    let big = Mesh::from_faces(&positions, &faces).unwrap();
    let cube = make_box_mesh([1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    let err = formora_mesh::boolean::boolean(&big, &cube, formora_mesh::boolean::Mode::Union)
        .unwrap_err();
    assert_eq!(err.code, formora::error::Code::MeshLimitExceeded);
}

#[test]
fn singular_target_transform_fails_with_invalid_value() {
    let ws = Workspace::init();
    ws.add_cube("a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.add_cube("b", [1.0, 1.0, 1.0], [0.5, 0.0, 0.0]);
    ws.op_ok(
        "scene.set_transform",
        &json!({"id": "a", "scale": [0.0, 1.0, 1.0]}),
    );
    ws.op_error(
        "mesh.boolean",
        &json!({"mesh": "a", "tool": "b", "mode": "union"}),
        "mesh.invalid_value",
        "/mesh",
    );
}

#[test]
fn chained_boolean_unions_weld_ulp_apart_coplanar_vertices() {
    // Reproduces #103: chaining 5 boolean unions with floating-point entity translations
    // and sizes that produce 1-4 ULP differences (~1.39e-17 m) at coplanar intersections
    // (such as ±0.221, 0.225, 0.021, 0.029, 0.031) must leave zero sub-1e-12 m edges and
    // zero f32-degenerate triangles on GLB export/import round-trip.
    let ws = Workspace::init();
    ws.add_cube("seat", [0.45, 0.45, 0.05], [0.0, 0.0, 0.0]);
    let parts = [
        ("leg_fl", [0.04, 0.04, 0.45], [-0.205, -0.205, -0.225]),
        ("leg_fr", [0.04, 0.04, 0.45], [0.205, -0.205, -0.225]),
        ("leg_bl", [0.04, 0.04, 0.45], [-0.205, 0.205, -0.225]),
        ("leg_br", [0.04, 0.04, 0.45], [0.205, 0.205, -0.225]),
        // Slightly overlapping rotated backrest meeting seat at y = 0.225, x = ±0.221, z = 0.021..0.031
        ("back", [0.442, 0.04, 0.45], [0.0, 0.205, 0.225]),
    ];
    for (name, size, tr) in parts {
        ws.add_cube(name, size, tr);
    }
    // Nudge backrest slightly with non-dyadic decimal shifts / overlap to force ULP intersections.
    ws.op_ok(
        "scene.set_transform",
        &json!({
            "id": "seat",
            "translation": [0.0, 0.0, 0.45]
        }),
    );
    ws.op_ok(
        "scene.set_transform",
        &json!({
            "id": "leg_fl",
            "translation": [-0.205, -0.205, 0.225]
        }),
    );
    ws.op_ok(
        "scene.set_transform",
        &json!({
            "id": "leg_fr",
            "translation": [0.205, -0.205, 0.225]
        }),
    );
    ws.op_ok(
        "scene.set_transform",
        &json!({
            "id": "leg_bl",
            "translation": [-0.205, 0.205, 0.225]
        }),
    );
    ws.op_ok(
        "scene.set_transform",
        &json!({
            "id": "leg_br",
            "translation": [0.205, 0.205, 0.225]
        }),
    );
    ws.op_ok(
        "scene.set_transform",
        &json!({
            "id": "back",
            "translation": [0.0, 0.205, 0.675],
            "rotation_euler_degrees": [5.0, 0.0, 0.0]
        }),
    );
    for (name, _, _) in parts {
        ws.op_ok(
            "mesh.boolean",
            &json!({"mesh": "seat", "tool": name, "mode": "union"}),
        );
    }

    // Also test direct f64 ULP-apart coplanar cubes (exact #103 coordinates: 1.39e-17 m gap).
    let a = make_box_mesh([0.442, 0.45, 0.05], [0.0, 0.0, 0.0]);
    let ulp_z = f64::from_bits(0.031_f64.to_bits() + 2) - 0.031_f64;
    let b = make_box_mesh([0.442, 0.04, 0.05], [0.0, 0.225 - 0.02, ulp_z]);
    let ulp_res =
        formora_mesh::boolean::boolean(&a, &b, formora_mesh::boolean::Mode::Union).unwrap();

    for (label, mesh) in [("chair_seat", ws.mesh("seat")), ("ulp_cubes", ulp_res.mesh)] {
        let mut min_edge_len = f64::INFINITY;
        for e in mesh.edges() {
            let [v0, v1] = mesh.edge_vertices(e);
            let p0 = DVec3::from_array(mesh.position(v0));
            let p1 = DVec3::from_array(mesh.position(v1));
            let len = p0.distance(p1);
            if len < min_edge_len {
                min_edge_len = len;
            }
            assert!(
                len >= 1e-12,
                "{label}: found ULP-sliver edge {} of length {len:e} between {:?} and {:?}",
                mesh.id(e),
                mesh.position(v0),
                mesh.position(v1)
            );
        }
        // Verify zero faces collapse when positions are quantized to f32 (GLB round-trip).
        let tri = triangulate(&mesh);
        for [c0, c1, c2] in tri.triangles {
            let q = |c| {
                let p = mesh.position(mesh.corner_vertex(c));
                [
                    (p[0] as f32).to_bits(),
                    (p[1] as f32).to_bits(),
                    (p[2] as f32).to_bits(),
                ]
            };
            let (q0, q1, q2) = (q(c0), q(c1), q(c2));
            assert!(
                q0 != q1 && q1 != q2 && q2 != q0,
                "{label}: triangle collapsed to duplicate f32 vertices (min_edge_len={min_edge_len:e})"
            );
        }
        let report = formora_mesh::check::validate(&mesh, 16);
        assert!(
            report.passed(),
            "{label}: validation failed ({} total): {:?}",
            report.total,
            report.findings
        );
    }
}
