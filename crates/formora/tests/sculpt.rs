//! Integration tests for data-driven sculpting, dynamic topology, voxel remesh,
//! masking, and multiresolution (issue #143).
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-sculpt-test-{}-{}",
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
        use std::io::Write;
        let payload = input.to_string();
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(["ops", "run", op, "--project", project, "--input", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out: Output = child.wait_with_output().unwrap();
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

    fn cli(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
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
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn query_vertices(ws: &Workspace, project: &str, mesh: &str) -> BTreeMap<String, [f64; 3]> {
    let mut out = BTreeMap::new();
    let mut offset = 0usize;
    loop {
        let res = ws.ok(
            "mesh.query",
            project,
            &json!({"mesh": mesh, "domain": "vertex", "offset": offset, "limit": 1000}),
        );
        let total = res["result"]["total"].as_u64().unwrap() as usize;
        let elems = res["result"]["elements"].as_array().unwrap();
        for elem in elems {
            let id = elem["id"].as_str().unwrap().to_owned();
            let p = elem["position"].as_array().unwrap();
            out.insert(
                id,
                [
                    p[0].as_f64().unwrap(),
                    p[1].as_f64().unwrap(),
                    p[2].as_f64().unwrap(),
                ],
            );
        }
        offset += elems.len();
        if offset >= total || elems.is_empty() {
            break;
        }
    }
    out
}

fn query_vertex_masks(ws: &Workspace, project: &str, mesh: &str) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    let mut offset = 0usize;
    loop {
        let res = ws.ok(
            "mesh.query",
            project,
            &json!({"mesh": mesh, "domain": "vertex", "offset": offset, "limit": 1000}),
        );
        let total = res["result"]["total"].as_u64().unwrap() as usize;
        let elems = res["result"]["elements"].as_array().unwrap();
        for elem in elems {
            let id = elem["id"].as_str().unwrap().to_owned();
            let mask = elem["attributes"]["sculpt_mask"].as_f64().unwrap_or(0.0);
            out.insert(id, mask);
        }
        offset += elems.len();
        if offset >= total || elems.is_empty() {
            break;
        }
    }
    out
}

fn query_edges(ws: &Workspace, project: &str, mesh: &str) -> Vec<[String; 2]> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    loop {
        let res = ws.ok(
            "mesh.query",
            project,
            &json!({"mesh": mesh, "domain": "edge", "offset": offset, "limit": 1000}),
        );
        let total = res["result"]["total"].as_u64().unwrap() as usize;
        let elems = res["result"]["elements"].as_array().unwrap();
        for elem in elems {
            let vs = elem["vertices"].as_array().unwrap();
            out.push([
                vs[0].as_str().unwrap().to_owned(),
                vs[1].as_str().unwrap().to_owned(),
            ]);
        }
        offset += elems.len();
        if offset >= total || elems.is_empty() {
            break;
        }
    }
    out
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn len(a: [f64; 3]) -> f64 {
    dist(a, [0.0, 0.0, 0.0])
}

#[test]
fn draw_falloff_exact_and_outside_radius_bit_identical() {
    let ws = Workspace::new();
    let project = ws.init_project("falloff.formora");
    // 2x2m plane with 3 cuts -> 4x4 grid (spacing 0.5m). Vertices at x,y in {-1,-0.5,0,0.5,1}.
    ws.ok(
        "mesh.primitive_plane",
        &project,
        &json!({"mesh": "grid", "size": [2.0, 2.0], "cuts": [3, 3]}),
    );
    let before = query_vertices(&ws, &project, "grid");

    // Draw at origin with radius = 1.0, strength = 0.1.
    // Center d=0 -> z=0.1
    // (0.5, 0, 0) d=0.5=r/2 -> z=0.1 * (1 - 0.25)^2 = 0.05625
    // (1.0, 0, 0) d=1.0=r -> bit-identical
    // (1.0, 1.0, 0) d=sqrt(2)>r -> bit-identical
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "grid",
            "strokes": [{
                "brush": "draw",
                "radius": 1.0,
                "strength": 0.1,
                "points": [{"position": [0.0, 0.0, 0.0], "pressure": 1.0}]
            }]
        }),
    );

    let after = query_vertices(&ws, &project, "grid");
    assert_eq!(before.len(), after.len());
    for (id, p_before) in &before {
        let p_after = after[id];
        let d = (p_before[0] * p_before[0] + p_before[1] * p_before[1]).sqrt();
        if d >= 1.0 {
            assert_eq!(
                p_after[0].to_bits(),
                p_before[0].to_bits(),
                "vertex {id} x changed outside radius"
            );
            assert_eq!(
                p_after[1].to_bits(),
                p_before[1].to_bits(),
                "vertex {id} y changed outside radius"
            );
            assert_eq!(
                p_after[2].to_bits(),
                p_before[2].to_bits(),
                "vertex {id} z changed outside radius"
            );
        } else if d < 1e-12 {
            assert!(
                (p_after[2] - 0.1).abs() < 1e-9,
                "center z={}, expected 0.1",
                p_after[2]
            );
        } else if (d - 0.5).abs() < 1e-12 {
            assert!(
                (p_after[2] - 0.05625).abs() < 1e-9,
                "d=r/2 z={}, expected 0.05625",
                p_after[2]
            );
        }
    }
}

