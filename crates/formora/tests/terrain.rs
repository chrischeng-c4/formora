//! Integration tests for #183: tiled terrain heightfields, layers, painting, erosion, and sampling.
use serde_json::Value;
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
            "formora-terrain-test-{}-{}",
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

    fn read_tile_f32(&self, project: &Path, asset_hash: &str) -> Vec<f32> {
        let bytes = fs::read(project.join("assets").join(asset_hash)).unwrap();
        assert_eq!(bytes.len() % 4, 0);
        let mut h = Sha256::new();
        h.update(&bytes);
        let actual = format!("{:x}", h.finalize());
        assert_eq!(actual, asset_hash, "asset hash mismatch");
        bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_gray16_png(path: &Path, width: u32, height: u32, mut pixel: impl FnMut(u32, u32) -> u16) {
    let file = fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Sixteen);
    let mut writer = encoder.write_header().unwrap();
    let mut data = Vec::with_capacity((width * height * 2) as usize);
    for y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&pixel(x, y).to_be_bytes());
        }
    }
    writer.write_image_data(&data).unwrap();
}

fn all_height_hashes(doc: &Value, terrain_id: &str) -> BTreeMap<String, String> {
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
    out
}

fn composite_sum_and_finite(
    ws: &Workspace,
    project: &Path,
    doc: &Value,
    terrain_id: &str,
) -> (f64, u32, u32) {
    let t = &doc["terrains"][terrain_id];
    let tile_samples = t["tile_samples"].as_u64().unwrap() as usize;
    let tiles_per_side = t["tiles_per_side"].as_u64().unwrap() as usize;
    let total = t["total_samples"].as_u64().unwrap() as usize;
    let tq = tile_samples - 1;
    let mut grid = vec![f64::NAN; total * total];
    for ty in 0..tiles_per_side {
        for tx in 0..tiles_per_side {
            let key = format!("{tx},{ty}");
            let hash = t["composite_tiles"][&key].as_str().unwrap();
            let data = ws.read_tile_f32(project, hash);
            assert_eq!(data.len(), tile_samples * tile_samples);
            for ly in 0..tile_samples {
                for lx in 0..tile_samples {
                    let v = f64::from(data[ly * tile_samples + lx]);
                    assert!(
                        v.is_finite(),
                        "non-finite height at tile ({tx},{ty}) local ({lx},{ly})"
                    );
                    let gx = tx * tq + lx;
                    let gy = ty * tq + ly;
                    grid[gy * total + gx] = v;
                }
            }
        }
    }
    let sum: f64 = grid.iter().copied().sum();
    (sum, tile_samples as u32, total as u32)
}

