//! Integration tests for conditional selection and named selections (issue #135).
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-selection-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn init_project(&self, name: &str) -> String {
        let path = self.0.join(name);
        let out = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(["project", "init", "--project", path.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        path.to_str().unwrap().to_owned()
    }

    fn run(&self, op: &str, project: &str, input: &Value) -> (i32, Value) {
        let out: Output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args([
                "ops",
                "run",
                op,
                "--project",
                project,
                "--input",
                &input.to_string(),
            ])
            .output()
            .unwrap();
        let code = out.status.code().unwrap_or(-1);
        let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout was not JSON ({e}):\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, value)
    }

    fn ok(&self, op: &str, project: &str, input: &Value) -> Value {
        let (code, value) = self.run(op, project, input);
        assert_eq!(code, 0, "{op} failed: {value}");
        assert_eq!(value["ok"], true, "{op} ok=false: {value}");
        value
    }

    fn err(&self, op: &str, project: &str, input: &Value, expected_code: &str) -> Value {
        let (code, value) = self.run(op, project, input);
        assert_eq!(code, 1, "{op} expected exit 1: {value}");
        assert_eq!(value["ok"], false, "{op} expected ok=false: {value}");
        assert_eq!(value["error"]["code"], expected_code, "{op}: {value}");
        value
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn unit_cube_input(mesh: &str) -> Value {
    json!({
        "mesh": mesh,
        "positions": [
            [0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0],
            [0, 0, 1], [1, 0, 1], [1, 1, 1], [0, 1, 1]
        ],
        "faces": [
            [0, 3, 2, 1], // -Z
            [4, 5, 6, 7], // +Z
            [0, 1, 5, 4], // -Y
            [2, 3, 7, 6], // +Y
            [0, 4, 7, 3], // -X
            [1, 2, 6, 5]  // +X
        ]
    })
}

fn single_quad_input(mesh: &str) -> Value {
    json!({
        "mesh": mesh,
        "positions": [[0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0]],
        "faces": [[0, 1, 2, 3]]
    })
}

fn cylinder_input(mesh: &str, segments: u32) -> Value {
    let mut positions = Vec::with_capacity((segments * 2) as usize);
    for i in 0..segments {
        let a = 2.0 * std::f64::consts::PI * f64::from(i) / f64::from(segments);
        positions.push([a.cos(), a.sin(), 0.0]);
    }
    for i in 0..segments {
        let a = 2.0 * std::f64::consts::PI * f64::from(i) / f64::from(segments);
        positions.push([a.cos(), a.sin(), 1.0]);
    }
    let mut faces: Vec<Vec<u32>> = Vec::with_capacity((segments + 2) as usize);
    for i in 0..segments {
        let next = (i + 1) % segments;
        faces.push(vec![i, next, segments + next, segments + i]);
    }
    // Bottom cap (clockwise seen from +Z -> normal -Z)
    faces.push((0..segments).rev().collect());
    // Top cap (CCW seen from +Z -> normal +Z)
    faces.push((segments..2 * segments).collect());
    json!({
        "mesh": mesh,
        "positions": positions,
        "faces": faces
    })
}

fn uv_sphere_input(mesh: &str, segs: u32, rings: u32) -> Value {
    let mut positions = Vec::new();
    positions.push([0.0, 0.0, 1.0]); // north pole = 0
    for r in 1..rings {
        let phi = std::f64::consts::PI * f64::from(r) / f64::from(rings);
        let z = phi.cos();
        let rho = phi.sin();
        for s in 0..segs {
            let theta = 2.0 * std::f64::consts::PI * f64::from(s) / f64::from(segs);
            positions.push([rho * theta.cos(), rho * theta.sin(), z]);
        }
    }
    let south_pole = positions.len() as u32;
    positions.push([0.0, 0.0, -1.0]);

    let ring_v = |r: u32, s: u32| 1 + (r - 1) * segs + (s % segs);
    let mut faces: Vec<Vec<u32>> = Vec::new();
    // North cap triangles
    for s in 0..segs {
        faces.push(vec![0, ring_v(1, s), ring_v(1, s + 1)]);
    }
    // Mid quad bands
    for r in 1..rings - 1 {
        for s in 0..segs {
            faces.push(vec![
                ring_v(r, s),
                ring_v(r + 1, s),
                ring_v(r + 1, s + 1),
                ring_v(r, s + 1),
            ]);
        }
    }
    // South cap triangles
    for s in 0..segs {
        faces.push(vec![
            south_pole,
            ring_v(rings - 1, s + 1),
            ring_v(rings - 1, s),
        ]);
    }
    json!({
        "mesh": mesh,
        "positions": positions,
        "faces": faces
    })
}

fn grid_input(mesh: &str, nx: u32, ny: u32) -> Value {
    let mut positions = Vec::new();
    for y in 0..=ny {
        for x in 0..=nx {
            positions.push([f64::from(x), f64::from(y), 0.0]);
        }
    }
    let stride = nx + 1;
    let mut faces = Vec::new();
    for y in 0..ny {
        for x in 0..nx {
            let v0 = y * stride + x;
            faces.push(vec![v0, v0 + 1, v0 + stride + 1, v0 + stride]);
        }
    }
    json!({
        "mesh": mesh,
        "positions": positions,
        "faces": faces
    })
}

fn ids_of(resp: &Value) -> Vec<String> {
    resp["result"]["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

// AC #1: unit cube +Z normal within 1 degree -> exactly 1 face
#[test]
fn ac1_unit_cube_normal_plus_z_returns_one_face() {
    let ws = Workspace::new();
    let p = ws.init_project("ac1.formora");
    ws.ok("mesh.create", &p, &unit_cube_input("cube"));
    let res = ws.ok(
        "mesh.select",
        &p,
        &json!({
            "mesh": "cube",
            "domain": "face",
            "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1}}
        }),
    );
    assert_eq!(res["result"]["count"], 1);
    assert_eq!(ids_of(&res), vec!["f1"]);
}

// AC #2: 32-segment cylinder: sides=4 -> 32 faces, sides=32 -> 2 faces
#[test]
fn ac2_cylinder_sides_selection() {
    let ws = Workspace::new();
    let p = ws.init_project("ac2.formora");
    ws.ok("mesh.create", &p, &cylinder_input("cyl", 32));
    let quads = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "cyl", "domain": "face", "where": {"sides": 4}}),
    );
    assert_eq!(quads["result"]["count"], 32);
    let caps = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "cyl", "domain": "face", "where": {"sides": 32}}),
    );
    assert_eq!(caps["result"]["count"], 2);
}