#[test]
fn x_symmetry_produces_exact_mirror_displacement() {
    let ws = Workspace::new();
    let project = ws.init_project("sym.formora");
    ws.ok(
        "mesh.primitive_plane",
        &project,
        &json!({"mesh": "grid", "size": [4.0, 4.0], "cuts": [15, 15]}),
    );
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "grid",
            "strokes": [{
                "brush": "draw",
                "radius": 0.9,
                "strength": 0.12,
                "symmetry": ["x"],
                "points": [{"position": [0.75, 0.25, 0.0], "pressure": 1.0}]
            }]
        }),
    );
    let verts = query_vertices(&ws, &project, "grid");
    let mut pairs = 0usize;
    for p in verts.values() {
        if p[0] > 1e-9 {
            let mirror = verts
                .values()
                .find(|q| (q[0] + p[0]).abs() < 1e-9 && (q[1] - p[1]).abs() < 1e-9)
                .expect("mirror vertex exists");
            assert!(
                (p[2] - mirror[2]).abs() < 1e-9,
                "asymmetric z at {p:?} vs {mirror:?}"
            );
            pairs += 1;
        }
    }
    assert!(pairs > 10);
}

#[test]
fn smooth_ten_iterations_reduces_noisy_sphere_radius_stddev() {
    let ws = Workspace::new();
    let project = ws.init_project("smooth.formora");
    ws.ok(
        "mesh.primitive_ico_sphere",
        &project,
        &json!({"mesh": "ball", "radius": 1.0, "level": 3}),
    );
    let base = query_vertices(&ws, &project, "ball");
    // Deterministically perturb radii with alternating high-frequency noise.
    let mut noisy_pos = Vec::new();
    let mut id_order: Vec<(&String, &[f64; 3])> = base.iter().collect();
    id_order.sort_by_key(|(id, _)| id[1..].parse::<usize>().unwrap());
    let mut idx_map = BTreeMap::new();
    for (i, (id, p)) in id_order.iter().enumerate() {
        idx_map.insert((*id).clone(), i as u32);
        // deterministic hash-like sign
        let hash = (i as u64)
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let noise = ((hash >> 50) as f64 / 16384.0) * 0.2 - 0.1; // [-0.1, 0.1]
        let r = len(**p);
        let scale = (r + noise) / r;
        noisy_pos.push([p[0] * scale, p[1] * scale, p[2] * scale]);
    }
    let faces_res = ws.ok(
        "mesh.query",
        &project,
        &json!({"mesh": "ball", "domain": "face", "offset": 0, "limit": 1000}),
    );
    let faces: Vec<Vec<u32>> = faces_res["result"]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            f["vertices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| idx_map[v.as_str().unwrap()])
                .collect()
        })
        .collect();
    ws.ok(
        "mesh.create",
        &project,
        &json!({"mesh": "noisy", "positions": noisy_pos, "faces": faces}),
    );

    let stddev = |verts: &BTreeMap<String, [f64; 3]>| {
        let radii: Vec<f64> = verts.values().map(|p| len(*p)).collect();
        let mean = radii.iter().sum::<f64>() / radii.len() as f64;
        let var = radii.iter().map(|r| (r - mean) * (r - mean)).sum::<f64>() / radii.len() as f64;
        var.sqrt()
    };

    let std_before = stddev(&query_vertices(&ws, &project, "noisy"));
    assert!(std_before > 0.03, "expected meaningful noise: {std_before}");

    let strokes: Vec<Value> = (0..10)
        .map(|_| {
            json!({
                "brush": "smooth",
                "radius": 5.0,
                "strength": 0.6,
                "points": [{"position": [0.0, 0.0, 0.0], "pressure": 1.0}]
            })
        })
        .collect();
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({"mesh": "noisy", "strokes": strokes}),
    );
    let std_after = stddev(&query_vertices(&ws, &project, "noisy"));
    assert!(
        std_after <= std_before * 0.5,
        "expected >=50% stddev drop: before={std_before}, after={std_after}"
    );
}

