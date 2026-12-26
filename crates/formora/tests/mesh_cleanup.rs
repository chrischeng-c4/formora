//! End-to-end acceptance tests for issue #138: mesh cleanup, symmetry, normals, and join.
use formora::mesh::topology::{AttributeType, Domain, Mesh, Value as TopoValue};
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

const PROJECT: &str = "cleanup.formora";

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-mesh-cleanup-{}-{}",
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
    fn op_err(&self, op: &str, input: &Value, expected_code: &str) -> Value {
        let args = ["ops", "run", op, "--project", PROJECT, "--input", "-"];
        let doc = self.answer(&args, input.to_string().as_bytes(), 1);
        assert_eq!(doc["ok"], false, "{doc}");
        assert_eq!(doc["error"]["code"], expected_code, "{doc}");
        doc
    }

    fn load_mesh(&self, mesh_id: &str) -> Mesh {
        let project_json = fs::read_to_string(self.path(PROJECT).join("project.json")).unwrap();
        let doc: Value = serde_json::from_str(&project_json).unwrap();
        let asset_id = doc["mesh_assets"][mesh_id]["asset"]
            .as_str()
            .expect("mesh asset exists");
        let bytes = fs::read(self.path(PROJECT).join("assets").join(asset_id)).unwrap();
        Mesh::decode(&bytes).expect("bare FORMESH bytes")
    }

    fn load_mesh_from_scene(&self, mesh_id: &str) -> Mesh {
        let project_json = fs::read_to_string(self.path(PROJECT).join("project.json")).unwrap();
        let doc: Value = serde_json::from_str(&project_json).unwrap();
        let asset_id = doc["mesh_assets"][mesh_id]["asset"]
            .as_str()
            .expect("mesh asset exists");
        let bytes = fs::read(self.path(PROJECT).join("assets").join(asset_id)).unwrap();
        let (mesh, _) = formora_core::mesh::topology_from_bytes(&bytes).unwrap();
        mesh
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn signed_volume(mesh: &Mesh) -> f64 {
    let tri = triangulate(mesh);
    let mut vol = 0.0;
    for [c0, c1, c2] in tri.triangles {
        let a = DVec3::from_array(mesh.position(mesh.corner_vertex(c0)));
        let b = DVec3::from_array(mesh.position(mesh.corner_vertex(c1)));
        let c = DVec3::from_array(mesh.position(mesh.corner_vertex(c2)));
        vol += a.dot(b.cross(c)) / 6.0;
    }
    vol
}

fn face_normal(mesh: &Mesh, face: formora::mesh::topology::Face) -> DVec3 {
    let pts: Vec<DVec3> = mesh
        .face_corners(face)
        .map(|c| DVec3::from_array(mesh.position(mesh.corner_vertex(c))))
        .collect();
    let mut n = DVec3::ZERO;
    for i in 0..pts.len() {
        let p = pts[i];
        let q = pts[(i + 1) % pts.len()];
        n.x += (p.y - q.y) * (p.z + q.z);
        n.y += (p.z - q.z) * (p.x + q.x);
        n.z += (p.x - q.x) * (p.y + q.y);
    }
    let len = (n.x * n.x + n.y * n.y + n.z * n.z).sqrt();
    n / len
}

fn split_cube_positions_and_faces() -> (Vec<[f64; 3]>, Vec<Vec<u32>>) {
    let quads: [[[f64; 3]; 4]; 6] = [
        [[-1., -1., 1.], [1., -1., 1.], [1., 1., 1.], [-1., 1., 1.]],
        [
            [-1., 1., -1.],
            [1., 1., -1.],
            [1., -1., -1.],
            [-1., -1., -1.],
        ],
        [[1., -1., -1.], [1., 1., -1.], [1., 1., 1.], [1., -1., 1.]],
        [
            [-1., 1., -1.],
            [-1., -1., -1.],
            [-1., -1., 1.],
            [-1., 1., 1.],
        ],
        [[1., 1., -1.], [-1., 1., -1.], [-1., 1., 1.], [1., 1., 1.]],
        [
            [-1., -1., -1.],
            [1., -1., -1.],
            [1., -1., 1.],
            [-1., -1., 1.],
        ],
    ];
    let mut positions = Vec::with_capacity(24);
    let mut faces = Vec::with_capacity(6);
    for quad in quads {
        let base = positions.len() as u32;
        positions.extend_from_slice(&quad);
        faces.push(vec![base, base + 1, base + 2, base + 3]);
    }
    (positions, faces)
}

fn subdivided_cube_positions_and_faces() -> (Vec<[f64; 3]>, Vec<Vec<u32>>) {
    // Subdivide each face of a 2x2x2 cube once (2x2 quads per face -> 24 faces, 26 vertices).
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut faces = Vec::new();
    let mut find_or_add = |p: [f64; 3]| -> u32 {
        for (i, existing) in positions.iter().enumerate() {
            let dx = existing[0] - p[0];
            let dy = existing[1] - p[1];
            let dz = existing[2] - p[2];
            if dx * dx + dy * dy + dz * dz < 1e-18 {
                return i as u32;
            }
        }
        let id = positions.len() as u32;
        positions.push(p);
        id
    };
    let lerp = |a: [f64; 3], b: [f64; 3], t: f64| -> [f64; 3] {
        [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
        ]
    };
    let bilerp = |q: [[f64; 3]; 4], u: f64, v: f64| -> [f64; 3] {
        lerp(lerp(q[0], q[1], u), lerp(q[3], q[2], u), v)
    };
    let (_, base_quads) = split_cube_positions_and_faces();
    let base_pos = split_cube_positions_and_faces().0;
    for f in base_quads {
        let q = [
            base_pos[f[0] as usize],
            base_pos[f[1] as usize],
            base_pos[f[2] as usize],
            base_pos[f[3] as usize],
        ];
        let mut grid = [[0u32; 3]; 3];
        for (j, row) in grid.iter_mut().enumerate() {
            for (i, cell) in row.iter_mut().enumerate() {
                *cell = find_or_add(bilerp(q, i as f64 * 0.5, j as f64 * 0.5));
            }
        }
        for j in 0..2 {
            for i in 0..2 {
                faces.push(vec![
                    grid[j][i],
                    grid[j][i + 1],
                    grid[j + 1][i + 1],
                    grid[j + 1][i],
                ]);
            }
        }
    }
    (positions, faces)
}

fn mobius_strip_positions_and_faces(segments: usize) -> (Vec<[f64; 3]>, Vec<Vec<u32>>) {
    let mut positions = Vec::with_capacity(segments * 2);
    let mut faces = Vec::with_capacity(segments);
    let radius = 1.0;
    let half_w = 0.25;
    for i in 0..segments {
        let theta = 2.0 * PI * (i as f64) / (segments as f64);
        let half = theta * 0.5;
        for s in [-1.0, 1.0] {
            let w = s * half_w;
            let r = radius + w * half.cos();
            let x = r * theta.cos();
            let y = r * theta.sin();
            let z = w * half.sin();
            positions.push([x, y, z]);
        }
    }
    for i in 0..segments {
        let next = (i + 1) % segments;
        let a0 = (i * 2) as u32;
        let a1 = (i * 2 + 1) as u32;
        if i + 1 < segments {
            let b0 = (next * 2) as u32;
            let b1 = (next * 2 + 1) as u32;
            faces.push(vec![a0, b0, b1, a1]);
        } else {
            // Half-twist connects (a0, a1) to (1, 0) instead of (0, 1).
            faces.push(vec![a0, 1, 0, a1]);
        }
    }
    (positions, faces)
}

// AC 1: cube split into 6 disconnected faces (V=24) -> merge by distance -> V=8, Euler=2.
#[test]
fn merge_split_cube_restores_eight_vertices_and_euler_two() {
    let ws = Workspace::init();
    let (positions, faces) = split_cube_positions_and_faces();
    assert_eq!(positions.len(), 24);
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "cube", "positions": positions, "faces": faces}),
    );

    let res = ws.op_ok(
        "mesh.merge",
        &json!({"mesh": "cube", "by_distance": 0.0001}),
    );
    assert_eq!(res["result"]["vertices"], 8, "{res}");
    assert_eq!(res["result"]["faces"], 6, "{res}");
    assert_eq!(res["result"]["euler_characteristic"], 2, "{res}");

    let mesh = ws.load_mesh("cube");
    assert_eq!(mesh.count(Domain::Vertex), 8);
    assert_eq!(mesh.count(Domain::Edge), 12);
    assert_eq!(mesh.count(Domain::Face), 6);
}

