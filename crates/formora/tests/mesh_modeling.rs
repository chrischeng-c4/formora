//! End-to-end acceptance tests for issue #137: hard-surface mesh modeling operations.
use formora::mesh::topology::{AttributeType, Domain, Mesh, Value as TopoValue};
use formora::scene::Scene;
use formora_mesh::check::validate;
use formora_mesh::triangulate;
use glam::DVec3;
use serde_json::{Value, json};
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const PROJECT: &str = "modeling.formora";

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-mesh-modeling-{}-{}",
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
    fn op_error(&self, op: &str, input: &Value, code: &str) -> Value {
        let before = fs::read(self.path(PROJECT).join("project.json")).unwrap();
        let args = ["ops", "run", op, "--project", PROJECT, "--input", "-"];
        let doc = self.answer(&args, input.to_string().as_bytes(), 1);
        assert_eq!(doc["ok"], false, "{doc}");
        assert_eq!(doc["error"]["code"], code, "{doc}");
        let after = fs::read(self.path(PROJECT).join("project.json")).unwrap();
        assert_eq!(before, after, "failed call must not change project.json");
        doc
    }

    fn with_scene<T>(&self, f: impl FnMut(&Scene) -> formora::operation::Result<T>) -> T {
        let (_, out) = formora::project::read(&self.path(PROJECT), f).unwrap();
        out
    }

    fn mesh_and_sha(&self, id: &str) -> (Mesh, String) {
        self.with_scene(|scene| {
            let handle = scene.mesh_assets.get(id).expect("mesh exists");
            let (mesh, _) = handle.topology()?;
            Ok((mesh.clone(), handle.id().to_string()))
        })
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

fn total_area(mesh: &Mesh) -> f64 {
    let tri = triangulate(mesh);
    assert!(
        tri.diagnostics.is_empty(),
        "unexpected triangulation diagnostics: {:?}",
        tri.diagnostics
    );
    tri.triangles
        .into_iter()
        .map(|[c0, c1, c2]| {
            let a = DVec3::from_array(mesh.position(mesh.corner_vertex(c0)));
            let b = DVec3::from_array(mesh.position(mesh.corner_vertex(c1)));
            let c = DVec3::from_array(mesh.position(mesh.corner_vertex(c2)));
            0.5 * (b - a).cross(c - a).length()
        })
        .sum()
}

fn face_area(mesh: &Mesh, face_id: &str) -> f64 {
    let face = mesh.face(face_id).unwrap();
    let tri = triangulate(mesh);
    tri.triangles
        .into_iter()
        .filter(|t| mesh.corner_face(t[0]) == face)
        .map(|[c0, c1, c2]| {
            let a = DVec3::from_array(mesh.position(mesh.corner_vertex(c0)));
            let b = DVec3::from_array(mesh.position(mesh.corner_vertex(c1)));
            let c = DVec3::from_array(mesh.position(mesh.corner_vertex(c2)));
            0.5 * (b - a).cross(c - a).length()
        })
        .sum()
}

fn create_unit_cube(ws: &Workspace, id: &str) {
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": id, "size": [1.0, 1.0, 1.0]}),
    );
}

#[test]
fn extrude_unit_cube_top_face_matches_exact_topology_and_volume() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "cube");

    ws.op_ok(
        "mesh.select",
        &json!({
            "mesh": "cube",
            "domain": "face",
            "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1.0}},
            "save_as": "top"
        }),
    );

    let doc = ws.op_ok(
        "mesh.extrude",
        &json!({"mesh": "cube", "select": "top", "distance": 0.5, "mode": "region"}),
    );
    assert_eq!(doc["result"]["vertices"], 12);
    assert_eq!(doc["result"]["edges"], 20);
    assert_eq!(doc["result"]["faces"], 10);
    assert_eq!(
        doc["result"]["created"]["vertices"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        doc["result"]["created"]["faces"].as_array().unwrap().len(),
        5
    );

    let (mesh, _) = ws.mesh_and_sha("cube");
    assert_eq!(mesh.count(Domain::Vertex), 12);
    assert_eq!(mesh.count(Domain::Edge), 20);
    assert_eq!(mesh.count(Domain::Face), 10);
    assert!(validate(&mesh, 100).passed());
    let vol = signed_volume(&mesh);
    assert!((vol - 1.5).abs() < 1e-12, "expected volume 1.5, got {vol}");
}

