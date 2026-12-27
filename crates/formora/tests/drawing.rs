//! Integration and acceptance tests for issue #193 (0.8-05):
//! 2D stroke drawing, frame-by-frame keyframes, interpolation, simplification, and CPU rasterization.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "formora-drawing-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn project(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn formora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .output()
        .expect("run formora")
}

fn run_ok(args: &[&str]) -> Value {
    let out = formora(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected exit 0 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let doc: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    doc
}

fn run_err(args: &[&str], expected_code: &str) -> Value {
    let out = formora(args);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit 1 for {args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], false, "{doc}");
    assert_eq!(doc["error"]["code"], expected_code, "{doc}");
    doc
}

fn setup_project(dir: &TempDir) -> PathBuf {
    let proj = dir.project("film.formora");
    run_ok(&["project", "init", "--project", proj.to_str().unwrap()]);
    proj
}

fn read_revision(proj: &Path) -> u64 {
    let text = fs::read_to_string(proj.join("project.json")).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    doc["revision"].as_u64().unwrap()
}

fn decode_rgba_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().expect("read png info");
    let info = reader.info();
    assert_eq!(info.color_type, png::ColorType::Rgba, "expected RGBA PNG");
    assert_eq!(info.bit_depth, png::BitDepth::Eight, "expected 8-bit PNG");
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let out_info = reader.next_frame(&mut buf).expect("decode png frame");
    buf.truncate(out_info.buffer_size());
    (out_info.width, out_info.height, buf)
}

fn alpha_sum(rgba: &[u8]) -> f64 {
    rgba.chunks_exact(4)
        .map(|px| f64::from(px[3]) / 255.0)
        .sum()
}

fn pixel(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

/// AC 1: 100x100 opaque filled square (width 0, even-odd rule) -> alpha coverage sum = 10000 ±0.5%.
#[test]
fn ac1_filled_square_even_odd_coverage() {
    let dir = TempDir::new("ac1");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();
    let out_dir = dir.path("out");

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "320",
        "--height",
        "320",
    ]);

    let add_input = json!({
        "drawing": "sketch",
        "layer": "ink",
        "frame": 0,
        "strokes": [{
            "points": [[100, 100], [200, 100], [200, 200], [100, 200]],
            "width": 0.0,
            "color": [0.0, 0.0, 0.0, 1.0],
            "fill": [0.2, 0.4, 0.8, 1.0],
            "closed": true
        }]
    });
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &add_input.to_string(),
    ]);

    run_ok(&[
        "drawing",
        "render",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--start",
        "0",
        "--end",
        "0",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let (w, h, rgba) = decode_rgba_png(&out_dir.join("000000.png"));
    assert_eq!((w, h), (320, 320));
    let sum = alpha_sum(&rgba);
    let err_ratio = (sum - 10_000.0).abs() / 10_000.0;
    assert!(
        err_ratio <= 0.005,
        "expected filled square coverage 10000 ±0.5%, got {sum} (err={err_ratio:.6})"
    );
    assert_eq!(pixel(&rgba, w, 150, 150)[3], 255);
    assert_eq!(pixel(&rgba, w, 50, 50)[3], 0);
}

/// AC 2: length 200, width 8 flat/butt-capped segment -> coverage area = 1600 ±1%.
#[test]
fn ac2_butt_capped_segment_coverage() {
    let dir = TempDir::new("ac2");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();
    let out_dir = dir.path("out");

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "640",
        "--height",
        "360",
    ]);

    let add_input = json!({
        "drawing": "sketch",
        "layer": "ink",
        "frame": 0,
        "strokes": [{
            "points": [[100, 100], [300, 100]],
            "width": 8.0,
            "color": [0.0, 0.0, 0.0, 1.0],
            "closed": false
        }]
    });
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &add_input.to_string(),
    ]);

    run_ok(&[
        "drawing",
        "render",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--start",
        "0",
        "--end",
        "0",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let (w, h, rgba) = decode_rgba_png(&out_dir.join("000000.png"));
    assert_eq!((w, h), (640, 360));
    let sum = alpha_sum(&rgba);
    let err_ratio = (sum - 1_600.0).abs() / 1_600.0;
    assert!(
        err_ratio <= 0.01,
        "expected segment coverage 1600 ±1%, got {sum} (err={err_ratio:.6})"
    );
    // Flat/butt caps must not bleed past x=100 or x=300.
    assert_eq!(pixel(&rgba, w, 99, 100)[3], 0);
    assert_eq!(pixel(&rgba, w, 300, 100)[3], 0);
    assert_eq!(pixel(&rgba, w, 200, 100)[3], 255);
}

/// AC 3: interpolate (100,100)->(300,100) at frame 0 and +120 Y at frame 12 -> frame 6 endpoints (100,160),(300,160) ±1e-9.
#[test]
fn ac3_interpolate_endpoints_at_midpoint() {
    let dir = TempDir::new("ac3");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "640",
        "--height",
        "360",
    ]);

    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{
                "points": [[100, 100], [300, 100]],
                "width": 8.0,
                "color": [0.0, 0.0, 0.0, 1.0],
                "closed": false
            }]
        })
        .to_string(),
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 12,
            "strokes": [{
                "points": [[100, 220], [300, 220]],
                "width": 8.0,
                "color": [0.0, 0.0, 0.0, 1.0],
                "closed": false
            }]
        })
        .to_string(),
    ]);

    run_ok(&[
        "drawing",
        "interpolate",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--layer",
        "ink",
        "--from",
        "0",
        "--to",
        "12",
    ]);

    let q = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "6",
    ]);
    let res = &q["result"];
    assert_eq!(res["stroke_count"], 1);
    assert_eq!(res["point_count"], 2);
    let pts = res["strokes"][0]["points"].as_array().unwrap();
    let p0x = pts[0]["x"].as_f64().unwrap();
    let p0y = pts[0]["y"].as_f64().unwrap();
    let p1x = pts[1]["x"].as_f64().unwrap();
    let p1y = pts[1]["y"].as_f64().unwrap();
    assert!((p0x - 100.0).abs() <= 1e-9, "p0x={p0x}");
    assert!((p0y - 160.0).abs() <= 1e-9, "p0y={p0y}");
    assert!((p1x - 300.0).abs() <= 1e-9, "p1x={p1x}");
    assert!((p1y - 160.0).abs() <= 1e-9, "p1y={p1y}");

    let bounds = res["bounds"].as_array().unwrap();
    assert!((bounds[0].as_f64().unwrap() - 100.0).abs() <= 1e-9);
    assert!((bounds[1].as_f64().unwrap() - 160.0).abs() <= 1e-9);
    assert!((bounds[2].as_f64().unwrap() - 300.0).abs() <= 1e-9);
    assert!((bounds[3].as_f64().unwrap() - 160.0).abs() <= 1e-9);
    assert!((res["total_length"].as_f64().unwrap() - 200.0).abs() <= 1e-9);
}