#[test]
fn merge_target_modes_center_first_last_point() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "quad",
            "positions": [[0, 0, 0], [2, 0, 0], [2, 2, 0], [0, 2, 0]],
            "faces": [[0, 1, 2, 3]]
        }),
    );
    let res = ws.op_ok(
        "mesh.merge",
        &json!({
            "mesh": "quad",
            "select": {"domain": "vertex", "where": {"ids": ["v0", "v1"]}},
            "target": "point",
            "point": [1.0, -0.5, 0.0]
        }),
    );
    assert_eq!(res["result"]["vertices"], 3, "{res}");
    let mesh = ws.load_mesh("quad");
    let v = mesh.vertices().next().unwrap();
    assert!((DVec3::from_array(mesh.position(v)) - DVec3::new(1.0, -0.5, 0.0)).length() < 1e-12);
}

// AC 2: subdivided cube (1 cut) -> limited dissolve 1 degree -> V=8, F=6.
#[test]
fn limited_dissolve_subdivided_cube_restores_eight_vertices_six_faces() {
    let ws = Workspace::init();
    let (positions, faces) = subdivided_cube_positions_and_faces();
    assert_eq!(positions.len(), 26);
    assert_eq!(faces.len(), 24);
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "subcube", "positions": positions, "faces": faces}),
    );

    let res = ws.op_ok(
        "mesh.dissolve",
        &json!({"mesh": "subcube", "angle_degrees": 1.0}),
    );
    assert_eq!(res["result"]["vertices"], 8, "{res}");
    assert_eq!(res["result"]["faces"], 6, "{res}");

    let mesh = ws.load_mesh("subcube");
    assert_eq!(mesh.count(Domain::Vertex), 8);
    assert_eq!(mesh.count(Domain::Face), 6);
    assert_eq!(mesh.count(Domain::Edge), 12);
}

