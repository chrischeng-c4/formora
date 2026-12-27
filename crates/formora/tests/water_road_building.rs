//! Integration tests for #187: water bodies, roads, and procedural buildings.
use serde_json::{Value, json};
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
            "formora-wrb-test-{}-{}",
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

    fn doc(&self, project: &Path) -> Value {
        let bytes = fs::read(project.join("project.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn terrain_all_tile_hashes(doc: &Value, terrain_id: &str) -> BTreeMap<String, String> {
    let t = &doc["terrains"][terrain_id];
    let mut out = BTreeMap::new();
    if let Some(comp) = t["composite_tiles"].as_object() {
        for (k, v) in comp {
            out.insert(format!("composite:{k}"), v.as_str().unwrap().to_owned());
        }
    }
    if let Some(layers) = t["height_layers"].as_array() {
        for layer in layers {
            let name = layer["name"].as_str().unwrap();
            if let Some(tiles) = layer["tiles"].as_object() {
                for (k, v) in tiles {
                    out.insert(format!("layer:{name}:{k}"), v.as_str().unwrap().to_owned());
                }
            }
        }
    }
    if let Some(mats) = t["material_layers"].as_object() {
        for (name, layer) in mats {
            if let Some(tiles) = layer["tiles"].as_object() {
                for (k, v) in tiles {
                    out.insert(
                        format!("material:{name}:{k}"),
                        v.as_str().unwrap().to_owned(),
                    );
                }
            }
        }
    }
    out
}

fn point_to_segment_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-24 {
        return ((p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2)).sqrt();
    }
    let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len_sq).clamp(0.0, 1.0);
    let cx = a[0] + t * abx;
    let cy = a[1] + t * aby;
    ((p[0] - cx).powi(2) + (p[1] - cy).powi(2)).sqrt()
}

// ---- AC 1: Gerstner deep-water dispersion period ----

#[test]
fn ac1_single_wave_period_and_height_repeat() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    let created = ws.ok(&[
        "water",
        "create",
        "--project",
        ps,
        "--id",
        "sea",
        "--kind",
        "ocean",
        "--level-m",
        "0",
        "--waves",
        r#"[{"length_m":100,"amplitude_m":1,"direction_degrees":0}]"#,
    ]);
    let period = created["result"]["dominant_period_s"].as_f64().unwrap();
    assert!(
        (period - 8.0044).abs() <= 0.01,
        "expected period ~8.00 s +- 0.01, got {period}"
    );

    // Check height repeats within <= 1e-3 m between t and t + 8.004 across multiple t values.
    for t in [0.0, 1.25, 2.0, 3.7] {
        let t_str = t.to_string();
        let t2_str = (t + 8.004).to_string();
        let s1 = ws.ok(&[
            "water",
            "sample",
            "--project",
            ps,
            "--water",
            "sea",
            "--points",
            "[[0,0],[17.5,3.2],[42.0,-9.1]]",
            "--time-s",
            &t_str,
        ]);
        let s2 = ws.ok(&[
            "water",
            "sample",
            "--project",
            ps,
            "--water",
            "sea",
            "--points",
            "[[0,0],[17.5,3.2],[42.0,-9.1]]",
            "--time-s",
            &t2_str,
        ]);
        let arr1 = s1["result"]["samples"].as_array().unwrap();
        let arr2 = s2["result"]["samples"].as_array().unwrap();
        assert_eq!(arr1.len(), arr2.len());
        for (a, b) in arr1.iter().zip(arr2.iter()) {
            let h1 = a["height_m"].as_f64().unwrap();
            let h2 = b["height_m"].as_f64().unwrap();
            assert!(
                (h1 - h2).abs() <= 1e-3,
                "at t={t}: h1={h1}, h2={h2}, diff={}",
                (h1 - h2).abs()
            );
        }
    }
    // Verify wave actually oscillates (not flat).
    let s_t0 = ws.ok(&[
        "water",
        "sample",
        "--project",
        ps,
        "--water",
        "sea",
        "--points",
        "[[0,0]]",
        "--time-s",
        "0",
    ]);
    let s_t4 = ws.ok(&[
        "water",
        "sample",
        "--project",
        ps,
        "--water",
        "sea",
        "--points",
        "[[0,0]]",
        "--time-s",
        "4.002",
    ]);
    let h0 = s_t0["result"]["samples"][0]["height_m"].as_f64().unwrap();
    let h4 = s_t4["result"]["samples"][0]["height_m"].as_f64().unwrap();
    assert!(
        (h0 - h4).abs() > 1.5,
        "wave should oscillate: h0={h0}, h4={h4}"
    );
}