#[test]
fn extrude_supports_individual_along_normals_edge_and_vertex_modes() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "grid", "size": [2.0, 2.0], "cuts": [1, 0]}),
    );
    let doc = ws.op_ok(
        "mesh.extrude",
        &json!({"mesh": "grid", "select": "all", "distance": 0.5, "mode": "individual"}),
    );
    assert_eq!(doc["result"]["faces"], 10); // 2 caps + 8 side quads

    // Along normals on two adjacent faces of a cube
    create_unit_cube(&ws, "c2");
    ws.op_ok(
        "mesh.extrude",
        &json!({
            "mesh": "c2",
            "select": {"domain": "face", "where": {"ids": ["f0", "f2"]}},
            "distance": 0.25,
            "mode": "along_normals"
        }),
    );
    let (m2, _) = ws.mesh_and_sha("c2");
    assert!(validate(&m2, 100).passed());
    assert!(signed_volume(&m2) > 1.0);

    // Edge extrude on a plane boundary edge
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "p_edge", "size": [1.0, 1.0]}),
    );
    let e_doc = ws.op_ok(
        "mesh.extrude",
        &json!({
            "mesh": "p_edge",
            "select": {"domain": "edge", "where": {"ids": ["e0"]}},
            "distance": 0.5,
            "direction": [0, 0, 1]
        }),
    );
    assert_eq!(e_doc["result"]["faces"], 2);
    assert_eq!(e_doc["result"]["vertices"], 6);

    // Vertex extrude
    let v_doc = ws.op_ok(
        "mesh.extrude",
        &json!({
            "mesh": "p_edge",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "distance": 0.5,
            "direction": [0, 0, 1]
        }),
    );
    assert_eq!(v_doc["result"]["vertices"], 7);
    assert_eq!(v_doc["result"]["edges"], 8);
}

#[test]
fn inset_unit_plane_preserves_total_area_and_exact_inner_area() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "plane", "size": [1.0, 1.0]}),
    );
    let doc = ws.op_ok(
        "mesh.inset",
        &json!({"mesh": "plane", "select": "all", "thickness": 0.1}),
    );
    assert_eq!(doc["result"]["vertices"], 8);
    assert_eq!(doc["result"]["faces"], 5);

    let (mesh, _) = ws.mesh_and_sha("plane");
    assert!(validate(&mesh, 100).passed());
    let total = total_area(&mesh);
    assert!(
        (total - 1.0).abs() < 1e-12,
        "expected total area 1.0, got {total}"
    );

    let areas: Vec<f64> = mesh
        .faces()
        .map(|f| face_area(&mesh, &mesh.id(f)))
        .collect();
    let inner = areas.iter().copied().fold(0.0, f64::max);
    assert!(
        (inner - 0.64).abs() < 1e-12,
        "expected inner area 0.64, got {inner}, all={areas:?}"
    );
}

#[test]
fn inset_with_depth_and_error_on_excess_thickness() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "cube");
    ws.op_ok(
        "mesh.select",
        &json!({
            "mesh": "cube",
            "domain": "face",
            "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1.0}},
            "save_as": "top"
        }),
    );
    ws.op_error(
        "mesh.inset",
        &json!({"mesh": "cube", "select": "top", "thickness": 0.9}),
        "mesh.invalid_edit",
    );
    ws.op_ok(
        "mesh.inset",
        &json!({"mesh": "cube", "select": "top", "thickness": 0.1, "depth": 0.2}),
    );
    let (mesh, _) = ws.mesh_and_sha("cube");
    assert!(validate(&mesh, 100).passed());
    // Truncated pyramid frustum of height 0.2, bases 1.0 and 0.64:
    // V = 1.0 + (0.2 / 3) * (1.0 + 0.64 + sqrt(0.64)) = 1.0 + (0.2/3) * 2.44 = 1.1626666666666667
    let expected = 1.0 + (0.2 / 3.0) * (1.0 + 0.64 + 0.8);
    let vol = signed_volume(&mesh);
    assert!(
        (vol - expected).abs() < 1e-12,
        "expected {expected}, got {vol}"
    );
}