/// Interpolate resamples by arc length when paired strokes have different point counts.
#[test]
fn interpolate_resamples_mismatched_point_counts() {
    let dir = TempDir::new("resample");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "640",
        "--height",
        "360",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{"points": [[0, 100], [100, 100]], "width": 4.0, "color": [0, 0, 0, 1]}]
        })
        .to_string(),
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 4,
            "strokes": [{"points": [[0, 200], [25, 200], [50, 200], [75, 200], [100, 200]], "width": 4.0, "color": [0, 0, 0, 1]}]
        })
        .to_string(),
    ]);
    run_ok(&[
        "drawing",
        "interpolate",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--layer",
        "ink",
        "--from",
        "0",
        "--to",
        "4",
    ]);
    let q = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "2",
    ]);
    assert_eq!(q["result"]["point_count"], 5);
    let pts = q["result"]["strokes"][0]["points"].as_array().unwrap();
    assert!((pts[2]["x"].as_f64().unwrap() - 50.0).abs() <= 1e-9);
    assert!((pts[2]["y"].as_f64().unwrap() - 150.0).abs() <= 1e-9);
}

/// AC 4: 1000 collinear points simplified with tolerance 0.5 reduce to 2 points.
#[test]
fn ac4_simplify_collinear_points() {
    let dir = TempDir::new("ac4");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "1200",
        "--height",
        "200",
    ]);

    let pts: Vec<[f64; 2]> = (0..1000).map(|i| [10.0 + i as f64, 50.0]).collect();
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{
                "points": pts,
                "width": 4.0,
                "color": [0.0, 0.0, 0.0, 1.0],
                "closed": false
            }]
        })
        .to_string(),
    ]);

    let q_before = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "0",
    ]);
    assert_eq!(q_before["result"]["point_count"], 1000);

    run_ok(&[
        "drawing",
        "edit-strokes",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--strokes",
        "s1",
        "--action",
        "simplify",
        "--tolerance",
        "0.5",
    ]);

    let q_after = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "0",
    ]);
    assert_eq!(q_after["result"]["point_count"], 2);
    let out_pts = q_after["result"]["strokes"][0]["points"]
        .as_array()
        .unwrap();
    assert_eq!(out_pts[0]["x"].as_f64().unwrap(), 10.0);
    assert_eq!(out_pts[1]["x"].as_f64().unwrap(), 1009.0);
}