#[test]
fn dyntopo_detail_bounds_manifold_and_euler() {
    let ws = Workspace::new();
    let project = ws.init_project("dyntopo.formora");
    // ico-sphere radius 0.3 level 2 -> edge length ~0.16m
    ws.ok(
        "mesh.primitive_ico_sphere",
        &project,
        &json!({"mesh": "organic", "radius": 0.3, "level": 2}),
    );
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "organic",
            "strokes": [{
                "brush": "draw",
                "radius": 0.12,
                "strength": 0.015,
                "dyntopo": {"detail_size": 0.02},
                "points": [{"position": [0.0, 0.0, 0.3], "pressure": 1.0}]
            }]
        }),
    );
    let (vcode, vres) = ws.run("mesh.validate", &project, &json!({"mesh": "organic"}));
    assert_eq!(vcode, 0, "mesh.validate failed: {vres}");
    assert_eq!(
        vres["result"]["passed"], true,
        "validation findings: {vres}"
    );
    assert_eq!(vres["result"]["stats"]["euler_characteristic"], 2);
    let non_manifold = vres["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["kind"] == "non_manifold_edge")
        .count();
    assert_eq!(non_manifold, 0);

    let verts = query_vertices(&ws, &project, "organic");
    let edges = query_edges(&ws, &project, "organic");
    let mut interior_edges = 0usize;
    for [a, b] in edges {
        let pa = verts[&a];
        let pb = verts[&b];
        if dist(pa, [0.0, 0.0, 0.3]) < 0.08 && dist(pb, [0.0, 0.0, 0.3]) < 0.08 {
            let l = dist(pa, pb);
            assert!(
                (0.008..=0.030).contains(&l),
                "edge ({a},{b}) length {l} outside [0.008, 0.030]"
            );
            interior_edges += 1;
        }
    }
    assert!(
        interior_edges >= 10,
        "expected refined edges inside brush, got {interior_edges}"
    );
}

