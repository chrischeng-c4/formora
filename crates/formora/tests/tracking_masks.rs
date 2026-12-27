//! Acceptance tests for #194 (`0.8-06`: camera tracking and spline masks).
use png::{ColorType, Decoder, Encoder};
use serde_json::{Value, json};
use std::collections::BTreeMap;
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
            "formora-track-test-{}-{}",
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

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {:?}\nstdout: {text}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(text.trim()).expect("stdout must be JSON")
    }

    fn run_exit(&self, args: &[&str], expected_code: i32) -> (Value, String) {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "expected exit {expected_code} for {:?}\nstdout: {text}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        let val = serde_json::from_str(text.trim()).expect("stdout must be JSON");
        (val, text)
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let project = self.path(name);
        self.ok(&["project", "init", "--project", project.to_str().unwrap()]);
        project
    }

    fn ops_run_ok(&self, project: &Path, op: &str, input: &Value) -> (Value, String) {
        let input_path = self.path(&format!(
            "{}_{}.json",
            op.replace('.', "_"),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&input_path, serde_json::to_vec_pretty(input).unwrap()).unwrap();
        let at_arg = format!("@{}", input_path.display());
        self.run_exit(
            &[
                "ops",
                "run",
                op,
                "--project",
                project.to_str().unwrap(),
                "--input",
                &at_arg,
            ],
            0,
        )
    }

    fn ops_run_err(&self, project: &Path, op: &str, input: &Value) -> Value {
        let input_path = self.path(&format!(
            "{}_err_{}.json",
            op.replace('.', "_"),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&input_path, serde_json::to_vec_pretty(input).unwrap()).unwrap();
        let at_arg = format!("@{}", input_path.display());
        self.run_exit(
            &[
                "ops",
                "run",
                op,
                "--project",
                project.to_str().unwrap(),
                "--input",
                &at_arg,
            ],
            1,
        )
        .0
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---- deterministic PRNG for synthetic test data ----

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn uniform_01(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    fn gaussian(&mut self) -> f64 {
        let u1 = self.uniform_01().max(1e-12);
        let u2 = self.uniform_01();
        u1.max(1e-12).ln().mul_add(-2.0, 0.0).sqrt() * (2.0 * PI * u2).cos()
    }
}

// ---- small 3D math helpers for synthetic camera projection ----

fn v_sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn v_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn v_cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn v_norm(a: [f64; 3]) -> f64 {
    v_dot(a, a).sqrt()
}

fn v_normalize(a: [f64; 3]) -> [f64; 3] {
    let n = v_norm(a);
    [a[0] / n, a[1] / n, a[2] / n]
}

fn v_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    v_norm(v_sub(a, b))
}

/// Camera-to-world rotation matrix (`R_cw`) for Formora right-handed Z-up camera (`-Z` forward, `+Y` up).
fn look_at_r_cw(eye: [f64; 3], target: [f64; 3]) -> [[f64; 3]; 3] {
    let forward = v_normalize(v_sub(target, eye));
    let world_up = [0.0, 0.0, 1.0];
    let right = v_normalize(v_cross(forward, world_up));
    let up = v_cross(right, forward);
    let back = [-forward[0], -forward[1], -forward[2]];
    // Columns are [right, up, back].
    [
        [right[0], up[0], back[0]],
        [right[1], up[1], back[1]],
        [right[2], up[2], back[2]],
    ]
}

fn mat_t_mul_v(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2],
    ]
}

fn mat_t_mul_mat(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = a[0][i] * b[0][j] + a[1][i] * b[1][j] + a[2][i] * b[2][j];
        }
    }
    out
}

fn quat_to_mat(q: [f64; 4]) -> [[f64; 3]; 3] {
    let [x, y, z, w] = q;
    let xx = x * x;
    let yy = y * y;
    let zz = z * z;
    let xy = x * y;
    let xz = x * z;
    let yz = y * z;
    let wx = w * x;
    let wy = w * y;
    let wz = w * z;
    [
        [1.0 - 2.0 * (yy + zz), 2.0 * (xy - wz), 2.0 * (xz + wy)],
        [2.0 * (xy + wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz - wx)],
        [2.0 * (xz - wy), 2.0 * (yz + wx), 1.0 - 2.0 * (xx + yy)],
    ]
}

fn rotation_angle_deg(r1: [[f64; 3]; 3], r2: [[f64; 3]; 3]) -> f64 {
    let rel = mat_t_mul_mat(r1, r2);
    let trace = rel[0][0] + rel[1][1] + rel[2][2];
    let c = ((trace - 1.0) * 0.5).clamp(-1.0, 1.0);
    c.acos() * (180.0 / PI)
}

fn write_gray_png(path: &Path, width: u32, height: u32, data: &[u8]) {
    let file = fs::File::create(path).unwrap();
    let mut enc = Encoder::new(file, width, height);
    enc.set_color(ColorType::Grayscale);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().unwrap();
    writer.write_image_data(data).unwrap();
}

fn read_gray_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap();
    let dec = Decoder::new(std::io::BufReader::new(file));
    let mut reader = dec.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    assert_eq!(info.color_type, ColorType::Grayscale);
    (info.width, info.height, buf)
}