#[test]
fn bevel_unit_cube_all_edges_matches_exact_counts_and_volume() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "cube");

    let doc = ws.op_ok(
        "mesh.bevel",
        &json!({"mesh": "cube", "select": {"all": []}, "width": 0.1, "segments": 1}),
    );
    assert_eq!(doc["result"]["vertices"], 24);
    assert_eq!(doc["result"]["faces"], 26);

    let (mesh, _) = ws.mesh_and_sha("cube");
    assert_eq!(mesh.count(Domain::Vertex), 24);
    assert_eq!(mesh.count(Domain::Face), 26);
    assert_eq!(mesh.count(Domain::Edge), 48);
    assert!(validate(&mesh, 100).passed());
    let vol = signed_volume(&mesh);
    assert!(
        (vol - 0.945_333_333).abs() < 1e-9,
        "expected volume 0.945333333, got {vol}"
    );
}

#[test]
fn bevel_overlap_fails_without_mutating_and_clamp_succeeds_with_warning() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "cube");
    let (_, sha_before) = ws.mesh_and_sha("cube");

    ws.op_error(
        "mesh.bevel",
        &json!({"mesh": "cube", "select": "all", "width": 0.6, "segments": 1}),
        "mesh.bevel_overlap",
    );
    let (_, sha_after) = ws.mesh_and_sha("cube");
    assert_eq!(
        sha_before, sha_after,
        "asset SHA-256 must not change on mesh.bevel_overlap"
    );

    let doc = ws.op_ok(
        "mesh.bevel",
        &json!({"mesh": "cube", "select": "all", "width": 0.6, "segments": 1, "clamp": true}),
    );
    let warnings = doc["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "mesh.bevel_overlap"),
        "expected mesh.bevel_overlap warning, got {warnings:?}"
    );
    let (mesh, _) = ws.mesh_and_sha("cube");
    assert!(validate(&mesh, 100).passed());
    assert!(signed_volume(&mesh) > 0.0);
}

#[test]
fn bevel_segments_profile_partial_and_vertex_bevel() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "c_seg");
    let doc = ws.op_ok(
        "mesh.bevel",
        &json!({"mesh": "c_seg", "select": "all", "width": 0.1, "segments": 2, "profile": 0.5}),
    );
    assert!(doc["result"]["vertices"].as_u64().unwrap() > 24);
    let (m_seg, _) = ws.mesh_and_sha("c_seg");
    assert!(validate(&m_seg, 100).passed());
    assert!(signed_volume(&m_seg) > 0.945 && signed_volume(&m_seg) < 1.0);

    // Partial single-edge bevel
    create_unit_cube(&ws, "c_one");
    ws.op_ok(
        "mesh.bevel",
        &json!({"mesh": "c_one", "select": ["e0"], "width": 0.1, "segments": 1}),
    );
    let (m_one, _) = ws.mesh_and_sha("c_one");
    let v_one = validate(&m_one, 100);
    assert!(v_one.passed(), "m_one validation failed: {v_one:?}");
    assert_eq!(m_one.count(Domain::Face), 7);

    // Vertex bevel on all 8 corners of a cube
    create_unit_cube(&ws, "c_vert");
    ws.op_ok(
        "mesh.bevel",
        &json!({
            "mesh": "c_vert",
            "select": {"domain": "vertex", "where": {"all": []}},
            "width": 0.1,
            "segments": 1
        }),
    );
    let (m_vert, _) = ws.mesh_and_sha("c_vert");
    let v_vert = validate(&m_vert, 100);
    assert!(v_vert.passed(), "m_vert validation failed: {v_vert:?}");
    assert_eq!(m_vert.count(Domain::Vertex), 24);
    assert_eq!(m_vert.count(Domain::Face), 14); // 6 octagons + 8 triangles

    // Out-of-range segments / profile rejected
    ws.op_error(
        "mesh.bevel",
        &json!({"mesh": "c_one", "select": "all", "width": 0.1, "segments": 33}),
        "input.invalid",
    );
}