#[test]
fn dissolve_invalid_when_would_create_face_with_hole() {
    let ws = Workspace::init();
    // Annulus/frame made of 4 quads around a central square hole.
    // Two opposing faces connected along two disjoint edges form a hole when dissolved.
    let positions = vec![
        [-2.0, -2.0, 0.0], // 0
        [2.0, -2.0, 0.0],  // 1
        [2.0, 2.0, 0.0],   // 2
        [-2.0, 2.0, 0.0],  // 3
        [-1.0, -1.0, 0.0], // 4
        [1.0, -1.0, 0.0],  // 5
        [1.0, 1.0, 0.0],   // 6
        [-1.0, 1.0, 0.0],  // 7
    ];
    // Split into 2 U-shaped faces meeting along edges (0,4) and (2,6)
    let faces = vec![vec![0, 1, 2, 6, 5, 4], vec![2, 3, 0, 4, 7, 6]];
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "ring", "positions": positions, "faces": faces}),
    );
    ws.op_err(
        "mesh.dissolve",
        &json!({
            "mesh": "ring",
            "select": {"domain": "edge", "where": {"ids": ["e5"]}}
        }),
        "mesh.dissolve_invalid",
    );
}

// AC 3: cube delete top face -> exactly 4 boundary edges.
#[test]
fn delete_cube_top_face_leaves_four_boundary_edges() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "cube", "size": [2, 2, 2]}),
    );
    let res = ws.op_ok(
        "mesh.delete",
        &json!({
            "mesh": "cube",
            "select": {"domain": "face", "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1}}},
            "mode": "faces"
        }),
    );
    assert_eq!(res["result"]["faces"], 5, "{res}");
    let mesh = ws.load_mesh_from_scene("cube");
    let boundary_edges = mesh
        .edges()
        .filter(|e| mesh.edge_faces(*e).len() == 1)
        .count();
    assert_eq!(boundary_edges, 4);
}

#[test]
fn split_face_to_new_mesh_separates_top_face() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "seat", "size": [2, 2, 2]}),
    );
    let res = ws.op_ok(
        "mesh.split",
        &json!({
            "mesh": "seat",
            "select": {"domain": "face", "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1}}},
            "to_mesh": "cushion"
        }),
    );
    assert_eq!(res["result"]["moved_faces"], 1, "{res}");
    assert_eq!(res["result"]["faces"], 5, "{res}");
    assert_eq!(res["result"]["to_faces"], 1, "{res}");
    let cushion = ws.load_mesh_from_scene("cushion");
    assert_eq!(cushion.count(Domain::Face), 1);
    assert_eq!(cushion.count(Domain::Vertex), 4);
}