fn write_dummy_frames(dir: &Path, count: usize, width: u32, height: u32) {
    fs::create_dir_all(dir).unwrap();
    let pixels = vec![128u8; (width * height) as usize];
    for f in 0..count {
        write_gray_png(&dir.join(format!("{f:06}.png")), width, height, &pixels);
    }
}

struct SyntheticDataset {
    width: u32,
    height: u32,
    focal_mm: f64,
    sensor_width_mm: f64,
    frames: usize,
    gt_positions: Vec<[f64; 3]>,
    gt_rotations: Vec<[[f64; 3]; 3]>,
    tracks_json: Value,
    gt_point_dist: f64,
}

fn generate_synthetic_dataset(noise_px: f64, outlier_fraction: f64, seed: u64) -> SyntheticDataset {
    let width = 1280u32;
    let height = 720u32;
    let focal_mm = 35.0;
    let sensor_width_mm = 36.0;
    let fx = (focal_mm / sensor_width_mm) * f64::from(width);
    let fy = fx;
    let cx = f64::from(width) * 0.5;
    let cy = f64::from(height) * 0.5;
    let frames = 60usize;
    let n_points = 100usize;
    let mut rng = SplitMix64(seed);

    let mut points = Vec::with_capacity(n_points);
    for _ in 0..n_points {
        points.push([
            (rng.uniform_01() - 0.5) * 4.0,
            (rng.uniform_01() - 0.5) * 4.0,
            (rng.uniform_01() - 0.5) * 3.0,
        ]);
    }

    let mut gt_positions = Vec::with_capacity(frames);
    let mut gt_rotations = Vec::with_capacity(frames);
    for f in 0..frames {
        let t = f as f64 / (frames - 1) as f64;
        let angle = -0.45 + 0.90 * t;
        let radius = 8.0 - 0.8 * (t * PI).sin();
        let eye = [
            radius * angle.sin(),
            -radius * angle.cos(),
            1.2 + 0.6 * (2.0 * PI * t).sin(),
        ];
        let target = [0.2 * t, 0.0, 0.1 * (t * PI).cos()];
        gt_positions.push(eye);
        gt_rotations.push(look_at_r_cw(eye, target));
    }

    let outlier_count = ((n_points as f64) * outlier_fraction).round() as usize;
    let mut tracks_map = BTreeMap::new();
    for (p_idx, &pt) in points.iter().enumerate() {
        let is_outlier = p_idx >= n_points - outlier_count;
        let mut obs = BTreeMap::new();
        for f in 0..frames {
            let rel = v_sub(pt, gt_positions[f]);
            let p_cam = mat_t_mul_v(gt_rotations[f], rel);
            let d = -p_cam[2];
            assert!(d > 0.5, "synthetic point behind camera");
            let mut u = fx * (p_cam[0] / d) + cx;
            let mut v = fy * (-p_cam[1] / d) + cy;
            if noise_px > 0.0 {
                u += rng.gaussian() * noise_px;
                v += rng.gaussian() * noise_px;
            }
            if is_outlier {
                // Moving object outlier: drifts significantly away from static scene geometry.
                u += 25.0 + 1.8 * (f as f64);
                v -= 18.0 + 1.2 * (f as f64);
            }
            obs.insert(f.to_string(), json!([u, v]));
        }
        tracks_map.insert(format!("t{}", p_idx + 1), json!({"observations": obs}));
    }

    let gt_point_dist = v_dist(points[0], points[1]);
    SyntheticDataset {
        width,
        height,
        focal_mm,
        sensor_width_mm,
        frames,
        gt_positions,
        gt_rotations,
        tracks_json: json!(tracks_map),
        gt_point_dist,
    }
}

fn path_length(positions: &[[f64; 3]]) -> f64 {
    positions.windows(2).map(|w| v_dist(w[0], w[1])).sum()
}

fn circle_mask_input(
    id: &str,
    width: u32,
    height: u32,
    cx: f64,
    cy: f64,
    r: f64,
    feather: f64,
) -> Value {
    let k = 4.0 * (2.0_f64.sqrt() - 1.0) / 3.0 * r;
    json!({
        "id": id,
        "width": width,
        "height": height,
        "feather": feather,
        "splines": [{
            "id": "circle",
            "mode": "add",
            "closed": true,
            "points": [
                {"pos": [cx + r, cy], "handle_in": [0.0, -k], "handle_out": [0.0, k]},
                {"pos": [cx, cy + r], "handle_in": [k, 0.0], "handle_out": [-k, 0.0]},
                {"pos": [cx - r, cy], "handle_in": [0.0, k], "handle_out": [0.0, -k]},
                {"pos": [cx, cy - r], "handle_in": [-k, 0.0], "handle_out": [k, 0.0]}
            ]
        }]
    })
}

fn coverage_sum(pixels: &[u8]) -> f64 {
    pixels.iter().map(|&v| f64::from(v) / 255.0).sum()
}

