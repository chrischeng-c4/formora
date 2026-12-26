//! Acceptance and contract tests for issue #136:
//! `mesh.transform`, `scene.set_transform` (space/pivot), `object.apply_transform`,
//! `object.set_origin`, and `mesh.snap`.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_formora")
}

struct TempProject {
    dir: PathBuf,
    project: PathBuf,
}

impl TempProject {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "formora-mesh-transform-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("work.formora");
        let out = Command::new(bin())
            .args(["project", "init", "--project"])
            .arg(&project)
            .output()
            .unwrap();
        assert!(out.status.success(), "init failed: {:?}", out);
        Self { dir, project }
    }

    fn path(&self) -> &Path {
        &self.project
    }

    fn run_raw(&self, args: &[&str]) -> Output {
        Command::new(bin()).args(args).output().unwrap()
    }

    fn run_ok(&self, op: &str, input: Value) -> Value {
        let out = self.run_raw(&[
            "ops",
            "run",
            op,
            "--project",
            self.path().to_str().unwrap(),
            "--input",
            &input.to_string(),
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "op {op} failed (exit {:?}):\nstdout: {stdout}\nstderr: {stderr}",
            out.status.code()
        );
        let doc: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON from {op}: {e}\n{stdout}"));
        assert_eq!(doc["ok"], true, "op {op} returned ok=false: {doc}");
        doc
    }

    fn run_err(&self, op: &str, input: Value) -> Value {
        let out = self.run_raw(&[
            "ops",
            "run",
            op,
            "--project",
            self.path().to_str().unwrap(),
            "--input",
            &input.to_string(),
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected exit 1 for {op}, got {:?}\nstdout: {stdout}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let doc: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(doc["ok"], false, "expected ok=false for {op}: {doc}");
        doc
    }

    fn vertex_positions(&self, mesh: &str) -> Vec<(String, [f64; 3])> {
        let doc = self.run_ok(
            "mesh.query",
            json!({"mesh": mesh, "domain": "vertex", "limit": 1000}),
        );
        doc["result"]["elements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|el| {
                let id = el["id"].as_str().unwrap().to_owned();
                let pos = el["position"].as_array().unwrap();
                (
                    id,
                    [
                        pos[0].as_f64().unwrap(),
                        pos[1].as_f64().unwrap(),
                        pos[2].as_f64().unwrap(),
                    ],
                )
            })
            .collect()
    }

    fn revision(&self) -> u64 {
        let doc = self.run_ok("scene.inspect", json!({}));
        doc["revision"].as_u64().unwrap()
    }

    fn world_vertices(&self, entity: &str) -> Vec<[f64; 3]> {
        let doc = self.run_ok("scene.inspect", json!({"id": entity, "world": true}));
        let verts = doc["result"]["world_vertices"]
            .as_object()
            .expect("world_vertices object");
        let mut keys: Vec<_> = verts.keys().cloned().collect();
        keys.sort();
        keys.into_iter()
            .map(|k| {
                let arr = verts[&k].as_array().unwrap();
                [
                    arr[0].as_f64().unwrap(),
                    arr[1].as_f64().unwrap(),
                    arr[2].as_f64().unwrap(),
                ]
            })
            .collect()
    }

    fn signed_volume(&self, mesh: &str) -> f64 {
        let doc = self.run_ok(
            "mesh.query",
            json!({"mesh": mesh, "domain": "vertex", "limit": 1000}),
        );
        let mut verts = std::collections::BTreeMap::new();
        for el in doc["result"]["elements"].as_array().unwrap() {
            let id = el["id"].as_str().unwrap().to_owned();
            let p = el["position"].as_array().unwrap();
            verts.insert(
                id,
                [
                    p[0].as_f64().unwrap(),
                    p[1].as_f64().unwrap(),
                    p[2].as_f64().unwrap(),
                ],
            );
        }
        let faces = self.run_ok(
            "mesh.query",
            json!({"mesh": mesh, "domain": "face", "limit": 1000}),
        );
        let mut vol = 0.0;
        for f in faces["result"]["elements"].as_array().unwrap() {
            let vs: Vec<[f64; 3]> = f["vertices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| verts[id.as_str().unwrap()])
                .collect();
            let p0 = vs[0];
            for i in 1..vs.len() - 1 {
                let p1 = vs[i];
                let p2 = vs[i + 1];
                let cx = p1[1] * p2[2] - p1[2] * p2[1];
                let cy = p1[2] * p2[0] - p1[0] * p2[2];
                let cz = p1[0] * p2[1] - p1[1] * p2[0];
                vol += (p0[0] * cx + p0[1] * cy + p0[2] * cz) / 6.0;
            }
        }
        vol
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn polygon_area(pts: &[[f64; 3]]) -> f64 {
    let p0 = pts[0];
    let mut area = 0.0;
    for i in 1..pts.len() - 1 {
        let u = [pts[i][0] - p0[0], pts[i][1] - p0[1], pts[i][2] - p0[2]];
        let v = [
            pts[i + 1][0] - p0[0],
            pts[i + 1][1] - p0[1],
            pts[i + 1][2] - p0[2],
        ];
        let cx = u[1] * v[2] - u[2] * v[1];
        let cy = u[2] * v[0] - u[0] * v[2];
        let cz = u[0] * v[1] - u[1] * v[0];
        area += 0.5 * (cx * cx + cy * cy + cz * cz).sqrt();
    }
    area
}

fn centroid(pts: &[[f64; 3]]) -> [f64; 3] {
    let n = pts.len() as f64;
    [
        pts.iter().map(|p| p[0]).sum::<f64>() / n,
        pts.iter().map(|p| p[1]).sum::<f64>() / n,
        pts.iter().map(|p| p[2]).sum::<f64>() / n,
    ]
}

// AC1: 點 (1,0,0) 對原點繞 Z 轉 90 度得 (0,1,0)，誤差 1e-12。
#[test]
fn ac1_rotate_point_about_origin_z_90_degrees() {
    let p = TempProject::new("ac1");
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "tri",
            "positions": [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 1.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    p.run_ok(
        "mesh.transform",
        json!({
            "mesh": "tri",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "rotation_euler_degrees": [0.0, 0.0, 90.0],
            "space": "world",
            "pivot": "origin"
        }),
    );
    let verts = p.vertex_positions("tri");
    let v0 = verts.iter().find(|(id, _)| id == "v0").unwrap().1;
    let err = dist(v0, [0.0, 1.0, 0.0]);
    assert!(err < 1e-12, "expected (0,1,0), got {v0:?}, err={err}");
}

// AC2: proportional linear、radius=2、位移 1，距離 1 的點移動 0.5，距離 3 的點移動 0，誤差 1e-12。
#[test]
fn ac2_proportional_linear_falloff() {
    let p = TempProject::new("ac2");
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "line",
            "positions": [
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [3.0, 0.0, 0.0],
                [0.0, 10.0, 0.0]
            ],
            "faces": [[0, 1, 3]]
        }),
    );
    p.run_ok(
        "mesh.transform",
        json!({
            "mesh": "line",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "translation": [1.0, 0.0, 0.0],
            "proportional": {"radius": 2.0, "falloff": "linear", "connected": false}
        }),
    );
    let verts = p.vertex_positions("line");
    let get = |id: &str| verts.iter().find(|(vid, _)| vid == id).unwrap().1;
    assert!(
        dist(get("v0"), [1.0, 0.0, 0.0]) < 1e-12,
        "v0={:?}",
        get("v0")
    );
    assert!(
        dist(get("v1"), [1.5, 0.0, 0.0]) < 1e-12,
        "v1={:?}",
        get("v1")
    );
    assert!(
        dist(get("v2"), [3.0, 0.0, 0.0]) < 1e-12,
        "v2={:?}",
        get("v2")
    );
}

#[test]
fn proportional_smooth_falloff_formula() {
    let p = TempProject::new("smooth");
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "m",
            "positions": [
                [0.0, 0.0, 0.0],
                [0.5, 0.0, 0.0],
                [1.5, 0.0, 0.0]
            ],
            "faces": [[0, 1, 2]]
        }),
    );
    p.run_ok(
        "mesh.transform",
        json!({
            "mesh": "m",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "translation": [0.0, 0.0, 1.0],
            "proportional": {"radius": 2.0, "falloff": "smooth", "connected": false}
        }),
    );
    let verts = p.vertex_positions("m");
    let get = |id: &str| verts.iter().find(|(vid, _)| vid == id).unwrap().1;
    // d=0.5, r=2.0 => t = 0.75 => w = 3*0.75^2 - 2*0.75^3 = 0.84375
    let w1 = 3.0 * 0.75_f64.powi(2) - 2.0 * 0.75_f64.powi(3);
    assert!(
        (get("v1")[2] - w1).abs() < 1e-12,
        "expected {w1}, got {}",
        get("v1")[2]
    );
    // d=1.5, r=2.0 => t = 0.25 => w = 3*0.25^2 - 2*0.25^3 = 0.15625
    let w2 = 3.0 * 0.25_f64.powi(2) - 2.0 * 0.25_f64.powi(3);
    assert!(
        (get("v2")[2] - w2).abs() < 1e-12,
        "expected {w2}, got {}",
        get("v2")[2]
    );
}