#[test]
fn loop_cut_cube_ring_matches_counts_and_stops_at_non_quads() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "cube");

    let doc = ws.op_ok(
        "mesh.loop_cut",
        &json!({"mesh": "cube", "edge": "e0", "cuts": 1, "slide": 0.0}),
    );
    assert_eq!(doc["result"]["vertices"], 12);
    assert_eq!(doc["result"]["edges"], 20);
    assert_eq!(doc["result"]["faces"], 10);

    let (mesh, _) = ws.mesh_and_sha("cube");
    assert!(validate(&mesh, 100).passed());
    assert!((signed_volume(&mesh) - 1.0).abs() < 1e-12);

    // Non-quad stopping test: a quad joined to a triangle stops at the triangle
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "quad_tri",
            "positions": [[0,0,0],[1,0,0],[1,1,0],[0,1,0],[2,0,0],[2,1,0],[3,0.5,0]],
            "faces": [[0,1,2,3],[1,4,5,2],[4,6,5]]
        }),
    );
    let qt = ws.op_ok(
        "mesh.loop_cut",
        &json!({"mesh": "quad_tri", "edge": "e1", "cuts": 1, "slide": 0.0}),
    );
    // e1=(1,2) is shared by the two quads; ring edges are e3=(3,0), e1=(1,2), and (4,5) on the boundary of the tri.
    // The triangle (4,6,5) must NOT be split.
    assert_eq!(qt["result"]["faces"], 5); // 2 quads split into 4 + 1 untouched tri
}

#[test]
fn subdivide_unit_cube_preserves_volume_and_matches_counts() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "cube");

    let doc = ws.op_ok(
        "mesh.subdivide",
        &json!({"mesh": "cube", "select": "all", "cuts": 1}),
    );
    assert_eq!(doc["result"]["vertices"], 26);
    assert_eq!(doc["result"]["faces"], 24);
    assert_eq!(doc["result"]["edges"], 48);

    let (mesh, _) = ws.mesh_and_sha("cube");
    assert!(validate(&mesh, 100).passed());
    let vol = signed_volume(&mesh);
    assert!((vol - 1.0).abs() < 1e-12, "expected volume 1.0, got {vol}");
}

#[test]
fn knife_plane_cuts_cube_at_x_zero_with_exact_precision() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "cube");

    let doc = ws.op_ok(
        "mesh.knife",
        &json!({
            "mesh": "cube",
            "plane": {"point": [0.0, 0.0, 0.0], "normal": [1.0, 0.0, 0.0]}
        }),
    );
    assert_eq!(doc["result"]["vertices"], 12);
    assert_eq!(doc["result"]["faces"], 10);

    let created_verts = doc["result"]["created"]["vertices"].as_array().unwrap();
    assert_eq!(created_verts.len(), 4);

    let (mesh, _) = ws.mesh_and_sha("cube");
    assert!(validate(&mesh, 100).passed());
    assert!((signed_volume(&mesh) - 1.0).abs() < 1e-12);
    for id in created_verts {
        let v = mesh.vertex(id.as_str().unwrap()).unwrap();
        let x = mesh.position(v)[0];
        assert!(x.abs() < 1e-12, "expected |x| < 1e-12, got {x}");
    }
}