/// edit-strokes supports move, smooth, and delete actions.
#[test]
fn edit_strokes_move_smooth_and_delete() {
    let dir = TempDir::new("edit");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "640",
        "--height",
        "360",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{
                "points": [[0, 0], [50, 100], [100, 0]],
                "width": 4.0,
                "color": [0, 0, 0, 1]
            }]
        })
        .to_string(),
    ]);

    run_ok(&[
        "drawing",
        "edit-strokes",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--strokes",
        "s1",
        "--action",
        "smooth",
        "--iterations",
        "1",
    ]);
    let q_smooth = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "0",
    ]);
    let mid_y = q_smooth["result"]["strokes"][0]["points"][1]["y"]
        .as_f64()
        .unwrap();
    assert!((mid_y - 50.0).abs() <= 1e-9, "mid_y={mid_y}");

    run_ok(&[
        "drawing",
        "edit-strokes",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--strokes",
        "s1",
        "--action",
        "move",
        "--offset",
        "[10, 20]",
    ]);
    let q_moved = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "0",
    ]);
    assert!(
        (q_moved["result"]["strokes"][0]["points"][0]["x"]
            .as_f64()
            .unwrap()
            - 10.0)
            .abs()
            <= 1e-9
    );
    assert!(
        (q_moved["result"]["strokes"][0]["points"][0]["y"]
            .as_f64()
            .unwrap()
            - 20.0)
            .abs()
            <= 1e-9
    );

    run_ok(&[
        "drawing",
        "edit-strokes",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--strokes",
        "s1",
        "--action",
        "delete",
    ]);
    let q_del = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "0",
    ]);
    assert_eq!(q_del["result"]["stroke_count"], 0);
}

/// AC 5: keyframe at 0, next keyframe at 12 -> rendered hashes for frames 1..=11 equal frame 0.
#[test]
fn ac5_keyframe_hold_identical_hashes() {
    let dir = TempDir::new("ac5");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();
    let out_dir = dir.path("out");

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "160",
        "--height",
        "120",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{"points": [[10, 20], [100, 20]], "width": 6.0, "color": [1, 0, 0, 1]}]
        })
        .to_string(),
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 12,
            "strokes": [{"points": [[10, 90], [100, 90]], "width": 6.0, "color": [0, 0, 1, 1]}]
        })
        .to_string(),
    ]);

    let rendered = run_ok(&[
        "drawing",
        "render",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--start",
        "0",
        "--end",
        "12",
        "--output",
        out_dir.to_str().unwrap(),
    ]);
    let frames = rendered["result"]["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 13);
    let hash0 = frames[0]["sha256"].as_str().unwrap();
    for (f, frame) in frames.iter().enumerate().take(12).skip(1) {
        let h = frame["sha256"].as_str().unwrap();
        assert_eq!(h, hash0, "frame {f} hash must equal held frame 0");
    }
    let hash12 = frames[12]["sha256"].as_str().unwrap();
    assert_ne!(hash12, hash0, "frame 12 keyframe must differ from frame 0");
}

/// AC 6: stroke count 2 vs 3 interpolation returns drawing.stroke_mismatch with revision unchanged.
#[test]
fn ac6_interpolate_stroke_mismatch_leaves_revision_unchanged() {
    let dir = TempDir::new("ac6");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "320",
        "--height",
        "240",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [
                {"points": [[10, 10], [50, 10]], "width": 2.0, "color": [0, 0, 0, 1]},
                {"points": [[10, 20], [50, 20]], "width": 2.0, "color": [0, 0, 0, 1]}
            ]
        })
        .to_string(),
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 12,
            "strokes": [
                {"points": [[10, 100], [50, 100]], "width": 2.0, "color": [0, 0, 0, 1]},
                {"points": [[10, 110], [50, 110]], "width": 2.0, "color": [0, 0, 0, 1]},
                {"points": [[10, 120], [50, 120]], "width": 2.0, "color": [0, 0, 0, 1]}
            ]
        })
        .to_string(),
    ]);

    let rev_before = read_revision(&proj);
    run_err(
        &[
            "drawing",
            "interpolate",
            "--project",
            p,
            "--drawing",
            "sketch",
            "--layer",
            "ink",
            "--from",
            "0",
            "--to",
            "12",
        ],
        "drawing.stroke_mismatch",
    );
    let rev_after = read_revision(&proj);
    assert_eq!(rev_after, rev_before);
}