// AC3: individual 軸心縮放 0.5，兩個分離面的中心不動，面積各變 0.25 倍。
#[test]
fn ac3_individual_pivot_scales_disjoint_faces_in_place() {
    let p = TempProject::new("ac3");
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "two_quads",
            "positions": [
                [0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 2.0, 0.0], [0.0, 2.0, 0.0],
                [10.0, 0.0, 0.0], [12.0, 0.0, 0.0], [12.0, 2.0, 0.0], [10.0, 2.0, 0.0]
            ],
            "faces": [[0, 1, 2, 3], [4, 5, 6, 7]]
        }),
    );
    let before = p.vertex_positions("two_quads");
    let f0_before: Vec<[f64; 3]> = before[0..4].iter().map(|(_, pos)| *pos).collect();
    let f1_before: Vec<[f64; 3]> = before[4..8].iter().map(|(_, pos)| *pos).collect();
    let c0_before = centroid(&f0_before);
    let c1_before = centroid(&f1_before);
    let a0_before = polygon_area(&f0_before);
    let a1_before = polygon_area(&f1_before);

    p.run_ok(
        "mesh.transform",
        json!({
            "mesh": "two_quads",
            "select": {"domain": "face", "where": {"all": []}},
            "scale": [0.5, 0.5, 0.5],
            "pivot": "individual"
        }),
    );

    let after = p.vertex_positions("two_quads");
    let f0_after: Vec<[f64; 3]> = after[0..4].iter().map(|(_, pos)| *pos).collect();
    let f1_after: Vec<[f64; 3]> = after[4..8].iter().map(|(_, pos)| *pos).collect();
    assert!(dist(centroid(&f0_after), c0_before) < 1e-12);
    assert!(dist(centroid(&f1_after), c1_before) < 1e-12);
    assert!((polygon_area(&f0_after) - 0.25 * a0_before).abs() < 1e-12);
    assert!((polygon_area(&f1_after) - 0.25 * a1_before).abs() < 1e-12);
}