// ---- AC 2: Zero amplitude water is exact level_m with upward normal ----

#[test]
fn ac2_zero_amplitude_water_is_flat_with_upward_normal() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    ws.ok(&[
        "water",
        "create",
        "--project",
        ps,
        "--id",
        "calm_lake",
        "--kind",
        "lake",
        "--level-m",
        "12.5",
        "--waves",
        r#"[{"length_m":50,"amplitude_m":0,"direction_degrees":30}]"#,
    ]);
    ws.ok(&[
        "water",
        "create",
        "--project",
        ps,
        "--id",
        "empty_sea",
        "--kind",
        "ocean",
        "--level-m",
        "-3.25",
    ]);

    for (wid, expected_z) in [("calm_lake", 12.5), ("empty_sea", -3.25)] {
        let sampled = ws.ok(&[
            "water",
            "sample",
            "--project",
            ps,
            "--water",
            wid,
            "--points",
            "[[0,0],[15.3,-27.8],[-100,200]]",
            "--time-s",
            "5.5",
        ]);
        for s in sampled["result"]["samples"].as_array().unwrap() {
            let h = s["height_m"].as_f64().unwrap();
            let n = s["normal"].as_array().unwrap();
            assert!(
                (h - expected_z).abs() <= 1e-9,
                "{wid}: h={h} expected={expected_z}"
            );
            assert!(
                (n[0].as_f64().unwrap() - 0.0).abs() <= 1e-9,
                "{wid}: n={n:?}"
            );
            assert!(
                (n[1].as_f64().unwrap() - 0.0).abs() <= 1e-9,
                "{wid}: n={n:?}"
            );
            assert!(
                (n[2].as_f64().unwrap() - 1.0).abs() <= 1e-9,
                "{wid}: n={n:?}"
            );
        }
    }
}

// ---- AC 3: Uphill river fails with water.uphill, wave steepness & limits ----

#[test]
fn ac3_uphill_river_rejected_and_wave_limits_enforced() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    let rev_before = ws.doc(&p)["revision"].as_u64().unwrap();
    ws.err(
        &[
            "water",
            "create",
            "--project",
            ps,
            "--id",
            "bad_river",
            "--kind",
            "river",
            "--points",
            "[[0,0,10],[50,0,5],[100,0,8]]",
            "--width-m",
            "6",
        ],
        "water.uphill",
    );
    assert_eq!(ws.doc(&p)["revision"].as_u64().unwrap(), rev_before);

    // Valid downhill river (including flat downstream plateau) succeeds.
    ws.ok(&[
        "water",
        "create",
        "--project",
        ps,
        "--id",
        "good_river",
        "--kind",
        "river",
        "--points",
        "[[0,0,10],[50,0,5],[100,0,5]]",
        "--width-m",
        "6",
    ]);
    let rs = ws.ok(&[
        "water",
        "sample",
        "--project",
        ps,
        "--water",
        "good_river",
        "--points",
        "[[0,0],[50,0],[100,0]]",
    ]);
    let h0 = rs["result"]["samples"][0]["height_m"].as_f64().unwrap();
    let h1 = rs["result"]["samples"][1]["height_m"].as_f64().unwrap();
    let h2 = rs["result"]["samples"][2]["height_m"].as_f64().unwrap();
    assert!((h0 - 10.0).abs() <= 1e-6);
    assert!((h1 - 5.0).abs() <= 1e-6);
    assert!((h2 - 5.0).abs() <= 1e-6);

    // Wave too steep (amplitude * k > 1.0).
    ws.err(
        &[
            "water",
            "create",
            "--project",
            ps,
            "--id",
            "steep1",
            "--kind",
            "ocean",
            "--waves",
            r#"[{"length_m":10,"amplitude_m":2.0,"direction_degrees":0}]"#,
        ],
        "water.wave_too_steep",
    );

    // Cumulative explicit Gerstner steepness > 1.0.
    ws.err(
        &[
            "water",
            "create",
            "--project",
            ps,
            "--id",
            "steep2",
            "--kind",
            "ocean",
            "--waves",
            r#"[{"length_m":20,"amplitude_m":2.0,"direction_degrees":0,"steepness":1.0},{"length_m":20,"amplitude_m":2.0,"direction_degrees":45,"steepness":1.0}]"#,
        ],
        "water.wave_too_steep",
    );

    // > 32 waves rejected.
    let too_many: Vec<Value> = (0..33)
        .map(|i| json!({"length_m": 100.0 + i as f64, "amplitude_m": 0.01, "direction_degrees": i as f64}))
        .collect();
    let too_many_str = serde_json::to_string(&too_many).unwrap();
    ws.err(
        &[
            "water",
            "create",
            "--project",
            ps,
            "--id",
            "too_many",
            "--kind",
            "ocean",
            "--waves",
            &too_many_str,
        ],
        "water.invalid_parameter",
    );

    // Unknown water ID.
    ws.err(
        &[
            "water",
            "sample",
            "--project",
            ps,
            "--water",
            "nonexistent",
            "--points",
            "[[0,0]]",
        ],
        "water.not_found",
    );
}