#[test]
fn multires_preserves_level2_detail_magnitude_after_level0_deformation() {
    let ws = Workspace::new();
    let project = ws.init_project("multires.formora");
    ws.ok(
        "mesh.primitive_cube",
        &project,
        &json!({"mesh": "box", "size": [2.0, 2.0, 2.0]}),
    );
    // Subdivide to level 1, then level 2
    let r1 = ws.ok(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "box"}),
    );
    assert_eq!(r1["result"]["active_level"], 1);
    assert_eq!(r1["result"]["max_level"], 1);
    let r2 = ws.ok(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "box"}),
    );
    assert_eq!(r2["result"]["active_level"], 2);
    assert_eq!(r2["result"]["max_level"], 2);

    let smooth_before = query_vertices(&ws, &project, "box");

    // Sculpt a bump on top (+Z) face at level 2
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "box",
            "strokes": [{
                "brush": "draw",
                "radius": 0.6,
                "strength": 0.15,
                "points": [{"position": [0.0, 0.0, 1.0], "pressure": 1.0}]
            }]
        }),
    );
    let sculpted_l2 = query_vertices(&ws, &project, "box");
    let mut max_disp_id = String::new();
    let mut max_disp_before = 0.0f64;
    for (id, p) in &sculpted_l2 {
        let d = dist(*p, smooth_before[id]);
        if d > max_disp_before {
            max_disp_before = d;
            max_disp_id = id.clone();
        }
    }
    assert!(
        max_disp_before > 0.05,
        "expected clear bump displacement: {max_disp_before}"
    );

    // Switch to level 0
    let s0 = ws.ok(
        "sculpt.multires_set_level",
        &project,
        &json!({"mesh": "box", "level": 0}),
    );
    assert_eq!(s0["result"]["active_level"], 0);
    let base_l0 = query_vertices(&ws, &project, "box");
    assert_eq!(base_l0.len(), 8);

    // Deform level 0 with a grab stroke (translate top slightly upward and tilted)
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "box",
            "strokes": [{
                "brush": "draw",
                "radius": 2.0,
                "strength": 0.35,
                "points": [{"position": [0.5, 0.0, 1.0], "pressure": 1.0}]
            }]
        }),
    );

    // Now test against a fresh un-sculpted copy of the deformed level-0 cube?
    // Even simpler: save deformed level 0 vertices, measure level 2 after switching back,
    // and compare detail magnitude against a reference mesh subdivided from deformed level 0.
    let deformed_l0 = query_vertices(&ws, &project, "box");
    let mut order: Vec<(&String, &[f64; 3])> = deformed_l0.iter().collect();
    order.sort_by_key(|(id, _)| id[1..].parse::<usize>().unwrap());
    let mut idx_map = BTreeMap::new();
    let mut ref_pos = Vec::new();
    for (i, (id, p)) in order.iter().enumerate() {
        idx_map.insert((*id).clone(), i as u32);
        ref_pos.push(**p);
    }
    let faces_res = ws.ok(
        "mesh.query",
        &project,
        &json!({"mesh": "box", "domain": "face", "offset": 0, "limit": 100}),
    );
    let ref_faces: Vec<Vec<u32>> = faces_res["result"]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            f["vertices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| idx_map[v.as_str().unwrap()])
                .collect()
        })
        .collect();
    ws.ok(
        "mesh.create",
        &project,
        &json!({"mesh": "ref_box", "positions": ref_pos, "faces": ref_faces}),
    );
    ws.ok(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "ref_box"}),
    );
    ws.ok(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "ref_box"}),
    );
    let smooth_after = query_vertices(&ws, &project, "ref_box");

    // Switch original box back to level 2
    let s2 = ws.ok(
        "sculpt.multires_set_level",
        &project,
        &json!({"mesh": "box", "level": 2}),
    );
    assert_eq!(s2["result"]["active_level"], 2);
    let reconstructed_l2 = query_vertices(&ws, &project, "box");

    let disp_after = dist(reconstructed_l2[&max_disp_id], smooth_after[&max_disp_id]);
    let rel_err = (disp_after - max_disp_before).abs() / max_disp_before;
    assert!(
        rel_err < 0.01,
        "detail displacement changed by {:.4}% (before={max_disp_before}, after={disp_after})",
        rel_err * 100.0
    );

    // Also verify persistence across undo/redo and multires_conflict with dyntopo
    ws.err(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "box",
            "strokes": [{
                "brush": "draw",
                "radius": 0.5,
                "strength": 0.05,
                "dyntopo": {"detail_size": 0.05},
                "points": [{"position": [0.0, 0.0, 1.0]}]
            }]
        }),
        "sculpt.multires_conflict",
    );
}

#[test]
fn identical_stroke_file_produces_identical_sha256() {
    let ws = Workspace::new();
    let p1 = ws.init_project("det1.formora");
    let p2 = ws.init_project("det2.formora");
    let stroke_path = ws.0.join("strokes.json");
    let strokes = json!({
        "strokes": [
            {
                "brush": "draw",
                "radius": 0.2,
                "strength": 0.03,
                "symmetry": ["x"],
                "points": [
                    {"position": [0.1, 0.0, 0.3], "pressure": 0.8},
                    {"position": [0.1, 0.1, 0.3], "pressure": 1.0}
                ]
            },
            {
                "brush": "inflate",
                "radius": 0.15,
                "strength": 0.01,
                "points": [{"position": [0.0, -0.1, 0.3], "pressure": 0.6}]
            }
        ]
    });
    fs::write(
        &stroke_path,
        serde_json::to_string_pretty(&strokes).unwrap(),
    )
    .unwrap();

    for p in [&p1, &p2] {
        ws.ok(
            "mesh.primitive_ico_sphere",
            p,
            &json!({"mesh": "organic", "radius": 0.3, "level": 3}),
        );
    }
    let (c1, r1) = ws.cli(&[
        "sculpt",
        "stroke",
        "--project",
        &p1,
        "--mesh",
        "organic",
        "--input",
        stroke_path.to_str().unwrap(),
    ]);
    let (c2, r2) = ws.cli(&[
        "sculpt",
        "stroke",
        "--project",
        &p2,
        "--mesh",
        "organic",
        "--input",
        stroke_path.to_str().unwrap(),
    ]);
    assert_eq!(c1, 0, "{r1}");
    assert_eq!(c2, 0, "{r2}");
    assert_eq!(r1["result"]["asset"], r2["result"]["asset"]);
}