/// AC 7: undoing add_strokes once restores drawing.query stroke count to prior value.
#[test]
fn ac7_undo_add_strokes_restores_count() {
    let dir = TempDir::new("ac7");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "320",
        "--height",
        "240",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [
                {"points": [[10, 10], [50, 10]], "width": 2.0, "color": [0, 0, 0, 1]}
            ]
        })
        .to_string(),
    ]);
    let q1 = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "0",
    ]);
    assert_eq!(q1["result"]["stroke_count"], 1);

    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [
                {"points": [[10, 30], [50, 30]], "width": 2.0, "color": [0, 0, 0, 1]},
                {"points": [[10, 50], [50, 50]], "width": 2.0, "color": [0, 0, 0, 1]}
            ]
        })
        .to_string(),
    ]);
    let q2 = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "0",
    ]);
    assert_eq!(q2["result"]["stroke_count"], 3);

    run_ok(&["history", "undo", "--project", p]);

    let q3 = run_ok(&[
        "drawing",
        "query",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--frame",
        "0",
    ]);
    assert_eq!(q3["result"]["stroke_count"], 1);
}

/// Epic #9 Step 5: draw a red overlay line and render transparent frames.
#[test]
fn epic9_step5_red_line_overlay_transparent() {
    let dir = TempDir::new("epic9");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();
    let out_dir = dir.path("draw");

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "overlay",
        "--width",
        "640",
        "--height",
        "360",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "overlay",
            "layer": "ink",
            "frame": 0,
            "strokes": [{
                "points": [[100, 180], [540, 180]],
                "width": 10.0,
                "color": [1.0, 0.0, 0.0, 1.0],
                "closed": false
            }]
        })
        .to_string(),
    ]);
    run_ok(&[
        "drawing",
        "render",
        "--project",
        p,
        "--drawing",
        "overlay",
        "--start",
        "0",
        "--end",
        "2",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let (w, _h, rgba) = decode_rgba_png(&out_dir.join("000000.png"));
    let on_line = pixel(&rgba, w, 320, 180);
    assert!(
        f64::from(on_line[0]) / 255.0 > 0.9
            && f64::from(on_line[1]) / 255.0 < 0.1
            && on_line[3] > 230,
        "expected red opaque pixel on line, got {on_line:?}"
    );
    let off_line = pixel(&rgba, w, 10, 10);
    assert_eq!(off_line, [0, 0, 0, 0]);
}

/// Onion skin preview renders ghosting from adjacent keyframes without modifying the project.
#[test]
fn onion_skin_preview_is_non_destructive() {
    let dir = TempDir::new("onion");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();
    let out_dir = dir.path("onion_out");

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "128",
        "--height",
        "128",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{"points": [[20, 64], [100, 64]], "width": 6.0, "color": [0, 0, 0, 1]}]
        })
        .to_string(),
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 1,
            "strokes": [{"points": [[20, 96], [100, 96]], "width": 6.0, "color": [0, 0, 0, 1]}]
        })
        .to_string(),
    ]);
    let rev_before = read_revision(&proj);

    run_ok(&[
        "drawing",
        "render",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--start",
        "1",
        "--end",
        "1",
        "--output",
        out_dir.to_str().unwrap(),
        "--onion-before",
        "1",
        "--onion-after",
        "1",
    ]);
    assert_eq!(read_revision(&proj), rev_before);

    let (w, _h, rgba) = decode_rgba_png(&out_dir.join("000001.png"));
    let ghost = pixel(&rgba, w, 60, 64);
    assert!(
        ghost[3] > 0 && ghost[3] < 255,
        "expected semi-transparent onion ghost, got {ghost:?}"
    );
    let current = pixel(&rgba, w, 60, 96);
    assert_eq!(current[3], 255);
}