// ---- AC 4: Straight 200m x 8m road length & projected area ----

#[test]
fn ac4_straight_road_length_and_projected_area() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    ws.ok(&[
        "terrain",
        "create",
        "--project",
        ps,
        "--id",
        "land",
        "--size-m",
        "512",
        "--spacing-m",
        "2",
        "--tile-samples",
        "129",
        "--noise",
        "fbm",
        "--amplitude-m",
        "20",
        "--seed",
        "3",
    ]);

    let road = ws.ok(&[
        "road",
        "create",
        "--project",
        ps,
        "--terrain",
        "land",
        "--id",
        "straight",
        "--points",
        "[[0,0],[200,0]]",
        "--width-m",
        "8",
    ]);
    let length = road["result"]["centerline_length_m"].as_f64().unwrap();
    let area = road["result"]["projected_area_m2"].as_f64().unwrap();
    assert!(
        (length - 200.0).abs() <= 0.01,
        "expected length 200.0 +- 0.01, got {length}"
    );
    assert!(
        (area - 1600.0).abs() <= 1.6,
        "expected area 1600.0 +- 0.1%, got {area}"
    );
    let doc = ws.doc(&p);
    assert!(doc["entities"]["straight"].is_object());
    assert!(doc["mesh_assets"]["straight"].is_object());
}

// ---- AC 5: Terrain leveling under road deck and bit-identical restoration on remove & undo ----