// AC #3: 16x8 UV sphere mid-latitude ring edge_loop -> exact 16 edges
#[test]
fn ac3_uv_sphere_mid_latitude_edge_loop() {
    let ws = Workspace::new();
    let p = ws.init_project("ac3.formora");
    ws.ok("mesh.create", &p, &uv_sphere_input("sphere", 16, 8));

    // Find a mid-latitude ring edge: ring r=4 has z = cos(pi * 4 / 8) = 0.0
    let query = ws.ok(
        "mesh.query",
        &p,
        &json!({"mesh": "sphere", "domain": "edge", "limit": 1000}),
    );
    let eq_edges = ws.ok(
        "mesh.select",
        &p,
        &json!({
            "mesh": "sphere",
            "domain": "edge",
            "where": {"box": {"min": [-2, -2, -1e-6], "max": [2, 2, 1e-6]}}
        }),
    );
    let seed = ids_of(&eq_edges)[0].clone();
    let loop_res = ws.ok(
        "mesh.select",
        &p,
        &json!({
            "mesh": "sphere",
            "domain": "edge",
            "where": {"edge_loop": {"edge": seed}}
        }),
    );
    assert_eq!(
        loop_res["result"]["count"], 16,
        "query total: {}",
        query["result"]["total"]
    );
    assert_eq!(ids_of(&loop_res), ids_of(&eq_edges));
}