fn coverage_centroid_x(pixels: &[u8], width: u32, height: u32) -> f64 {
    let mut sum_w = 0.0;
    let mut sum_wx = 0.0;
    for y in 0..height {
        for x in 0..width {
            let w = f64::from(pixels[(y * width + x) as usize]) / 255.0;
            sum_w += w;
            sum_wx += w * (f64::from(x) + 0.5);
        }
    }
    sum_wx / sum_w
}

// ---- AC 1: clean 60-frame, 100-point synthetic camera solve ----

#[test]
fn ac1_synthetic_60_frames_100_points_rotation_and_position_accuracy() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let ds = generate_synthetic_dataset(0.0, 0.0, 42);
    let frames_dir = ws.path("plate_frames");
    write_dummy_frames(&frames_dir, ds.frames, ds.width, ds.height);

    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "plate",
        "--file",
        frames_dir.to_str().unwrap(),
    ]);
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({"clip": "plate", "tracks": ds.tracks_json}),
    );

    let (solve_res, _) = ws.ops_run_ok(
        &project,
        "tracking.solve",
        &json!({
            "clip": "plate",
            "focal_length_mm": ds.focal_mm,
            "sensor_width_mm": ds.sensor_width_mm,
            "seed": 1
        }),
    );
    let res = &solve_res["result"];
    let mean_err = res["mean_reprojection_error_px"].as_f64().unwrap();
    assert!(
        mean_err < 0.1,
        "clean mean reprojection error too high: {mean_err}"
    );

    let solved_frames = res["frames"].as_array().unwrap();
    assert_eq!(solved_frames.len(), ds.frames);

    // Align scale via total path length and rotate/translate frame 0 to GT frame 0.
    let solved_pos_raw: Vec<[f64; 3]> = solved_frames
        .iter()
        .map(|f| {
            let p = f["position"].as_array().unwrap();
            [
                p[0].as_f64().unwrap(),
                p[1].as_f64().unwrap(),
                p[2].as_f64().unwrap(),
            ]
        })
        .collect();
    let solved_rot_raw: Vec<[[f64; 3]; 3]> = solved_frames
        .iter()
        .map(|f| {
            let q = f["rotation"].as_array().unwrap();
            quat_to_mat([
                q[0].as_f64().unwrap(),
                q[1].as_f64().unwrap(),
                q[2].as_f64().unwrap(),
                q[3].as_f64().unwrap(),
            ])
        })
        .collect();

    let gt_len = path_length(&ds.gt_positions);
    let solved_len = path_length(&solved_pos_raw);
    assert!(solved_len > 1e-6, "solved path length is degenerate");
    let scale = gt_len / solved_len;

    // Frame 0 relative rotation and position error.
    let mut max_rot_err_deg = 0.0f64;
    let mut max_pos_err = 0.0f64;
    for f in 0..ds.frames {
        let gt_rel_r = mat_t_mul_mat(ds.gt_rotations[0], ds.gt_rotations[f]);
        let sol_rel_r = mat_t_mul_mat(solved_rot_raw[0], solved_rot_raw[f]);
        let rot_err = rotation_angle_deg(gt_rel_r, sol_rel_r);
        max_rot_err_deg = max_rot_err_deg.max(rot_err);

        let gt_rel_p = mat_t_mul_v(
            ds.gt_rotations[0],
            v_sub(ds.gt_positions[f], ds.gt_positions[0]),
        );
        let sol_rel_p_raw = mat_t_mul_v(
            solved_rot_raw[0],
            v_sub(solved_pos_raw[f], solved_pos_raw[0]),
        );
        let sol_rel_p = [
            sol_rel_p_raw[0] * scale,
            sol_rel_p_raw[1] * scale,
            sol_rel_p_raw[2] * scale,
        ];
        max_pos_err = max_pos_err.max(v_dist(gt_rel_p, sol_rel_p));
    }

    assert!(
        max_rot_err_deg < 0.1,
        "max rotation error {max_rot_err_deg:.5} deg exceeds 0.1 deg"
    );
    let pos_pct = (max_pos_err / gt_len) * 100.0;
    assert!(
        pos_pct < 0.5,
        "max scale-aligned position error {pos_pct:.5}% exceeds 0.5% of path length"
    );

    // Verify tracking.apply writes camera entity, FOV, and bound sequence animation.
    ws.ok(&[
        "sequence",
        "create",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "60",
    ]);
    ws.ok(&[
        "tracking",
        "apply",
        "--project",
        project.to_str().unwrap(),
        "--clip",
        "plate",
        "--sequence",
        "main",
        "--camera",
        "solved",
        "--origin-track",
        "t1",
        "--scale-tracks",
        "t1,t2",
        "--distance-m",
        &format!("{:.6}", ds.gt_point_dist),
    ]);
    let eval0 = ws.ok(&[
        "sequence",
        "evaluate",
        "--project",
        project.to_str().unwrap(),
        "--sequence",
        "main",
        "--frame",
        "0",
    ]);
    let eval30 = ws.ok(&[
        "sequence",
        "evaluate",
        "--project",
        project.to_str().unwrap(),
        "--sequence",
        "main",
        "--frame",
        "30",
    ]);
    assert_eq!(eval0["result"]["camera"], "solved");
    let p0 = eval0["result"]["position"].as_array().unwrap();
    let p30 = eval30["result"]["position"].as_array().unwrap();
    let moved = v_dist(
        [
            p0[0].as_f64().unwrap(),
            p0[1].as_f64().unwrap(),
            p0[2].as_f64().unwrap(),
        ],
        [
            p30[0].as_f64().unwrap(),
            p30[1].as_f64().unwrap(),
            p30[2].as_f64().unwrap(),
        ],
    );
    let gt_moved = v_dist(ds.gt_positions[0], ds.gt_positions[30]);
    assert!(
        (moved - gt_moved).abs() / gt_moved < 0.02,
        "applied camera movement {moved} disagrees with gt {gt_moved}"
    );
}

