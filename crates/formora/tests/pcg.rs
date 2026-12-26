//! Integration tests for #184: PCG graphs, deterministic scattering, chunked assets,
//! incremental regeneration, exclusion shapes, and error handling.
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
            "formora-pcg-test-{}-{}",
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

    fn store_doc(&self, project: &Path, doc: &Value) {
        fs::write(
            project.join("project.json"),
            serde_json::to_vec_pretty(doc).unwrap(),
        )
        .unwrap();
    }

    fn query_all(&self, project: &Path, graph: &str, region: Option<&str>) -> Vec<Value> {
        let p = project.to_str().unwrap();
        let mut all = Vec::new();
        let mut offset = 0usize;
        loop {
            let offset_s = offset.to_string();
            let mut args = vec![
                "pcg",
                "query",
                "--project",
                p,
                "--graph",
                graph,
                "--offset",
                &offset_s,
                "--limit",
                "1000",
            ];
            if let Some(r) = region {
                args.push("--region");
                args.push(r);
            }
            let res = self.ok(&args);
            let total = res["result"]["total"].as_u64().unwrap() as usize;
            let items = res["result"]["instances"].as_array().unwrap();
            all.extend(items.iter().cloned());
            if all.len() >= total || items.is_empty() {
                assert_eq!(all.len(), total, "pagination mismatch");
                break;
            }
            offset += items.len();
        }
        all
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn chunk_hashes(doc: &Value, graph: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(chunks) = doc["pcg_graphs"][graph]["generated"]["chunks"].as_object() {
        for (k, v) in chunks {
            map.insert(k.clone(), v["asset"].as_str().unwrap().to_owned());
        }
    }
    map
}

fn verify_chunk_asset_sha256(project: &Path, hash: &str) {
    let bytes = fs::read(project.join("assets").join(hash)).unwrap();
    let mut h = Sha256::new();
    h.update(&bytes);
    let actual = format!("{:x}", h.finalize());
    assert_eq!(actual, hash, "chunk asset sha256 mismatch");
    assert!(bytes.len() >= 48, "chunk asset missing header");
    assert_eq!(&bytes[..8], b"FMPCGC01");
}

fn simple_spawn_graph(surface_params: Value, prototype: &str) -> Value {
    json!({
        "nodes": [
            {"id": "pts", "type": "surface_points", "params": surface_params},
            {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": prototype, "weight": 1.0}]}}
        ],
        "edges": [
            {"from": "pts", "to": "sp"}
        ]
    })
}

fn create_flat_plane_mesh(ws: &Workspace, project: &Path, id: &str, size: f64) {
    let p = project.to_str().unwrap();
    let input = json!({
        "id": id,
        "kind": "plane",
        "size": [size, size]
    });
    ws.ok(&[
        "ops",
        "run",
        "scene.create",
        "--project",
        p,
        "--input",
        &input.to_string(),
    ]);
}

#[test]
fn ac1_jitter_grid_density_100x100() {
    let ws = Workspace::new();
    let proj = ws.init_project("w.formora");
    create_flat_plane_mesh(&ws, &proj, "plane", 100.0);

    let graph = ws.write_json(
        "jitter.json",
        &simple_spawn_graph(json!({"mode": "jitter_grid", "density": 0.1}), "tree"),
    );
    ws.ok(&[
        "pcg",
        "graph-set",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--input",
        graph.to_str().unwrap(),
    ]);
    let generated = ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--mesh",
        "plane",
        "--seed",
        "7",
    ]);
    let total = generated["result"]["instance_count"].as_u64().unwrap();
    assert!(
        (990..=1010).contains(&total),
        "expected 1000 +-1% instances on 100x100 m at 0.1/m^2, got {total}"
    );
    let q = ws.ok(&[
        "pcg",
        "query",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--limit",
        "10",
    ]);
    assert_eq!(q["result"]["total"].as_u64().unwrap(), total);
    let doc = ws.doc(&proj);
    let hashes = chunk_hashes(&doc, "forest");
    assert!(!hashes.is_empty());
    for hash in hashes.values() {
        verify_chunk_asset_sha256(&proj, hash);
    }
    // project.json must not embed raw instance arrays.
    assert!(
        doc["pcg_graphs"]["forest"]["generated"]
            .get("instances")
            .is_none()
    );
}