// AC #4: random ratio=0.5 same seed reproducible, 100 faces -> exact 50 faces
#[test]
fn ac4_random_reproducible_and_exact_count() {
    let ws = Workspace::new();
    let p = ws.init_project("ac4.formora");
    ws.ok("mesh.create", &p, &grid_input("grid", 10, 10));
    let req = json!({
        "mesh": "grid",
        "domain": "face",
        "where": {"random": {"ratio": 0.5, "seed": 12345}}
    });
    let r1 = ws.ok("mesh.select", &p, &req);
    let r2 = ws.ok("mesh.select", &p, &req);
    assert_eq!(r1["result"]["count"], 50);
    assert_eq!(ids_of(&r1), ids_of(&r2));

    let r3 = ws.ok(
        "mesh.select",
        &p,
        &json!({
            "mesh": "grid",
            "domain": "face",
            "where": {"random": {"ratio": 0.5, "seed": 99999}}
        }),
    );
    assert_eq!(r3["result"]["count"], 50);
    assert_ne!(ids_of(&r1), ids_of(&r3));
}

// AC #5: A union not A == total, A intersection not A == 0
#[test]
fn ac5_complement_partition_and_disjoint_intersection() {
    let ws = Workspace::new();
    let p = ws.init_project("ac5.formora");
    ws.ok("mesh.create", &p, &grid_input("grid", 5, 4));
    let cond = json!({"halfspace": {"point": [2.5, 0, 0], "normal": [1, 0, 0]}});
    let a = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "face", "where": cond, "save_as": "a"}),
    );
    let not_a = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "face", "where": {"not": cond}, "save_as": "not_a"}),
    );
    assert!(a["result"]["count"].as_u64().unwrap() > 0);
    assert!(not_a["result"]["count"].as_u64().unwrap() > 0);

    let union = ws.ok(
        "mesh.selection_combine",
        &p,
        &json!({"mesh": "grid", "a": "a", "b": "not_a", "mode": "union"}),
    );
    assert_eq!(union["result"]["count"], 20);

    let inter = ws.ok(
        "mesh.selection_combine",
        &p,
        &json!({"mesh": "grid", "a": "a", "b": "not_a", "mode": "intersection"}),
    );
    assert_eq!(inter["result"]["count"], 0);
    assert!(
        inter["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "mesh.selection_empty")
    );
}

// AC #6: unit cube boundary edges == 0; single plane quad boundary edges == 4
#[test]
fn ac6_boundary_edges_cube_and_quad() {
    let ws = Workspace::new();
    let p = ws.init_project("ac6.formora");
    ws.ok("mesh.create", &p, &unit_cube_input("cube"));
    ws.ok("mesh.create", &p, &single_quad_input("quad"));

    let cube_b = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "cube", "domain": "edge", "where": {"boundary": true}}),
    );
    assert_eq!(cube_b["result"]["count"], 0);
    assert!(
        cube_b["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "mesh.selection_empty")
    );

    let quad_b = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "quad", "domain": "edge", "where": {"boundary": true}}),
    );
    assert_eq!(quad_b["result"]["count"], 4);
}

// AC #7: unknown named selection -> mesh.selection_not_found, exit code 1
#[test]
fn ac7_unknown_named_selection_returns_error_exit_1() {
    let ws = Workspace::new();
    let p = ws.init_project("ac7.formora");
    ws.ok("mesh.create", &p, &unit_cube_input("cube"));
    ws.err(
        "mesh.selection_combine",
        &p,
        &json!({"mesh": "cube", "a": "does_not_exist", "mode": "invert"}),
        "mesh.selection_not_found",
    );
    ws.err(
        "mesh.selection_grow",
        &p,
        &json!({"mesh": "cube", "selection": "does_not_exist"}),
        "mesh.selection_not_found",
    );
}