// AC4: set-origin 前後所有點的世界座標差小於 1e-9。
#[test]
fn ac4_set_origin_preserves_world_positions() {
    let p = TempProject::new("ac4");
    p.run_ok(
        "mesh.primitive_cube",
        json!({"mesh": "box", "size": [2, 3, 4]}),
    );
    p.run_ok(
        "scene.create",
        json!({
            "id": "chair",
            "kind": "mesh",
            "mesh": "box",
            "translation": [3.0, -2.0, 5.0],
            "rotation_euler_degrees": [15.0, 30.0, 45.0],
            "scale": [1.5, 0.8, 2.0]
        }),
    );
    let before = p.world_vertices("chair");
    p.run_ok(
        "object.set_origin",
        json!({"entity": "chair", "to": "world_origin"}),
    );
    let after = p.world_vertices("chair");
    assert_eq!(before.len(), after.len());
    for (a, b) in before.iter().zip(after.iter()) {
        assert!(
            dist(*a, *b) < 1e-9,
            "world vertex drifted: before={a:?} after={b:?} err={}",
            dist(*a, *b)
        );
    }
    let inspected = p.run_ok("scene.inspect", json!({"id": "chair", "world": true}));
    let w = inspected["result"]["world_matrix"].as_array().unwrap();
    let tx = w[0][3].as_f64().unwrap();
    let ty = w[1][3].as_f64().unwrap();
    let tz = w[2][3].as_f64().unwrap();
    assert!(dist([tx, ty, tz], [0.0, 0.0, 0.0]) < 1e-9);
}