#[test]
fn ac2_poisson_min_distance_across_chunks() {
    let ws = Workspace::new();
    let proj = ws.init_project("w.formora");
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "land",
        "--size-m",
        "128",
        "--spacing-m",
        "2",
        "--tile-samples",
        "65",
        "--noise",
        "fbm",
        "--amplitude-m",
        "5",
        "--seed",
        "3",
    ]);
    let graph = ws.write_json(
        "poisson.json",
        &simple_spawn_graph(json!({"mode": "poisson", "min_distance_m": 2.0}), "bush"),
    );
    ws.ok(&[
        "pcg",
        "graph-set",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--input",
        graph.to_str().unwrap(),
    ]);
    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "11",
    ]);

    let instances = ws.query_all(&proj, "forest", None);
    assert!(
        instances.len() > 200,
        "too few poisson points: {}",
        instances.len()
    );

    let mut has_neg_x = false;
    let mut has_pos_x = false;
    let mut has_neg_y = false;
    let mut has_pos_y = false;
    let coords: Vec<[f64; 2]> = instances
        .iter()
        .map(|inst| {
            let p = inst["position"].as_array().unwrap();
            let x = p[0].as_f64().unwrap();
            let y = p[1].as_f64().unwrap();
            if x < 0.0 {
                has_neg_x = true;
            } else {
                has_pos_x = true;
            }
            if y < 0.0 {
                has_neg_y = true;
            } else {
                has_pos_y = true;
            }
            [x, y]
        })
        .collect();
    assert!(
        has_neg_x && has_pos_x && has_neg_y && has_pos_y,
        "points must span across chunk boundaries at x=0 and y=0"
    );

    // Spatial bucket check over all pairs (including across chunk boundaries).
    let cell = 2.0_f64;
    let mut buckets: BTreeMap<(i64, i64), Vec<usize>> = BTreeMap::new();
    for (i, &[x, y]) in coords.iter().enumerate() {
        let bx = (x / cell).floor() as i64;
        let by = (y / cell).floor() as i64;
        buckets.entry((bx, by)).or_default().push(i);
    }
    let min_allowed = 2.0 - 1e-4;
    for (i, &[x, y]) in coords.iter().enumerate() {
        let bx = (x / cell).floor() as i64;
        let by = (y / cell).floor() as i64;
        for dy in -1..=1 {
            for dx in -1..=1 {
                if let Some(list) = buckets.get(&(bx + dx, by + dy)) {
                    for &j in list {
                        if j <= i {
                            continue;
                        }
                        let [ox, oy] = coords[j];
                        let dist = (x - ox).hypot(y - oy);
                        assert!(
                            dist >= min_allowed,
                            "poisson violation between {i} ({x},{y}) and {j} ({ox},{oy}): dist={dist}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn ac3_filter_slope_max_30_degrees() {
    let ws = Workspace::new();
    let proj = ws.init_project("w.formora");
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "hills",
        "--size-m",
        "128",
        "--spacing-m",
        "2",
        "--tile-samples",
        "65",
        "--noise",
        "fbm",
        "--amplitude-m",
        "120",
        "--frequency",
        "0.015",
        "--seed",
        "7",
    ]);
    let graph = ws.write_json(
        "slope.json",
        &json!({
            "nodes": [
                {"id": "pts", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.05}},
                {"id": "sl", "type": "filter_slope", "params": {"max_degrees": 30.0}},
                {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "pine", "weight": 1.0}]}}
            ],
            "edges": [
                {"from": "pts", "to": "sl"},
                {"from": "sl", "to": "sp"}
            ]
        }),
    );
    ws.ok(&[
        "pcg",
        "graph-set",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "trees",
        "--input",
        graph.to_str().unwrap(),
    ]);
    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "trees",
        "--terrain",
        "hills",
        "--seed",
        "7",
    ]);
    let instances = ws.query_all(&proj, "trees", None);
    assert!(!instances.is_empty(), "expected some flat-enough instances");

    let pts: Vec<Value> = instances
        .iter()
        .map(|i| json!([i["position"][0], i["position"][1]]))
        .collect();
    let sample = ws.ok(&[
        "ops",
        "run",
        "terrain.sample",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        &json!({"terrain": "hills", "points": pts}).to_string(),
    ]);
    for (idx, s) in sample["result"]["samples"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let slope = s["slope_degrees"].as_f64().unwrap();
        assert!(
            slope <= 30.01,
            "instance {idx} has slope {slope} > 30.01 degrees"
        );
    }
}

