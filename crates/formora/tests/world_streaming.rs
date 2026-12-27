//! Integration tests for #185: world partition, HLOD QEM simplification, memory-budgeted
//! streaming traversal, hysteresis, determinism, staleness, and cell queries.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-world-streaming-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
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

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn err(&self, args: &[&str], expected_code: &str) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected exit 1 for {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["ok"], false, "{val}");
        assert_eq!(val["error"]["code"], expected_code, "{val}");
        val
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let p = self.path(name);
        self.ok(&["project", "init", "--project", p.to_str().unwrap()]);
        p
    }

    fn write_json(&self, name: &str, value: &Value) -> PathBuf {
        let p = self.path(name);
        fs::write(&p, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        p
    }

    fn doc(&self, project: &Path) -> Value {
        let bytes = fs::read(project.join("project.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn asset_hashes(&self, project: &Path) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        let assets_dir = project.join("assets");
        if !assets_dir.exists() {
            return map;
        }
        for entry in fs::read_dir(assets_dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = fs::read(entry.path()).unwrap();
            let mut h = Sha256::new();
            h.update(&bytes);
            let actual = format!("{:x}", h.finalize());
            assert_eq!(actual, name, "asset hash mismatch for {name}");
            map.insert(name, actual);
        }
        map
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Builds a subdivided plane mesh asset via `mesh.primitive_plane` so raw decoded world content
/// exceeds 1024 MiB without huge JSON inputs or disk writes.
fn add_grid_prototype_mesh(ws: &Workspace, project: &Path, id: &str, cuts: u32) {
    let p = project.to_str().unwrap();
    let cuts_s = format!("{cuts},{cuts}");
    ws.ok(&[
        "mesh",
        "primitive-plane",
        "--project",
        p,
        "--mesh",
        id,
        "--size",
        "4,4",
        "--cuts",
        &cuts_s,
    ]);
}

/// Builds a small deterministic world (512×512 m terrain + PCG forest + scene entities).
fn build_small_world(ws: &Workspace, name: &str) -> PathBuf {
    let proj = ws.init_project(name);
    let p = proj.to_str().unwrap();

    ws.ok(&[
        "terrain",
        "create",
        "--project",
        p,
        "--id",
        "land",
        "--size-m",
        "512",
        "--spacing-m",
        "4",
        "--tile-samples",
        "65",
        "--noise",
        "fbm",
        "--amplitude-m",
        "40",
        "--seed",
        "7",
    ]);

    let graph = json!({
        "graph": "forest",
        "nodes": [
            {
                "id": "pts",
                "type": "surface_points",
                "params": {"mode": "jitter_grid", "density": 0.002}
            },
            {
                "id": "sp",
                "type": "spawn",
                "params": {"prototypes": [{"id": "pine", "weight": 2.0}, {"id": "oak", "weight": 1.0}]}
            }
        ],
        "edges": [{"from": "pts", "to": "sp"}]
    });
    let graph_path = ws.write_json(&format!("{name}_forest.json"), &graph);
    ws.ok(&[
        "ops",
        "run",
        "pcg.graph_set",
        "--project",
        p,
        "--input",
        graph_path.to_str().unwrap(),
    ]);
    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        p,
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "7",
    ]);

    // Add a small entity assigned to one cell and a huge entity classified as always_resident.
    ws.ok(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "house",
        "--kind",
        "cube",
        "--translation",
        "64,64,10",
        "--size",
        "8,8,6",
    ]);
    ws.ok(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "megabridge",
        "--kind",
        "cube",
        "--translation",
        "0,0,20",
        "--size",
        "400,10,12",
    ]);
    proj
}