#[test]
fn knife_polyline_with_explicit_projection_direction() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "plane", "size": [2.0, 2.0]}),
    );
    let doc = ws.op_ok(
        "mesh.knife",
        &json!({
            "mesh": "plane",
            "polyline": {
                "points": [[-2.0, 0.0, 2.0], [2.0, 0.0, 2.0]],
                "direction": [0.0, 0.0, -1.0]
            }
        }),
    );
    assert_eq!(doc["result"]["faces"], 2);
    let (mesh, _) = ws.mesh_and_sha("plane");
    assert!(validate(&mesh, 100).passed());
    assert!((total_area(&mesh) - 4.0).abs() < 1e-12);
}

#[test]
fn bridge_two_aligned_16_edge_circles_creates_16_quads() {
    let ws = Workspace::init();
    let n = 16usize;
    let mut positions = Vec::with_capacity(n * 2);
    for z in [0.0_f64, 1.0_f64] {
        for i in 0..n {
            let theta = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
            positions.push([theta.cos(), theta.sin(), z]);
        }
    }
    let mut rim_positions = positions;
    for z in [-0.2_f64, 1.2_f64] {
        for i in 0..n {
            let theta = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
            rim_positions.push([theta.cos(), theta.sin(), z]);
        }
    }
    let mut faces = Vec::with_capacity(n * 2);
    for i in 0..n {
        let next = (i + 1) % n;
        // bottom rim from z=-0.2 to z=0.0 (boundary at z=0.0)
        faces.push(vec![
            (2 * n + i) as u32,
            (2 * n + next) as u32,
            next as u32,
            i as u32,
        ]);
        // top rim from z=1.0 to z=1.2 (boundary at z=1.0)
        faces.push(vec![
            (n + i) as u32,
            (n + next) as u32,
            (3 * n + next) as u32,
            (3 * n + i) as u32,
        ]);
    }
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "tube", "positions": rim_positions, "faces": faces}),
    );

    let doc = ws.op_ok(
        "mesh.bridge",
        &json!({
            "mesh": "tube",
            "loop_a": {"domain": "edge", "where": {"all": [{"boundary": true}, {"box": {"min": [-2,-2,-0.01], "max": [2,2,0.01]}}]}},
            "loop_b": {"domain": "edge", "where": {"all": [{"boundary": true}, {"box": {"min": [-2,-2,0.99], "max": [2,2,1.01]}}]}}
        }),
    );
    let created_faces = doc["result"]["created"]["faces"].as_array().unwrap();
    assert_eq!(
        created_faces.len(),
        16,
        "expected 16 bridge quads, got {doc}"
    );

    let (mesh, _) = ws.mesh_and_sha("tube");
    assert!(validate(&mesh, 100).passed());
    for fid in created_faces {
        let f = mesh.face(fid.as_str().unwrap()).unwrap();
        assert_eq!(mesh.face_corners(f).count(), 4);
    }

    // Mismatched loop sizes fail with mesh.loop_mismatch
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "mismatch",
            "positions": [[0,0,0],[1,0,0],[1,1,0],[0,1,0],[0,0,1],[1,0,1],[0.5,1,1]],
            "faces": [[0,1,2,3],[4,5,6]]
        }),
    );
    ws.op_error(
        "mesh.bridge",
        &json!({
            "mesh": "mismatch",
            "loop_a": {"domain": "edge", "where": {"box": {"min": [-1,-1,-0.1], "max": [2,2,0.1]}}},
            "loop_b": {"domain": "edge", "where": {"box": {"min": [-1,-1,0.9], "max": [2,2,1.1]}}}
        }),
        "mesh.loop_mismatch",
    );
}