#[test]
fn ac5_road_levels_terrain_and_remove_undo_restore_exact_hashes() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    ws.ok(&[
        "terrain",
        "create",
        "--project",
        ps,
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
        "80",
        "--seed",
        "7",
    ]);
    let before_hashes = terrain_all_tile_hashes(&ws.doc(&p), "land");

    let created = ws.ok(&[
        "road",
        "create",
        "--project",
        ps,
        "--terrain",
        "land",
        "--id",
        "main",
        "--points",
        "[[-150,0,10],[0,20,10],[150,0,10]]",
        "--width-m",
        "8",
        "--falloff-m",
        "4",
    ]);
    let after_hashes = terrain_all_tile_hashes(&ws.doc(&p), "land");
    assert_ne!(
        before_hashes, after_hashes,
        "road should modify terrain tiles"
    );

    // Sample points along the road deck centerline and edges (-3.9, 0, +3.9 off centerline).
    let sample_pts = created["result"]["deck_check_points"].clone();
    assert!(sample_pts.as_array().is_some());
    let xy_pts: Vec<[f64; 2]> = sample_pts
        .as_array()
        .unwrap()
        .iter()
        .map(|p| [p[0].as_f64().unwrap(), p[1].as_f64().unwrap()])
        .collect();
    let sampled = ws.ok(&[
        "terrain",
        "sample",
        "--project",
        ps,
        "--terrain",
        "land",
        "--points",
        &serde_json::to_string(&xy_pts).unwrap(),
    ]);
    for (expected, got) in sample_pts
        .as_array()
        .unwrap()
        .iter()
        .zip(sampled["result"]["samples"].as_array().unwrap().iter())
    {
        let road_z = expected[2].as_f64().unwrap();
        let terrain_z = got["height_m"].as_f64().unwrap();
        assert!(
            (terrain_z - road_z).abs() <= 0.05,
            "terrain_z={terrain_z} vs road_z={road_z} (diff={}) at ({}, {})",
            (terrain_z - road_z).abs(),
            expected[0],
            expected[1]
        );
    }

    // Undo restores exact pre-road hashes.
    ws.ok(&["history", "undo", "--project", ps]);
    assert_eq!(terrain_all_tile_hashes(&ws.doc(&p), "land"), before_hashes);

    // Re-create and remove via road.remove -> bit-identical pre-road hashes!
    ws.ok(&[
        "road",
        "create",
        "--project",
        ps,
        "--terrain",
        "land",
        "--id",
        "main",
        "--points",
        "[[-150,0,10],[0,20,10],[150,0,10]]",
        "--width-m",
        "8",
        "--falloff-m",
        "4",
    ]);
    ws.ok(&["road", "remove", "--project", ps, "--id", "main"]);
    let doc_after_rm = ws.doc(&p);
    assert_eq!(
        terrain_all_tile_hashes(&doc_after_rm, "land"),
        before_hashes
    );
    assert!(doc_after_rm["entities"].get("main").is_none());
    assert!(doc_after_rm["mesh_assets"].get("main").is_none());
    assert!(
        doc_after_rm
            .get("exclusion_shapes")
            .and_then(|m| m.get("road-main"))
            .is_none()
    );

    // Removing missing road returns road.not_found.
    ws.err(
        &["road", "remove", "--project", ps, "--id", "main"],
        "road.not_found",
    );
}

// ---- AC 6: PCG exclusion zone contains 0 instances ----

#[test]
fn ac6_pcg_places_zero_instances_inside_road_exclusion_zone() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    ws.ok(&[
        "terrain",
        "create",
        "--project",
        ps,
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
        "15",
        "--seed",
        "7",
    ]);

    ws.ok(&[
        "road",
        "create",
        "--project",
        ps,
        "--terrain",
        "land",
        "--id",
        "main",
        "--points",
        "[[-100,0],[0,25],[100,0]]",
        "--width-m",
        "8",
        "--falloff-m",
        "4",
    ]);

    let doc = ws.doc(&p);
    let corridor = &doc["exclusion_shapes"]["road-main"];
    assert_eq!(corridor["kind"], "corridor", "{corridor}");
    let half_w = corridor["half_width_m"].as_f64().unwrap();
    let pts: Vec<[f64; 2]> = corridor["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| [v[0].as_f64().unwrap(), v[1].as_f64().unwrap()])
        .collect();

    let graph = json!({
        "nodes": [
            {"id": "src", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.05}},
            {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "pine", "weight": 1.0}]}}
        ],
        "edges": [
            {"from": "src", "to": "sp"}
        ]
    });
    let graph_path = ws.path("forest.json");
    fs::write(&graph_path, serde_json::to_vec(&graph).unwrap()).unwrap();

    ws.ok(&[
        "pcg",
        "graph-set",
        "--project",
        ps,
        "--graph",
        "forest",
        "--input",
        graph_path.to_str().unwrap(),
    ]);
    let gen_res = ws.ok(&[
        "pcg",
        "generate",
        "--project",
        ps,
        "--graph",
        "forest",
        "--terrain",
        "land",
        "--seed",
        "7",
    ]);
    let total = gen_res["result"]["instance_count"].as_u64().unwrap();
    assert!(
        total > 500,
        "expected substantial forest instances, got {total}"
    );

    let queried = ws.ok(&[
        "pcg",
        "query",
        "--project",
        ps,
        "--graph",
        "forest",
        "--limit",
        "10000",
    ]);
    let instances = queried["result"]["instances"].as_array().unwrap();
    assert_eq!(instances.len() as u64, total);
    let mut inside = 0usize;
    for inst in instances {
        let pos = inst["position"].as_array().unwrap();
        let xy = [pos[0].as_f64().unwrap(), pos[1].as_f64().unwrap()];
        let min_d = pts
            .windows(2)
            .map(|w| point_to_segment_dist(xy, w[0], w[1]))
            .fold(f64::INFINITY, f64::min);
        if min_d <= half_w - 1e-4 {
            inside += 1;
        }
    }
    assert_eq!(
        inside, 0,
        "found {inside} PCG instances inside road exclusion zone"
    );
}

