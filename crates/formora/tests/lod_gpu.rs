//! Acceptance tests for issue #158: GPU cluster culling & rendering (`render.image --cluster-lod`).
//! See `docs/lod.md` and `docs/render.md`.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("formora-lod-gpu-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn project(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        let out = run_cli(&["project", "init", "--project", dir.to_str().unwrap()]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        dir
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .output()
        .expect("run formora binary")
}

fn run_ok(args: &[&str]) -> Value {
    let out = run_cli(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "expected exit 0 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    doc
}

fn run_err(args: &[&str], expected_code: &str) -> Value {
    let out = run_cli(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit 1 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], false, "{doc}");
    assert_eq!(doc["error"]["code"], expected_code, "{doc}");
    doc
}

fn run_op(project: &str, op: &str, input: Value) -> Value {
    let text = input.to_string();
    run_ok(&[
        "ops",
        "run",
        op,
        "--project",
        project,
        "--input",
        &text,
    ])
}

fn run_op_err(project: &str, op: &str, input: Value, expected_code: &str) -> Value {
    let text = input.to_string();
    run_err(
        &[
            "ops",
            "run",
            op,
            "--project",
            project,
            "--input",
            &text,
        ],
        expected_code,
    )
}

fn has_gpu_adapter() -> bool {
    let doc = run_ok(&["render", "info"]);
    doc["result"]["adapters"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
        && doc["result"]["default_engine"] == "gpu"
}

fn decode_rgba8(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = std::io::BufReader::new(fs::File::open(path).unwrap());
    let decoder = png::Decoder::new(file);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    (info.width, info.height, buf)
}

fn build_sphere_scene(project: &str, mesh: &str, level: u32, cluster_triangles: usize) {
    run_op(
        project,
        "mesh.primitive_ico_sphere",
        json!({ "mesh": mesh, "radius": 1.0, "level": level }),
    );
    run_op(
        project,
        "scene.create",
        json!({
            "id": "sphere_ent",
            "kind": "mesh",
            "mesh": mesh,
        }),
    );
    run_op(
        project,
        "lod.build",
        json!({ "mesh": mesh, "cluster_triangles": cluster_triangles, "threads": 2 }),
    );
}

fn create_camera_looking_at_origin(project: &str, id: &str, pos: [f64; 3], fov_deg: f64) {
    // Forward vector from `pos` to origin, right-handed Z up, Euler XYZ with camera local -Z looking forward.
    let dx = -pos[0];
    let dy = -pos[1];
    let dz = -pos[2];
    let horiz = (dx * dx + dy * dy).sqrt();
    let yaw_deg = (-dx).atan2(dy).to_degrees();
    let pitch_deg = 90.0 + dz.atan2(horiz).to_degrees();
    run_op(
        project,
        "scene.create",
        json!({
            "id": id,
            "kind": "camera",
            "translation": pos,
            "rotation_euler_degrees": [pitch_deg, 0.0, yaw_deg],
            "vertical_fov_degrees": fov_deg,
            "near": 0.1,
            "far": 1000.0,
        }),
    );
}

/// AC1: Fixed 20 cameras; with occlusion culling disabled, selected cluster count matches `lod.cut` identically.
#[test]
fn ac1_twenty_cameras_match_lod_cut_with_occlusion_disabled() {
    let dir = TempDir::new("ac1");
    let proj = dir.project("scene.formora");
    let p = proj.to_str().unwrap();
    build_sphere_scene(p, "ico", 4, 64);

    let gpu_available = has_gpu_adapter();
    let engine = if gpu_available { "gpu" } else { "cpu" };
    if !gpu_available {
        eprintln!(
            "SKIPPED live GPU AC1 check: no graphics adapter available (running CPU parity check)"
        );
    }

    let distances = [4.5, 6.0, 10.0, 18.0, 35.0];
    let azimuths = [0.0_f64, 72.0, 144.0, 216.0];
    let mut cam_idx = 0usize;
    for (di, &dist) in distances.iter().enumerate() {
        for (ai, &az_deg) in azimuths.iter().enumerate() {
            let az = az_deg.to_radians();
            let elev = ((di as f64) * 10.0 - 15.0).to_radians();
            let pos = [
                dist * elev.cos() * az.sin(),
                -dist * elev.cos() * az.cos(),
                dist * elev.sin(),
            ];
            let cam_id = format!("cam_{cam_idx}");
            let fov = 40.0 + (ai as f64) * 5.0;
            create_camera_looking_at_origin(p, &cam_id, pos, fov);

            let view = format!("camera:{cam_id}");
            let cut = run_op(
                p,
                "lod.cut",
                json!({
                    "mesh": "ico",
                    "view": view,
                    "pixel_error": 1.5,
                    "width": 128,
                    "height": 128,
                }),
            );
            let expected_clusters = cut["result"]["selected_clusters"].as_u64().unwrap();
            let expected_tris = cut["result"]["total_triangles"].as_u64().unwrap();

            let out = dir.file(&format!("ac1_{cam_idx}.png"));
            let rendered = run_op(
                p,
                "render.image",
                json!({
                    "output": out,
                    "overwrite": true,
                    "view": view,
                    "width": 128,
                    "height": 128,
                    "passes": ["color"],
                    "engine": engine,
                    "cluster_lod": true,
                    "pixel_error": 1.5,
                    "occlusion_culling": false,
                }),
            );
            assert_eq!(
                rendered["result"]["clusters_drawn"].as_u64().unwrap(),
                expected_clusters,
                "camera {cam_idx} cluster count mismatch vs lod.cut"
            );
            assert_eq!(
                rendered["result"]["triangles_drawn"].as_u64().unwrap(),
                expected_tris,
                "camera {cam_idx} triangle count mismatch vs lod.cut"
            );
            cam_idx += 1;
        }
    }
    assert_eq!(cam_idx, 20);
}

/// AC2: Occlusion culling enabled vs disabled image pixel difference <= 0.1%.
#[test]
fn ac2_occlusion_culling_on_vs_off_matches_within_point_one_percent() {
    let dir = TempDir::new("ac2");
    let proj = dir.project("scene.formora");
    let p = proj.to_str().unwrap();
    build_sphere_scene(p, "ico", 4, 64);
    // Add a small occluder partially blocking the sphere.
    run_op(
        p,
        "scene.create",
        json!({
            "id": "pillar",
            "kind": "cube",
            "translation": [0.4, -2.0, 0.0],
            "scale": [0.5, 0.2, 2.0],
        }),
    );
    create_camera_looking_at_origin(p, "main", [0.0, -5.0, 0.0], 45.0);

    let gpu_available = has_gpu_adapter();
    let engine = if gpu_available { "gpu" } else { "cpu" };
    if !gpu_available {
        eprintln!(
            "SKIPPED live GPU AC2 check: no graphics adapter available (running CPU Hi-Z check)"
        );
    }

    let out_on = dir.file("occ_on.png");
    let out_off = dir.file("occ_off.png");
    let res_on = run_op(
        p,
        "render.image",
        json!({
            "output": out_on,
            "view": "camera:main",
            "width": 128,
            "height": 128,
            "engine": engine,
            "cluster_lod": true,
            "pixel_error": 1.0,
            "occlusion_culling": true,
        }),
    );
    let res_off = run_op(
        p,
        "render.image",
        json!({
            "output": out_off,
            "view": "camera:main",
            "width": 128,
            "height": 128,
            "engine": engine,
            "cluster_lod": true,
            "pixel_error": 1.0,
            "occlusion_culling": false,
        }),
    );
    assert!(
        res_on["result"]["clusters_drawn"].as_u64().unwrap()
            <= res_off["result"]["clusters_drawn"].as_u64().unwrap()
    );

    let (w, h, px_on) = decode_rgba8(&out_on);
    let (w2, h2, px_off) = decode_rgba8(&out_off);
    assert_eq!((w, h), (w2, h2));
    let total_px = (w * h) as usize;
    let diff_px = px_on
        .chunks_exact(4)
        .zip(px_off.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    let ratio = diff_px as f64 / total_px as f64;
    assert!(
        ratio <= 0.001,
        "occlusion on vs off pixel diff ratio {ratio:.6} ({diff_px}/{total_px}) exceeds 0.1%"
    );
}

/// AC3: Object completely behind a wall has `clusters_drawn == 0`; camera facing away culls all clusters.
#[test]
fn ac3_occluded_and_behind_camera_clusters_are_not_drawn() {
    let dir = TempDir::new("ac3");
    let proj = dir.project("scene.formora");
    let p = proj.to_str().unwrap();
    build_sphere_scene(p, "ico", 4, 64);
    // Large solid wall completely blocking the sphere from camera at (0, -6, 0).
    run_op(
        p,
        "scene.create",
        json!({
            "id": "wall",
            "kind": "cube",
            "translation": [0.0, -2.5, 0.0],
            "scale": [12.0, 0.5, 12.0],
        }),
    );
    create_camera_looking_at_origin(p, "blocked", [0.0, -6.0, 0.0], 45.0);
    // Camera looking away from the sphere (+Y away from origin at (0, -6, 0) rotated 180 deg).
    run_op(
        p,
        "scene.create",
        json!({
            "id": "away",
            "kind": "camera",
            "translation": [0.0, -6.0, 0.0],
            "rotation_euler_degrees": [90.0, 0.0, 180.0],
            "vertical_fov_degrees": 45.0,
            "near": 0.1,
            "far": 1000.0,
        }),
    );

    let gpu_available = has_gpu_adapter();
    let engine = if gpu_available { "gpu" } else { "cpu" };
    if !gpu_available {
        eprintln!(
            "SKIPPED live GPU AC3 check: no graphics adapter available (running CPU culling check)"
        );
    }

    let occluded = run_op(
        p,
        "render.image",
        json!({
            "output": dir.file("occluded.png"),
            "view": "camera:blocked",
            "width": 128,
            "height": 128,
            "engine": engine,
            "cluster_lod": true,
            "pixel_error": 1.0,
            "occlusion_culling": true,
        }),
    );
    assert!(occluded["result"]["clusters_total"].as_u64().unwrap() > 0);
    assert_eq!(occluded["result"]["clusters_drawn"].as_u64().unwrap(), 0);
    assert_eq!(occluded["result"]["triangles_drawn"].as_u64().unwrap(), 0);

    let frustum_culled = run_op(
        p,
        "render.image",
        json!({
            "output": dir.file("away.png"),
            "view": "camera:away",
            "width": 128,
            "height": 128,
            "engine": engine,
            "cluster_lod": true,
            "pixel_error": 1.0,
            "occlusion_culling": false,
        }),
    );
    assert_eq!(
        frustum_culled["result"]["clusters_drawn"].as_u64().unwrap(),
        0
    );
    assert_eq!(
        frustum_culled["result"]["triangles_drawn"].as_u64().unwrap(),
        0
    );
}

/// AC4: `--cluster-lod true --pixel-error 1` vs full-res silhouette mismatch <= 1.0 * perimeter pixels.
#[test]
fn ac4_silhouette_mismatch_within_one_perimeter() {
    let dir = TempDir::new("ac4");
    let proj = dir.project("scene.formora");
    let p = proj.to_str().unwrap();
    build_sphere_scene(p, "ico", 4, 64);
    create_camera_looking_at_origin(p, "main", [0.0, -4.5, 0.0], 45.0);

    let gpu_available = has_gpu_adapter();
    let engine = if gpu_available { "gpu" } else { "cpu" };
    if !gpu_available {
        eprintln!(
            "SKIPPED live GPU AC4 check: no graphics adapter available (running CPU silhouette check)"
        );
    }

    let full_png = dir.file("full.png");
    let lod_png = dir.file("lod.png");
    run_op(
        p,
        "render.image",
        json!({
            "output": full_png,
            "view": "camera:main",
            "width": 128,
            "height": 128,
            "passes": ["normal"],
            "engine": engine,
            "cluster_lod": false,
        }),
    );
    run_op(
        p,
        "render.image",
        json!({
            "output": lod_png,
            "view": "camera:main",
            "width": 128,
            "height": 128,
            "passes": ["normal"],
            "engine": engine,
            "cluster_lod": true,
            "pixel_error": 1.0,
        }),
    );

    let (w, h, full_px) = decode_rgba8(&full_png);
    let (_, _, lod_px) = decode_rgba8(&lod_png);
    let w = w as usize;
    let h = h as usize;
    let is_hit = |buf: &[u8], i: usize| -> bool {
        let o = i * 4;
        buf[o] != 0 || buf[o + 1] != 0 || buf[o + 2] != 0
    };
    let mut mismatch = 0u64;
    let mut perimeter = 0u64;
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let hf = is_hit(&full_px, i);
            let hl = is_hit(&lod_px, i);
            if hf != hl {
                mismatch += 1;
            }
            if hf {
                let on_edge = x == 0
                    || y == 0
                    || x + 1 == w
                    || y + 1 == h
                    || !is_hit(&full_px, i - 1)
                    || !is_hit(&full_px, i + 1)
                    || !is_hit(&full_px, i - w)
                    || !is_hit(&full_px, i + w);
                if on_edge {
                    perimeter += 1;
                }
            }
        }
    }
    assert!(perimeter > 0, "expected non-empty silhouette");
    assert!(
        mismatch <= perimeter,
        "silhouette mismatch {mismatch} exceeds 1x perimeter {perimeter}"
    );
}