// AC 4: offset ico sphere symmetrized -> every vertex has a mirror within 1e-9.
#[test]
fn symmetrize_offset_ico_sphere_has_exact_mirror_vertices() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "blob", "radius": 1.0, "level": 2}),
    );
    // Offset all vertices in memory and re-create so mesh is asymmetric across x = 0.
    let orig = ws.load_mesh_from_scene("blob");
    let positions: Vec<[f64; 3]> = orig
        .vertices()
        .map(|v| {
            let p = orig.position(v);
            [p[0] + 0.35, p[1], p[2]]
        })
        .collect();
    let v_index: std::collections::BTreeMap<_, _> = orig
        .vertices()
        .enumerate()
        .map(|(i, v)| (v, i as u32))
        .collect();
    let faces: Vec<Vec<u32>> = orig
        .faces()
        .map(|f| {
            orig.face_corners(f)
                .map(|c| v_index[&orig.corner_vertex(c)])
                .collect()
        })
        .collect();
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "blob", "positions": positions, "faces": faces}),
    );

    ws.op_ok(
        "mesh.symmetrize",
        &json!({"mesh": "blob", "axis": "x", "keep": "positive"}),
    );

    let sym = ws.load_mesh_from_scene("blob");
    let pts: Vec<DVec3> = sym
        .vertices()
        .map(|v| DVec3::from_array(sym.position(v)))
        .collect();
    assert!(!pts.is_empty());
    for p in &pts {
        let mirror = DVec3::new(-p.x, p.y, p.z);
        let min_dist = pts
            .iter()
            .map(|q| (*q - mirror).length())
            .fold(f64::INFINITY, f64::min);
        assert!(
            min_dist < 1e-9,
            "vertex {p:?} has no mirror within 1e-9 (closest={min_dist})"
        );
    }
}

// AC 5: flip half the faces then recalculate_outside -> positive signed volume, consistent winding.
#[test]
fn normals_recalculate_outside_fixes_flipped_half_cube() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "cube", "size": [2, 2, 2]}),
    );
    let orig = ws.load_mesh_from_scene("cube");
    let positions: Vec<[f64; 3]> = orig.vertices().map(|v| orig.position(v)).collect();
    let v_index: std::collections::BTreeMap<_, _> = orig
        .vertices()
        .enumerate()
        .map(|(i, v)| (v, i as u32))
        .collect();
    let faces: Vec<Vec<u32>> = orig
        .faces()
        .enumerate()
        .map(|(idx, f)| {
            let mut verts: Vec<u32> = orig
                .face_corners(f)
                .map(|c| v_index[&orig.corner_vertex(c)])
                .collect();
            if idx < 3 {
                verts.reverse();
            }
            verts
        })
        .collect();
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "cube", "positions": positions, "faces": faces}),
    );

    let res = ws.op_ok(
        "mesh.normals",
        &json!({"mesh": "cube", "mode": "recalculate_outside"}),
    );
    assert!(
        res["result"]["signed_volume"].as_f64().unwrap() > 0.0,
        "{res}"
    );
    let fixed = ws.load_mesh_from_scene("cube");
    assert!(signed_volume(&fixed) > 0.0);
    let report = formora_mesh::check::validate(&fixed, 100);
    let winding_issues = report
        .findings
        .iter()
        .filter(|f| f.kind == FindingKind::InconsistentWinding)
        .count();
    assert_eq!(winding_issues, 0, "{:?}", report.findings);
}

// AC 6: cube with sharp_angle_degrees=30 -> every corner normal equals its face normal within 1e-12.
#[test]
fn normals_sharp_30_degrees_cube_corner_normals_match_face_normals() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "cube", "size": [2, 2, 2]}),
    );
    ws.op_ok(
        "mesh.normals",
        &json!({"mesh": "cube", "mode": "sharp", "sharp_angle_degrees": 30.0}),
    );
    let mesh = ws.load_mesh_from_scene("cube");
    for f in mesh.faces() {
        let fnrm = face_normal(&mesh, f);
        for c in mesh.face_corners(f) {
            let TopoValue::Vec3(cn) = mesh.value("normal", c).expect("normal layer") else {
                panic!("normal layer must be Vec3");
            };
            let diff = (DVec3::from_array(cn) - fnrm).length();
            assert!(diff < 1e-12, "corner {} diff={diff}", mesh.id(c));
        }
    }
}