#[test]
fn mask_blocks_movement_and_all_brushes_and_no_effect_warning() {
    let ws = Workspace::new();
    let project = ws.init_project("mask.formora");
    ws.ok(
        "mesh.primitive_plane",
        &project,
        &json!({"mesh": "grid", "size": [2.0, 2.0], "cuts": [4, 4]}),
    );
    // Mask halfspace x >= 0 to 1.0
    ws.ok(
        "sculpt.mask",
        &project,
        &json!({
            "mesh": "grid",
            "mode": "set",
            "value": 1.0,
            "select": {"domain": "vertex", "where": {"halfspace": {"point": [0.0, 0.0, 0.0], "normal": [1.0, 0.0, 0.0]}}}
        }),
    );
    let masks = query_vertex_masks(&ws, &project, "grid");
    assert!(masks.values().any(|&m| (m - 1.0).abs() < 1e-12));
    assert!(masks.values().any(|&m| m.abs() < 1e-12));

    let before = query_vertices(&ws, &project, "grid");
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "grid",
            "strokes": [{
                "brush": "draw",
                "radius": 2.0,
                "strength": 0.2,
                "points": [{"position": [0.0, 0.0, 0.0]}]
            }]
        }),
    );
    let after = query_vertices(&ws, &project, "grid");
    for (id, p_before) in &before {
        let p_after = after[id];
        if masks[id] >= 1.0 {
            assert_eq!(
                p_after[2].to_bits(),
                p_before[2].to_bits(),
                "masked vertex moved"
            );
        } else {
            assert!(p_after[2] > 0.0, "unmasked vertex should move");
        }
    }

    // Invert and clear masks
    ws.ok(
        "sculpt.mask",
        &project,
        &json!({"mesh": "grid", "mode": "invert"}),
    );
    let inverted = query_vertex_masks(&ws, &project, "grid");
    for (id, m) in &masks {
        assert!((inverted[id] - (1.0 - m)).abs() < 1e-12);
    }
    ws.ok(
        "sculpt.mask",
        &project,
        &json!({"mesh": "grid", "mode": "clear"}),
    );
    let cleared = query_vertex_masks(&ws, &project, "grid");
    assert!(cleared.values().all(|&m| m.abs() < 1e-12));

    // Missing surface produces ok=true with sculpt.no_effect warning
    let miss = ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "grid",
            "strokes": [{
                "brush": "draw",
                "radius": 0.2,
                "strength": 0.1,
                "points": [{"position": [10.0, 10.0, 10.0]}]
            }]
        }),
    );
    let warnings = miss["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "sculpt.no_effect"),
        "expected sculpt.no_effect warning, got {miss}"
    );

    // Exercise remaining brushes (clay, inflate, grab, flatten, pinch, crease)
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "grid",
            "strokes": [
                {"brush": "clay", "radius": 0.6, "strength": 0.05, "points": [{"position": [0.0, 0.0, 0.0]}]},
                {"brush": "inflate", "radius": 0.6, "strength": 0.02, "points": [{"position": [0.0, 0.0, 0.0]}]},
                {"brush": "grab", "radius": 0.6, "strength": 1.0, "points": [{"position": [0.0, 0.0, 0.0]}, {"position": [0.05, 0.0, 0.05]}]},
                {"brush": "flatten", "radius": 0.6, "strength": 0.5, "points": [{"position": [0.0, 0.0, 0.0]}]},
                {"brush": "pinch", "radius": 0.6, "strength": 0.2, "points": [{"position": [0.0, 0.0, 0.0]}]},
                {"brush": "crease", "radius": 0.6, "strength": 0.05, "points": [{"position": [0.0, 0.0, 0.0]}]}
            ]
        }),
    );
}

#[test]
fn voxel_remesh_produces_watertight_manifold_mesh() {
    let ws = Workspace::new();
    let project = ws.init_project("remesh.formora");
    ws.ok(
        "mesh.primitive_cube",
        &project,
        &json!({"mesh": "solid", "size": [1.0, 1.0, 1.0]}),
    );
    let res = ws.ok(
        "sculpt.remesh",
        &project,
        &json!({"mesh": "solid", "voxel_size": 0.2}),
    );
    assert!(res["result"]["faces"].as_u64().unwrap() > 12);
    let (vcode, vres) = ws.run("mesh.validate", &project, &json!({"mesh": "solid"}));
    assert_eq!(vcode, 0, "remesh validation failed: {vres}");
    assert_eq!(vres["result"]["passed"], true, "{vres}");
    assert_eq!(vres["result"]["stats"]["euler_characteristic"], 2);
}