/// AC5 & AC6: Missing adapter returns `render.no_adapter`; two consecutive renders are byte-identical.
#[test]
fn ac5_no_adapter_and_ac6_byte_identical_determinism() {
    let dir = TempDir::new("ac56");
    let proj = dir.project("scene.formora");
    let p = proj.to_str().unwrap();
    build_sphere_scene(p, "ico", 3, 64);
    create_camera_looking_at_origin(p, "main", [0.0, -4.5, 0.0], 45.0);

    // AC6 on CPU always.
    let c1 = dir.file("cpu1.png");
    let c2 = dir.file("cpu2.png");
    let r1 = run_op(
        p,
        "render.image",
        json!({
            "output": c1,
            "view": "camera:main",
            "width": 64,
            "height": 64,
            "engine": "cpu",
            "cluster_lod": true,
            "pixel_error": 1.0,
        }),
    );
    let r2 = run_op(
        p,
        "render.image",
        json!({
            "output": c2,
            "view": "camera:main",
            "width": 64,
            "height": 64,
            "engine": "cpu",
            "cluster_lod": true,
            "pixel_error": 1.0,
        }),
    );
    assert_eq!(fs::read(&c1).unwrap(), fs::read(&c2).unwrap());
    assert_eq!(r1["result"]["clusters_drawn"], r2["result"]["clusters_drawn"]);
    assert_eq!(
        r1["result"]["triangles_drawn"],
        r2["result"]["triangles_drawn"]
    );

    // AC5 & AC6 on GPU.
    let g1 = dir.file("gpu1.png");
    let g2 = dir.file("gpu2.png");
    if has_gpu_adapter() {
        let gr1 = run_op(
            p,
            "render.image",
            json!({
                "output": g1,
                "view": "camera:main",
                "width": 64,
                "height": 64,
                "engine": "gpu",
                "cluster_lod": true,
                "pixel_error": 1.0,
            }),
        );
        let gr2 = run_op(
            p,
            "render.image",
            json!({
                "output": g2,
                "view": "camera:main",
                "width": 64,
                "height": 64,
                "engine": "gpu",
                "cluster_lod": true,
                "pixel_error": 1.0,
            }),
        );
        assert_eq!(fs::read(&g1).unwrap(), fs::read(&g2).unwrap());
        assert_eq!(
            gr1["result"]["clusters_drawn"],
            gr2["result"]["clusters_drawn"]
        );
    } else {
        eprintln!("SKIPPED live GPU AC6 determinism check: no graphics adapter available");
        run_op_err(
            p,
            "render.image",
            json!({
                "output": g1,
                "view": "camera:main",
                "width": 64,
                "height": 64,
                "engine": "gpu",
                "cluster_lod": true,
                "pixel_error": 1.0,
            }),
            "render.no_adapter",
        );
        assert!(!g1.exists(), "no output file should be written on failure");
    }
}