// ---- AC 7: Building watertight closed manifold volume & Euler characteristic ----

#[test]
fn ac7_building_flat_gable_concave_and_openings_manifold_volume() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    // Exact AC 7: 10 x 8 m, 3 floors x 3 m, flat roof, no openings.
    let flat = ws.ok(&[
        "building",
        "create",
        "--project",
        ps,
        "--id",
        "b_flat",
        "--footprint",
        "[[0,0],[10,0],[10,8],[0,8]]",
        "--floors",
        "3",
        "--floor-height-m",
        "3",
        "--roof",
        "flat",
        "--seed",
        "7",
    ]);
    let vol = flat["result"]["volume_m3"].as_f64().unwrap();
    let euler = flat["result"]["euler_characteristic"].as_i64().unwrap();
    let non_manifold = flat["result"]["non_manifold_edges"].as_u64().unwrap();
    assert!(
        (vol - 720.0).abs() <= 1e-6,
        "expected volume 720.0 +- 1e-6, got {vol}"
    );
    assert_eq!(euler, 2, "expected Euler characteristic 2, got {euler}");
    assert_eq!(non_manifold, 0, "expected 0 non-manifold edges");

    // Gable roof: exact box + triangular prism volume.
    let gable = ws.ok(&[
        "building",
        "create",
        "--project",
        ps,
        "--id",
        "b_gable",
        "--footprint",
        "[[20,0],[30,0],[30,8],[20,8]]",
        "--floors",
        "2",
        "--floor-height-m",
        "3",
        "--roof",
        "gable",
        "--ridge-height-m",
        "2.5",
        "--seed",
        "7",
    ]);
    let g_vol = gable["result"]["volume_m3"].as_f64().unwrap();
    let expected_g = 10.0 * 8.0 * 6.0 + 0.5 * 10.0 * 8.0 * 2.5;
    assert!(
        (g_vol - expected_g).abs() <= 1e-6,
        "expected gable volume {expected_g}, got {g_vol}"
    );
    assert_eq!(gable["result"]["euler_characteristic"].as_i64().unwrap(), 2);
    assert_eq!(gable["result"]["non_manifold_edges"].as_u64().unwrap(), 0);

    // Modular openings (recessed door + windows) keep closed genus-0 manifold topology.
    let opened = ws.ok(&[
        "building",
        "create",
        "--project",
        ps,
        "--id",
        "b_open",
        "--footprint",
        "[[40,0],[52,0],[52,10],[40,10]]",
        "--floors",
        "2",
        "--floor-height-m",
        "3",
        "--roof",
        "flat",
        "--wall-thickness-m",
        "0.3",
        "--openings",
        r#"{"door":true,"windows_per_wall":2}"#,
        "--seed",
        "7",
    ]);
    assert_eq!(
        opened["result"]["euler_characteristic"].as_i64().unwrap(),
        2
    );
    assert_eq!(opened["result"]["non_manifold_edges"].as_u64().unwrap(), 0);
    assert!(opened["result"]["volume_m3"].as_f64().unwrap() < 12.0 * 10.0 * 6.0);

    // Concave L-shape footprint (CW winding to verify auto-CCW normalization).
    let l_shape = ws.ok(&[
        "building",
        "create",
        "--project",
        ps,
        "--id",
        "b_l",
        "--footprint",
        "[[60,0],[60,10],[65,10],[65,4],[70,4],[70,0]]",
        "--floors",
        "1",
        "--floor-height-m",
        "4",
        "--roof",
        "flat",
        "--seed",
        "1",
    ]);
    // Area = 5*10 + 5*4 = 70 m^2, volume = 280 m^3.
    let l_vol = l_shape["result"]["volume_m3"].as_f64().unwrap();
    assert!((l_vol - 280.0).abs() <= 1e-6, "expected 280.0, got {l_vol}");
    assert_eq!(
        l_shape["result"]["euler_characteristic"].as_i64().unwrap(),
        2
    );
    assert_eq!(l_shape["result"]["non_manifold_edges"].as_u64().unwrap(), 0);
}