// ---- AC 2: 0.5 px Gaussian noise + 10% outlier tracks ----

#[test]
fn ac2_noisy_with_10_percent_outliers_under_1px_inlier_error() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let ds = generate_synthetic_dataset(0.5, 0.10, 777);
    let frames_dir = ws.path("plate_noisy");
    write_dummy_frames(&frames_dir, ds.frames, ds.width, ds.height);

    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "plate",
        "--file",
        frames_dir.to_str().unwrap(),
    ]);
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({"clip": "plate", "tracks": ds.tracks_json}),
    );

    let (solve_res, _) = ws.ops_run_ok(
        &project,
        "tracking.solve",
        &json!({
            "clip": "plate",
            "focal_length_mm": ds.focal_mm,
            "sensor_width_mm": ds.sensor_width_mm,
            "seed": 7
        }),
    );
    let res = &solve_res["result"];
    let mean_err = res["mean_reprojection_error_px"].as_f64().unwrap();
    let outliers = res["outlier_tracks"].as_u64().unwrap();
    let inliers = res["inlier_tracks"].as_u64().unwrap();
    assert!(
        outliers >= 10,
        "expected >= 10 rejected outlier tracks, got {outliers} (inliers={inliers}, err={mean_err})"
    );
    assert!(inliers >= 80, "expected >= 80 inlier tracks, got {inliers}");
    assert!(
        mean_err < 1.0,
        "expected mean inlier reprojection error < 1.0 px, got {mean_err}"
    );
}

// ---- AC 3: Subpixel translation tracking (3.25, -1.5) px/frame over 30 frames ----

fn sample_procedural_texture(x: f64, y: f64) -> f64 {
    let v = 0.5
        + 0.18 * (x * 0.19).sin() * (y * 0.17).cos()
        + 0.14 * ((x + y) * 0.31).sin()
        + 0.12 * ((x - 1.3 * y) * 0.23).cos()
        + 0.06 * (x * 0.07 + 0.5).sin() * (y * 0.09 - 0.3).sin();
    // Add crisp Gaussian blobs for strong Shi-Tomasi corners.
    let mut blobs = 0.0;
    for &(bx, by, amp) in &[
        (80.0, 120.0, 0.35),
        (110.0, 150.0, -0.35),
        (95.0, 100.0, 0.30),
        (140.0, 130.0, -0.30),
        (65.0, 155.0, 0.32),
        (125.0, 95.0, -0.32),
    ] {
        let dx = x - bx;
        let dy = y - by;
        blobs += amp * (-(dx * dx + dy * dy) / 28.0).exp();
    }
    (v + blobs).clamp(0.0, 1.0)
}

