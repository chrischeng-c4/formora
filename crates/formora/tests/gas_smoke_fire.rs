//! End-to-end CLI tests for `gas.domain_set`, `sim.bake --ids <domain>`, `fluid.inspect`,
//! CPU volume raymarching, and all six acceptance criteria of #170.
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-gas-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ws = Self(dir);
        let init = ws.run(&["project", "init", "--project", "scene.formora"]);
        assert_eq!(init.0, 0, "project init failed: {}", init.1);
        ws
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run formora");
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
        let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json (exit {code}): {e}\nstdout: {stdout}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, json)
    }

    fn op(&self, name: &str, input: Value) -> (i32, Value) {
        let input_str = serde_json::to_string(&input).unwrap();
        self.run(&[
            "ops",
            "run",
            name,
            "--project",
            "scene.formora",
            "--input",
            &input_str,
        ])
    }

    fn ok(&self, name: &str, input: Value) -> Value {
        let (code, body) = self.op(name, input);
        assert_eq!(code, 0, "{name} failed (exit {code}): {body}");
        assert_eq!(body["ok"], true, "{name} not ok: {body}");
        body
    }

    fn err(&self, name: &str, input: Value, expected_code: &str) -> Value {
        let (code, body) = self.op(name, input);
        assert_eq!(code, 1, "{name} expected exit 1, got {code}: {body}");
        assert_eq!(body["ok"], false, "{name} expected failure: {body}");
        assert_eq!(
            body["error"]["code"], expected_code,
            "{name} wrong error code: {body}"
        );
        body
    }

    fn frame_voxel_hash(&self, cache: &str, frame: u32, channel: &str) -> String {
        let doc_text = fs::read_to_string(self.path("scene.formora/project.json")).unwrap();
        let doc: Value = serde_json::from_str(&doc_text).unwrap();
        doc["sim_caches"][cache]["frames"][frame.to_string()][channel]
            .as_str()
            .unwrap_or_else(|| panic!("missing {cache} frame {frame} channel {channel}"))
            .to_owned()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Criterion 1 & 2:
/// - Every projected frame has max |div u| < 0.001 (1/s).
/// - Hot buoyant smoke (T = 600 K above ambient) over 60 frames has monotonically non-decreasing
///   density centroid Z, rises > 0.5 m, and min_density >= 0.0.
#[test]
fn hot_smoke_rises_monotonically_and_stays_divergence_free() {
    let ws = Workspace::new();
    ws.ok(
        "gas.domain_set",
        json!({
            "id": "smoke",
            "bounds": [[-2.0, -2.0, 0.0], [2.0, 2.0, 4.0]],
            "voxel_size": 0.25,
            "boundaries": {
                "min_x": "closed",
                "max_x": "closed",
                "min_y": "closed",
                "max_y": "closed",
                "min_z": "closed",
                "max_z": "open"
            },
            "inflows": [{
                "shape": {"type": "sphere", "radius": 0.4},
                "position": [0.0, 0.0, 0.6],
                "density": 1.0,
                "temperature": 600.0,
                "fuel": 0.0
            }],
            "dissipation": 0.0
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "cache": "main",
            "ids": ["smoke"],
            "start": 1,
            "end": 60,
            "seed": 3
        }),
    );

    let mut prev_z = f64::NEG_INFINITY;
    let mut first_z = 0.0;
    let mut last_z = 0.0;

    for frame in 1..=60 {
        let res = ws.ok(
            "fluid.inspect",
            json!({"cache": "main", "domain": "smoke", "frame": frame}),
        );
        let r = &res["result"];
        let max_div = r["max_divergence"].as_f64().expect("max_divergence");
        let min_density = r["min_density"].as_f64().expect("min_density");
        let centroid_z = r["centroid"][2].as_f64().expect("centroid z");

        assert!(
            max_div < 0.001,
            "frame {frame} max_divergence {max_div} >= 0.001"
        );
        assert!(
            min_density >= 0.0,
            "frame {frame} min_density {min_density} < 0"
        );
        if frame == 1 {
            first_z = centroid_z;
        } else {
            assert!(
                centroid_z + 1e-6 >= prev_z,
                "frame {frame} centroid z decreased: {prev_z} -> {centroid_z}"
            );
        }
        prev_z = centroid_z;
        last_z = centroid_z;
    }

    assert!(
        last_z - first_z > 0.5,
        "smoke centroid rose only {} m (from {first_z} to {last_z}), expected > 0.5 m",
        last_z - first_z
    );
}

/// Criterion 3: Closed domain, zero inflow, zero dissipation -> total density change < 10% after 120 frames.
#[test]
fn closed_domain_conserves_density_over_120_frames() {
    let ws = Workspace::new();
    ws.ok(
        "gas.domain_set",
        json!({
            "id": "box_smoke",
            "bounds": [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
            "voxel_size": 0.25,
            "boundaries": {
                "min_x": "closed",
                "max_x": "closed",
                "min_y": "closed",
                "max_y": "closed",
                "min_z": "closed",
                "max_z": "closed"
            },
            "initial": [{
                "shape": {"type": "sphere", "radius": 0.5},
                "position": [0.0, 0.0, 1.0],
                "density": 1.0,
                "temperature": 293.15,
                "fuel": 0.0
            }],
            "inflows": [],
            "dissipation": 0.0,
            "buoyancy_alpha": 0.0,
            "buoyancy_beta": 0.0
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "cache": "conserve",
            "ids": ["box_smoke"],
            "start": 1,
            "end": 120,
            "seed": 7
        }),
    );

    let f1 = ws.ok(
        "fluid.inspect",
        json!({"cache": "conserve", "domain": "box_smoke", "frame": 1}),
    );
    let f120 = ws.ok(
        "fluid.inspect",
        json!({"cache": "conserve", "domain": "box_smoke", "frame": 120}),
    );
    let d1 = f1["result"]["total_density"].as_f64().unwrap();
    let d120 = f120["result"]["total_density"].as_f64().unwrap();
    assert!(d1 > 0.0, "initial total density must be positive");
    let rel_change = (d120 - d1).abs() / d1;
    assert!(
        rel_change < 0.10,
        "total density changed by {:.2}% ({d1} -> {d120}), expected < 10%",
        rel_change * 100.0
    );
}

/// Criterion 4: Voxels inside static/kinematic obstacle colliders have exact density == 0.0.
#[test]
fn obstacle_collider_enforces_zero_density_inside() {
    let ws = Workspace::new();
    // Place a static box obstacle right in the path of a rising smoke plume.
    ws.ok(
        "scene.create",
        json!({"id": "blocker", "kind": "cube", "translation": [0.0, 0.0, 1.5], "scale": [1.0, 1.0, 0.5]}),
    );
    ws.ok(
        "physics.body_set",
        json!({"entity": "blocker", "kind": "static"}),
    );
    ws.ok(
        "physics.collider_set",
        json!({"entity": "blocker", "shape": {"type": "box", "half_extents": [0.5, 0.5, 0.25]}}),
    );

    ws.ok(
        "gas.domain_set",
        json!({
            "id": "smoke",
            "bounds": [[-1.5, -1.5, 0.0], [1.5, 1.5, 3.0]],
            "voxel_size": 0.25,
            "inflows": [{
                "shape": {"type": "sphere", "radius": 0.5},
                "position": [0.0, 0.0, 1.5],
                "density": 1.0,
                "temperature": 600.0,
                "fuel": 0.0
            }]
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "cache": "obs",
            "ids": ["smoke"],
            "start": 1,
            "end": 10,
            "seed": 1
        }),
    );

    // Export raw voxel density channel and verify every voxel center inside the blocker box is exact 0.0.
    let out_file = ws.path("frame10.fsmc");
    ws.ok(
        "sim.export",
        json!({
            "cache": "obs",
            "frame": 10,
            "format": "voxel",
            "output": out_file,
            "overwrite": true
        }),
    );
    let raw = fs::read(&out_file).expect("read exported voxel channel");
    let decoded = formora_core::sim_cache::decode_channel(&raw, "/test").unwrap();
    let formora_core::sim_cache::ChannelData::Voxels(grids) = decoded else {
        panic!("expected voxels channel");
    };
    let grid = grids.get("smoke").expect("smoke grid");
    let [nx, ny, nz] = [
        grid.dims[0] as usize,
        grid.dims[1] as usize,
        grid.dims[2] as usize,
    ];
    let mut inside_checked = 0usize;
    let mut nonzero_outside = 0usize;
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let x = grid.origin[0] + (i as f64 + 0.5) * grid.voxel_size;
                let y = grid.origin[1] + (j as f64 + 0.5) * grid.voxel_size;
                let z = grid.origin[2] + (k as f64 + 0.5) * grid.voxel_size;
                let val = grid.values[i + nx * (j + ny * k)];
                if x.abs() < 0.45 && y.abs() < 0.45 && (z - 1.5).abs() < 0.22 {
                    inside_checked += 1;
                    assert_eq!(
                        val, 0.0,
                        "voxel inside obstacle at ({x},{y},{z}) has density {val}"
                    );
                } else if val > 0.01 {
                    nonzero_outside += 1;
                }
            }
        }
    }
    assert!(inside_checked > 0, "expected voxels inside blocker");
    assert!(
        nonzero_outside > 0,
        "expected smoke density outside blocker"
    );
}