/// AC 1: terrain z = 0.1 * x from 16-bit PNG has slope 5.7106° ± 0.01° at interior points.
#[test]
fn ac1_slope_of_plane_from_16bit_png() {
    let ws = Workspace::new();
    let project = ws.init_project("plane.formora");
    let png_path = ws.path("ramp.png");
    // 129x129, spacing 2m => actual_size_m = 256m, x in [-128, 128].
    // z = 0.1 * (x - (-128)) => range [0.0, 25.6].
    let n = 129_u32;
    let size_m = 256.0_f64;
    let scale_m = 0.1 * size_m;
    write_gray16_png(&png_path, n, n, |x, _y| {
        ((f64::from(x) / f64::from(n - 1)) * 65535.0).round() as u16
    });

    ws.ok(&[
        "terrain",
        "create",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "ramp",
        "--size-m",
        "256",
        "--spacing-m",
        "2",
        "--tile-samples",
        "65",
        "--heightmap",
        png_path.to_str().unwrap(),
        "--height-scale-m",
        &scale_m.to_string(),
        "--height-offset-m",
        "0",
    ]);

    let res = ws.ok(&[
        "terrain",
        "sample",
        "--project",
        project.to_str().unwrap(),
        "--terrain",
        "ramp",
        "--points",
        "[[-100,-50],[0,0],[10,5],[75.3,-33.7],[120,120]]",
    ]);
    let samples = res["result"]["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 5);
    let expected_slope = 0.1_f64.atan().to_degrees();
    assert!((expected_slope - 5.7106).abs() < 0.0001);
    for s in samples {
        let slope = s["slope_degrees"].as_f64().unwrap();
        assert!(
            (slope - 5.7106).abs() <= 0.01,
            "expected slope 5.7106 ± 0.01, got {slope} at {s}"
        );
        let normal = s["normal"].as_array().unwrap();
        let nz = normal[2].as_f64().unwrap();
        assert!(nz > 0.0, "normal Z must be > 0, got {nz}");
        let nlen = (normal[0].as_f64().unwrap().powi(2)
            + normal[1].as_f64().unwrap().powi(2)
            + nz.powi(2))
        .sqrt();
        assert!((nlen - 1.0).abs() < 1e-6, "normal not unit length: {nlen}");
        let x = s["point"][0].as_f64().unwrap();
        let h = s["height_m"].as_f64().unwrap();
        let expected_h = 0.1 * (x + 128.0);
        assert!(
            (h - expected_h).abs() < 0.01,
            "expected h={expected_h}, got {h}"
        );
    }
}

/// AC 2: identical params & seed produce identical SHA-256 hashes; seed + 1 differs.
#[test]
fn ac2_determinism_and_seed_sensitivity() {
    let ws = Workspace::new();
    let p1 = ws.init_project("a.formora");
    let p2 = ws.init_project("b.formora");
    let p3 = ws.init_project("c.formora");

    for (proj, seed) in [(&p1, "7"), (&p2, "7"), (&p3, "8")] {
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
            "120",
            "--seed",
            seed,
        ]);
    }

    let h1 = all_height_hashes(&ws.doc(&p1), "land");
    let h2 = all_height_hashes(&ws.doc(&p2), "land");
    let h3 = all_height_hashes(&ws.doc(&p3), "land");

    assert!(!h1.is_empty());
    assert_eq!(
        h1, h2,
        "same parameters and seed must produce identical hashes"
    );
    assert_ne!(
        h1, h3,
        "changing seed by 1 must change at least one height asset hash"
    );
}

/// AC 3: shared boundary samples between adjacent tiles are bit-identical (diff == 0.0).
#[test]
fn ac3_shared_tile_boundaries_are_bit_identical() {
    let ws = Workspace::new();
    let p = ws.init_project("tiles.formora");
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        p.to_str().unwrap(),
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
        "120",
        "--seed",
        "42",
    ]);
    // Sculpt directly across tile boundaries (center at (0, 0) touches all 4 central tiles!).
    ws.ok(&[
        "terrain",
        "sculpt",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "land",
        "--layer",
        "edits",
        "--mode",
        "raise",
        "--center",
        "0,0",
        "--radius-m",
        "80",
        "--amount-m",
        "12",
    ]);

    let doc = ws.doc(&p);
    let t = &doc["terrains"]["land"];
    let ts = t["tile_samples"].as_u64().unwrap() as usize;
    let tps = t["tiles_per_side"].as_u64().unwrap() as usize;
    assert!(tps >= 2, "must have multiple tiles");

    for ty in 0..tps {
        for tx in 0..tps {
            let cur_hash = t["composite_tiles"][format!("{tx},{ty}")].as_str().unwrap();
            let cur = ws.read_tile_f32(&p, cur_hash);
            if tx + 1 < tps {
                let right_hash = t["composite_tiles"][format!("{},{ty}", tx + 1)]
                    .as_str()
                    .unwrap();
                let right = ws.read_tile_f32(&p, right_hash);
                for ly in 0..ts {
                    let a = cur[ly * ts + (ts - 1)];
                    let b = right[ly * ts];
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "X-seam mismatch at tile ({tx},{ty}) row {ly}: {a} != {b}"
                    );
                }
            }
            if ty + 1 < tps {
                let top_hash = t["composite_tiles"][format!("{tx},{}", ty + 1)]
                    .as_str()
                    .unwrap();
                let top = ws.read_tile_f32(&p, top_hash);
                for lx in 0..ts {
                    let a = cur[(ts - 1) * ts + lx];
                    let b = top[lx];
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "Y-seam mismatch at tile ({tx},{ty}) col {lx}: {a} != {b}"
                    );
                }
            }
        }
    }
}