#[test]
fn ac1_partition_assigns_every_sample_and_instance_exactly_once() {
    let ws = Workspace::new();
    let proj = build_small_world(&ws, "ac1");
    let p = proj.to_str().unwrap();

    let doc_before = ws.doc(&proj);
    let pre_instances = doc_before["pcg_graphs"]["forest"]["generated"]["total_instances"]
        .as_u64()
        .unwrap();
    let terrain_total_samples = doc_before["terrains"]["land"]["total_samples"]
        .as_u64()
        .unwrap();
    assert!(pre_instances > 0);

    let res = ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);
    let r = &res["result"];
    assert_eq!(r["cell_m"], 256.0);
    assert_eq!(r["total_instances"].as_u64().unwrap(), pre_instances);
    assert_eq!(
        r["total_terrain_samples"].as_u64().unwrap(),
        terrain_total_samples * terrain_total_samples
    );
    assert_eq!(
        r["total_non_boundary_terrain_samples"].as_u64().unwrap(),
        (terrain_total_samples - 2) * (terrain_total_samples - 2)
    );
    assert_eq!(r["always_resident_count"].as_u64().unwrap(), 1);

    let cells = ws.ok(&[
        "world",
        "cells",
        "--project",
        p,
        "--at",
        "0,0,0",
        "--radius-m",
        "1024",
    ]);
    let cell_list = cells["result"]["cells"].as_array().unwrap();
    let sum_instances: u64 = cell_list
        .iter()
        .map(|c| c["instance_count"].as_u64().unwrap())
        .sum();
    let sum_samples: u64 = cell_list
        .iter()
        .map(|c| c["terrain_samples"].as_u64().unwrap())
        .sum();
    assert_eq!(sum_instances, pre_instances);
    assert_eq!(sum_samples, terrain_total_samples * terrain_total_samples);
    assert!(
        cells["result"]["always_resident_entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "megabridge")
    );
    let house_cells: usize = cell_list
        .iter()
        .filter(|c| {
            c["entity_ids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e == "house")
        })
        .count();
    assert_eq!(house_cells, 1);
}

#[test]
fn ac2_ac3_ac6_ac8_large_world_budget_heap_determinism_and_coverage() {
    let ws = Workspace::new();
    let proj_a = ws.init_project("world_a");
    let proj_b = ws.init_project("world_b");

    // 4096×4096 m world with raw decoded content > 1024 MiB (`> 2 * 512 MiB`).
    // Use 96×96 quad prototype meshes (18,432 tris, 9,409 verts -> 522,272 B/cell/proto).
    // Across 256 cells and 8 prototypes: ~1,020 MiB + terrain (~75 MiB) + instances (~13 MiB) > 1,100 MiB.
    for proj in [&proj_a, &proj_b] {
        let p = proj.to_str().unwrap();
        ws.ok(&[
            "terrain",
            "create",
            "--project",
            p,
            "--id",
            "land",
            "--size-m",
            "4096",
            "--spacing-m",
            "4",
            "--tile-samples",
            "129",
            "--noise",
            "fbm",
            "--amplitude-m",
            "200",
            "--seed",
            "7",
        ]);
        let protos = [
            "pine", "oak", "birch", "cedar", "maple", "spruce", "rock", "fern",
        ];
        for id in protos {
            add_grid_prototype_mesh(&ws, proj, id, 96);
        }
        let proto_entries: Vec<Value> = protos
            .iter()
            .map(|id| json!({"id": id, "weight": 1.0}))
            .collect();
        let graph = json!({
            "graph": "forest",
            "nodes": [
                {
                    "id": "pts",
                    "type": "surface_points",
                    "params": {"mode": "jitter_grid", "density": 0.006}
                },
                {
                    "id": "sp",
                    "type": "spawn",
                    "params": {"prototypes": proto_entries}
                }
            ],
            "edges": [{"from": "pts", "to": "sp"}]
        });
        let graph_path = ws.write_json("forest.json", &graph);
        ws.ok(&[
            "ops",
            "run",
            "pcg.graph_set",
            "--project",
            p,
            "--input",
            graph_path.to_str().unwrap(),
        ]);
        ws.ok(&[
            "pcg",
            "generate",
            "--project",
            p,
            "--graph",
            "forest",
            "--terrain",
            "land",
            "--seed",
            "7",
        ]);
        ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);
        ws.ok(&[
            "world",
            "hlod-build",
            "--project",
            p,
            "--levels",
            "2",
            "--triangle-ratio",
            "0.1",
        ]);
    }

    // Epic #8 Step 11: identical seed in two projects yields identical asset hashes.
    assert_eq!(ws.asset_hashes(&proj_a), ws.asset_hashes(&proj_b));

    let flight = json!([
        [-1600.0, -1600.0, 80.0],
        [-800.0, -800.0, 80.0],
        [0.0, 0.0, 80.0],
        [800.0, 800.0, 80.0],
        [1600.0, 1600.0, 80.0]
    ]);
    let flight_path = ws.write_json("flight.json", &flight);
    let report_1 = ws.path("report_1.json");
    let report_2 = ws.path("report_2.json");

    let budget_bytes = 512_u64 * 1024 * 1024;
    let peak_heap_limit = (budget_bytes * 5) / 4 + 128 * 1024 * 1024;

    ws.ok(&[
        "world",
        "traverse",
        "--project",
        proj_a.to_str().unwrap(),
        "--path",
        flight_path.to_str().unwrap(),
        "--budget-mib",
        "512",
        "--load-radius-m",
        "768",
        "--report",
        report_1.to_str().unwrap(),
    ]);
    ws.ok(&[
        "world",
        "traverse",
        "--project",
        proj_b.to_str().unwrap(),
        "--path",
        flight_path.to_str().unwrap(),
        "--budget-mib",
        "512",
        "--load-radius-m",
        "768",
        "--report",
        report_2.to_str().unwrap(),
    ]);

    // AC 6 & Epic #8 Step 11: byte-identical report.json across identical runs & projects.
    let bytes_1 = fs::read(&report_1).unwrap();
    let bytes_2 = fs::read(&report_2).unwrap();
    assert_eq!(bytes_1, bytes_2, "report.json must be byte-identical");

    let rep: Value = serde_json::from_slice(&bytes_1).unwrap();
    // Epic #8 Step 10: flight >= 3000 m, raw content > 2 * budget (1024 MiB).
    assert!(rep["total_distance_m"].as_f64().unwrap() >= 3000.0);
    assert!(
        rep["total_raw_bytes"].as_u64().unwrap() > 2 * budget_bytes,
        "raw bytes {} must exceed 2x budget {}",
        rep["total_raw_bytes"],
        2 * budget_bytes
    );
    // AC 2: resident bytes <= budget every tick.
    assert!(rep["peak_resident_bytes"].as_u64().unwrap() <= budget_bytes);
    // AC 3: tracked peak heap <= budget * 1.25 + 128 MiB.
    assert!(rep["peak_heap_bytes"].as_u64().unwrap() <= peak_heap_limit);
    // AC 8: zero missing cells in load_radius across every tick.
    assert_eq!(rep["total_missing_cells"].as_u64().unwrap(), 0);
    for tick in rep["ticks"].as_array().unwrap() {
        assert!(tick["resident_bytes"].as_u64().unwrap() <= budget_bytes);
        assert_eq!(tick["missing_cells"].as_u64().unwrap(), 0);
    }
}