#[test]
fn topology_edit_prunes_deleted_ids_and_rename_delete_follow_mesh() {
    let ws = Workspace::new();
    let p = ws.init_project("prune.formora");
    ws.ok("mesh.create", &p, &unit_cube_input("cube"));
    ws.ok(
        "mesh.select",
        &p,
        &json!({
            "mesh": "cube",
            "domain": "face",
            "where": {"ids": ["f0", "f1", "f5"]},
            "save_as": "picked"
        }),
    );
    // Rename mesh -> selection moves with it.
    ws.ok(
        "scene.rename",
        &p,
        &json!({"of": "meshes", "id": "cube", "new_id": "box_renamed"}),
    );
    // Replace topology with a single quad (only f0 survives).
    ws.ok("mesh.create", &p, &single_quad_input("box_renamed"));
    let kept = ws.ok(
        "mesh.selection_combine",
        &p,
        &json!({"mesh": "box_renamed", "a": "picked", "mode": "invert"}),
    );
    // Single face f0 is in "picked", so invert leaves 0 faces.
    assert_eq!(kept["result"]["count"], 0);
    // Check persisted project.json only contains f0.
    let doc: Value =
        serde_json::from_slice(&fs::read(format!("{p}/project.json")).unwrap()).unwrap();
    assert_eq!(
        doc["mesh_selections"]["box_renamed"]["picked"]["ids"],
        json!(["f0"])
    );
    // Deleting the mesh removes its selections entry cleanly.
    ws.ok("mesh.delete_asset", &p, &json!({"mesh": "box_renamed"}));
    let doc_after: Value =
        serde_json::from_slice(&fs::read(format!("{p}/project.json")).unwrap()).unwrap();
    assert!(doc_after.get("mesh_selections").is_none());
}

#[test]
fn nesting_depth_limit_and_invalid_selectors() {
    let ws = Workspace::new();
    let p = ws.init_project("depth.formora");
    ws.ok("mesh.create", &p, &unit_cube_input("cube"));

    // Build depth 8 (allowed) and depth 9 (rejected).
    let mut d8 = json!({"boundary": false});
    for _ in 0..7 {
        d8 = json!({"not": d8});
    }
    let ok = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "cube", "domain": "face", "where": d8}),
    );
    assert_eq!(ok["ok"], true);

    let d9 = json!({"not": d8});
    ws.err(
        "mesh.select",
        &p,
        &json!({"mesh": "cube", "domain": "face", "where": d9}),
        "mesh.invalid_selector",
    );

    // Wrong domain & malformed objects
    for bad in [
        json!({}),
        json!({"sides": 4, "boundary": false}),
        json!({"no_such": 1}),
        json!({"area": {"min": 0}}), // wrong domain on edge below
    ] {
        let domain = if bad.get("area").is_some() {
            "edge"
        } else {
            "face"
        };
        ws.err(
            "mesh.select",
            &p,
            &json!({"mesh": "cube", "domain": domain, "where": bad}),
            "mesh.invalid_selector",
        );
    }

    // Domain mismatch in selection_combine
    ws.err(
        "mesh.selection_combine",
        &p,
        &json!({
            "mesh": "cube",
            "a": {"domain": "vertex", "where": {"index": {"min": 0, "max": 1}}},
            "b": {"domain": "face", "where": {"index": {"min": 0, "max": 1}}},
            "mode": "union"
        }),
        "mesh.invalid_selector",
    );
}