/// Errors: stale LOD returns `lod.stale`, invalid `pixel_error` returns `input.invalid`,
/// and `cluster_lod: false` omits cluster statistics fields.
#[test]
fn cluster_lod_errors_and_default_omission() {
    let dir = TempDir::new("errs");
    let proj = dir.project("scene.formora");
    let p = proj.to_str().unwrap();
    build_sphere_scene(p, "ico", 3, 64);

    let plain = run_op(
        p,
        "render.image",
        json!({
            "output": dir.file("plain.png"),
            "view": "front",
            "width": 64,
            "height": 64,
            "engine": "cpu",
            "cluster_lod": false,
        }),
    );
    assert!(plain["result"].get("clusters_total").is_none());
    assert!(plain["result"].get("clusters_drawn").is_none());
    assert!(plain["result"].get("triangles_drawn").is_none());

    run_op_err(
        p,
        "render.image",
        json!({
            "output": dir.file("bad.png"),
            "view": "front",
            "width": 64,
            "height": 64,
            "engine": "cpu",
            "cluster_lod": true,
            "pixel_error": -1.0,
        }),
        "input.invalid",
    );

    // Replace base mesh so LOD asset becomes stale.
    run_op(
        p,
        "mesh.create",
        json!({
            "mesh": "ico",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            "faces": [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
        }),
    );
    let stale_png = dir.file("stale.png");
    run_op_err(
        p,
        "render.image",
        json!({
            "output": stale_png,
            "view": "front",
            "width": 64,
            "height": 64,
            "engine": "cpu",
            "cluster_lod": true,
            "pixel_error": 1.0,
        }),
        "lod.stale",
    );
    assert!(!stale_png.exists());
}