/// Pressure scales local stroke width proportionally (`width * pressure`).
#[test]
fn pressure_scales_local_width() {
    let dir = TempDir::new("pressure");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();
    let out_dir = dir.path("out");

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "320",
        "--height",
        "160",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{
                "points": [{"x": 100, "y": 80, "pressure": 0.5}, {"x": 300, "y": 80, "pressure": 0.5}],
                "width": 8.0,
                "color": [0, 0, 0, 1]
            }]
        })
        .to_string(),
    ]);
    run_ok(&[
        "drawing",
        "render",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--start",
        "0",
        "--end",
        "0",
        "--output",
        out_dir.to_str().unwrap(),
    ]);
    let (_w, _h, rgba) = decode_rgba_png(&out_dir.join("000000.png"));
    let sum = alpha_sum(&rgba);
    // width 8 * pressure 0.5 = 4 * length 200 = 800
    assert!(
        (sum - 800.0).abs() / 800.0 <= 0.01,
        "expected 800 ±1%, got {sum}"
    );
}

/// Error codes and limits: already_exists, not_found, layer_not_found, stroke_not_found, invalid_point, limit_exceeded.
#[test]
fn validation_errors_and_limits() {
    let dir = TempDir::new("errors");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "320",
        "--height",
        "240",
    ]);
    run_err(
        &[
            "drawing",
            "create",
            "--project",
            p,
            "--id",
            "sketch",
            "--width",
            "320",
            "--height",
            "240",
        ],
        "drawing.already_exists",
    );
    run_err(
        &[
            "drawing",
            "query",
            "--project",
            p,
            "--drawing",
            "missing",
            "--frame",
            "0",
        ],
        "drawing.not_found",
    );
    run_err(
        &[
            "drawing",
            "interpolate",
            "--project",
            p,
            "--drawing",
            "sketch",
            "--layer",
            "missing",
            "--from",
            "0",
            "--to",
            "12",
        ],
        "drawing.layer_not_found",
    );
    run_err(
        &[
            "drawing",
            "edit-strokes",
            "--project",
            p,
            "--drawing",
            "sketch",
            "--strokes",
            "missing",
            "--action",
            "delete",
        ],
        "drawing.stroke_not_found",
    );
    run_err(
        &[
            "ops",
            "run",
            "drawing.add_strokes",
            "--project",
            p,
            "--input",
            &json!({
                "drawing": "sketch",
                "layer": "ink",
                "frame": 0,
                "strokes": [{"points": [[10, 10, 1.5], [20, 20, 1.0]], "width": 2.0, "color": [0, 0, 0, 1]}]
            })
            .to_string(),
        ],
        "drawing.invalid_point",
    );

    // Output inside project directory must be refused.
    let inside = proj.join("draw_inside");
    run_err(
        &[
            "drawing",
            "render",
            "--project",
            p,
            "--drawing",
            "sketch",
            "--start",
            "0",
            "--end",
            "0",
            "--output",
            inside.to_str().unwrap(),
        ],
        "input.invalid",
    );

    // > 100,000 points in one stroke must return drawing.limit_exceeded.
    let big_file = dir.path("too_many_points.json");
    let big_pts: Vec<[f64; 2]> = (0..100_001).map(|i| [i as f64 * 0.01, 10.0]).collect();
    let big_input = json!({
        "drawing": "sketch",
        "layer": "ink",
        "frame": 0,
        "strokes": [{"points": big_pts, "width": 2.0, "color": [0, 0, 0, 1]}]
    });
    fs::write(&big_file, serde_json::to_vec(&big_input).unwrap()).unwrap();
    let big_arg = format!("@{}", big_file.display());
    run_err(
        &[
            "ops",
            "run",
            "drawing.add_strokes",
            "--project",
            p,
            "--input",
            &big_arg,
        ],
        "drawing.limit_exceeded",
    );
}

/// Regression #318-1: interpolating empty keyframes across a huge frame span must fail cleanly
/// with `drawing.limit_exceeded` instead of allocating unboundedly.
#[test]
fn regression_318_interpolate_empty_keyframes_enforces_span_limit() {
    let dir = TempDir::new("reg318_span");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "64",
        "--height",
        "64",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({"drawing": "sketch", "layer": "ink", "frame": 0, "strokes": []}).to_string(),
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({"drawing": "sketch", "layer": "ink", "frame": 100_000, "strokes": []}).to_string(),
    ]);
    let rev_before = read_revision(&proj);
    run_err(
        &[
            "drawing",
            "interpolate",
            "--project",
            p,
            "--drawing",
            "sketch",
            "--layer",
            "ink",
            "--from",
            "0",
            "--to",
            "100000",
        ],
        "drawing.limit_exceeded",
    );
    assert_eq!(read_revision(&proj), rev_before);
}