// ---- AC 8: Invalid footprints and parameters rejected ----

#[test]
fn ac8_invalid_building_footprints_and_parameters_rejected() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    for (id, fp) in [
        ("bowtie", "[[0,0],[10,10],[10,0],[0,10]]"),
        ("too_few", "[[0,0],[10,0]]"),
        ("collinear", "[[0,0],[5,0],[10,0]]"),
        ("dup_consec", "[[0,0],[10,0],[10,0],[10,8],[0,8]]"),
        ("dup_wrap", "[[0,0],[10,0],[10,8],[0,0]]"),
    ] {
        ws.err(
            &[
                "building",
                "create",
                "--project",
                ps,
                "--id",
                id,
                "--footprint",
                fp,
                "--floors",
                "2",
                "--floor-height-m",
                "3",
            ],
            "building.invalid_footprint",
        );
    }

    // Floor bounds 1..=200.
    for floors in ["0", "201"] {
        ws.err(
            &[
                "building",
                "create",
                "--project",
                ps,
                "--id",
                "bad_floors",
                "--footprint",
                "[[0,0],[10,0],[10,8],[0,8]]",
                "--floors",
                floors,
                "--floor-height-m",
                "3",
            ],
            "building.invalid_parameter",
        );
    }

    ws.err(
        &[
            "building",
            "create",
            "--project",
            ps,
            "--id",
            "bad_h",
            "--footprint",
            "[[0,0],[10,0],[10,8],[0,8]]",
            "--floors",
            "1",
            "--floor-height-m",
            "0",
        ],
        "building.invalid_parameter",
    );
}

// ---- Determinism across two fresh projects (Epic #8 steps 4-6) ----

#[test]
fn epic8_steps_4_to_6_deterministic_across_projects() {
    let ws = Workspace::new();
    let run_pipeline = |name: &str| -> Value {
        let p = ws.init_project(name);
        let ps = p.to_str().unwrap();
        ws.ok(&[
            "terrain",
            "create",
            "--project",
            ps,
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
            "water",
            "create",
            "--project",
            ps,
            "--id",
            "sea",
            "--kind",
            "ocean",
            "--level-m",
            "0",
        ]);
        ws.ok(&[
            "road",
            "create",
            "--project",
            ps,
            "--terrain",
            "land",
            "--id",
            "main",
            "--points",
            "[[-80,0],[0,20],[80,0]]",
            "--width-m",
            "8",
        ]);
        ws.ok(&[
            "building",
            "create",
            "--project",
            ps,
            "--id",
            "house",
            "--footprint",
            "[[0,40],[10,40],[10,48],[0,48]]",
            "--floors",
            "3",
            "--floor-height-m",
            "3",
            "--seed",
            "7",
        ]);
        ws.doc(&p)
    };

    let d1 = run_pipeline("p1.formora");
    let d2 = run_pipeline("p2.formora");
    assert_eq!(
        d1, d2,
        "two runs with identical inputs must produce identical project.json"
    );
}

// ---- Regression tests for review #328 ----