/// AC 4: thermal erosion conserves height sum (rel diff <= 1e-6) and converges max slope <= talus + 0.5°.
#[test]
fn ac4_thermal_erosion_conservation_and_talus_slope() {
    let ws = Workspace::new();
    let p = ws.init_project("thermal.formora");
    // Build a steep cone / pyramid above a positive base so sum_before is well away from zero.
    let png_path = ws.path("spike.png");
    let n = 65_u32;
    let half = (n - 1) as f64 / 2.0;
    write_gray16_png(&png_path, n, n, |x, y| {
        let dx = x as f64 - half;
        let dy = y as f64 - half;
        let r = (dx * dx + dy * dy).sqrt();
        let norm = (0.3 + 0.7 * (1.0 - r / (half * 1.42)).max(0.0).powi(2)).clamp(0.0, 1.0);
        (norm * 65535.0).round() as u16
    });

    ws.ok(&[
        "terrain",
        "create",
        "--project",
        p.to_str().unwrap(),
        "--id",
        "cone",
        "--size-m",
        "128",
        "--spacing-m",
        "2",
        "--tile-samples",
        "65",
        "--heightmap",
        png_path.to_str().unwrap(),
        "--height-scale-m",
        "120",
        "--height-offset-m",
        "10",
    ]);

    let (sum_before, _, _) = composite_sum_and_finite(&ws, &p, &ws.doc(&p), "cone");
    let talus_deg = 25.0_f64;

    let res = ws.ok(&[
        "terrain",
        "erode",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "cone",
        "--kind",
        "thermal",
        "--iterations",
        "500",
        "--talus-degrees",
        &talus_deg.to_string(),
        "--seed",
        "7",
    ]);
    let (sum_after, _, _) = composite_sum_and_finite(&ws, &p, &ws.doc(&p), "cone");
    let rel_diff = (sum_after - sum_before).abs() / sum_before.abs();
    assert!(
        rel_diff <= 1e-6,
        "thermal relative mass error {rel_diff} > 1e-6"
    );

    let max_slope = res["result"]["max_slope_degrees"].as_f64().unwrap();
    assert!(
        max_slope <= talus_deg + 0.5,
        "thermal max slope {max_slope} > talus ({talus_deg}) + 0.5"
    );

    // Check iteration limit error.
    ws.err(
        &[
            "terrain",
            "erode",
            "--project",
            p.to_str().unwrap(),
            "--terrain",
            "cone",
            "--kind",
            "thermal",
            "--iterations",
            "10001",
            "--seed",
            "7",
        ],
        "terrain.limit_exceeded",
    );
}

/// AC 5: hydraulic erosion conserves height sum + unsettled sediment (rel diff <= 1e-6), zero NaN/Inf.
#[test]
fn ac5_hydraulic_erosion_conservation_and_finiteness() {
    let ws = Workspace::new();
    let p = ws.init_project("hydro.formora");
    let png_path = ws.path("hills.png");
    let n = 129_u32;
    let half = (n - 1) as f64 / 2.0;
    write_gray16_png(&png_path, n, n, |x, y| {
        let dx = (x as f64 - half) / half;
        let dy = (y as f64 - half) / half;
        let norm = (0.4 + 0.5 * (-(dx * dx + dy * dy) * 3.0).exp()).clamp(0.0, 1.0);
        (norm * 65535.0).round() as u16
    });

    ws.ok(&[
        "terrain",
        "create",
        "--project",
        p.to_str().unwrap(),
        "--id",
        "hills",
        "--size-m",
        "256",
        "--spacing-m",
        "2",
        "--tile-samples",
        "65",
        "--heightmap",
        png_path.to_str().unwrap(),
        "--height-scale-m",
        "80",
        "--height-offset-m",
        "20",
    ]);

    let (sum_before, _, _) = composite_sum_and_finite(&ws, &p, &ws.doc(&p), "hills");

    let res = ws.ok(&[
        "terrain",
        "erode",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "hills",
        "--kind",
        "hydraulic",
        "--droplets",
        "20000",
        "--seed",
        "7",
    ]);
    let unsettled = res["result"]["unsettled_sediment"].as_f64().unwrap();
    assert!(unsettled.is_finite());

    let (sum_after, _, _) = composite_sum_and_finite(&ws, &p, &ws.doc(&p), "hills");
    let rel_diff = (sum_after + unsettled - sum_before).abs() / sum_before.abs();
    assert!(
        rel_diff <= 1e-6,
        "hydraulic relative mass error {rel_diff} > 1e-6 (before={sum_before}, after={sum_after}, unsettled={unsettled})"
    );

    // Check droplet limit error.
    ws.err(
        &[
            "terrain",
            "erode",
            "--project",
            p.to_str().unwrap(),
            "--terrain",
            "hills",
            "--kind",
            "hydraulic",
            "--droplets",
            "5000001",
            "--seed",
            "7",
        ],
        "terrain.limit_exceeded",
    );
}