// AC 7: two cubes joined -> V=16, F=12, UV attribute count 48.
#[test]
fn join_two_cubes_preserves_counts_and_uv_attributes() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "c1", "size": [1, 1, 1]}),
    );
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "c2", "size": [1, 1, 1], "translation": [2, 0, 0]}),
    );
    let res = ws.op_ok(
        "mesh.join",
        &json!({"meshes": ["c1", "c2"], "into": "both"}),
    );
    assert_eq!(res["result"]["vertices"], 16, "{res}");
    assert_eq!(res["result"]["faces"], 12, "{res}");
    assert_eq!(res["result"]["uv_count"], 48, "{res}");

    let joined = ws.load_mesh_from_scene("both");
    assert_eq!(joined.count(Domain::Vertex), 16);
    assert_eq!(joined.count(Domain::Face), 12);
    assert_eq!(joined.count(Domain::Corner), 48);
    let uv_layer = joined
        .layers()
        .into_iter()
        .find(|l| l.name == "uv" && l.domain == Domain::Corner && l.kind == AttributeType::Vec2);
    assert!(uv_layer.is_some(), "joined mesh must preserve uv layer");
}

// AC 8: Mobius strip fixture returns mesh.not_orientable.
#[test]
fn normals_recalculate_outside_on_mobius_strip_returns_not_orientable() {
    let ws = Workspace::init();
    let (positions, faces) = mobius_strip_positions_and_faces(12);
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "mobius", "positions": positions, "faces": faces}),
    );
    ws.op_err(
        "mesh.normals",
        &json!({"mesh": "mobius", "mode": "recalculate_outside"}),
        "mesh.not_orientable",
    );
}

// ---- Review regression tests (#42) ----

// Fix 1: mode: "sharp" must force flat face normals even when dihedral angles < sharp_angle_degrees.
#[test]
fn normals_sharp_vs_smooth_on_ico_sphere() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "ico", "radius": 1.0, "level": 3}),
    );
    ws.op_ok(
        "mesh.normals",
        &json!({"mesh": "ico", "mode": "sharp", "sharp_angle_degrees": 90.0}),
    );
    let sharp_mesh = ws.load_mesh_from_scene("ico");
    for f in sharp_mesh.faces() {
        let fnrm = face_normal(&sharp_mesh, f);
        let TopoValue::Bool(is_smooth) = sharp_mesh.value("smooth", f).expect("smooth layer")
        else {
            panic!("smooth layer must be Bool");
        };
        assert!(!is_smooth, "sharp mode must set face smooth=false");
        for c in sharp_mesh.face_corners(f) {
            let TopoValue::Vec3(cn) = sharp_mesh.value("normal", c).expect("normal layer") else {
                panic!("normal layer must be Vec3");
            };
            let diff = (DVec3::from_array(cn) - fnrm).length();
            assert!(
                diff < 1e-12,
                "sharp mode corner {} diff={diff}",
                sharp_mesh.id(c)
            );
        }
    }

    ws.op_ok(
        "mesh.normals",
        &json!({"mesh": "ico", "mode": "smooth", "sharp_angle_degrees": 90.0}),
    );
    let smooth_mesh = ws.load_mesh_from_scene("ico");
    let mut differed = 0usize;
    for f in smooth_mesh.faces() {
        let fnrm = face_normal(&smooth_mesh, f);
        for c in smooth_mesh.face_corners(f) {
            let TopoValue::Vec3(cn) = smooth_mesh.value("normal", c).expect("normal layer") else {
                panic!("normal layer must be Vec3");
            };
            if (DVec3::from_array(cn) - fnrm).length() > 1e-4 {
                differed += 1;
            }
        }
    }
    assert!(
        differed > 0,
        "smooth mode must average adjacent face normals on an ico sphere"
    );
}