#[test]
fn ac3_subpixel_translation_tracking_30_frames() {
    let ws = Workspace::new();
    let project = ws.init_project("track.formora");
    let frames_dir = ws.path("shift_frames");
    fs::create_dir_all(&frames_dir).unwrap();
    let w = 256u32;
    let h = 256u32;
    let dx_per_frame = 3.25;
    let dy_per_frame = -1.5;
    let frames = 30usize;

    // Build base high-res frame 0 and warp subsequent frames via bilinear subpixel shift.
    let mut base = vec![0.0f64; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            base[(y * w + x) as usize] = sample_procedural_texture(f64::from(x), f64::from(y));
        }
    }
    let sample_bilinear = |sx: f64, sy: f64| -> f64 {
        let x = sx.clamp(0.0, f64::from(w - 1));
        let y = sy.clamp(0.0, f64::from(h - 1));
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(w as usize - 1);
        let y1 = (y0 + 1).min(h as usize - 1);
        let fx = x - x0 as f64;
        let fy = y - y0 as f64;
        let v00 = base[y0 * w as usize + x0];
        let v10 = base[y0 * w as usize + x1];
        let v01 = base[y1 * w as usize + x0];
        let v11 = base[y1 * w as usize + x1];
        let top = v00 + (v10 - v00) * fx;
        let bot = v01 + (v11 - v01) * fx;
        top + (bot - top) * fy
    };

    for f in 0..frames {
        let shift_x = dx_per_frame * (f as f64);
        let shift_y = dy_per_frame * (f as f64);
        let mut pixels = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let val = sample_bilinear(f64::from(x) - shift_x, f64::from(y) - shift_y);
                pixels[(y * w + x) as usize] = (val.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        write_gray_png(&frames_dir.join(format!("{f:06}.png")), w, h, &pixels);
    }

    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "plate",
        "--file",
        frames_dir.to_str().unwrap(),
    ]);

    // Seed a track near our crisp corner region (keeps inside 256x256 across all 30 frames: +94, -43).
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({
            "clip": "plate",
            "tracks": {
                "p1": {"observations": {"0": [80.0, 120.0]}},
                "p2": {"observations": {"0": [110.0, 150.0]}},
                "p3": {"observations": {"0": [95.0, 100.0]}}
            }
        }),
    );

    let tracked = ws.ok(&[
        "tracking",
        "track",
        "--project",
        project.to_str().unwrap(),
        "--clip",
        "plate",
        "--tracks",
        "all",
        "--start",
        "0",
        "--end",
        "29",
    ]);
    let tracks = tracked["result"]["tracks"].as_object().unwrap();
    for (id, start_pos) in [
        ("p1", [80.0, 120.0]),
        ("p2", [110.0, 150.0]),
        ("p3", [95.0, 100.0]),
    ] {
        let obs = tracks[id]["observations"].as_array().unwrap();
        assert_eq!(
            obs.len(),
            frames,
            "track {id} lost early: len={}",
            obs.len()
        );
        let last = obs.last().unwrap();
        let ex = start_pos[0] + dx_per_frame * ((frames - 1) as f64);
        let ey = start_pos[1] + dy_per_frame * ((frames - 1) as f64);
        let ax = last["x"].as_f64().unwrap();
        let ay = last["y"].as_f64().unwrap();
        let err = (ax - ex).hypot(ay - ey);
        assert!(
            err < 0.2,
            "track {id} final error {err:.4} px exceeds 0.2 px (got ({ax}, {ay}), expected ({ex}, {ey}))"
        );
    }

    // Also verify Shi-Tomasi detection works deterministically.
    let det = ws.ok(&[
        "tracking",
        "detect",
        "--project",
        project.to_str().unwrap(),
        "--clip",
        "plate",
        "--frame",
        "0",
        "--max",
        "12",
    ]);
    assert!(det["result"]["detected"].as_u64().unwrap() >= 8);
}

// ---- AC 4: 7 tracks -> not_enough_tracks; stationary & pure rotation -> degenerate_motion ----

#[test]
fn ac4_not_enough_tracks_and_degenerate_motion() {
    let ws = Workspace::new();
    let project = ws.init_project("deg.formora");
    let frames_dir = ws.path("deg_frames");
    write_dummy_frames(&frames_dir, 10, 640, 360);

    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "plate",
        "--file",
        frames_dir.to_str().unwrap(),
    ]);

    // 7 tracks -> tracking.not_enough_tracks.
    let mut seven = BTreeMap::new();
    for i in 0..7 {
        seven.insert(
            format!("t{}", i + 1),
            json!({"observations": {"0": [100.0 + i as f64 * 40.0, 180.0], "1": [105.0 + i as f64 * 40.0, 180.0]}}),
        );
    }
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({"clip": "plate", "tracks": seven}),
    );
    let err7 = ws.ops_run_err(
        &project,
        "tracking.solve",
        &json!({"clip": "plate", "focal_length_mm": 35.0, "sensor_width_mm": 36.0, "seed": 1}),
    );
    assert_eq!(err7["error"]["code"], "tracking.not_enough_tracks");

    // Stationary camera (12 tracks with identical pixel coords across 10 frames).
    let mut stationary = BTreeMap::new();
    for i in 0..12 {
        let mut obs = BTreeMap::new();
        for f in 0..10 {
            obs.insert(
                f.to_string(),
                json!([120.0 + (i % 4) as f64 * 120.0, 80.0 + (i / 4) as f64 * 90.0]),
            );
        }
        stationary.insert(format!("s{}", i + 1), json!({"observations": obs}));
    }
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({"clip": "plate", "tracks": stationary}),
    );
    let err_stat = ws.ops_run_err(
        &project,
        "tracking.solve",
        &json!({"clip": "plate", "focal_length_mm": 35.0, "sensor_width_mm": 36.0, "seed": 1}),
    );
    assert_eq!(err_stat["error"]["code"], "tracking.degenerate_motion");

    // Pure rotation (panning yaw with fixed camera center -> zero parallax).
    let fx = (35.0 / 36.0) * 640.0;
    let cx = 320.0;
    let cy = 180.0;
    let mut rng = SplitMix64(12345);
    let mut pure_rot = BTreeMap::new();
    for i in 0..20 {
        let pt = [
            (rng.uniform_01() - 0.5) * 6.0,
            6.0 + rng.uniform_01() * 6.0,
            (rng.uniform_01() - 0.5) * 4.0,
        ];
        let mut obs = BTreeMap::new();
        for f in 0..10 {
            let yaw = 0.03 * (f as f64);
            let target = [yaw.sin() * 10.0, yaw.cos() * 10.0, 0.0];
            let r = look_at_r_cw([0.0, 0.0, 0.0], target);
            let p_cam = mat_t_mul_v(r, pt);
            let d = -p_cam[2];
            obs.insert(
                f.to_string(),
                json!([fx * (p_cam[0] / d) + cx, fx * (-p_cam[1] / d) + cy]),
            );
        }
        pure_rot.insert(format!("r{}", i + 1), json!({"observations": obs}));
    }
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({"clip": "plate", "tracks": pure_rot}),
    );
    let err_rot = ws.ops_run_err(
        &project,
        "tracking.solve",
        &json!({"clip": "plate", "focal_length_mm": 35.0, "sensor_width_mm": 36.0, "seed": 1}),
    );
    assert_eq!(err_rot["error"]["code"], "tracking.degenerate_motion");
}