#[test]
fn ac4_region_equals_global_subset() {
    let ws = Workspace::new();
    let proj_global = ws.init_project("global.formora");
    let proj_region = ws.init_project("region.formora");

    let graph_json = json!({
        "nodes": [
            {"id": "pts", "type": "surface_points", "params": {"mode": "poisson", "min_distance_m": 4.0}},
            {"id": "sl", "type": "filter_slope", "params": {"max_degrees": 45.0}},
            {"id": "nd", "type": "noise_density", "params": {"frequency": 0.03, "octaves": 3, "min_value": 0.2, "max_value": 1.0}},
            {"id": "al", "type": "align_to_normal", "params": {"strength": 0.7}},
            {"id": "rt", "type": "random_transform", "params": {"scale_min": 0.8, "scale_max": 1.3, "yaw_min_degrees": 0.0, "yaw_max_degrees": 360.0, "tilt_max_degrees": 8.0}},
            {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "oak", "weight": 2.0}, {"id": "birch", "weight": 1.0}]}}
        ],
        "edges": [
            {"from": "pts", "to": "sl"},
            {"from": "sl", "to": "nd"},
            {"from": "nd", "to": "al"},
            {"from": "al", "to": "rt"},
            {"from": "rt", "to": "sp"}
        ]
    });
    let graph_file = ws.write_json("forest.json", &graph_json);

    for p in [&proj_global, &proj_region] {
        ws.ok(&[
            "terrain",
            "create",
            "--project",
            p.to_str().unwrap(),
            "--id",
            "land",
            "--size-m",
            "256",
            "--spacing-m",
            "2",
            "--tile-samples",
            "65",
            "--noise",
            "fbm",
            "--amplitude-m",
            "40",
            "--seed",
            "7",
        ]);
        ws.ok(&[
            "pcg",
            "graph-set",
            "--project",
            p.to_str().unwrap(),
            "--graph",
            "forest",
            "--input",
            graph_file.to_str().unwrap(),
        ]);
    }

    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj_global.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "42",
    ]);
    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj_region.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "42",
        "--region",
        "0,0,64,64",
    ]);

    let global_sub = ws.query_all(&proj_global, "forest", Some("0,0,64,64"));
    let region_all = ws.query_all(&proj_region, "forest", None);
    assert!(!region_all.is_empty());
    assert_eq!(global_sub, region_all);
}

#[test]
fn ac5_threads_1_vs_8_identical_hashes() {
    let ws = Workspace::new();
    let p1 = ws.init_project("t1.formora");
    let p8 = ws.init_project("t8.formora");

    let graph_file = ws.write_json(
        "forest.json",
        &simple_spawn_graph(json!({"mode": "poisson", "min_distance_m": 3.0}), "pine"),
    );

    for p in [&p1, &p8] {
        ws.ok(&[
            "terrain",
            "create",
            "--project",
            p.to_str().unwrap(),
            "--id",
            "land",
            "--size-m",
            "256",
            "--spacing-m",
            "2",
            "--tile-samples",
            "65",
            "--noise",
            "fbm",
            "--amplitude-m",
            "25",
            "--seed",
            "5",
        ]);
        ws.ok(&[
            "pcg",
            "graph-set",
            "--project",
            p.to_str().unwrap(),
            "--graph",
            "forest",
            "--input",
            graph_file.to_str().unwrap(),
        ]);
    }

    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        p1.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "9",
        "--threads",
        "1",
    ]);
    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        p8.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "9",
        "--threads",
        "8",
    ]);

    let h1 = chunk_hashes(&ws.doc(&p1), "forest");
    let h8 = chunk_hashes(&ws.doc(&p8), "forest");
    assert!(!h1.is_empty());
    assert_eq!(h1, h8);
}