/// Criterion 5: Same seed with 1 thread vs 8 threads produces identical cache SHA-256 hashes.
#[test]
fn deterministic_across_1_and_8_threads() {
    let ws = Workspace::new();
    ws.ok(
        "gas.domain_set",
        json!({
            "id": "smoke",
            "bounds": [[-1.5, -1.5, 0.0], [1.5, 1.5, 3.0]],
            "voxel_size": 0.25,
            "inflows": [{
                "shape": {"type": "sphere", "radius": 0.35},
                "position": [0.0, 0.0, 0.5],
                "density": 1.0,
                "temperature": 700.0,
                "fuel": 0.5
            }]
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "cache": "t1",
            "ids": ["smoke"],
            "start": 1,
            "end": 12,
            "seed": 3,
            "threads": 1
        }),
    );
    ws.ok(
        "sim.bake",
        json!({
            "cache": "t8",
            "ids": ["smoke"],
            "start": 1,
            "end": 12,
            "seed": 3,
            "threads": 8
        }),
    );

    for frame in 1..=12 {
        for ch in ["voxels", "voxels_temperature", "voxels_flame"] {
            assert_eq!(
                ws.frame_voxel_hash("t1", frame, ch),
                ws.frame_voxel_hash("t8", frame, ch),
                "hash mismatch on frame {frame} channel {ch}"
            );
        }
    }

    let cmp = ws.ok(
        "sim.compare",
        json!({"a": "t1", "b": "t8", "tolerance": 0.0}),
    );
    assert_eq!(cmp["result"]["passed"], true, "compare failed: {cmp}");
}