// ---- AC 5: Same seed solves to byte-identical JSON ----

#[test]
fn ac5_same_seed_byte_identical_json() {
    let ws = Workspace::new();
    let p1 = ws.init_project("a.formora");
    let p2 = ws.init_project("b.formora");
    let ds = generate_synthetic_dataset(0.25, 0.05, 999);
    let frames_dir = ws.path("det_frames");
    write_dummy_frames(&frames_dir, ds.frames, ds.width, ds.height);

    for p in [&p1, &p2] {
        ws.ok(&[
            "tracking",
            "clip-add",
            "--project",
            p.to_str().unwrap(),
            "--id",
            "plate",
            "--file",
            frames_dir.to_str().unwrap(),
        ]);
        ws.ops_run_ok(
            p,
            "tracking.set_tracks",
            &json!({"clip": "plate", "tracks": ds.tracks_json}),
        );
    }

    let req = json!({
        "clip": "plate",
        "focal_length_mm": ds.focal_mm,
        "sensor_width_mm": ds.sensor_width_mm,
        "seed": 2026
    });
    let (_, raw1) = ws.ops_run_ok(&p1, "tracking.solve", &req);
    let (_, raw2) = ws.ops_run_ok(&p2, "tracking.solve", &req);
    assert_eq!(
        raw1, raw2,
        "tracking.solve with identical seed must be byte-identical"
    );
}

// ---- AC 6: Radius 100 px circular Bezier mask coverage sum within 1% of pi * 100^2 ----