#[test]
fn remaining_predicates_and_grow_shrink_linked() {
    let ws = Workspace::new();
    let p = ws.init_project("preds.formora");
    ws.ok("mesh.create", &p, &grid_input("grid", 3, 3));
    ws.ok(
        "mesh.attribute_set",
        &p,
        &json!({
            "mesh": "grid",
            "name": "tag",
            "domain": "face",
            "type": "i64",
            "values": {"f0": 10, "f4": 20}
        }),
    );

    // index, sphere, area, length, valence, attribute, shortest_path, edge_ring, linked, sharp, material
    let idx = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "face", "where": {"index": {"min": 2, "max": 4}}}),
    );
    assert_eq!(ids_of(&idx), vec!["f2", "f3", "f4"]);

    let sph = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "vertex", "where": {"sphere": {"center": [0, 0, 0], "radius": 1.0}}}),
    );
    assert_eq!(sph["result"]["count"], 3); // (0,0), (1,0), (0,1)

    let attr = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "face", "where": {"attribute": {"name": "tag", "op": "ge", "value": 10}}}),
    );
    assert_eq!(ids_of(&attr), vec!["f0", "f4"]);

    let mat = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "face", "where": {"material": null}}),
    );
    assert_eq!(mat["result"]["count"], 9);

    let area = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "face", "where": {"area": {"min": 0.9, "max": 1.1}}}),
    );
    assert_eq!(area["result"]["count"], 9);

    let len = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "edge", "where": {"length": {"min": 0.9, "max": 1.1}}}),
    );
    assert_eq!(len["result"]["count"], 24);

    let val = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "vertex", "where": {"valence": {"count": 4}}}),
    );
    assert_eq!(val["result"]["count"], 4); // 4 interior vertices of 3x3 grid

    // grow center face f4 -> plus shape of 5 faces; shrink back -> [f4]
    let grown = ws.ok(
        "mesh.selection_grow",
        &p,
        &json!({
            "mesh": "grid",
            "selection": {"domain": "face", "where": {"ids": ["f4"]}},
            "mode": "grow",
            "steps": 1,
            "save_as": "plus"
        }),
    );
    assert_eq!(grown["result"]["count"], 5);

    let shrunk = ws.ok(
        "mesh.selection_grow",
        &p,
        &json!({"mesh": "grid", "selection": "plus", "mode": "shrink", "steps": 1}),
    );
    assert_eq!(ids_of(&shrunk), vec!["f4"]);

    // linked from f4 -> all 9 faces
    let linked = ws.ok(
        "mesh.selection_grow",
        &p,
        &json!({"mesh": "grid", "selection": "plus", "mode": "linked"}),
    );
    assert_eq!(linked["result"]["count"], 9);

    // shortest_path from v0 to v3 along bottom row -> 4 vertices (v0, v1, v2, v3)
    let path = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "vertex", "where": {"shortest_path": {"from": "v0", "to": "v3"}}}),
    );
    assert_eq!(ids_of(&path), vec!["v0", "v1", "v2", "v3"]);

    // edge_ring on horizontal edge e0 (bottom of f0) -> 4 horizontal edges in column 0
    let ring = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "grid", "domain": "edge", "where": {"edge_ring": {"edge": "e0"}}}),
    );
    assert_eq!(ring["result"]["count"], 4);

    // sharp on unit cube -> all 12 edges are 90 degrees
    ws.ok("mesh.create", &p, &unit_cube_input("cube"));
    let sharp = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "cube", "domain": "edge", "where": {"sharp": {"angle_degrees": 80}}}),
    );
    assert_eq!(sharp["result"]["count"], 12);
    let sharp_ids: BTreeSet<String> = ids_of(&sharp).into_iter().collect();
    assert_eq!(sharp_ids.len(), 12);

    // non_manifold on cube -> 0
    let nm = ws.ok(
        "mesh.select",
        &p,
        &json!({"mesh": "cube", "domain": "edge", "where": {"non_manifold": true}}),
    );
    assert_eq!(nm["result"]["count"], 0);

    // selection_combine: difference, invert with b error, union without b error
    let diff = ws.ok(
        "mesh.selection_combine",
        &p,
        &json!({
            "mesh": "grid",
            "a": {"domain": "face", "where": {"ids": ["f0", "f1", "f2"]}},
            "b": {"domain": "face", "where": {"ids": ["f1"]}},
            "mode": "difference"
        }),
    );
    assert_eq!(ids_of(&diff), vec!["f0", "f2"]);

    ws.err(
        "mesh.selection_combine",
        &p,
        &json!({"mesh": "grid", "a": "plus", "b": "plus", "mode": "invert"}),
        "mesh.invalid_selector",
    );
    ws.err(
        "mesh.selection_combine",
        &p,
        &json!({"mesh": "grid", "a": "plus", "mode": "union"}),
        "mesh.invalid_selector",
    );

    // selection_grow: negative steps shrinks; out-of-range steps fails
    let neg_grow = ws.ok(
        "mesh.selection_grow",
        &p,
        &json!({"mesh": "grid", "selection": "plus", "mode": "grow", "steps": -1}),
    );
    assert_eq!(ids_of(&neg_grow), vec!["f4"]);

    ws.err(
        "mesh.selection_grow",
        &p,
        &json!({"mesh": "grid", "selection": "plus", "steps": 10001}),
        "input.invalid",
    );
}
