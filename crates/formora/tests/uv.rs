//! Acceptance and CLI integration tests for UV operations (#144).
use serde_json::{Value, json};
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-uv-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let project = self.path(name);
        let out = self.run(&["project", "init", "--project", project.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "project init failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        project
    }

    fn ops_run(&self, project: &Path, op: &str, input: Value) -> (i32, Value) {
        let out = self.run(&[
            "ops",
            "run",
            op,
            "--project",
            project.to_str().unwrap(),
            "--input",
            &input.to_string(),
        ]);
        let code = out.status.code().unwrap_or(-1);
        let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout not JSON ({e}): stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, body)
    }

    fn cli(&self, args: &[&str]) -> (i32, Value) {
        let out = self.run(args);
        let code = out.status.code().unwrap_or(-1);
        let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout not JSON ({e}): stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, body)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn find_cube_seven_seams(ws: &Workspace, project: &Path, mesh: &str) -> Vec<String> {
    // Query faces (6 quads) and edges (12 edges) and pick 5 spanning-tree edges; remaining 7 are seams.
    let (code, q_edges) = ws.ops_run(
        project,
        "mesh.query",
        json!({"mesh": mesh, "domain": "edge", "limit": 100}),
    );
    assert_eq!(code, 0, "{q_edges}");
    let edges = q_edges["result"]["elements"].as_array().unwrap();
    assert_eq!(edges.len(), 12);

    // Pick a spanning tree of faces f0..f5 deterministically by union-find.
    let mut parent: Vec<usize> = (0..6).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    let mut seams = Vec::new();
    for edge in edges {
        let id = edge["id"].as_str().unwrap().to_string();
        let faces: Vec<usize> = edge["faces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f.as_str().unwrap()[1..].parse::<usize>().unwrap())
            .collect();
        assert_eq!(faces.len(), 2);
        let ra = find(&mut parent, faces[0]);
        let rb = find(&mut parent, faces[1]);
        if ra == rb {
            seams.push(id);
        } else {
            parent[ra.max(rb)] = ra.min(rb);
        }
    }
    assert_eq!(seams.len(), 7, "expected 7 seams for a cube net");
    seams
}

/// AC #1: cube unwrapped along 7 seams produces 1 island with area distortion < 1e-6.
#[test]
fn ac1_cube_seven_seams_one_island_low_area_distortion() {
    let ws = Workspace::new();
    let project = ws.init_project("ac1.formora");
    let (code, res) = ws.ops_run(
        &project,
        "mesh.primitive_cube",
        json!({"mesh": "cube", "size": [1.0, 1.0, 1.0]}),
    );
    assert_eq!(code, 0, "{res}");

    let seams = find_cube_seven_seams(&ws, &project, "cube");
    let (code, mark) = ws.ops_run(
        &project,
        "uv.mark_seam",
        json!({"mesh": "cube", "select": seams}),
    );
    assert_eq!(code, 0, "{mark}");
    assert_eq!(mark["result"]["total_seams"], 7);

    // Test both lscm and slim methods.
    for method in ["lscm", "slim"] {
        let (code, unwrap) = ws.ops_run(
            &project,
            "uv.unwrap",
            json!({"mesh": "cube", "method": method, "layer": "uv"}),
        );
        assert_eq!(code, 0, "unwrap ({method}) failed: {unwrap}");
        assert_eq!(unwrap["result"]["islands"], 1, "{unwrap}");

        let (code, check) = ws.cli(&[
            "uv",
            "check",
            "--project",
            project.to_str().unwrap(),
            "--mesh",
            "cube",
        ]);
        assert_eq!(code, 0, "check ({method}) failed: {check}");
        assert_eq!(check["ok"], true);
        assert_eq!(check["result"]["passed"], true);
        assert_eq!(check["result"]["islands"], 1);
        assert_eq!(check["result"]["overlap_pairs"], 0);
        assert_eq!(check["result"]["out_of_bounds"], 0);
        let area_dist = check["result"]["max_area_distortion"].as_f64().unwrap();
        assert!(
            area_dist < 1e-6,
            "{method}: expected max_area_distortion < 1e-6, got {area_dist}"
        );
    }
}

/// AC #2: open cylinder side unwrapped along 1 seam has angle distortion < 1 degree.
#[test]
fn ac2_open_cylinder_one_seam_angle_distortion_under_one_degree() {
    let ws = Workspace::new();
    let project = ws.init_project("ac2.formora");
    let n = 32usize;
    let r = 0.5f64;
    let h = 2.0f64;
    let mut positions = Vec::with_capacity(2 * n);
    for i in 0..n {
        let a = 2.0 * PI * (i as f64) / (n as f64);
        positions.push([r * a.cos(), r * a.sin(), 0.0]);
    }
    for i in 0..n {
        let a = 2.0 * PI * (i as f64) / (n as f64);
        positions.push([r * a.cos(), r * a.sin(), h]);
    }
    let mut faces = Vec::with_capacity(n);
    for i in 0..n {
        let next = (i + 1) % n;
        faces.push(vec![i, next, n + next, n + i]);
    }
    let (code, res) = ws.ops_run(
        &project,
        "mesh.create",
        json!({"mesh": "cyl", "positions": positions, "faces": faces}),
    );
    assert_eq!(code, 0, "{res}");

    // Find the single vertical edge connecting v0 and v{n}.
    let (code, q_edges) = ws.ops_run(
        &project,
        "mesh.query",
        json!({"mesh": "cyl", "domain": "edge", "limit": 200}),
    );
    assert_eq!(code, 0, "{q_edges}");
    let seam_id = q_edges["result"]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| {
            let verts: Vec<&str> = e["vertices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let top = format!("v{n}");
            (verts[0] == "v0" && verts[1] == top) || (verts[1] == "v0" && verts[0] == top)
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, mark) = ws.ops_run(
        &project,
        "uv.mark_seam",
        json!({"mesh": "cyl", "select": [seam_id]}),
    );
    assert_eq!(code, 0, "{mark}");
    assert_eq!(mark["result"]["total_seams"], 1);

    for method in ["lscm", "slim"] {
        let (code, unwrap) = ws.ops_run(
            &project,
            "uv.unwrap",
            json!({"mesh": "cyl", "method": method, "layer": "uv"}),
        );
        assert_eq!(code, 0, "unwrap ({method}) failed: {unwrap}");
        assert_eq!(unwrap["result"]["islands"], 1);

        let (code, check) = ws.ops_run(&project, "uv.check", json!({"mesh": "cyl", "layer": "uv"}));
        assert_eq!(code, 0, "check ({method}) failed: {check}");
        assert_eq!(check["result"]["passed"], true);
        let max_angle = check["result"]["max_angle_distortion_degrees"]
            .as_f64()
            .unwrap();
        assert!(
            max_angle < 1.0,
            "{method}: expected max_angle_distortion_degrees < 1.0, got {max_angle}"
        );
    }
}

/// AC #3: planar projection of a unit 1x1 plane yields UV area 1.0 within 1e-12.
#[test]
fn ac3_planar_project_unit_plane_area_one() {
    let ws = Workspace::new();
    let project = ws.init_project("ac3.formora");
    let (code, res) = ws.ops_run(
        &project,
        "mesh.primitive_plane",
        json!({"mesh": "quad", "size": [1.0, 1.0]}),
    );
    assert_eq!(code, 0, "{res}");

    let (code, proj) = ws.cli(&[
        "uv",
        "project",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "quad",
        "--method",
        "planar",
    ]);
    assert_eq!(code, 0, "{proj}");

    let (code, check) = ws.ops_run(&project, "uv.check", json!({"mesh": "quad", "layer": "uv"}));
    assert_eq!(code, 0, "{check}");
    assert_eq!(check["result"]["passed"], true);
    let coverage = check["result"]["coverage"].as_f64().unwrap();
    assert!(
        (coverage - 1.0).abs() < 1e-12,
        "expected UV area 1.0 +- 1e-12, got {coverage}"
    );
}

/// AC #4: smart project + pack on an icosphere has zero overlap area and all UVs in [0, 1].
#[test]
fn ac4_icosphere_smart_project_and_pack_no_overlap_in_unit_square() {
    let ws = Workspace::new();
    let project = ws.init_project("ac4.formora");
    let (code, res) = ws.ops_run(
        &project,
        "mesh.primitive_ico_sphere",
        json!({"mesh": "ico", "radius": 1.0, "level": 2}),
    );
    assert_eq!(code, 0, "{res}");

    let (code, proj) = ws.cli(&[
        "uv",
        "project",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "ico",
        "--method",
        "smart",
    ]);
    assert_eq!(code, 0, "{proj}");

    let (code, pack) = ws.cli(&[
        "uv",
        "pack",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "ico",
        "--margin",
        "0.005",
        "--rotate",
    ]);
    assert_eq!(code, 0, "{pack}");

    let (code, check) = ws.ops_run(&project, "uv.check", json!({"mesh": "ico", "layer": "uv"}));
    assert_eq!(code, 0, "{check}");
    assert_eq!(check["result"]["passed"], true);
    assert_eq!(check["result"]["overlap_pairs"], 0);
    assert_eq!(check["result"]["overlap_area"].as_f64().unwrap(), 0.0);
    assert_eq!(check["result"]["out_of_bounds"], 0);
}

/// AC #5: after uv.pack, minimum Euclidean distance between any two islands is >= margin (1e-9).
#[test]
fn ac5_pack_enforces_pairwise_margin() {
    let ws = Workspace::new();
    let project = ws.init_project("ac5.formora");
    let mut positions = Vec::new();
    let mut faces = Vec::new();
    for i in 0..8usize {
        let base = (i * 4) as u32;
        let x0 = (i as f64) * 2.0;
        positions.push([x0, 0.0, 0.0]);
        positions.push([x0 + 1.0, 0.0, 0.0]);
        positions.push([x0 + 1.0, 1.0, 0.0]);
        positions.push([x0, 1.0, 0.0]);
        faces.push(vec![base, base + 1, base + 2, base + 3]);
    }
    let (code, res) = ws.ops_run(
        &project,
        "mesh.create",
        json!({"mesh": "tiles", "positions": positions, "faces": faces}),
    );
    assert_eq!(code, 0, "{res}");

    let (code, proj) = ws.ops_run(
        &project,
        "uv.project",
        json!({"mesh": "tiles", "method": "smart"}),
    );
    assert_eq!(code, 0, "{proj}");

    let margin = 0.02f64;
    let (code, pack) = ws.ops_run(
        &project,
        "uv.pack",
        json!({"mesh": "tiles", "margin": margin, "rotate": false}),
    );
    assert_eq!(code, 0, "{pack}");
    assert_eq!(pack["result"]["islands"], 8);
    let min_dist = pack["result"]["min_distance"].as_f64().unwrap();
    assert!(
        min_dist >= margin - 1e-9,
        "expected min_distance >= {margin} - 1e-9, got {min_dist}"
    );

    // Independently verify pairwise distance from island_stats bounds in uv.check.
    let (code, check) = ws.ops_run(&project, "uv.check", json!({"mesh": "tiles"}));
    assert_eq!(code, 0, "{check}");
    assert_eq!(check["result"]["passed"], true);
    let stats = check["result"]["island_stats"].as_array().unwrap();
    assert_eq!(stats.len(), 8);
    for i in 0..stats.len() {
        let a = stats[i]["bounds"].as_array().unwrap();
        let (ax0, ay0, ax1, ay1) = (
            a[0].as_f64().unwrap(),
            a[1].as_f64().unwrap(),
            a[2].as_f64().unwrap(),
            a[3].as_f64().unwrap(),
        );
        for (j, b_stat) in stats.iter().enumerate().skip(i + 1) {
            let b = b_stat["bounds"].as_array().unwrap();
            let (bx0, by0, bx1, by1) = (
                b[0].as_f64().unwrap(),
                b[1].as_f64().unwrap(),
                b[2].as_f64().unwrap(),
                b[3].as_f64().unwrap(),
            );
            let dx = (ax0 - bx1).max(bx0 - ax1).max(0.0);
            let dy = (ay0 - by1).max(by0 - ay1).max(0.0);
            let dist = dx.hypot(dy);
            assert!(
                dist >= margin - 1e-9,
                "islands {i} and {j} distance {dist} < margin {margin}"
            );
        }
    }
}

/// AC #6: 20 equal-sized square islands with margin 0 achieve coverage >= 0.75.
#[test]
fn ac6_twenty_equal_squares_zero_margin_coverage_at_least_75_percent() {
    let ws = Workspace::new();
    let project = ws.init_project("ac6.formora");
    let mut positions = Vec::new();
    let mut faces = Vec::new();
    for i in 0..20usize {
        let base = (i * 4) as u32;
        let x0 = (i as f64) * 2.0;
        positions.push([x0, 0.0, 0.0]);
        positions.push([x0 + 1.0, 0.0, 0.0]);
        positions.push([x0 + 1.0, 1.0, 0.0]);
        positions.push([x0, 1.0, 0.0]);
        faces.push(vec![base, base + 1, base + 2, base + 3]);
    }
    let (code, res) = ws.ops_run(
        &project,
        "mesh.create",
        json!({"mesh": "squares", "positions": positions, "faces": faces}),
    );
    assert_eq!(code, 0, "{res}");

    let (code, proj) = ws.ops_run(
        &project,
        "uv.project",
        json!({"mesh": "squares", "method": "smart"}),
    );
    assert_eq!(code, 0, "{proj}");

    let (code, pack) = ws.ops_run(
        &project,
        "uv.pack",
        json!({"mesh": "squares", "margin": 0.0}),
    );
    assert_eq!(code, 0, "{pack}");
    assert_eq!(pack["result"]["islands"], 20);
    let coverage = pack["result"]["coverage"].as_f64().unwrap();
    assert!(
        coverage >= 0.75,
        "expected coverage >= 0.75 for 20 equal squares, got {coverage}"
    );

    let (code, check) = ws.ops_run(&project, "uv.check", json!({"mesh": "squares"}));
    assert_eq!(code, 0, "{check}");
    assert_eq!(check["result"]["passed"], true);
    assert_eq!(check["result"]["overlap_pairs"], 0);
}

/// AC #7: closed sphere without seams fails with uv.needs_seam.
#[test]
fn ac7_closed_sphere_without_seams_returns_uv_needs_seam() {
    let ws = Workspace::new();
    let project = ws.init_project("ac7.formora");
    let (code, res) = ws.ops_run(
        &project,
        "mesh.primitive_ico_sphere",
        json!({"mesh": "ball", "radius": 1.0, "level": 1}),
    );
    assert_eq!(code, 0, "{res}");

    let (code, err) = ws.ops_run(
        &project,
        "uv.unwrap",
        json!({"mesh": "ball", "method": "lscm"}),
    );
    assert_eq!(code, 1, "{err}");
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "uv.needs_seam");
}

/// AC #8: deliberately overlapping fixture returns exit code 2, ok=true, passed=false, overlap_pairs=1.
#[test]
fn ac8_overlapping_fixture_returns_exit_code_2_and_one_overlap_pair() {
    let ws = Workspace::new();
    let project = ws.init_project("ac8.formora");
    let (code, res) = ws.ops_run(
        &project,
        "mesh.create",
        json!({
            "mesh": "overlap",
            "positions": [
                [0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0],
                [2.0, 0.0, 0.0], [3.0, 0.0, 0.0], [2.0, 1.0, 0.0]
            ],
            "faces": [[0, 1, 2], [3, 4, 5]]
        }),
    );
    assert_eq!(code, 0, "{res}");

    // Assign identical overlapping UVs to both triangles.
    let (code, attr) = ws.ops_run(
        &project,
        "mesh.attribute_set",
        json!({
            "mesh": "overlap",
            "name": "uv",
            "domain": "corner",
            "type": "vec2",
            "values": {
                "c0": [0.1, 0.1], "c1": [0.6, 0.1], "c2": [0.1, 0.6],
                "c3": [0.2, 0.2], "c4": [0.7, 0.2], "c5": [0.2, 0.7]
            }
        }),
    );
    assert_eq!(code, 0, "{attr}");

    let (code, check) = ws.cli(&[
        "uv",
        "check",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "overlap",
    ]);
    assert_eq!(code, 2, "{check}");
    assert_eq!(check["ok"], true);
    assert_eq!(check["result"]["passed"], false);
    assert_eq!(check["result"]["overlap_pairs"], 1);
    assert!(check["result"]["overlap_area"].as_f64().unwrap() > 0.0);
}

#[test]
fn cli_mark_seam_hard_edges_project_methods_transform_and_clear() {
    let ws = Workspace::new();
    let project = ws.init_project("cli.formora");
    let (code, _) = ws.ops_run(
        &project,
        "mesh.primitive_cube",
        json!({"mesh": "seat", "size": [1.0, 1.0, 0.5]}),
    );
    assert_eq!(code, 0);

    // Mark all 12 hard edges on cube via CLI shorthand.
    let (code, mark) = ws.cli(&[
        "uv",
        "mark-seam",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "seat",
        "--select",
        "hard_edges",
    ]);
    assert_eq!(code, 0, "{mark}");
    assert_eq!(mark["result"]["total_seams"], 12);

    // Clear all seams.
    let (code, clear) = ws.cli(&[
        "uv",
        "mark-seam",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "seat",
        "--select",
        "all",
        "--clear",
    ]);
    assert_eq!(code, 0, "{clear}");
    assert_eq!(clear["result"]["total_seams"], 0);

    // Box, cylinder, sphere projections succeed and produce valid UVs.
    for method in ["box", "cylinder", "sphere"] {
        let (code, proj) = ws.cli(&[
            "uv",
            "project",
            "--project",
            project.to_str().unwrap(),
            "--mesh",
            "seat",
            "--method",
            method,
        ]);
        assert_eq!(code, 0, "project ({method}): {proj}");
    }

    // Transform island 0 via CLI and verify out-of-bounds triggers exit code 2.
    let (code, xform) = ws.cli(&[
        "uv",
        "transform",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "seat",
        "--island",
        "0",
        "--scale",
        "0.5,0.5",
        "--offset",
        "2.0,0.0",
        "--rotate-degrees",
        "45",
    ]);
    assert_eq!(code, 0, "{xform}");

    let (code, check) = ws.cli(&[
        "uv",
        "check",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "seat",
    ]);
    assert_eq!(code, 2, "{check}");
    assert_eq!(check["ok"], true);
    assert_eq!(check["result"]["passed"], false);
    assert!(check["result"]["out_of_bounds"].as_u64().unwrap() > 0);
}

#[test]
fn error_cases_non_manifold_missing_layer_bad_island_and_degenerate_faces() {
    let ws = Workspace::new();
    let project = ws.init_project("errors.formora");

    // 1. Non-manifold mesh (3 faces sharing one edge) -> uv.non_manifold.
    let (code, _) = ws.ops_run(
        &project,
        "mesh.create",
        json!({
            "mesh": "nm",
            "positions": [
                [0, 0, 0], [1, 0, 0],
                [0, 1, 0], [0, -1, 0], [0, 0, 1]
            ],
            "faces": [[0, 1, 2], [0, 1, 3], [0, 1, 4]]
        }),
    );
    assert_eq!(code, 0);
    let (code, err) = ws.ops_run(&project, "uv.unwrap", json!({"mesh": "nm"}));
    assert_eq!(code, 1, "{err}");
    assert_eq!(err["error"]["code"], "uv.non_manifold");

    // 2. Missing UV layer -> uv.layer_not_found.
    let (code, err) = ws.ops_run(&project, "uv.check", json!({"mesh": "nm"}));
    assert_eq!(code, 1, "{err}");
    assert_eq!(err["error"]["code"], "uv.layer_not_found");

    // 3. Out-of-range island -> uv.island_not_found.
    let (code, _) = ws.ops_run(&project, "mesh.primitive_plane", json!({"mesh": "pl"}));
    assert_eq!(code, 0);
    let (code, err) = ws.ops_run(
        &project,
        "uv.transform",
        json!({"mesh": "pl", "island": 99}),
    );
    assert_eq!(code, 1, "{err}");
    assert_eq!(err["error"]["code"], "uv.island_not_found");

    // 4. Degenerate face listed in uv.check without failing the operation.
    let (code, _) = ws.ops_run(
        &project,
        "mesh.create",
        json!({
            "mesh": "degen",
            "positions": [
                [0, 0, 0], [1, 0, 0], [0, 1, 0],
                [2, 0, 0], [3, 0, 0], [4, 0, 0]
            ],
            "faces": [[0, 1, 2], [3, 4, 5]]
        }),
    );
    assert_eq!(code, 0);
    let (code, _) = ws.ops_run(
        &project,
        "mesh.attribute_set",
        json!({
            "mesh": "degen",
            "name": "uv",
            "domain": "corner",
            "type": "vec2",
            "values": {
                "c0": [0.0, 0.0], "c1": [0.5, 0.0], "c2": [0.0, 0.5],
                "c3": [0.6, 0.0], "c4": [0.8, 0.0], "c5": [0.7, 0.0]
            }
        }),
    );
    assert_eq!(code, 0);
    let (code, check) = ws.ops_run(&project, "uv.check", json!({"mesh": "degen"}));
    assert_eq!(code, 0, "{check}");
    assert_eq!(check["result"]["passed"], true);
    let degen = check["result"]["degenerate_faces"].as_array().unwrap();
    assert!(degen.contains(&json!("f1")), "expected f1 in {degen:?}");

    // 5. Out-of-range margin (>= 1.0) and infeasible margin for 8 islands -> input.invalid.
    let (code, err) = ws.ops_run(&project, "uv.pack", json!({"mesh": "degen", "margin": 1.0}));
    assert_eq!(code, 1, "{err}");
    assert_eq!(err["error"]["code"], "input.invalid");

    let mut positions = Vec::new();
    let mut faces = Vec::new();
    for i in 0..8usize {
        let base = (i * 4) as u32;
        let x0 = (i as f64) * 2.0;
        positions.extend_from_slice(&[
            [x0, 0.0, 0.0],
            [x0 + 1.0, 0.0, 0.0],
            [x0 + 1.0, 1.0, 0.0],
            [x0, 1.0, 0.0],
        ]);
        faces.push(vec![base, base + 1, base + 2, base + 3]);
    }
    let (code, _) = ws.ops_run(
        &project,
        "mesh.create",
        json!({"mesh": "eight", "positions": positions, "faces": faces}),
    );
    assert_eq!(code, 0);
    let (code, _) = ws.ops_run(
        &project,
        "uv.project",
        json!({"mesh": "eight", "method": "smart"}),
    );
    assert_eq!(code, 0);
    let (code, err) = ws.ops_run(&project, "uv.pack", json!({"mesh": "eight", "margin": 0.9}));
    assert_eq!(code, 1, "{err}");
    assert_eq!(err["error"]["code"], "input.invalid");
}

#[test]
fn review_370_regression_tests() {
    let ws = Workspace::new();
    let project = ws.init_project("r370.formora");

    // Bug #1: 9 disjoint unit squares with margin 0.5 leaves zero room for islands -> input.invalid.
    let mut positions = Vec::new();
    let mut faces = Vec::new();
    for i in 0..9usize {
        let base = (i * 4) as u32;
        let x0 = (i as f64) * 2.0;
        positions.extend_from_slice(&[
            [x0, 0.0, 0.0],
            [x0 + 1.0, 0.0, 0.0],
            [x0 + 1.0, 1.0, 0.0],
            [x0, 1.0, 0.0],
        ]);
        faces.push(vec![base, base + 1, base + 2, base + 3]);
    }
    let (code, res) = ws.ops_run(
        &project,
        "mesh.create",
        json!({"mesh": "nine", "positions": positions, "faces": faces}),
    );
    assert_eq!(code, 0, "{res}");
    let (code, res) = ws.ops_run(
        &project,
        "uv.project",
        json!({"mesh": "nine", "method": "smart"}),
    );
    assert_eq!(code, 0, "{res}");
    let (code, err) = ws.ops_run(&project, "uv.pack", json!({"mesh": "nine", "margin": 0.5}));
    assert_eq!(code, 1, "expected margin 0.5 on 9 squares to fail: {err}");
    assert_eq!(err["error"]["code"], "input.invalid");

    // Bug #2: uv.transform overflow rejects non-finite transformed coordinates.
    let (code, res) = ws.ops_run(
        &project,
        "mesh.primitive_plane",
        json!({"mesh": "pl", "size": [1.0, 1.0]}),
    );
    assert_eq!(code, 0, "{res}");
    let (code, err) = ws.ops_run(
        &project,
        "uv.transform",
        json!({"mesh": "pl", "scale": [1e308, 1e308], "offset": [1e308, 0.0]}),
    );
    assert_eq!(code, 1, "expected overflow transform to fail: {err}");
    assert_eq!(err["error"]["code"], "input.invalid");

    // Bug #3a: uv.project --method box on a flat 2x2 grid reports true island count (1, not 4).
    let (code, res) = ws.ops_run(
        &project,
        "mesh.primitive_plane",
        json!({"mesh": "grid", "size": [2.0, 2.0], "cuts": [1, 1]}),
    );
    assert_eq!(code, 0, "{res}");
    let (code, proj) = ws.ops_run(
        &project,
        "uv.project",
        json!({"mesh": "grid", "method": "box"}),
    );
    assert_eq!(code, 0, "{proj}");
    let (code, check) = ws.ops_run(&project, "uv.check", json!({"mesh": "grid"}));
    assert_eq!(code, 0, "{check}");
    assert_eq!(
        proj["result"]["islands"], check["result"]["islands"],
        "uv.project islands ({}) must match uv.check islands ({})",
        proj["result"]["islands"], check["result"]["islands"]
    );
    assert_eq!(proj["result"]["islands"], 1);

    // Bug #3b: uv.project --method planar rejects invalid margin upfront.
    let (code, err) = ws.ops_run(
        &project,
        "uv.project",
        json!({"mesh": "grid", "method": "planar", "margin": -5.0}),
    );
    assert_eq!(code, 1, "expected invalid margin to fail: {err}");
    assert_eq!(err["error"]["code"], "input.invalid");
}