#[test]
fn ac6_circle_bezier_mask_area_within_1_percent() {
    let ws = Workspace::new();
    let project = ws.init_project("mask.formora");
    let out_dir = ws.path("mask_circle");
    let mask = circle_mask_input("circle", 300, 300, 150.0, 150.0, 100.0, 0.0);
    ws.ops_run_ok(&project, "mask.set", &mask);

    ws.ok(&[
        "mask",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--mask",
        "circle",
        "--start",
        "0",
        "--end",
        "0",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let (w, h, pixels) = read_gray_png(&out_dir.join("000000.png"));
    assert_eq!((w, h), (300, 300));
    let sum = coverage_sum(&pixels);
    let expected = PI * 100.0 * 100.0;
    let rel_err = (sum - expected).abs() / expected;
    assert!(
        rel_err < 0.01,
        "circle mask coverage sum {sum:.2} differs from pi*100^2={expected:.2} by {:.3}%",
        rel_err * 100.0
    );
}

// ---- AC 7: Keyframed mask translation +100 px from frame 0 to 10 -> frame 5 centroid +50 ± 0.5 px ----

#[test]
fn ac7_keyframed_mask_translation_midpoint_centroid() {
    let ws = Workspace::new();
    let project = ws.init_project("mask_anim.formora");
    let out_dir = ws.path("mask_anim_out");

    let mk_rect = |dx: f64| {
        json!([
            {"pos": [60.0 + dx, 80.0], "handle_in": [0.0, 0.0], "handle_out": [0.0, 0.0]},
            {"pos": [140.0 + dx, 80.0], "handle_in": [0.0, 0.0], "handle_out": [0.0, 0.0]},
            {"pos": [140.0 + dx, 160.0], "handle_in": [0.0, 0.0], "handle_out": [0.0, 0.0]},
            {"pos": [60.0 + dx, 160.0], "handle_in": [0.0, 0.0], "handle_out": [0.0, 0.0]}
        ])
    };

    ws.ops_run_ok(
        &project,
        "mask.set",
        &json!({
            "id": "mover",
            "width": 320,
            "height": 240,
            "feather": 0.0,
            "splines": [{
                "id": "box",
                "mode": "add",
                "closed": true,
                "points": mk_rect(0.0),
                "keyframes": [
                    {"frame": 0, "points": mk_rect(0.0)},
                    {"frame": 10, "points": mk_rect(100.0)}
                ]
            }]
        }),
    );

    ws.ok(&[
        "mask",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--mask",
        "mover",
        "--start",
        "0",
        "--end",
        "10",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let (w0, h0, p0) = read_gray_png(&out_dir.join("000000.png"));
    let (w5, h5, p5) = read_gray_png(&out_dir.join("000005.png"));
    let (w10, h10, p10) = read_gray_png(&out_dir.join("000010.png"));
    let c0 = coverage_centroid_x(&p0, w0, h0);
    let c5 = coverage_centroid_x(&p5, w5, h5);
    let c10 = coverage_centroid_x(&p10, w10, h10);
    assert!(
        (c10 - c0 - 100.0).abs() <= 0.5,
        "c10-c0={} expected 100",
        c10 - c0
    );
    assert!(
        (c5 - c0 - 50.0).abs() <= 0.5,
        "c5-c0={} expected 50±0.5",
        c5 - c0
    );
}

// ---- Compositor spline_mask node + subtract + feather + occlusion stop + AVI import ----

#[test]
fn spline_mask_compositor_node_and_subtract_feather() {
    let ws = Workspace::new();
    let project = ws.init_project("comp_mask.formora");

    // Outer box 10..90 with inner hole 35..65 subtracted.
    ws.ops_run_ok(
        &project,
        "mask.set",
        &json!({
            "id": "donut",
            "width": 100,
            "height": 100,
            "feather": 0.0,
            "splines": [
                {
                    "id": "outer",
                    "mode": "add",
                    "closed": true,
                    "points": [
                        {"pos": [10.0, 10.0]}, {"pos": [90.0, 10.0]},
                        {"pos": [90.0, 90.0]}, {"pos": [10.0, 90.0]}
                    ]
                },
                {
                    "id": "hole",
                    "mode": "subtract",
                    "closed": true,
                    "points": [
                        {"pos": [35.0, 35.0]}, {"pos": [65.0, 35.0]},
                        {"pos": [65.0, 65.0]}, {"pos": [35.0, 65.0]}
                    ]
                }
            ]
        }),
    );

    ws.ops_run_ok(
        &project,
        "composite.set_graph",
        &json!({
            "id": "g",
            "nodes": {
                "fg": {"type": "solid_color", "params": {"width": 100, "height": 100, "color": [1.0, 0.0, 0.0, 1.0]}},
                "bg": {"type": "solid_color", "params": {"width": 100, "height": 100, "color": [0.0, 0.0, 1.0, 1.0]}},
                "m": {"type": "spline_mask", "params": {"mask": "donut"}},
                "over": {"type": "alpha_over"},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "fg", "from_socket": "image", "to_node": "over", "to_socket": "fg"},
                {"from_node": "bg", "from_socket": "image", "to_node": "over", "to_socket": "bg"},
                {"from_node": "m", "from_socket": "mask", "to_node": "over", "to_socket": "mask"},
                {"from_node": "over", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let comp_out = ws.path("comp_out");
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "g",
        "--start",
        "0",
        "--end",
        "0",
        "--output",
        comp_out.to_str().unwrap(),
    ]);
    let frame_path = comp_out.join("000000.png");

    // Ring (20, 50) should be red.
    let s_ring = ws.ok(&[
        "image",
        "sample",
        "--file",
        frame_path.to_str().unwrap(),
        "--x",
        "20",
        "--y",
        "50",
    ]);
    assert!(s_ring["result"]["linear"][0].as_f64().unwrap() > 0.9);
    assert!(s_ring["result"]["linear"][2].as_f64().unwrap() < 0.1);

    // Subtracted hole (50, 50) should be blue.
    let s_hole = ws.ok(&[
        "image",
        "sample",
        "--file",
        frame_path.to_str().unwrap(),
        "--x",
        "50",
        "--y",
        "50",
    ]);
    assert!(s_hole["result"]["linear"][2].as_f64().unwrap() > 0.9);
    assert!(s_hole["result"]["linear"][0].as_f64().unwrap() < 0.1);

    // Outside (2, 2) should be blue.
    let s_out = ws.ok(&[
        "image",
        "sample",
        "--file",
        frame_path.to_str().unwrap(),
        "--x",
        "2",
        "--y",
        "2",
    ]);
    assert!(s_out["result"]["linear"][2].as_f64().unwrap() > 0.9);
}

#[test]
fn track_stops_on_low_confidence_and_avi_import() {
    let ws = Workspace::new();
    let project = ws.init_project("stop.formora");
    let frames_dir = ws.path("occ_frames");
    fs::create_dir_all(&frames_dir).unwrap();
    let w = 128u32;
    let h = 128u32;
    for f in 0..6 {
        let mut pixels = vec![0u8; (w * h) as usize];
        if f < 3 {
            for y in 0..h {
                for x in 0..w {
                    let v = sample_procedural_texture(f64::from(x) + 30.0, f64::from(y) + 70.0);
                    pixels[(y * w + x) as usize] = (v * 255.0).round() as u8;
                }
            }
        }
        // Frames 3..6 are solid black (occlusion -> confidence drops below 0.8).
        write_gray_png(&frames_dir.join(format!("{f:06}.png")), w, h, &pixels);
    }

    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "occ",
        "--file",
        frames_dir.to_str().unwrap(),
    ]);
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({"clip": "occ", "tracks": {"t1": {"observations": {"0": [50.0, 50.0]}}}}),
    );
    let tracked = ws.ok(&[
        "tracking",
        "track",
        "--project",
        project.to_str().unwrap(),
        "--clip",
        "occ",
        "--tracks",
        "t1",
        "--start",
        "0",
        "--end",
        "5",
    ]);
    let t1 = &tracked["result"]["tracks"]["t1"];
    assert_eq!(t1["status"], "lost");
    let end_f = t1["end_frame"].as_u64().unwrap();
    assert!(
        end_f < 3,
        "expected track to stop before occluded frame 3, got {end_f}"
    );

    // Also test AVI clip import using committed fixture tests/fixtures/video/sample.avi.
    let fixture_avi =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/video/sample.avi");
    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "avi_clip",
        "--file",
        fixture_avi.to_str().unwrap(),
    ]);
}

// ---- Review #418 regression tests ----

#[test]
fn regression_418_detect_handles_u64_max_track_id_without_overflow() {
    let ws = Workspace::new();
    let project = ws.init_project("u64max.formora");
    let frames_dir = ws.path("u64max_frames");
    fs::create_dir_all(&frames_dir).unwrap();
    let w = 64u32;
    let h = 64u32;
    let mut pixels = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let v = sample_procedural_texture(f64::from(x) + 60.0, f64::from(y) + 90.0);
            pixels[(y * w + x) as usize] = (v * 255.0).round() as u8;
        }
    }
    write_gray_png(&frames_dir.join("000000.png"), w, h, &pixels);

    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "plate",
        "--file",
        frames_dir.to_str().unwrap(),
    ]);
    let max_id = format!("t{}", u64::MAX);
    let mut tracks = BTreeMap::new();
    tracks.insert(max_id.clone(), json!({"observations": {"0": [20.0, 20.0]}}));
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({"clip": "plate", "tracks": tracks}),
    );

    let det = ws.ok(&[
        "tracking",
        "detect",
        "--project",
        project.to_str().unwrap(),
        "--clip",
        "plate",
        "--frame",
        "0",
        "--max",
        "4",
    ]);
    assert!(det["result"]["detected"].as_u64().unwrap() >= 1);
    assert!(
        !det["result"]["tracks"]
            .as_object()
            .unwrap()
            .contains_key(&max_id)
    );
}