#[test]
fn ac6_terrain_edit_preserves_distant_chunk_hashes() {
    let ws = Workspace::new();
    let proj = ws.init_project("inc.formora");
    // 512x512 m: 4x4 terrain tiles of 128 m each, 8x8 PCG chunks of 64 m each.
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "land",
        "--size-m",
        "512",
        "--spacing-m",
        "2",
        "--tile-samples",
        "65",
        "--noise",
        "fbm",
        "--amplitude-m",
        "30",
        "--seed",
        "7",
    ]);
    let graph_file = ws.write_json(
        "forest.json",
        &simple_spawn_graph(json!({"mode": "poisson", "min_distance_m": 6.0}), "tree"),
    );
    ws.ok(&[
        "pcg",
        "graph-set",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--input",
        graph_file.to_str().unwrap(),
    ]);
    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "7",
    ]);
    let before = chunk_hashes(&ws.doc(&proj), "forest");
    assert!(before.len() >= 16);

    // Sculpt inside tile (0,0) covering [-256, -128] x [-256, -128].
    ws.ok(&[
        "terrain",
        "sculpt",
        "--project",
        proj.to_str().unwrap(),
        "--terrain",
        "land",
        "--mode",
        "raise",
        "--center",
        "-200,-200",
        "--radius-m",
        "12",
        "--amount-m",
        "10",
    ]);
    let regen = ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "7",
    ]);
    let after = chunk_hashes(&ws.doc(&proj), "forest");
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );

    let mut changed = 0usize;
    let mut unchanged_far = 0usize;
    for (key, old_hash) in &before {
        let new_hash = &after[key];
        let mut parts = key.split(',');
        let cx: i32 = parts.next().unwrap().parse().unwrap();
        let cy: i32 = parts.next().unwrap().parse().unwrap();
        if old_hash != new_hash {
            changed += 1;
        }
        // Chunks strictly in positive quadrant [0, 256] are >128 m away from dirty tile (0,0).
        if cx >= 0 && cy >= 0 {
            assert_eq!(
                old_hash, new_hash,
                "distant chunk {key} should not change hash after sculpting (-200,-200)"
            );
            unchanged_far += 1;
        }
    }
    assert!(
        changed >= 1,
        "expected at least one chunk near sculpt to change"
    );
    assert!(unchanged_far >= 4, "expected distant chunks to be checked");
    assert!(
        regen["result"]["reused_chunks"].as_u64().unwrap() > 0,
        "expected incremental reuse of unchanged chunks: {regen}"
    );
}

#[test]
fn ac7_cycle_unknown_node_and_type_mismatch() {
    let ws = Workspace::new();
    let proj = ws.init_project("err.formora");
    let p = proj.to_str().unwrap();
    let rev_before = ws.doc(&proj)["revision"].as_u64().unwrap();

    // Cycle -> pcg.cycle, revision unchanged.
    let cycle = ws.write_json(
        "cycle.json",
        &json!({
            "nodes": [
                {"id": "a", "type": "filter_slope", "params": {"max_degrees": 30.0}},
                {"id": "b", "type": "filter_height", "params": {"min_m": 0.0}}
            ],
            "edges": [
                {"from": "a", "to": "b"},
                {"from": "b", "to": "a"}
            ]
        }),
    );
    ws.err(
        &[
            "pcg",
            "graph-set",
            "--project",
            p,
            "--graph",
            "bad_cycle",
            "--input",
            cycle.to_str().unwrap(),
        ],
        "pcg.cycle",
    );
    assert_eq!(ws.doc(&proj)["revision"].as_u64().unwrap(), rev_before);

    // Unknown node -> pcg.unknown_node.
    let unknown = ws.write_json(
        "unknown.json",
        &json!({
            "nodes": [
                {"id": "n1", "type": "magic_sparkles", "params": {}}
            ],
            "edges": []
        }),
    );
    ws.err(
        &[
            "pcg",
            "graph-set",
            "--project",
            p,
            "--graph",
            "bad_unknown",
            "--input",
            unknown.to_str().unwrap(),
        ],
        "pcg.unknown_node",
    );
    assert_eq!(ws.doc(&proj)["revision"].as_u64().unwrap(), rev_before);

    // Type mismatch -> pcg.type_mismatch naming offending node.
    let mismatch = ws.write_json(
        "mismatch.json",
        &json!({
            "nodes": [
                {"id": "pts", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.1}},
                {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "t", "weight": 1.0}]}},
                {"id": "fl", "type": "filter_slope", "params": {"max_degrees": 30.0}}
            ],
            "edges": [
                {"from": "pts", "to": "sp"},
                {"from": "sp", "to": "fl"}
            ]
        }),
    );
    let err = ws.err(
        &[
            "pcg",
            "graph-set",
            "--project",
            p,
            "--graph",
            "bad_type",
            "--input",
            mismatch.to_str().unwrap(),
        ],
        "pcg.type_mismatch",
    );
    let err_str = err.to_string();
    assert!(
        err_str.contains("fl"),
        "expected offending node 'fl' in error: {err}"
    );
    assert_eq!(ws.doc(&proj)["revision"].as_u64().unwrap(), rev_before);
}