/// AC 6: all material weight samples sum to 1.0 ± 1e-5 after painting rules and brushes.
#[test]
fn ac6_material_weights_sum_to_one() {
    let ws = Workspace::new();
    let p = ws.init_project("paint.formora");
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
        "120",
        "--seed",
        "7",
    ]);
    ws.ok(&[
        "terrain",
        "paint",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "land",
        "--layer",
        "rock",
        "--rule",
        r#"{"slope_min_degrees":20}"#,
    ]);
    ws.ok(&[
        "terrain",
        "paint",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "land",
        "--layer",
        "snow",
        "--rule",
        r#"{"height_min_m":30}"#,
    ]);
    ws.ok(&[
        "terrain",
        "paint",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "land",
        "--layer",
        "sand",
        "--center",
        "10,10",
        "--radius-m",
        "40",
        "--weight",
        "0.7",
    ]);

    let doc = ws.doc(&p);
    let t = &doc["terrains"]["land"];
    let ts = t["tile_samples"].as_u64().unwrap() as usize;
    let tps = t["tiles_per_side"].as_u64().unwrap() as usize;
    let mat_layers = t["material_layers"].as_object().unwrap();
    assert!(mat_layers.len() >= 4);

    for ty in 0..tps {
        for tx in 0..tps {
            let key = format!("{tx},{ty}");
            let mut sums = vec![0.0_f64; ts * ts];
            for layer in mat_layers.values() {
                if let Some(hash) = layer["tiles"].get(&key).and_then(Value::as_str) {
                    let weights = ws.read_tile_f32(&p, hash);
                    for (i, &w) in weights.iter().enumerate() {
                        assert!(w.is_finite() && w >= 0.0, "invalid weight {w}");
                        sums[i] += f64::from(w);
                    }
                }
            }
            for (i, &sum) in sums.iter().enumerate() {
                assert!(
                    (sum - 1.0).abs() <= 1e-5,
                    "weight sum {sum} out of 1 ± 1e-5 at tile {key} idx {i}"
                );
            }
        }
    }

    // Also verify terrain.sample returns normalized weights.
    let sampled = ws.ok(&[
        "terrain",
        "sample",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "land",
        "--points",
        "[[0,0],[10,10],[-50,40]]",
    ]);
    for s in sampled["result"]["samples"].as_array().unwrap() {
        let sum: f64 = s["weights"]
            .as_object()
            .unwrap()
            .values()
            .map(|v| v.as_f64().unwrap())
            .sum();
        assert!((sum - 1.0).abs() <= 1e-5, "sampled weight sum {sum} at {s}");
    }
}