/// Criterion 6: 1000^3 domain fails immediately with `fluid.domain_too_large` suggesting voxel_size.
#[test]
fn oversized_domain_and_invalid_bounds_rejected_without_allocation() {
    let ws = Workspace::new();
    let err = ws.err(
        "gas.domain_set",
        json!({
            "id": "huge",
            "bounds": [[0.0, 0.0, 0.0], [1000.0, 1000.0, 1000.0]],
            "voxel_size": 1.0
        }),
        "fluid.domain_too_large",
    );
    let msg = format!(
        "{} {}",
        err["error"]["message"].as_str().unwrap_or(""),
        err["error"]["hint"].as_str().unwrap_or("")
    );
    assert!(
        msg.contains("voxel_size"),
        "expected suggested voxel_size in error: {err}"
    );

    ws.err(
        "gas.domain_set",
        json!({
            "id": "bad_bounds",
            "bounds": [[1.0, 0.0, 0.0], [1.0, 2.0, 2.0]],
            "voxel_size": 0.25
        }),
        "fluid.invalid_bounds",
    );
}

/// Render smoke & fire volume on CPU and confirm pixels contain emitted/absorbed signal.
#[test]
fn render_image_raymarches_cached_smoke_and_fire_volume() {
    let ws = Workspace::new();
    ws.ok(
        "gas.domain_set",
        json!({
            "id": "fire",
            "bounds": [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
            "voxel_size": 0.25,
            "inflows": [{
                "shape": {"type": "sphere", "radius": 0.45},
                "position": [0.0, 0.0, 0.8],
                "density": 1.5,
                "temperature": 1200.0,
                "fuel": 1.0
            }]
        }),
    );
    ws.ok(
        "sim.bake",
        json!({
            "cache": "fire_cache",
            "ids": ["fire"],
            "start": 1,
            "end": 5,
            "seed": 9
        }),
    );

    let out_png = ws.path("fire.png");
    ws.ok(
        "render.image",
        json!({
            "output": out_png,
            "view": "front",
            "width": 64,
            "height": 64,
            "engine": "cpu",
            "cache": "fire_cache",
            "frame": 5,
            "overwrite": true
        }),
    );
    let png_bytes = fs::read(&out_png).expect("read rendered png");
    assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    let decoder = png::Decoder::new(std::io::Cursor::new(&png_bytes));
    let mut reader = decoder.read_info().expect("decode png info");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("png buf size")];
    let info = reader.next_frame(&mut buf).expect("decode png frame");
    let bytes = &buf[..info.buffer_size()];
    let stride = info.color_type.samples();
    let bg = &bytes[..stride];
    let bright_pixels = bytes
        .chunks_exact(stride)
        .filter(|p| {
            let dr = (p[0] as i32 - bg[0] as i32).abs();
            let dg = (p[1] as i32 - bg[1] as i32).abs();
            let db = (p[2] as i32 - bg[2] as i32).abs();
            dr + dg + db > 40
        })
        .count();
    assert!(
        bright_pixels > 20,
        "expected visible smoke/fire volume pixels, found only {bright_pixels}"
    );
}