// AC5: scale [-1,1,1] 套用後有號體積仍大於 0。
#[test]
fn ac5_apply_transform_negative_determinant_flips_winding() {
    let p = TempProject::new("ac5");
    p.run_ok(
        "mesh.primitive_cube",
        json!({"mesh": "box", "size": [2, 2, 2]}),
    );
    p.run_ok(
        "scene.create",
        json!({
            "id": "chair",
            "kind": "mesh",
            "mesh": "box",
            "scale": [-1.0, 1.0, 1.0]
        }),
    );
    let vol_before = p.signed_volume("box");
    assert!(
        vol_before > 0.0,
        "expected positive cube volume, got {vol_before}"
    );

    let res = p.run_ok(
        "object.apply_transform",
        json!({"entity": "chair", "channels": ["scale"]}),
    );
    assert_eq!(res["result"]["flipped_winding"], true);

    let vol_after = p.signed_volume("box");
    assert!(
        vol_after > 0.0,
        "expected positive signed volume after negative scale apply, got {vol_after}"
    );
    assert!(
        (vol_after - vol_before).abs() < 1e-9,
        "volume magnitude changed: before={vol_before}, after={vol_after}"
    );
}

// AC6: 頂點吸附後目標距離小於 1e-12。
#[test]
fn ac6_mesh_snap_vertex_grid_edge_face_and_max_distance() {
    let p = TempProject::new("ac6");
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "target",
            "positions": [[1.0, 0.0, 0.0], [3.0, 0.0, 0.0], [1.0, 2.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "src",
            "positions": [[1.05, 0.02, 0.01], [50.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    let res = p.run_ok(
        "mesh.snap",
        json!({
            "mesh": "src",
            "select": {"domain": "vertex", "where": {"ids": ["v0", "v1"]}},
            "target": "target",
            "to": "vertex",
            "max_distance": 0.5
        }),
    );
    let verts = p.vertex_positions("src");
    let v0 = verts.iter().find(|(id, _)| id == "v0").unwrap().1;
    let v1 = verts.iter().find(|(id, _)| id == "v1").unwrap().1;
    assert!(dist(v0, [1.0, 0.0, 0.0]) < 1e-12, "v0={v0:?}");
    assert!(
        dist(v1, [50.0, 0.0, 0.0]) < 1e-12,
        "out-of-range v1 moved: {v1:?}"
    );
    assert!(!res["warnings"].as_array().unwrap().is_empty());

    // Grid snap default 0.1 m
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "g",
            "positions": [[0.14, 0.26, -0.34], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    p.run_ok(
        "mesh.snap",
        json!({
            "mesh": "g",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "to": "grid"
        }),
    );
    let gv0 = p.vertex_positions("g")[0].1;
    assert!(dist(gv0, [0.1, 0.3, -0.3]) < 1e-12, "gv0={gv0:?}");
}

// AC7: scale 含 0 後用 local 座標查詢回 transform.singular，revision 不變。
#[test]
fn ac7_singular_scale_local_space_returns_error_and_preserves_revision() {
    let p = TempProject::new("ac7");
    p.run_ok(
        "mesh.primitive_cube",
        json!({"mesh": "box", "size": [1, 1, 1]}),
    );
    p.run_ok(
        "scene.create",
        json!({
            "id": "flat",
            "kind": "mesh",
            "mesh": "box",
            "scale": [1.0, 0.0, 1.0]
        }),
    );
    let rev_before = p.revision();

    let err1 = p.run_err(
        "scene.set_transform",
        json!({
            "id": "flat",
            "translation": [1.0, 0.0, 0.0],
            "space": "local"
        }),
    );
    assert_eq!(err1["error"]["code"], "transform.singular");
    assert_eq!(p.revision(), rev_before);

    let err2 = p.run_err(
        "mesh.transform",
        json!({
            "mesh": "box",
            "entity": "flat",
            "select": "all",
            "translation": [1.0, 0.0, 0.0],
            "space": "local"
        }),
    );
    assert_eq!(err2["error"]["code"], "transform.singular");
    assert_eq!(p.revision(), rev_before);
}

#[test]
fn review_mesh_transform_rotated_entity_local_vs_world_space() {
    let p = TempProject::new("space_rot");
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "tri",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    // Entity rotated +90 deg around Z: mesh-local +X maps to world +Y, world +X maps to mesh-local -Y.
    p.run_ok(
        "scene.create",
        json!({
            "id": "ent",
            "kind": "mesh",
            "mesh": "tri",
            "rotation_euler_degrees": [0.0, 0.0, 90.0]
        }),
    );

    // Move v0 by +1 along LOCAL +X => local v0 becomes (1, 0, 0).
    p.run_ok(
        "mesh.transform",
        json!({
            "mesh": "tri",
            "entity": "ent",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "translation": [1.0, 0.0, 0.0],
            "space": "local"
        }),
    );
    let v0_local = p.vertex_positions("tri")[0].1;
    assert!(
        dist(v0_local, [1.0, 0.0, 0.0]) < 1e-12,
        "local +X should stay (1,0,0) in mesh local space, got {v0_local:?}"
    );

    // Move v0 by +1 along WORLD +X => since entity is rotated +90 deg Z, local delta is (0, -1, 0).
    p.run_ok(
        "mesh.transform",
        json!({
            "mesh": "tri",
            "entity": "ent",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "translation": [1.0, 0.0, 0.0],
            "space": "world"
        }),
    );
    let v0_after_world = p.vertex_positions("tri")[0].1;
    assert!(
        dist(v0_after_world, [1.0, -1.0, 0.0]) < 1e-12,
        "world +X on +90Z entity should shift local by (0,-1,0) to (1,-1,0), got {v0_after_world:?}"
    );
}

#[test]
fn review_apply_transform_partial_translation_preserves_world_vertices() {
    let p = TempProject::new("apply_partial");
    p.run_ok(
        "mesh.primitive_cube",
        json!({"mesh": "box", "size": [1, 2, 3]}),
    );
    p.run_ok(
        "scene.create",
        json!({
            "id": "chair",
            "kind": "mesh",
            "mesh": "box",
            "translation": [2.0, -1.0, 0.5],
            "rotation_euler_degrees": [0.0, 0.0, 90.0],
            "scale": [2.0, 0.5, 1.5]
        }),
    );
    let before = p.world_vertices("chair");
    p.run_ok(
        "object.apply_transform",
        json!({"entity": "chair", "channels": ["translation"]}),
    );
    let after = p.world_vertices("chair");
    assert_eq!(before.len(), after.len());
    for (a, b) in before.iter().zip(after.iter()) {
        assert!(
            dist(*a, *b) < 1e-9,
            "partial apply_transform drifted world vertex: before={a:?} after={b:?} err={}",
            dist(*a, *b)
        );
    }
}

#[test]
fn review_mesh_snap_edge_face_tiebreak_and_entity_target() {
    let p = TempProject::new("snap_more");
    // Target triangle in XY plane with edges from (0,0,0) to (2,0,0) and (0,2,0).
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "tgt",
            "positions": [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    // Equidistant vertex tie-break: v0 at (-1,0,0) and v1 at (1,0,0); source at (0,0,0) picks v0.
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "tie_tgt",
            "positions": [[-1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 5.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "src_tie",
            "positions": [[0.0, 0.0, 0.0], [0.5, 0.2, 0.0], [0.3, 0.3, 0.8]],
            "faces": [[0, 1, 2]]
        }),
    );
    p.run_ok(
        "mesh.snap",
        json!({
            "mesh": "src_tie",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "target": "tie_tgt",
            "to": "vertex"
        }),
    );
    assert!(dist(p.vertex_positions("src_tie")[0].1, [-1.0, 0.0, 0.0]) < 1e-12);

    // Edge snap: (0.5, -0.2, 0.0) -> (0.5, 0.0, 0.0) on tgt edge.
    p.run_ok(
        "mesh.snap",
        json!({
            "mesh": "src_tie",
            "select": {"domain": "vertex", "where": {"ids": ["v1"]}},
            "target": "tgt",
            "to": "edge"
        }),
    );
    assert!(dist(p.vertex_positions("src_tie")[1].1, [0.5, 0.0, 0.0]) < 1e-12);

    // Face snap: (0.3, 0.3, 0.8) -> (0.3, 0.3, 0.0) on tgt face.
    p.run_ok(
        "mesh.snap",
        json!({
            "mesh": "src_tie",
            "select": {"domain": "vertex", "where": {"ids": ["v2"]}},
            "target": "tgt",
            "to": "face"
        }),
    );
    assert!(dist(p.vertex_positions("src_tie")[2].1, [0.3, 0.3, 0.0]) < 1e-12);

    // Entity-transformed target snap: translate tgt_ent by (0,0,5).
    p.run_ok(
        "scene.create",
        json!({
            "id": "tgt_ent",
            "kind": "mesh",
            "mesh": "tgt",
            "translation": [0.0, 0.0, 5.0]
        }),
    );
    p.run_ok(
        "mesh.create",
        json!({
            "mesh": "src_ent_mesh",
            "positions": [[0.3, 0.3, 4.7], [1.0, 0.0, 4.7], [0.0, 1.0, 4.7]],
            "faces": [[0, 1, 2]]
        }),
    );
    p.run_ok(
        "mesh.snap",
        json!({
            "mesh": "src_ent_mesh",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "target": "tgt_ent",
            "to": "face"
        }),
    );
    assert!(
        dist(p.vertex_positions("src_ent_mesh")[0].1, [0.3, 0.3, 5.0]) < 1e-12,
        "entity target snap ignored target translation: {:?}",
        p.vertex_positions("src_ent_mesh")[0].1
    );

    // Out-of-range produces mesh.snap_out_of_range summary warning.
    let res = p.run_ok(
        "mesh.snap",
        json!({
            "mesh": "src_ent_mesh",
            "select": {"domain": "vertex", "where": {"ids": ["v1", "v2"]}},
            "target": "tgt",
            "to": "vertex",
            "max_distance": 0.1
        }),
    );
    let warnings = res["warnings"].as_array().unwrap();
    assert_eq!(
        warnings.len(),
        1,
        "expected 1 summary warning, got {warnings:?}"
    );
    assert_eq!(warnings[0]["code"], "mesh.snap_out_of_range");
}

#[test]
fn review_validation_rejects_silent_ignore_combinations() {
    let p = TempProject::new("validate_combos");
    p.run_ok(
        "mesh.primitive_cube",
        json!({"mesh": "box", "size": [1, 1, 1]}),
    );
    p.run_ok(
        "scene.create",
        json!({"id": "c", "kind": "mesh", "mesh": "box"}),
    );

    let err1 = p.run_err(
        "scene.set_transform",
        json!({"id": "c", "translation": [1, 0, 0], "pivot_point": [0, 0, 0]}),
    );
    assert_eq!(err1["error"]["code"], "input.invalid");

    let err2 = p.run_err(
        "mesh.transform",
        json!({
            "mesh": "box",
            "select": {"domain": "face", "where": {"all": []}},
            "scale": [0.5, 0.5, 0.5],
            "pivot": "individual",
            "proportional": {"radius": 1.0, "falloff": "linear"}
        }),
    );
    assert_eq!(err2["error"]["code"], "input.invalid");
}