#[test]
fn regression_328_building_bounds_and_height_overflow() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    // Unbounded windows_per_wall rejected cleanly before allocation.
    let err = ws.err(
        &[
            "building",
            "create",
            "--project",
            ps,
            "--id",
            "b_many_win",
            "--footprint",
            "[[0,0],[10,0],[10,8],[0,8]]",
            "--floors",
            "1",
            "--floor-height-m",
            "3",
            "--openings",
            r#"{"windows_per_wall":4294967295}"#,
        ],
        "building.invalid_parameter",
    );
    assert_eq!(err["error"]["path"], "/openings/windows_per_wall");

    // Footprint exceeding MAX_FOOTPRINT_VERTICES (1024) rejected cleanly.
    let n = 1025_usize;
    let pts: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let a = (i as f64) * 2.0 * std::f64::consts::PI / (n as f64);
            [50.0 + 10.0 * a.cos(), 50.0 + 10.0 * a.sin()]
        })
        .collect();
    ws.err(
        &[
            "building",
            "create",
            "--project",
            ps,
            "--id",
            "b_many_verts",
            "--footprint",
            &serde_json::to_string(&pts).unwrap(),
            "--floors",
            "1",
            "--floor-height-m",
            "3",
        ],
        "building.invalid_footprint",
    );

    // Height overflow to INFINITY rejected cleanly.
    ws.err(
        &[
            "building",
            "create",
            "--project",
            ps,
            "--id",
            "b_inf_h",
            "--footprint",
            "[[0,0],[10,0],[10,8],[0,8]]",
            "--floors",
            "2",
            "--floor-height-m",
            "1e308",
        ],
        "building.invalid_parameter",
    );
    ws.err(
        &[
            "building",
            "create",
            "--project",
            ps,
            "--id",
            "b_inf_ridge",
            "--footprint",
            "[[0,0],[10,0],[10,8],[0,8]]",
            "--floors",
            "1",
            "--floor-height-m",
            "1e308",
            "--roof",
            "gable",
            "--ridge-height-m",
            "1e308",
        ],
        "building.invalid_parameter",
    );
}

#[test]
fn regression_328_water_tiny_wavelength_non_finite_rejected() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    ws.err(
        &[
            "water",
            "create",
            "--project",
            ps,
            "--id",
            "tiny_wl",
            "--kind",
            "ocean",
            "--waves",
            r#"[{"length_m":1e-308,"amplitude_m":0.0,"direction_degrees":0}]"#,
        ],
        "water.invalid_parameter",
    );
}

#[test]
fn regression_328_road_zero_falloff_interior_seam_consistent() {
    let ws = Workspace::new();
    let p = ws.init_project("w.formora");
    let ps = p.to_str().unwrap();

    // 2x2 tiles: center [0,0], size_m = 256, spacing_m = 2, tile_samples = 65 -> x = 0.0 is interior seam.
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        ps,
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
        "20",
        "--seed",
        "7",
    ]);

    // Road centerline at x = 4.0 with width_m = 8.0 and falloff_m = 0.0 -> left edge sx0 = 0.0 lands
    // squarely on the interior seam between tiles (0, y) and (1, y).
    ws.ok(&[
        "road",
        "create",
        "--project",
        ps,
        "--terrain",
        "land",
        "--id",
        "seam_road",
        "--points",
        "[[4,-60,15],[4,60,15]]",
        "--width-m",
        "8",
        "--falloff-m",
        "0",
    ]);

    let doc = ws.doc(&p);
    let comp = doc["terrains"]["land"]["composite_tiles"]
        .as_object()
        .unwrap();
    let read_tile = |hash: &str| -> Vec<f32> {
        let bytes = fs::read(p.join("assets").join(hash)).unwrap();
        bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    };

    for ty in 0..2 {
        let left = read_tile(comp[&format!("0,{ty}")].as_str().unwrap());
        let right = read_tile(comp[&format!("1,{ty}")].as_str().unwrap());
        for ly in 0..65 {
            let lv = left[ly * 65 + 64];
            let rv = right[ly * 65];
            assert_eq!(
                lv.to_bits(),
                rv.to_bits(),
                "seam mismatch at ty={ty}, ly={ly}: left={lv}, right={rv}"
            );
        }
    }
}