#[test]
fn ac4_hysteresis_zero_loads_after_initial_boundary_oscillation() {
    let ws = Workspace::new();
    let proj = build_small_world(&ws, "ac4");
    let p = proj.to_str().unwrap();

    ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);
    ws.ok(&[
        "world",
        "hlod-build",
        "--project",
        p,
        "--levels",
        "2",
        "--triangle-ratio",
        "0.1",
    ]);

    // Oscillate ±1 m across cell boundary x = 0.0 (from -1.0 to +1.0) 100 times.
    let mut waypoints = Vec::with_capacity(101);
    for i in 0..=100 {
        let x = if i % 2 == 0 { -1.0 } else { 1.0 };
        waypoints.push(json!([x, 0.0, 20.0]));
    }
    let flight_path = ws.write_json("oscillate.json", &json!(waypoints));
    let report_path = ws.path("oscillate_report.json");

    let res = ws.ok(&[
        "world",
        "traverse",
        "--project",
        p,
        "--path",
        flight_path.to_str().unwrap(),
        "--budget-mib",
        "512",
        "--load-radius-m",
        "256",
        "--report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(res["result"]["loads_after_initial"].as_u64().unwrap(), 0);
    let rep: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    for tick in rep["ticks"].as_array().unwrap().iter().skip(1) {
        assert_eq!(
            tick["load_count"].as_u64().unwrap(),
            0,
            "unexpected load on tick {}: {tick}",
            tick["tick"]
        );
    }
}

#[test]
fn ac5_hlod_triangle_ratio_and_aabb_deviation() {
    let ws = Workspace::new();
    let proj = build_small_world(&ws, "ac5");
    let p = proj.to_str().unwrap();

    ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);
    let res = ws.ok(&[
        "world",
        "hlod-build",
        "--project",
        p,
        "--levels",
        "2",
        "--triangle-ratio",
        "0.1",
    ]);
    let r = &res["result"];
    let cell_count = r["level_1_cell_count"].as_u64().unwrap();
    let src_tris = r["level_1_source_triangles"].as_u64().unwrap();
    let hlod_tris = r["level_1_triangles"].as_u64().unwrap();
    let limit = (src_tris as f64 * 0.10).floor() as u64 + 100 * cell_count;
    assert!(
        hlod_tris <= limit,
        "HLOD level-1 tris {hlod_tris} exceeded {limit} (src={src_tris}, cells={cell_count})"
    );
    let max_dev = r["max_aabb_deviation_m"].as_f64().unwrap();
    assert!(
        max_dev <= 0.02 * 256.0,
        "HLOD AABB deviation {max_dev} exceeded {}",
        0.02 * 256.0
    );
}