#[test]
fn limits_and_error_codes_fail_clearly() {
    let ws = Workspace::new();
    let project = ws.init_project("limits.formora");
    ws.ok(
        "mesh.primitive_cube",
        &project,
        &json!({"mesh": "box", "size": [1.0, 1.0, 1.0]}),
    );

    // > 10,000 points rejected
    let too_many: Vec<Value> = (0..10_001)
        .map(|i| json!({"position": [0.0, 0.0, i as f64 * 0.0001]}))
        .collect();
    ws.err(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "box",
            "strokes": [{"brush": "draw", "radius": 0.5, "strength": 0.01, "points": too_many}]
        }),
        "sculpt.limit_exceeded",
    );

    // Bad radius / voxel_size / mask value
    ws.err(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "box",
            "strokes": [{"brush": "draw", "radius": 0.0, "strength": 0.1, "points": [{"position": [0, 0, 0]}]}]
        }),
        "sculpt.invalid_value",
    );
    ws.err(
        "sculpt.remesh",
        &project,
        &json!({"mesh": "box", "voxel_size": 0.0}),
        "sculpt.invalid_value",
    );
    ws.err(
        "sculpt.remesh",
        &project,
        &json!({"mesh": "box", "voxel_size": 0.001}),
        "sculpt.limit_exceeded",
    );
    ws.err(
        "sculpt.mask",
        &project,
        &json!({"mesh": "box", "value": 1.5}),
        "sculpt.invalid_value",
    );

    // Multires max 6 levels
    for level in 1..=6 {
        let r = ws.ok(
            "sculpt.multires_subdivide",
            &project,
            &json!({"mesh": "box"}),
        );
        assert_eq!(r["result"]["max_level"], level);
    }
    ws.err(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "box"}),
        "sculpt.limit_exceeded",
    );
    ws.err(
        "sculpt.multires_set_level",
        &project,
        &json!({"mesh": "box", "level": 7}),
        "sculpt.invalid_value",
    );
}

#[test]
fn accept_style_ico_sphere_sculpt_keeps_euler_two() {
    let ws = Workspace::new();
    let project = ws.init_project("accept.formora");
    ws.ok(
        "mesh.primitive_ico_sphere",
        &project,
        &json!({"mesh": "organic", "radius": 0.3, "level": 5}),
    );
    let before = query_vertices(&ws, &project, "organic");
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "organic",
            "strokes": [{
                "brush": "draw",
                "radius": 0.15,
                "strength": 0.04,
                "points": [{"position": [0.0, 0.0, 0.3], "pressure": 1.0}]
            }]
        }),
    );
    let after = query_vertices(&ws, &project, "organic");
    let moved = before
        .iter()
        .filter(|(id, p)| dist(**p, after[*id]) > 0.005)
        .count();
    assert!(
        moved >= 100,
        "expected >=100 vertices moved > 0.005m, got {moved}"
    );
    let (vcode, vres) = ws.run("mesh.validate", &project, &json!({"mesh": "organic"}));
    assert_eq!(vcode, 0, "{vres}");
    assert_eq!(vres["result"]["stats"]["euler_characteristic"], 2);
}

#[test]
fn multires_survives_rename_and_delete_cleans_up() {
    let ws = Workspace::new();
    let project = ws.init_project("lifecycle.formora");
    ws.ok(
        "mesh.primitive_cube",
        &project,
        &json!({"mesh": "orig", "size": [1.0, 1.0, 1.0]}),
    );
    ws.ok(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "orig"}),
    );
    ws.ok(
        "scene.rename",
        &project,
        &json!({"of": "meshes", "id": "orig", "new_id": "renamed"}),
    );
    let res = ws.ok(
        "sculpt.multires_set_level",
        &project,
        &json!({"mesh": "renamed", "level": 0}),
    );
    assert_eq!(res["result"]["active_level"], 0);
    let moved_ids: BTreeSet<String> = query_vertices(&ws, &project, "renamed")
        .into_keys()
        .collect();
    assert_eq!(moved_ids.len(), 8);
    // Switching back to 1 still works after rename
    let back = ws.ok(
        "sculpt.multires_set_level",
        &project,
        &json!({"mesh": "renamed", "level": 1}),
    );
    assert_eq!(back["result"]["active_level"], 1);
    assert_eq!(query_vertices(&ws, &project, "renamed").len(), 26);

    // Delete referencing entity and mesh asset removes multires cleanly
    ws.ok("scene.delete", &project, &json!({"id": "orig"}));
    ws.ok("mesh.delete_asset", &project, &json!({"mesh": "renamed"}));
    // Creating a new mesh with the same id has no leftover multires conflict
    ws.ok(
        "mesh.primitive_cube",
        &project,
        &json!({"mesh": "renamed", "size": [1.0, 1.0, 1.0]}),
    );
    ws.ok(
        "sculpt.remesh",
        &project,
        &json!({"mesh": "renamed", "voxel_size": 0.25}),
    );
}