#[test]
fn fill_closed_loop_ngon_and_triangles_and_reject_open_loop() {
    let ws = Workspace::init();
    // Create an open 4-sided box (no top face)
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "box",
            "positions": [
                [0,0,0],[1,0,0],[1,1,0],[0,1,0],
                [0,0,1],[1,0,1],[1,1,1],[0,1,1]
            ],
            "faces": [
                [0,3,2,1],
                [0,1,5,4],
                [1,2,6,5],
                [2,3,7,6],
                [3,0,4,7]
            ]
        }),
    );

    // Open chain (only 2 boundary edges) returns mesh.not_a_loop
    ws.op_error(
        "mesh.fill",
        &json!({
            "mesh": "box",
            "select": {"domain": "edge", "where": {"all": [{"boundary": true}, {"box": {"min": [-0.1,-0.1,0.9], "max": [1.1,0.1,1.1]}}]}},
            "mode": "ngon"
        }),
        "mesh.not_a_loop",
    );

    // Closed boundary loop filled as ngon
    let doc = ws.op_ok(
        "mesh.fill",
        &json!({
            "mesh": "box",
            "select": {"domain": "edge", "where": {"boundary": true}},
            "mode": "ngon"
        }),
    );
    assert_eq!(doc["result"]["faces"], 6);
    let (mesh, _) = ws.mesh_and_sha("box");
    assert!(validate(&mesh, 100).passed());
    assert!((signed_volume(&mesh) - 1.0).abs() < 1e-12);

    // Closed pentagon filled as triangles (3 triangles)
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "pent",
            "positions": [
                [0,0,0],[2,0,0],[2.5,1.5,0],[1,2.5,0],[-0.5,1.5,0],
                [0,0,-1],[2,0,-1],[2.5,1.5,-1],[1,2.5,-1],[-0.5,1.5,-1]
            ],
            "faces": [
                [5,6,1,0],[6,7,2,1],[7,8,3,2],[8,9,4,3],[9,5,0,4]
            ]
        }),
    );
    let t_doc = ws.op_ok(
        "mesh.fill",
        &json!({
            "mesh": "pent",
            "select": {"domain": "edge", "where": {"all": [{"boundary": true}, {"box": {"min": [-1,-1,-0.1], "max": [3,3,0.1]}}]}},
            "mode": "triangles"
        }),
    );
    assert_eq!(
        t_doc["result"]["created"]["faces"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn non_manifold_inputs_rejected_and_attributes_interpolated() {
    let ws = Workspace::init();
    // Three faces sharing one edge e0=(0,1)
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "nm",
            "positions": [[0,0,0],[1,0,0],[0,1,0],[0,-1,0],[0,0,1]],
            "faces": [[0,1,2],[1,0,3],[0,1,4]]
        }),
    );
    ws.op_error(
        "mesh.bevel",
        &json!({"mesh": "nm", "select": ["e0"], "width": 0.1}),
        "mesh.non_manifold",
    );
    ws.op_error(
        "mesh.loop_cut",
        &json!({"mesh": "nm", "edge": "e0", "cuts": 1}),
        "mesh.non_manifold",
    );
    ws.op_error(
        "mesh.extrude",
        &json!({"mesh": "nm", "select": "all", "distance": 0.5, "mode": "region"}),
        "mesh.non_manifold",
    );

    // Attribute interpolation check on subdivide + knife + extrude
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "attr_plane", "size": [1.0, 1.0]}),
    );
    ws.op_ok(
        "mesh.attribute_set",
        &json!({
            "mesh": "attr_plane",
            "name": "weight",
            "domain": "vertex",
            "type": "f64",
            "values": {"v0": 0.0, "v1": 1.0, "v2": 1.0, "v3": 0.0}
        }),
    );
    let sub = ws.op_ok(
        "mesh.subdivide",
        &json!({"mesh": "attr_plane", "select": "all", "cuts": 1}),
    );
    let (m, _) = ws.mesh_and_sha("attr_plane");
    let mut saw_half = false;
    for vid in sub["result"]["created"]["vertices"].as_array().unwrap() {
        let v = m.vertex(vid.as_str().unwrap()).unwrap();
        let TopoValue::F64(w) = m.value("weight", v).unwrap() else {
            panic!("expected f64 weight");
        };
        if (w - 0.5).abs() < 1e-12 {
            saw_half = true;
        }
    }
    assert!(saw_half, "expected interpolated weight 0.5 on new vertices");
    // UV layer preserved on new corners
    assert!(
        m.layers()
            .iter()
            .any(|l| l.name == "uv" && l.domain == Domain::Corner && l.kind == AttributeType::Vec2)
    );
}