#[test]
fn regression_418_set_tracks_enforces_track_count_limit() {
    let ws = Workspace::new();
    let project = ws.init_project("lim.formora");
    let frames_dir = ws.path("lim_frames");
    write_dummy_frames(&frames_dir, 2, 16, 16);
    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "plate",
        "--file",
        frames_dir.to_str().unwrap(),
    ]);

    let mut too_many = BTreeMap::new();
    for i in 0..4097 {
        too_many.insert(format!("p{i}"), json!({"observations": {"0": [1.0, 1.0]}}));
    }
    let err = ws.ops_run_err(
        &project,
        "tracking.set_tracks",
        &json!({"clip": "plate", "tracks": too_many}),
    );
    assert_eq!(err["error"]["code"], "limit.exceeded");
}

#[test]
fn regression_418_apply_handles_long_ids_and_extreme_distance_overflow() {
    let ws = Workspace::new();
    let project = ws.init_project("longid.formora");
    let ds = generate_synthetic_dataset(0.0, 0.0, 99);
    let frames_dir = ws.path("longid_frames");
    write_dummy_frames(&frames_dir, ds.frames, ds.width, ds.height);
    let long_clip = "c".repeat(100);
    let long_cam = "k".repeat(100);

    ws.ok(&[
        "tracking",
        "clip-add",
        "--project",
        project.to_str().unwrap(),
        "--id",
        &long_clip,
        "--file",
        frames_dir.to_str().unwrap(),
    ]);
    ws.ops_run_ok(
        &project,
        "tracking.set_tracks",
        &json!({"clip": long_clip, "tracks": ds.tracks_json}),
    );
    ws.ops_run_ok(
        &project,
        "tracking.solve",
        &json!({
            "clip": long_clip,
            "focal_length_mm": ds.focal_mm,
            "sensor_width_mm": ds.sensor_width_mm,
            "seed": 1
        }),
    );
    ws.ok(&[
        "sequence",
        "create",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "main",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--frames",
        "60",
    ]);

    // Extreme distance_m with scale_tracks overflowing scale / position must return tracking.invalid_parameter (not scene.invalid).
    let err = ws.ops_run_err(
        &project,
        "tracking.apply",
        &json!({
            "clip": long_clip,
            "sequence": "main",
            "camera": long_cam,
            "scale_tracks": "t1,t2",
            "distance_m": 1e308
        }),
    );
    assert_eq!(err["error"]["code"], "tracking.invalid_parameter");

    // Long clip + camera IDs must succeed with a bounded valid action ID (<= 128 chars).
    let (applied, _) = ws.ops_run_ok(
        &project,
        "tracking.apply",
        &json!({
            "clip": long_clip,
            "sequence": "main",
            "camera": long_cam,
            "distance_m": 1.0
        }),
    );
    let action_id = applied["result"]["action"].as_str().unwrap();
    assert!(
        action_id.len() <= 128,
        "action ID length {} exceeds 128: {action_id}",
        action_id.len()
    );
}