/// AC 7: --size-m 1000000 --spacing-m 1 fails with exit 1, terrain.too_large, and unchanged revision.
#[test]
fn ac7_too_large_rejected_without_changing_revision() {
    let ws = Workspace::new();
    let p = ws.init_project("huge.formora");
    let before_rev = ws.doc(&p)["revision"].as_u64().unwrap();

    ws.err(
        &[
            "terrain",
            "create",
            "--project",
            p.to_str().unwrap(),
            "--id",
            "huge",
            "--size-m",
            "1000000",
            "--spacing-m",
            "1",
            "--noise",
            "fbm",
            "--seed",
            "1",
        ],
        "terrain.too_large",
    );
    assert_eq!(ws.doc(&p)["revision"].as_u64().unwrap(), before_rev);

    // Invalid tile_samples rejected cleanly.
    let err = ws.err(
        &[
            "terrain",
            "create",
            "--project",
            p.to_str().unwrap(),
            "--id",
            "bad_ts",
            "--size-m",
            "128",
            "--spacing-m",
            "2",
            "--tile-samples",
            "64",
            "--noise",
            "fbm",
            "--seed",
            "1",
        ],
        "terrain.invalid_parameter",
    );
    assert_eq!(err["error"]["path"], "/tile_samples");
    assert_eq!(ws.doc(&p)["revision"].as_u64().unwrap(), before_rev);
}

/// AC 8: after sculpt + undo, all height asset hashes return to their exact pre-sculpt values.
#[test]
fn ac8_undo_after_sculpt_restores_exact_hashes() {
    let ws = Workspace::new();
    let p = ws.init_project("undo.formora");
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        p.to_str().unwrap(),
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
        "120",
        "--seed",
        "7",
    ]);
    let hashes_before = all_height_hashes(&ws.doc(&p), "land");

    ws.ok(&[
        "terrain",
        "sculpt",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "land",
        "--layer",
        "edits",
        "--mode",
        "raise",
        "--center",
        "100,200",
        "--radius-m",
        "30",
        "--amount-m",
        "5",
    ]);
    let hashes_after_sculpt = all_height_hashes(&ws.doc(&p), "land");
    assert_ne!(
        hashes_before, hashes_after_sculpt,
        "sculpt must change height hashes"
    );

    ws.ok(&["history", "undo", "--project", p.to_str().unwrap()]);
    let hashes_after_undo = all_height_hashes(&ws.doc(&p), "land");
    assert_eq!(
        hashes_before, hashes_after_undo,
        "undo must restore every height asset SHA-256 hash"
    );
}

/// Extra contract check: out-of-bounds sample returns terrain.out_of_bounds with /points/<i> path.
#[test]
fn sample_out_of_bounds_reports_point_index() {
    let ws = Workspace::new();
    let p = ws.init_project("oob.formora");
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
        "50",
        "--seed",
        "3",
    ]);
    let err = ws.err(
        &[
            "terrain",
            "sample",
            "--project",
            p.to_str().unwrap(),
            "--terrain",
            "land",
            "--points",
            "[[0,0],[9999,0]]",
        ],
        "terrain.out_of_bounds",
    );
    assert_eq!(err["error"]["path"], "/points/1");
}