#[test]
fn modeling_is_deterministic_and_supports_cli_aliases() {
    let ws1 = Workspace::init();
    create_unit_cube(&ws1, "c");
    let doc1 = ws1.ok(&[
        "mesh",
        "loop-cut",
        "--project",
        PROJECT,
        "--mesh",
        "c",
        "--edge",
        "e0",
        "--cuts",
        "2",
        "--slide",
        "0.25",
    ]);
    let b1 = ws1.op_ok(
        "mesh.bevel",
        &json!({"mesh": "c", "select": "all", "width": 0.05, "segments": 2, "profile": 0.5}),
    );

    let ws2 = Workspace::init();
    create_unit_cube(&ws2, "c");
    let doc2 = ws2.ok(&[
        "mesh",
        "loop-cut",
        "--project",
        PROJECT,
        "--mesh",
        "c",
        "--edge",
        "e0",
        "--cuts",
        "2",
        "--slide",
        "0.25",
    ]);
    let b2 = ws2.op_ok(
        "mesh.bevel",
        &json!({"mesh": "c", "select": "all", "width": 0.05, "segments": 2, "profile": 0.5}),
    );

    assert_eq!(doc1["result"]["asset"], doc2["result"]["asset"]);
    assert_eq!(b1["result"]["asset"], b2["result"]["asset"]);
}

#[test]
fn subdivide_and_bevel_preserve_and_interpolate_corner_uvs() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "uv_plane", "size": [1.0, 1.0]}),
    );
    ws.op_ok(
        "mesh.subdivide",
        &json!({"mesh": "uv_plane", "select": "all", "cuts": 1}),
    );
    let (pm, _) = ws.mesh_and_sha("uv_plane");
    let mut found_center_uv = false;
    let mut nonzero_uvs = 0usize;
    for f in pm.faces() {
        for c in pm.face_corners(f) {
            let TopoValue::Vec2(uv) = pm.value("uv", c).unwrap() else {
                panic!("expected vec2 uv");
            };
            if uv[0].abs() > 1e-9 || uv[1].abs() > 1e-9 {
                nonzero_uvs += 1;
            }
            if (uv[0] - 0.5).abs() < 1e-12 && (uv[1] - 0.5).abs() < 1e-12 {
                found_center_uv = true;
            }
        }
    }
    assert!(
        found_center_uv,
        "expected subdivided center corner UV (0.5, 0.5)"
    );
    assert!(
        nonzero_uvs > 8,
        "expected interpolated non-zero UVs after subdivide, got {nonzero_uvs}"
    );

    // Edge bevel preserves and interpolates corner UVs across shrunk faces, strips, and corner patches.
    create_unit_cube(&ws, "uv_cube");
    ws.op_ok(
        "mesh.bevel",
        &json!({"mesh": "uv_cube", "select": "all", "width": 0.1, "segments": 1}),
    );
    let (bm, _) = ws.mesh_and_sha("uv_cube");
    let mut bevel_nonzero_uvs = 0usize;
    for f in bm.faces() {
        for c in bm.face_corners(f) {
            let TopoValue::Vec2(uv) = bm.value("uv", c).unwrap() else {
                panic!("expected vec2 uv");
            };
            if uv[0].abs() > 1e-9 || uv[1].abs() > 1e-9 {
                bevel_nonzero_uvs += 1;
            }
        }
    }
    assert!(
        bevel_nonzero_uvs > 50,
        "expected preserved/interpolated corner UVs after bevel, got {bevel_nonzero_uvs}"
    );
    // Vertex bevel preserves corner UVs too.
    create_unit_cube(&ws, "uv_vbevel");
    ws.op_ok(
        "mesh.bevel",
        &json!({
            "mesh": "uv_vbevel",
            "select": {"domain": "vertex", "where": {"all": []}},
            "width": 0.1,
            "segments": 1
        }),
    );
    let (vbm, _) = ws.mesh_and_sha("uv_vbevel");
    let mut vb_nonzero_uvs = 0usize;
    for f in vbm.faces() {
        for c in vbm.face_corners(f) {
            let TopoValue::Vec2(uv) = vbm.value("uv", c).unwrap() else {
                panic!("expected vec2 uv");
            };
            if uv[0].abs() > 1e-9 || uv[1].abs() > 1e-9 {
                vb_nonzero_uvs += 1;
            }
        }
    }
    assert!(
        vb_nonzero_uvs > 30,
        "expected preserved corner UVs after vertex bevel, got {vb_nonzero_uvs}"
    );
}