#[test]
fn ac7_budget_one_mib_fails_with_budget_too_small() {
    let ws = Workspace::new();
    let proj = build_small_world(&ws, "ac7");
    let p = proj.to_str().unwrap();

    // Add a large always_resident entity (> 1 MiB decoded) to guarantee baseline exceeds 1 MiB
    // on even a compact test world.
    ws.ok(&[
        "mesh",
        "primitive-plane",
        "--project",
        p,
        "--mesh",
        "huge_proto",
        "--size",
        "400,400",
        "--cuts",
        "150,150",
    ]);

    ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);
    ws.ok(&[
        "world",
        "hlod-build",
        "--project",
        p,
        "--levels",
        "2",
        "--triangle-ratio",
        "0.1",
    ]);

    let flight_path = ws.write_json("flight_tiny.json", &json!([[0.0, 0.0, 20.0]]));
    let err = ws.err(
        &[
            "world",
            "traverse",
            "--project",
            p,
            "--path",
            flight_path.to_str().unwrap(),
            "--budget-mib",
            "1",
            "--load-radius-m",
            "256",
        ],
        "world.budget_too_small",
    );
    let min_req = err["error"]["details"]["minimum_required_bytes"]
        .as_u64()
        .unwrap();
    assert!(min_req > 1024 * 1024);
}

#[test]
fn stale_partition_and_invalid_parameters_fail_clearly() {
    let ws = Workspace::new();
    let proj = build_small_world(&ws, "errors");
    let p = proj.to_str().unwrap();
    let flight_path = ws.write_json("f.json", &json!([[0.0, 0.0, 10.0]]));

    // Calling before partition fails with world.not_partitioned.
    ws.err(
        &[
            "world",
            "cells",
            "--project",
            p,
            "--at",
            "0,0,0",
            "--radius-m",
            "512",
        ],
        "world.not_partitioned",
    );
    ws.err(
        &["world", "hlod-build", "--project", p, "--levels", "2"],
        "world.not_partitioned",
    );
    ws.err(
        &[
            "world",
            "traverse",
            "--project",
            p,
            "--path",
            flight_path.to_str().unwrap(),
            "--budget-mib",
            "64",
            "--load-radius-m",
            "256",
        ],
        "world.not_partitioned",
    );

    // Invalid cell_m values fail with world.invalid_parameter at /cell_m.
    let e_lo = ws.err(
        &["world", "partition", "--project", p, "--cell-m", "16"],
        "world.invalid_parameter",
    );
    assert_eq!(e_lo["error"]["path"], "/cell_m");
    let e_hi = ws.err(
        &["world", "partition", "--project", p, "--cell-m", "8192"],
        "world.invalid_parameter",
    );
    assert_eq!(e_hi["error"]["path"], "/cell_m");

    // Partition cleanly, then verify invalid HLOD params fail.
    ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);
    ws.err(
        &["world", "hlod-build", "--project", p, "--levels", "5"],
        "world.invalid_parameter",
    );
    ws.err(
        &[
            "world",
            "hlod-build",
            "--project",
            p,
            "--triangle-ratio",
            "0.0",
        ],
        "world.invalid_parameter",
    );

    // Mutate scene after partition -> world.traverse returns world.partition_stale.
    ws.ok(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "new_rock",
        "--kind",
        "cube",
        "--translation",
        "10,10,5",
    ]);
    ws.err(
        &[
            "world",
            "traverse",
            "--project",
            p,
            "--path",
            flight_path.to_str().unwrap(),
            "--budget-mib",
            "64",
            "--load-radius-m",
            "256",
        ],
        "world.partition_stale",
    );
}