#[test]
fn ac8_instance_limit_aborts_without_writing() {
    let ws = Workspace::new();
    let proj = ws.init_project("lim.formora");
    create_flat_plane_mesh(&ws, &proj, "plane", 100.0);
    let graph = ws.write_json(
        "jitter.json",
        &simple_spawn_graph(json!({"mode": "jitter_grid", "density": 0.1}), "tree"),
    );
    ws.ok(&[
        "pcg",
        "graph-set",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--input",
        graph.to_str().unwrap(),
    ]);
    let rev_before = ws.doc(&proj)["revision"].as_u64().unwrap();
    ws.err(
        &[
            "pcg",
            "generate",
            "--project",
            proj.to_str().unwrap(),
            "--graph",
            "forest",
            "--mesh",
            "plane",
            "--seed",
            "7",
            "--instance-limit",
            "100",
        ],
        "pcg.instance_limit",
    );
    assert_eq!(ws.doc(&proj)["revision"].as_u64().unwrap(), rev_before);
    let q = ws.ok(&[
        "pcg",
        "query",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
    ]);
    assert_eq!(q["result"]["total"].as_u64().unwrap(), 0);
}

#[test]
fn exclusion_shapes_corridor_and_clear() {
    let ws = Workspace::new();
    let proj = ws.init_project("excl.formora");
    create_flat_plane_mesh(&ws, &proj, "plane", 100.0);

    // Register a road exclusion corridor directly in scene.exclusion_shapes (as #187 will).
    let mut doc = ws.doc(&proj);
    doc["exclusion_shapes"] = json!({
        "road_main": {
            "kind": "corridor",
            "points": [[-50.0, 0.0], [50.0, 0.0]],
            "half_width_m": 6.0
        }
    });
    ws.store_doc(&proj, &doc);

    let graph = ws.write_json(
        "forest.json",
        &json!({
            "nodes": [
                {"id": "p1", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.1}},
                {"id": "p2", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.05}},
                {"id": "mg", "type": "merge"},
                {"id": "ex_box", "type": "exclude_shape", "params": {
                    "shape": {"kind": "box", "center": [25.0, 25.0], "half_extents": [10.0, 10.0]}
                }},
                {"id": "ex_all", "type": "exclude_shape", "params": {"shape_id": "*"}},
                {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "oak", "weight": 3.0}, {"id": "rock", "weight": 1.0}]}}
            ],
            "edges": [
                {"from": "p1", "to": "mg"},
                {"from": "p2", "to": "mg"},
                {"from": "mg", "to": "ex_box"},
                {"from": "ex_box", "to": "ex_all"},
                {"from": "ex_all", "to": "sp"}
            ]
        }),
    );
    ws.ok(&[
        "pcg",
        "graph-set",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--input",
        graph.to_str().unwrap(),
    ]);
    ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--mesh",
        "plane",
        "--seed",
        "1",
    ]);

    let instances = ws.query_all(&proj, "forest", None);
    assert!(!instances.is_empty());
    let mut saw_oak = false;
    let mut saw_rock = false;
    for inst in &instances {
        let x = inst["position"][0].as_f64().unwrap();
        let y = inst["position"][1].as_f64().unwrap();
        assert!(y.abs() > 6.0, "instance inside road corridor: ({x}, {y})");
        assert!(
            !((15.0..=35.0).contains(&x) && (15.0..=35.0).contains(&y)),
            "instance inside inline box exclusion: ({x}, {y})"
        );
        match inst["prototype"].as_str().unwrap() {
            "oak" => saw_oak = true,
            "rock" => saw_rock = true,
            other => panic!("unexpected prototype {other}"),
        }
    }
    assert!(saw_oak && saw_rock, "expected both weighted prototypes");

    // Prototype filter.
    let rocks = ws.ok(&[
        "pcg",
        "query",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--prototype",
        "rock",
    ]);
    assert!(rocks["result"]["total"].as_u64().unwrap() > 0);
    for inst in rocks["result"]["instances"].as_array().unwrap() {
        assert_eq!(inst["prototype"], "rock");
    }

    // Clear removes generated instances while keeping the graph.
    ws.ok(&[
        "pcg",
        "clear",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
    ]);
    let after_clear = ws.ok(&[
        "pcg",
        "query",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
    ]);
    assert_eq!(after_clear["result"]["total"].as_u64().unwrap(), 0);
    assert!(ws.doc(&proj)["pcg_graphs"].get("forest").is_some());
}