#[test]
fn loop_cut_supports_more_than_510_cuts_without_hitting_face_corner_limit() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "cube600");
    let doc = ws.op_ok(
        "mesh.loop_cut",
        &json!({"mesh": "cube600", "edge": "e0", "cuts": 600, "slide": 0.0}),
    );
    assert_eq!(doc["result"]["vertices"], 8 + 4 * 600);
    assert_eq!(doc["result"]["faces"], 6 + 4 * 600);
    assert_eq!(doc["result"]["edges"], 12 + 8 * 600);
    let (mesh, _) = ws.mesh_and_sha("cube600");
    assert!((signed_volume(&mesh) - 1.0).abs() < 1e-12);
    for f in mesh.faces() {
        assert_eq!(mesh.face_corners(f).count(), 4);
    }
}

#[test]
fn vertex_bevel_rejects_segments_greater_than_one() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "vb_seg");
    ws.op_error(
        "mesh.bevel",
        &json!({
            "mesh": "vb_seg",
            "select": {"domain": "vertex", "where": {"all": []}},
            "width": 0.1,
            "segments": 2
        }),
        "mesh.invalid_parameter",
    );
}

#[test]
fn inset_then_extrude_region_then_bevel_stays_manifold_euler_2() {
    let ws = Workspace::init();
    create_unit_cube(&ws, "seat");

    // Step 1: inset the top face (creates 5 coplanar top faces: 4 border quads + 1 inner quad).
    ws.op_ok(
        "mesh.inset",
        &json!({
            "mesh": "seat",
            "select": {"domain": "face", "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1.0}}},
            "thickness": 0.1
        }),
    );

    // Step 2: extrude all 5 coplanar top faces as a single region.
    let ext = ws.op_ok(
        "mesh.extrude",
        &json!({
            "mesh": "seat",
            "select": {"domain": "face", "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1.0}}},
            "distance": 0.2,
            "mode": "region"
        }),
    );
    assert_eq!(
        ext["result"]["euler_characteristic"], 2,
        "expected closed manifold Euler=2 after inset+extrude region, got {ext}"
    );
    let (m_ext, _) = ws.mesh_and_sha("seat");
    let v_ext = validate(&m_ext, 100);
    assert!(
        v_ext.passed(),
        "validation failed after inset+extrude: {v_ext:?}"
    );
    for e in m_ext.edges() {
        assert_eq!(
            m_ext.edge_corners(e).len(),
            2,
            "stray non-manifold/wire edge {} after inset+extrude",
            m_ext.id(e)
        );
    }

    // Step 3: bevel all edges cleanly.
    let bev = ws.op_ok(
        "mesh.bevel",
        &json!({"mesh": "seat", "select": "all", "width": 0.02, "segments": 1}),
    );
    assert_eq!(bev["result"]["euler_characteristic"], 2);
    let (m_bev, _) = ws.mesh_and_sha("seat");
    let v_bev = validate(&m_bev, 100);
    assert!(
        v_bev.passed(),
        "validation failed after inset+extrude+bevel: {v_bev:?}"
    );
}