#[test]
fn mask_stroke_spacing_dyntopo_quad_and_multires_undo_redo() {
    let ws = Workspace::new();
    let project = ws.init_project("extra.formora");
    ws.ok(
        "mesh.primitive_plane",
        &project,
        &json!({"mesh": "grid", "size": [2.0, 2.0], "cuts": [4, 4]}),
    );
    // Paint mask by stroke with X symmetry
    let mr = ws.ok(
        "sculpt.mask",
        &project,
        &json!({
            "mesh": "grid",
            "mode": "set",
            "value": 1.0,
            "stroke": {
                "radius": 0.55,
                "strength": 1.0,
                "symmetry": ["x"],
                "points": [{"position": [0.5, 0.0, 0.0], "pressure": 1.0}]
            }
        }),
    );
    assert!(mr["result"]["vertices_affected"].as_u64().unwrap() >= 2);
    let masks = query_vertex_masks(&ws, &project, "grid");
    let masked_count = masks.values().filter(|&&m| m > 0.5).count();
    assert!(
        masked_count >= 2,
        "expected symmetric masked vertices, got {masked_count}"
    );

    // Resampled draw stroke using spacing
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "grid",
            "strokes": [{
                "brush": "draw",
                "radius": 0.5,
                "strength": 0.05,
                "spacing": 0.5,
                "points": [
                    {"position": [-0.5, -0.5, 0.0], "pressure": 1.0},
                    {"position": [0.5, -0.5, 0.0], "pressure": 0.5}
                ]
            }]
        }),
    );

    // Dyntopo on a quad cube remains valid manifold with Euler = 2
    ws.ok(
        "mesh.primitive_cube",
        &project,
        &json!({"mesh": "qbox", "size": [0.6, 0.6, 0.6]}),
    );
    ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "qbox",
            "strokes": [{
                "brush": "inflate",
                "radius": 0.4,
                "strength": 0.02,
                "dyntopo": {"detail_size": 0.15},
                "points": [{"position": [0.0, 0.0, 0.3]}]
            }]
        }),
    );
    let (vcode, vres) = ws.run("mesh.validate", &project, &json!({"mesh": "qbox"}));
    assert_eq!(vcode, 0, "{vres}");
    assert_eq!(vres["result"]["passed"], true, "{vres}");
    assert_eq!(vres["result"]["stats"]["euler_characteristic"], 2);

    // Multires rejects remesh, survives undo/redo
    ws.ok(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "qbox"}),
    );
    ws.err(
        "sculpt.remesh",
        &project,
        &json!({"mesh": "qbox", "voxel_size": 0.1}),
        "sculpt.multires_conflict",
    );
    let l1_verts = query_vertices(&ws, &project, "qbox").len();
    ws.ok(
        "sculpt.multires_set_level",
        &project,
        &json!({"mesh": "qbox", "level": 0}),
    );
    let l0_verts = query_vertices(&ws, &project, "qbox").len();
    assert!(l0_verts < l1_verts);
    // Undo restores active level 1
    ws.ok("history.undo", &project, &json!({}));
    assert_eq!(query_vertices(&ws, &project, "qbox").len(), l1_verts);
    // Redo returns to active level 0
    ws.ok("history.redo", &project, &json!({}));
    assert_eq!(query_vertices(&ws, &project, "qbox").len(), l0_verts);
}

#[test]
fn review_multires_subdivide_rejects_empty_and_wire_mesh() {
    let ws = Workspace::new();
    let project = ws.init_project("review_empty.formora");
    // Empty mesh (0 vertices, 0 faces)
    ws.ok(
        "mesh.create",
        &project,
        &json!({"mesh": "empty", "positions": [], "faces": []}),
    );
    ws.err(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "empty"}),
        "sculpt.invalid_value",
    );
    // Wire/circle mesh with fill=none (has vertices/edges, 0 faces)
    ws.ok(
        "mesh.primitive_circle",
        &project,
        &json!({"mesh": "wire", "radius": 1.0, "segments": 8, "fill": "none"}),
    );
    ws.err(
        "sculpt.multires_subdivide",
        &project,
        &json!({"mesh": "wire"}),
        "sculpt.invalid_value",
    );
}

