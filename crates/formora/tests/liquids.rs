//! End-to-end CLI tests for `liquid.domain_set`, `sim.bake --ids <domain>`, `fluid.inspect`,
//! `EvaluatedScene` rendering, and all five acceptance criteria of #174.
use formora_core::sim_cache::{ChannelData, decode_channel};
use serde_json::{Value, json};
use std::collections::BTreeMap;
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
            "formora-liquid-{}-{}",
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

    fn project_doc(&self) -> Value {
        let doc_text = fs::read_to_string(self.path("scene.formora/project.json")).unwrap();
        serde_json::from_str(&doc_text).unwrap()
    }

    fn frame_channel_hash(&self, cache: &str, frame: u32, channel: &str) -> String {
        let doc = self.project_doc();
        doc["sim_caches"][cache]["frames"][frame.to_string()][channel]
            .as_str()
            .unwrap_or_else(|| panic!("missing {cache} frame {frame} channel {channel}"))
            .to_owned()
    }

    fn read_asset(&self, hash: &str) -> Vec<u8> {
        fs::read(self.path(&format!("scene.formora/assets/{hash}")))
            .unwrap_or_else(|e| panic!("missing asset {hash}: {e}"))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_closed_manifold_and_volume(positions: &[[f64; 3]], triangles: &[[u32; 3]]) -> f64 {
    assert!(!triangles.is_empty(), "surface mesh has no triangles");
    let mut directed: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut volume = 0.0_f64;
    for t in triangles {
        let [a, b, c] = *t;
        *directed.entry((a, b)).or_insert(0) += 1;
        *directed.entry((b, c)).or_insert(0) += 1;
        *directed.entry((c, a)).or_insert(0) += 1;
        let va = positions[a as usize];
        let vb = positions[b as usize];
        let vc = positions[c as usize];
        let cross = [
            vb[1] * vc[2] - vb[2] * vc[1],
            vb[2] * vc[0] - vb[0] * vc[2],
            vb[0] * vc[1] - vb[1] * vc[0],
        ];
        volume += (va[0] * cross[0] + va[1] * cross[1] + va[2] * cross[2]) / 6.0;
    }
    for (&(u, v), &cnt) in &directed {
        assert_eq!(cnt, 1, "non-manifold directed edge ({u}, {v}) count={cnt}");
        assert_eq!(
            directed.get(&(v, u)).copied().unwrap_or(0),
            1,
            "open or inconsistently wound edge ({u}, {v})"
        );
    }
    volume
}

/// Criterion 1 & 3 (dam break):
/// - Every particle stays inside domain bounds `[0,0,0]..[2,1,1]`.
/// - Surface mesh is closed, watertight manifold on every frame.
/// - Enclosed volume stays within `0.4 m^3 ± 10%` (`0.36..=0.44`).
/// - Every frame's post-projection max |div u| < 0.001 (1/s).
#[test]
fn dam_break_stays_in_bounds_closed_volume_and_divergence_free() {
    let ws = Workspace::new();
    ws.ok(
        "liquid.domain_set",
        json!({
            "id": "tank",
            "bounds": [[0.0, 0.0, 0.0], [2.0, 1.0, 1.0]],
            "voxel_size": 0.03125,
            "initial": [{"box": [[0.0, 0.0, 0.0], [0.5, 1.0, 0.8]]}]
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "cache": "dam",
            "ids": ["tank"],
            "start": 1,
            "end": 120,
            "seed": 3,
            "threads": 8
        }),
    );

    // Check every frame via fluid.inspect for divergence, bounds, closed flag, and volume.
    for frame in 1..=120 {
        let res = ws.ok(
            "fluid.inspect",
            json!({"cache": "dam", "domain": "tank", "frame": frame}),
        );
        let r = &res["result"];
        let max_div = r["max_divergence"].as_f64().expect("max_divergence");
        let vol = r["volume"].as_f64().expect("volume");
        let closed = r["closed"].as_bool().expect("closed");
        let pcount = r["particle_count"].as_u64().expect("particle_count");

        assert!(
            max_div < 0.001,
            "frame {frame} max_divergence {max_div} >= 0.001"
        );
        assert!(closed, "frame {frame} liquid mesh is not closed");
        assert!(pcount > 0, "frame {frame} has no particles");
        assert!(
            (0.36..=0.44).contains(&vol),
            "frame {frame} volume {vol} outside 0.4 ± 10% [0.36, 0.44]"
        );

        // Verify raw channel bounds & manifoldness on sampled frames (1, 30, 60, 120).
        if matches!(frame, 1 | 30 | 60 | 120) {
            let pts_hash = ws.frame_channel_hash("dam", frame, "points");
            let ChannelData::Points(clouds) =
                decode_channel(&ws.read_asset(&pts_hash), "/").unwrap()
            else {
                panic!("expected points channel");
            };
            let cloud = clouds.get("tank").expect("tank points");
            for (idx, p) in cloud.positions.iter().enumerate() {
                assert!(
                    (0.0..=2.0).contains(&p[0])
                        && (0.0..=1.0).contains(&p[1])
                        && (0.0..=1.0).contains(&p[2]),
                    "frame {frame} particle {idx} out of domain bounds: {p:?}"
                );
            }

            let mesh_hash = ws.frame_channel_hash("dam", frame, "variable_mesh");
            let ChannelData::VariableMesh(meshes) =
                decode_channel(&ws.read_asset(&mesh_hash), "/").unwrap()
            else {
                panic!("expected variable_mesh channel");
            };
            let m = meshes.get("tank").expect("tank variable_mesh");
            let mesh_vol = check_closed_manifold_and_volume(&m.positions, &m.triangles);
            assert!(
                (0.36..=0.44).contains(&mesh_vol),
                "frame {frame} signed mesh volume {mesh_vol} outside [0.36, 0.44]"
            );
        }
    }

    // Confirm the dam actually collapsed (particles spread past x = 0.5).
    let f120 = ws.ok(
        "fluid.inspect",
        json!({"cache": "dam", "domain": "tank", "frame": 120}),
    );
    let max_x = f120["result"]["bounds"][1][0]
        .as_f64()
        .expect("bounds max x");
    assert!(
        max_x > 1.0,
        "dam break did not spread across tank (max_x = {max_x})"
    );
}

/// Criterion 2 & 3 (hydrostatic tank):
/// - Resting water tank settles cleanly: after 120 frames, max_speed < 0.05 m/s.
/// - Every frame has max |div u| < 0.001 (1/s).
#[test]
fn resting_hydrostatic_tank_settles_below_0_05_mps() {
    let ws = Workspace::new();
    ws.ok(
        "liquid.domain_set",
        json!({
            "id": "still",
            "bounds": [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
            "voxel_size": 0.1,
            "initial": [{"box": [[0.0, 0.0, 0.0], [1.0, 1.0, 0.5]]}]
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "cache": "still_cache",
            "ids": ["still"],
            "start": 1,
            "end": 120,
            "seed": 3
        }),
    );

    for frame in 1..=120 {
        let res = ws.ok(
            "fluid.inspect",
            json!({"cache": "still_cache", "domain": "still", "frame": frame}),
        );
        let max_div = res["result"]["max_divergence"].as_f64().unwrap();
        assert!(
            max_div < 0.001,
            "frame {frame} max_divergence {max_div} >= 0.001"
        );
    }

    let f120 = ws.ok(
        "fluid.inspect",
        json!({"cache": "still_cache", "domain": "still", "frame": 120}),
    );
    let max_speed = f120["result"]["max_speed"].as_f64().unwrap();
    assert!(
        max_speed < 0.05,
        "resting tank max_speed at frame 120 is {max_speed} m/s, expected < 0.05 m/s"
    );
}

/// Criterion 4: Same seed, 1 vs 8 threads produce bit-identical cache SHA-256 hashes.
#[test]
fn deterministic_across_1_and_8_threads() {
    let ws = Workspace::new();
    ws.ok(
        "liquid.domain_set",
        json!({
            "id": "tank",
            "bounds": [[0.0, 0.0, 0.0], [1.0, 0.5, 0.5]],
            "voxel_size": 0.0625,
            "initial": [{"box": [[0.0, 0.0, 0.0], [0.375, 0.5, 0.375]]}]
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "cache": "t1",
            "ids": ["tank"],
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
            "ids": ["tank"],
            "start": 1,
            "end": 12,
            "seed": 3,
            "threads": 8
        }),
    );

    for frame in 1..=12 {
        for ch in ["variable_mesh", "points"] {
            assert_eq!(
                ws.frame_channel_hash("t1", frame, ch),
                ws.frame_channel_hash("t8", frame, ch),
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

/// Criterion 5: 1000^3 domain fails immediately with `fluid.domain_too_large` suggesting voxel_size.
#[test]
fn oversized_domain_and_invalid_bounds_rejected_without_allocation() {
    let ws = Workspace::new();
    let err = ws.err(
        "liquid.domain_set",
        json!({
            "id": "huge",
            "bounds": [[0.0, 0.0, 0.0], [1000.0, 1000.0, 1000.0]],
            "voxel_size": 1.0,
            "initial": []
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
        "liquid.domain_set",
        json!({
            "id": "bad_bounds",
            "bounds": [[1.0, 0.0, 0.0], [1.0, 2.0, 2.0]],
            "voxel_size": 0.25,
            "initial": []
        }),
        "fluid.invalid_bounds",
    );
}

/// Render smoke test: `variable_mesh` exposed through `EvaluatedScene` renders visibly on CPU.
#[test]
fn render_image_draws_cached_liquid_surface_mesh() {
    let ws = Workspace::new();
    ws.ok(
        "liquid.domain_set",
        json!({
            "id": "pool",
            "bounds": [[-0.5, -0.5, 0.0], [0.5, 0.5, 0.5]],
            "voxel_size": 0.1,
            "initial": [{"box": [[-0.3, -0.3, 0.0], [0.3, 0.3, 0.4]]}]
        }),
    );
    ws.ok(
        "sim.bake",
        json!({
            "cache": "pool_cache",
            "ids": ["pool"],
            "start": 1,
            "end": 5,
            "seed": 3
        }),
    );

    let out_png = ws.path("liquid.png");
    ws.ok(
        "render.image",
        json!({
            "output": out_png,
            "view": "iso",
            "width": 64,
            "height": 64,
            "engine": "cpu",
            "cache": "pool_cache",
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
    let shaded_pixels = bytes
        .chunks_exact(stride)
        .filter(|p| {
            let dr = (p[0] as i32 - bg[0] as i32).abs();
            let dg = (p[1] as i32 - bg[1] as i32).abs();
            let db = (p[2] as i32 - bg[2] as i32).abs();
            dr + dg + db > 20
        })
        .count();
    assert!(
        shaded_pixels > 20,
        "expected visible liquid mesh pixels, found only {shaded_pixels}"
    );
}