#[test]
fn regression_337_cells_rejects_negative_load_radius() {
    let ws = Workspace::new();
    let proj = build_small_world(&ws, "reg337_cells");
    let p = proj.to_str().unwrap();
    ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);

    let err = ws.err(
        &[
            "world",
            "cells",
            "--project",
            p,
            "--at",
            "0,0,0",
            "--radius-m",
            "512",
            "--load-radius-m",
            "-10",
        ],
        "world.invalid_parameter",
    );
    assert_eq!(err["error"]["path"], "/load_radius_m");

    let err_budget = ws.err(
        &[
            "world",
            "cells",
            "--project",
            p,
            "--at",
            "0,0,0",
            "--radius-m",
            "512",
            "--budget-mib",
            "999999",
        ],
        "world.invalid_parameter",
    );
    assert_eq!(err_budget["error"]["path"], "/budget_mib");
}

#[test]
fn regression_337_flight_path_invalid_max_load_and_waypoint_limit() {
    let ws = Workspace::new();
    let proj = build_small_world(&ws, "reg337_flight");
    let p = proj.to_str().unwrap();
    ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);

    for bad_val in [json!(-1), json!("bad"), json!(0), json!(1.5)] {
        let bad_flight = ws.write_json(
            "bad_max_load.json",
            &json!({
                "waypoints": [[0.0, 0.0, 10.0]],
                "max_load_bytes_per_tick": bad_val
            }),
        );
        let err = ws.err(
            &[
                "world",
                "traverse",
                "--project",
                p,
                "--path",
                bad_flight.to_str().unwrap(),
                "--budget-mib",
                "64",
                "--load-radius-m",
                "256",
            ],
            "world.invalid_parameter",
        );
        assert_eq!(err["error"]["path"], "/path/max_load_bytes_per_tick");
    }

    let huge_wps: Vec<Value> = (0..100_001).map(|_| json!([0.0, 0.0, 10.0])).collect();
    let huge_flight = ws.write_json("huge_flight.json", &json!(huge_wps));
    ws.err(
        &[
            "world",
            "traverse",
            "--project",
            p,
            "--path",
            huge_flight.to_str().unwrap(),
            "--budget-mib",
            "64",
            "--load-radius-m",
            "256",
        ],
        "world.invalid_parameter",
    );
}

#[test]
fn regression_337_traverse_rejects_excessive_budget_mib() {
    let ws = Workspace::new();
    let proj = build_small_world(&ws, "reg337_budget");
    let p = proj.to_str().unwrap();
    ws.ok(&["world", "partition", "--project", p, "--cell-m", "256"]);
    let flight = ws.write_json("ok_flight.json", &json!([[0.0, 0.0, 10.0]]));

    let err = ws.err(
        &[
            "world",
            "traverse",
            "--project",
            p,
            "--path",
            flight.to_str().unwrap(),
            "--budget-mib",
            "1e20",
            "--load-radius-m",
            "256",
        ],
        "world.invalid_parameter",
    );
    assert_eq!(err["error"]["path"], "/budget_mib");

    let err2 = ws.err(
        &[
            "world",
            "traverse",
            "--project",
            p,
            "--path",
            flight.to_str().unwrap(),
            "--budget-mib",
            "16385",
            "--load-radius-m",
            "256",
        ],
        "world.invalid_parameter",
    );
    assert_eq!(err2["error"]["path"], "/budget_mib");
}