#[test]
fn review_dyntopo_quad_midpoint_inside_and_moved_count() {
    let ws = Workspace::new();
    let project = ws.init_project("review_dyntopo.formora");
    // Single 1x1m quad centered at origin: corners at (±0.5, ±0.5, 0) (dist 0.707 > radius 0.55),
    // edge midpoints at (±0.5, 0, 0) and (0, ±0.5, 0) (dist 0.5 < radius 0.55)!
    ws.ok(
        "mesh.create",
        &project,
        &json!({
            "mesh": "quad",
            "positions": [
                [-0.5, -0.5, 0.0],
                [0.5, -0.5, 0.0],
                [0.5, 0.5, 0.0],
                [-0.5, 0.5, 0.0]
            ],
            "faces": [[0, 1, 2, 3]]
        }),
    );
    let res = ws.ok(
        "sculpt.stroke",
        &project,
        &json!({
            "mesh": "quad",
            "strokes": [{
                "brush": "draw",
                "radius": 0.55,
                "strength": 0.1,
                "dyntopo": {"detail_size": 0.3},
                "points": [{"position": [0.0, 0.0, 0.0]}]
            }]
        }),
    );
    assert!(
        res["result"]["vertices_moved"].as_u64().unwrap() >= 2,
        "expected accurate moved vertex count >= 2 with dyntopo, got {res}"
    );
    let faces_res = ws.ok(
        "mesh.query",
        &project,
        &json!({"mesh": "quad", "domain": "face", "offset": 0, "limit": 200}),
    );
    for f in faces_res["result"]["elements"].as_array().unwrap() {
        assert_eq!(
            f["vertices"].as_array().unwrap().len(),
            3,
            "expected all faces touching brush midpoint to be triangles: {f}"
        );
    }
}

#[test]
fn review_mask_stroke_counts_distinct_vertices_once() {
    let ws = Workspace::new();
    let project = ws.init_project("review_mask_count.formora");
    ws.ok(
        "mesh.primitive_plane",
        &project,
        &json!({"mesh": "grid", "size": [1.0, 1.0], "cuts": [1, 1]}),
    );
    // 3x3 = 9 vertices total; apply 5 overlapping stroke points covering all 9 vertices.
    let res = ws.ok(
        "sculpt.mask",
        &project,
        &json!({
            "mesh": "grid",
            "mode": "set",
            "value": 0.9,
            "stroke": {
                "radius": 2.0,
                "strength": 0.2,
                "symmetry": ["x"],
                "points": [
                    {"position": [0.2, 0.0, 0.0]},
                    {"position": [0.2, 0.0, 0.0]},
                    {"position": [0.2, 0.0, 0.0]},
                    {"position": [0.2, 0.0, 0.0]},
                    {"position": [0.2, 0.0, 0.0]}
                ]
            }
        }),
    );
    let affected = res["result"]["vertices_affected"].as_u64().unwrap();
    assert!(
        affected <= 9,
        "vertices_affected {affected} exceeded total vertex count 9 (double-counted)"
    );
}

#[test]
fn review_remesh_open_plane_stays_bounded_and_manifold() {
    let ws = Workspace::new();
    let project = ws.init_project("review_remesh.formora");
    // Open plane: previously band > pad contaminated (0,0,0) with sdf < 0 and inverted the grid.
    ws.ok(
        "mesh.primitive_plane",
        &project,
        &json!({"mesh": "plane", "size": [1.0, 1.0], "cuts": [2, 2]}),
    );
    let res = ws.ok(
        "sculpt.remesh",
        &project,
        &json!({"mesh": "plane", "voxel_size": 0.25}),
    );
    let verts = query_vertices(&ws, &project, "plane");
    assert!(!verts.is_empty());
    // Must not span out to the entire padded bounding box (would be ~1.75m wide if inverted!).
    let max_abs_z = verts.values().map(|p| p[2].abs()).fold(0.0f64, f64::max);
    assert!(
        max_abs_z < 0.75,
        "remeshed open plane appears inverted/expanded (max |z| = {max_abs_z}, res = {res})"
    );
    let (vcode, vres) = ws.run("mesh.validate", &project, &json!({"mesh": "plane"}));
    assert_eq!(vcode, 0, "remesh validation failed: {vres}");
    assert_eq!(vres["result"]["passed"], true, "{vres}");
}