/// Regression #318-2: crafted `next_stroke_id = u64::MAX` colliding with an existing stroke ID
/// must return `drawing.limit_exceeded` instead of looping forever.
#[test]
fn regression_318_exhausted_stroke_id_counter_fails_cleanly() {
    let dir = TempDir::new("reg318_id");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "64",
        "--height",
        "64",
    ]);
    let max_id = format!("s{}", u64::MAX);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{"id": max_id, "points": [[1, 1], [2, 2]], "width": 1.0, "color": [0, 0, 0, 1]}]
        })
        .to_string(),
    ]);
    // Set next_stroke_id = u64::MAX directly in project.json.
    let doc_path = proj.join("project.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&doc_path).unwrap()).unwrap();
    doc["drawings"]["sketch"]["next_stroke_id"] = json!(u64::MAX);
    doc.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&doc).unwrap();
    bytes.push(b'\n');
    fs::write(&doc_path, bytes).unwrap();

    let rev_before = read_revision(&proj);
    let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args([
            "ops",
            "run",
            "drawing.add_strokes",
            "--project",
            p,
            "--input",
            &json!({
                "drawing": "sketch",
                "layer": "ink",
                "frame": 0,
                "strokes": [{"points": [[3, 3], [4, 4]], "width": 1.0, "color": [0, 0, 0, 1]}]
            })
            .to_string(),
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn formora");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("drawing.add_strokes hung on exhausted next_stroke_id = u64::MAX");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    let out = child.wait_with_output().expect("wait output");
    assert_eq!(
        status.code(),
        Some(1),
        "stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        parsed["error"]["code"], "drawing.limit_exceeded",
        "{parsed}"
    );
    assert_eq!(read_revision(&proj), rev_before);
}

/// Regression #318-3a: moving a stroke so `x + dx` overflows to Infinity must fail with
/// `drawing.invalid_point` without modifying project revision.
#[test]
fn regression_318_move_overflow_to_infinity_rejected() {
    let dir = TempDir::new("reg318_move");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "64",
        "--height",
        "64",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [{"points": [[1e308, 10.0], [20.0, 10.0]], "width": 2.0, "color": [0, 0, 0, 1]}]
        })
        .to_string(),
    ]);
    let rev_before = read_revision(&proj);
    run_err(
        &[
            "drawing",
            "edit-strokes",
            "--project",
            p,
            "--drawing",
            "sketch",
            "--strokes",
            "s1",
            "--action",
            "move",
            "--offset",
            "[1e308, 0.0]",
        ],
        "drawing.invalid_point",
    );
    assert_eq!(read_revision(&proj), rev_before);
}

/// Regression #318-3b: rendering extreme finite coordinates (`±1e308`) must succeed cleanly without NaN or panic.
#[test]
fn regression_318_render_extreme_coordinates_does_not_panic() {
    let dir = TempDir::new("reg318_extreme");
    let proj = setup_project(&dir);
    let p = proj.to_str().unwrap();
    let out_dir = dir.path("out");

    run_ok(&[
        "drawing",
        "create",
        "--project",
        p,
        "--id",
        "sketch",
        "--width",
        "64",
        "--height",
        "64",
    ]);
    run_ok(&[
        "ops",
        "run",
        "drawing.add_strokes",
        "--project",
        p,
        "--input",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [
                {"points": [[-1e308, 32.0], [1e308, 32.0]], "width": 4.0, "color": [1, 0, 0, 1]},
                {"points": [[-1e308, -1e308], [1e308, -1e308], [1e308, 1e308], [-1e308, 1e308]], "width": 0.0, "color": [0, 0, 0, 1], "fill": [0, 0, 1, 1], "closed": true}
            ]
        })
        .to_string(),
    ]);
    run_ok(&[
        "drawing",
        "render",
        "--project",
        p,
        "--drawing",
        "sketch",
        "--start",
        "0",
        "--end",
        "0",
        "--output",
        out_dir.to_str().unwrap(),
    ]);
    let (w, h, rgba) = decode_rgba_png(&out_dir.join("000000.png"));
    assert_eq!((w, h), (64, 64));
    assert_eq!(rgba.len(), 64 * 64 * 4);
}