#[test]
fn regression_full_generate_after_partial_region_recomputes_all_chunks() {
    let ws = Workspace::new();
    let proj_fresh = ws.init_project("fresh.formora");
    let proj_seq = ws.init_project("seq.formora");
    let graph_file = ws.write_json(
        "forest.json",
        &simple_spawn_graph(json!({"mode": "jitter_grid", "density": 0.01}), "tree"),
    );

    for p in [&proj_fresh, &proj_seq] {
        ws.ok(&[
            "terrain",
            "create",
            "--project",
            p.to_str().unwrap(),
            "--id",
            "land",
            "--size-m",
            "256",
            "--spacing-m",
            "2",
            "--tile-samples",
            "65",
            "--noise",
            "fbm",
            "--amplitude-m",
            "10",
            "--seed",
            "7",
        ]);
        ws.ok(&[
            "pcg",
            "graph-set",
            "--project",
            p.to_str().unwrap(),
            "--graph",
            "forest",
            "--input",
            graph_file.to_str().unwrap(),
        ]);
    }

    let fresh = ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj_fresh.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "7",
    ]);
    let fresh_count = fresh["result"]["instance_count"].as_u64().unwrap();

    let partial = ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj_seq.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "7",
        "--region",
        "0,0,64,64",
    ]);
    assert!(partial["result"]["instance_count"].as_u64().unwrap() < fresh_count);

    let full_after_partial = ws.ok(&[
        "pcg",
        "generate",
        "--project",
        proj_seq.to_str().unwrap(),
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "7",
    ]);
    assert_eq!(
        full_after_partial["result"]["instance_count"]
            .as_u64()
            .unwrap(),
        fresh_count,
        "full generate after partial --region must recompute all chunks"
    );
    assert_eq!(
        chunk_hashes(&ws.doc(&proj_seq), "forest"),
        chunk_hashes(&ws.doc(&proj_fresh), "forest")
    );
}

#[test]
fn regression_tiny_chunk_size_rejected_before_allocation() {
    let ws = Workspace::new();
    let proj = ws.init_project("chunkcap.formora");
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "land",
        "--size-m",
        "128",
        "--spacing-m",
        "2",
        "--tile-samples",
        "65",
        "--noise",
        "fbm",
        "--amplitude-m",
        "5",
        "--seed",
        "1",
    ]);
    let graph_file = ws.write_json(
        "forest.json",
        &simple_spawn_graph(json!({"mode": "jitter_grid", "density": 0.001}), "tree"),
    );
    ws.ok(&[
        "pcg",
        "graph-set",
        "--project",
        proj.to_str().unwrap(),
        "--graph",
        "forest",
        "--input",
        graph_file.to_str().unwrap(),
    ]);
    // Both 0.25 (263,169 chunks) and 0.001 (~1.6e10 chunks) exceed MAX_PCG_CHUNKS (65,536).
    for chunk_size in ["0.25", "0.001"] {
        let err = ws.err(
            &[
                "pcg",
                "generate",
                "--project",
                proj.to_str().unwrap(),
                "--graph",
                "forest",
                "--terrain",
                "land",
                "--seed",
                "1",
                "--chunk-size-m",
                chunk_size,
            ],
            "pcg.invalid_parameter",
        );
        assert_eq!(err["error"]["path"], "/chunk_size_m");
    }
}