// Fix 2: symmetrizing a closed half-cube (x in [0, 1]) must skip the coplanar x=0 cap when mirroring.
#[test]
fn symmetrize_closed_half_cube_produces_clean_manifold_cube() {
    let ws = Workspace::init();
    let positions = vec![
        [0.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [0.0, 1.0, -1.0],
        [0.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [0.0, 1.0, 1.0],
    ];
    let faces = vec![
        vec![0, 3, 2, 1], // bottom (-Z)
        vec![4, 5, 6, 7], // top (+Z)
        vec![1, 2, 6, 5], // +X
        vec![0, 4, 7, 3], // x=0 cap (coplanar with symmetry plane)
        vec![2, 3, 7, 6], // +Y
        vec![0, 1, 5, 4], // -Y
    ];
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "half", "positions": positions, "faces": faces}),
    );

    let res = ws.op_ok(
        "mesh.symmetrize",
        &json!({"mesh": "half", "axis": "x", "keep": "positive"}),
    );
    // Skipping the coplanar x=0 cap keeps the 4 seam vertices along the midline: V=12, E=20, F=10, Euler=2.
    assert_eq!(res["result"]["vertices"], 12, "{res}");
    assert_eq!(res["result"]["edges"], 20, "{res}");
    assert_eq!(res["result"]["faces"], 10, "{res}");
    assert_eq!(res["result"]["euler_characteristic"], 2, "{res}");
    let cube = ws.load_mesh("half");
    let report = formora_mesh::check::validate(&cube, 100);
    let non_manifold = report
        .findings
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                FindingKind::NonManifoldEdge | FindingKind::NonManifoldVertex
            )
        })
        .count();
    assert_eq!(non_manifold, 0, "{:?}", report.findings);
}

// Fix 3: vertex-pinch hole dissolve and valence-2 triangle collapse must return mesh.dissolve_invalid.
#[test]
fn dissolve_rejects_vertex_pinch_hole_and_triangle_collapse() {
    let ws = Workspace::init();
    // Two quads sharing edge (v0, v1) and ALSO sharing isolated opposite vertex v3 (pinch hole).
    let positions = vec![
        [0.0, 0.0, 0.0],  // 0
        [1.0, 0.0, 0.0],  // 1
        [2.0, 1.0, 0.0],  // 2
        [0.5, 2.0, 0.0],  // 3 (shared opposite vertex)
        [-1.0, 1.0, 0.0], // 4
    ];
    let faces = vec![vec![0, 1, 2, 3], vec![1, 0, 4, 3]];
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "pinch", "positions": positions, "faces": faces}),
    );
    let pinch = ws.load_mesh("pinch");
    let shared_edge = pinch
        .edges()
        .find(|&e| pinch.edge_faces(e).len() == 2)
        .expect("shared edge");
    let shared_edge_id = pinch.id(shared_edge);
    ws.op_err(
        "mesh.dissolve",
        &json!({
            "mesh": "pinch",
            "select": {"domain": "edge", "where": {"ids": [shared_edge_id]}}
        }),
        "mesh.dissolve_invalid",
    );

    // Direct vertex dissolve on valence-2 vertex of a single triangle would collapse it.
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "tri",
            "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
            "faces": [[0, 1, 2]]
        }),
    );
    ws.op_err(
        "mesh.dissolve",
        &json!({
            "mesh": "tri",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}}
        }),
        "mesh.dissolve_invalid",
    );
}

// Fix 4: merge tiny by_distance must not panic, and conflicting params must return mesh.invalid_parameter.
#[test]
fn merge_rejects_conflicting_params_and_handles_tiny_distance() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "cube", "size": [2, 2, 2]}),
    );
    let res = ws.op_ok("mesh.merge", &json!({"mesh": "cube", "by_distance": 1e-20}));
    assert_eq!(res["result"]["vertices"], 8, "{res}");

    ws.op_err(
        "mesh.merge",
        &json!({"mesh": "cube", "by_distance": 0.01, "target": "center"}),
        "mesh.invalid_parameter",
    );
    ws.op_err(
        "mesh.merge",
        &json!({"mesh": "cube", "target": "center", "point": [0, 0, 0]}),
        "mesh.invalid_parameter",
    );
    ws.op_err(
        "mesh.merge",
        &json!({"mesh": "cube", "point": [0, 0, 0]}),
        "mesh.invalid_parameter",
    );
}

// Fix 5: mesh.join with remove_sources=true must return scene.in_use if an entity uses a source mesh.
#[test]
fn join_remove_sources_rejects_mesh_in_use_by_entity() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "c1", "size": [1, 1, 1]}),
    );
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "c2", "size": [1, 1, 1], "translation": [2, 0, 0]}),
    );
    ws.op_err(
        "mesh.join",
        &json!({"meshes": ["c1", "c2"], "into": "both", "remove_sources": true}),
        "scene.in_use",
    );
}