/// Regression #287 (1): sculpting outer right/top edge of a 1x1 terrain must not underflow,
/// and sculpting a 2x2 terrain touching an interior seam from the right must not underflow or
/// break shared tile boundary equality.
#[test]
fn regression_287_sculpt_outer_edge_and_interior_seam() {
    let ws = Workspace::new();

    // 1x1 terrain: size_m = 128, spacing_m = 2, tile_samples = 65 => total = 65, tps = 1.
    // World bounds: [-64, 64] x [-64, 64]. Outer right/top corner is (64, 64) where gx = gy = 64 (% 64 == 0).
    let p1 = ws.init_project("edge1x1.formora");
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        p1.to_str().unwrap(),
        "--id",
        "solo",
        "--size-m",
        "128",
        "--spacing-m",
        "2",
        "--tile-samples",
        "65",
        "--noise",
        "fbm",
        "--amplitude-m",
        "20",
        "--seed",
        "5",
    ]);
    ws.ok(&[
        "terrain",
        "sculpt",
        "--project",
        p1.to_str().unwrap(),
        "--terrain",
        "solo",
        "--layer",
        "edits",
        "--mode",
        "raise",
        "--center",
        "64,64",
        "--radius-m",
        "10",
        "--amount-m",
        "4",
    ]);

    // 2x2 terrain: size_m = 256, spacing_m = 2, tile_samples = 65 => total = 129, tps = 2.
    // Interior seam is at x = 0.0 (gx = 64). Touching it from the right and crossing it must stay bit-identical.
    let p2 = ws.init_project("seam2x2.formora");
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        p2.to_str().unwrap(),
        "--id",
        "grid",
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
        "5",
    ]);
    // Sculpt outer right edge of 2x2 terrain too (gx == 128).
    ws.ok(&[
        "terrain",
        "sculpt",
        "--project",
        p2.to_str().unwrap(),
        "--terrain",
        "grid",
        "--layer",
        "edits",
        "--mode",
        "raise",
        "--center",
        "128,128",
        "--radius-m",
        "10",
        "--amount-m",
        "3",
    ]);
    // Sculpt touching the interior seam from the right (min_x == 0.0 -> gx_lo = 64).
    ws.ok(&[
        "terrain",
        "sculpt",
        "--project",
        p2.to_str().unwrap(),
        "--terrain",
        "grid",
        "--layer",
        "edits",
        "--mode",
        "raise",
        "--center",
        "10,0",
        "--radius-m",
        "10",
        "--amount-m",
        "5",
    ]);
    let doc = ws.doc(&p2);
    let t = &doc["terrains"]["grid"];
    let ts = t["tile_samples"].as_u64().unwrap() as usize;
    for ty in 0..2 {
        let left_h = t["composite_tiles"][format!("0,{ty}")].as_str().unwrap();
        let right_h = t["composite_tiles"][format!("1,{ty}")].as_str().unwrap();
        let left = ws.read_tile_f32(&p2, left_h);
        let right = ws.read_tile_f32(&p2, right_h);
        for ly in 0..ts {
            assert_eq!(
                left[ly * ts + (ts - 1)].to_bits(),
                right[ly * ts].to_bits(),
                "X-seam height mismatch at row {ly}"
            );
        }
    }
}

/// Regression #287 (2): painting with a brush on outer edges and touching an interior seam
/// from the right must clamp tile indices cleanly and keep shared-boundary weights equal.
#[test]
fn regression_287_paint_outer_edge_and_interior_seam() {
    let ws = Workspace::new();
    let p = ws.init_project("paint_seam.formora");
    ws.ok(&[
        "terrain",
        "create",
        "--project",
        p.to_str().unwrap(),
        "--id",
        "grid",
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
        "9",
    ]);
    // Brush whose bounding box lands on the interior X seam (min_x = 0.0) and slightly past it.
    ws.ok(&[
        "terrain",
        "paint",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "grid",
        "--layer",
        "moss",
        "--center",
        "10,0",
        "--radius-m",
        "10.0001",
        "--weight",
        "1.0",
    ]);
    // Also paint directly on the outer right edge (128, 0).
    ws.ok(&[
        "terrain",
        "paint",
        "--project",
        p.to_str().unwrap(),
        "--terrain",
        "grid",
        "--layer",
        "moss",
        "--center",
        "128,0",
        "--radius-m",
        "6",
        "--weight",
        "0.8",
    ]);

    let doc = ws.doc(&p);
    let t = &doc["terrains"]["grid"];
    let ts = t["tile_samples"].as_u64().unwrap() as usize;
    let tps = t["tiles_per_side"].as_u64().unwrap() as usize;
    let mat_layers = t["material_layers"].as_object().unwrap();

    for (layer_name, layer) in mat_layers {
        for ty in 0..tps {
            let lhash = layer["tiles"]
                .get(format!("0,{ty}"))
                .and_then(Value::as_str);
            let rhash = layer["tiles"]
                .get(format!("1,{ty}"))
                .and_then(Value::as_str);
            let left = lhash
                .map(|h| ws.read_tile_f32(&p, h))
                .unwrap_or_else(|| vec![0.0; ts * ts]);
            let right = rhash
                .map(|h| ws.read_tile_f32(&p, h))
                .unwrap_or_else(|| vec![0.0; ts * ts]);
            for ly in 0..ts {
                assert_eq!(
                    left[ly * ts + (ts - 1)].to_bits(),
                    right[ly * ts].to_bits(),
                    "X-seam weight mismatch for layer {layer_name} tile row {ty} ly {ly}"
                );
            }
        }
    }
}
