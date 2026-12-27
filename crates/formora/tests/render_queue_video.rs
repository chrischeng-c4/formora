//! Acceptance tests for #190 (`0.8-02`: render queue, resume, motion blur, and AVI video).
use formora_audio::wav::synth_sine_wav_pcm16;
use formora_render::exr_io::read_multilayer_exr;
use png::{ColorType, Decoder, Encoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-rqv-test-{}-{}",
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

    fn run_exit(&self, args: &[&str], expected_code: i32) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "expected exit {expected_code} for {:?}\nstdout: {text}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(text.trim()).expect("stdout must be JSON")
    }

    fn batch(&self, project: &Path, operations: Value) {
        let payload = json!({"operations": operations}).to_string();
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args([
                "ops",
                "run",
                "batch.run",
                "--project",
                project.to_str().unwrap(),
                "--input",
                "-",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "batch failed: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_film_project(&self, name: &str, frames: u64) -> PathBuf {
        let project = self.path(name);
        self.ok(&["project", "init", "--project", project.to_str().unwrap()]);
        self.batch(
            &project,
            json!([
                {"operation": "scene.create", "input": {"id": "ground", "kind": "plane", "size": [10.0, 10.0]}},
                {"operation": "scene.create", "input": {"id": "box", "kind": "cube", "size": [1.0, 1.0, 1.0]}},
                {"operation": "scene.set_transform", "input": {"id": "box", "translation": [0.0, 0.0, 0.5]}},
                {"operation": "scene.create", "input": {"id": "cam_a", "kind": "camera", "vertical_fov_degrees": 50.0}},
                {"operation": "scene.set_transform", "input": {"id": "cam_a", "translation": [0.0, -5.0, 2.0]}},
                {"operation": "scene.create", "input": {"id": "cam_b", "kind": "camera", "vertical_fov_degrees": 50.0}},
                {"operation": "scene.set_transform", "input": {"id": "cam_b", "translation": [5.0, 0.0, 2.0]}},
                {"operation": "light.add", "input": {"id": "sun", "type": "directional", "irradiance": 3.0}},
                {"operation": "sequence.create", "input": {"id": "main", "fps_num": 24, "fps_den": 1, "frames": frames}},
                {"operation": "sequence.set_cuts", "input": {"sequence": "main", "cuts": [{"frame": 0, "camera": "cam_a"}, {"frame": frames / 2, "camera": "cam_b"}]}},
                {"operation": "camera.set_rig", "input": {"sequence": "main", "camera": "cam_a", "look_at": "box"}},
                {"operation": "camera.set_rig", "input": {"sequence": "main", "camera": "cam_b", "look_at": "box"}}
            ]),
        );
        project
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).unwrap();
    format!("{:x}", Sha256::digest(&bytes))
}

fn write_png_rgb8(path: &Path, width: u32, height: u32, rgb: &[u8]) {
    let file = fs::File::create(path).unwrap();
    let mut encoder = Encoder::new(file, width, height);
    encoder.set_color(ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgb).unwrap();
}

fn read_png_rgb8(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap();
    let decoder = Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let bytes = &buf[..info.buffer_size()];
    let rgb = match info.color_type {
        ColorType::Rgb => bytes.to_vec(),
        ColorType::Rgba => bytes
            .chunks_exact(4)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect(),
        other => panic!("unexpected PNG color type: {other:?}"),
    };
    (info.width, info.height, rgb)
}

fn compute_psnr(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mse: f64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| {
            let d = f64::from(x) - f64::from(y);
            d * d
        })
        .sum::<f64>()
        / (a.len() as f64);
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0_f64 * 255.0_f64 / mse).log10()
    }
}

fn make_gradient_rgb8(width: u32, height: u32, frame: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255 / width.max(1)) + frame * 7) % 256;
            let g = ((y * 255 / height.max(1)) + frame * 13) % 256;
            let b = (((x + y) * 127 / (width + height).max(1)) + frame * 19) % 256;
            rgb.push(r as u8);
            rgb.push(g as u8);
            rgb.push(b as u8);
        }
    }
    rgb
}

#[test]
fn ac1_and_epic9_96_frame_partial_run_and_resume_preserves_first_24_frames() {
    let ws = Workspace::new();
    let project = ws.init_film_project("film.formora", 96);
    let job = ws.path("job1");

    ws.ok(&[
        "render-queue",
        "create",
        "--project",
        project.to_str().unwrap(),
        "--sequence",
        "main",
        "--output",
        job.to_str().unwrap(),
        "--width",
        "64",
        "--height",
        "36",
        "--passes",
        "color,depth,object_id",
        "--format",
        "exr",
    ]);

    // Mutate source project after job creation to verify snapshot isolation.
    ws.batch(
        &project,
        json!([
            {"operation": "scene.set_transform", "input": {"id": "box", "translation": [99.0, 99.0, 99.0]}}
        ]),
    );

    // Run first 24 frames.
    ws.ok(&[
        "render-queue",
        "run",
        "--job",
        job.to_str().unwrap(),
        "--max-frames",
        "24",
    ]);

    let status1 = ws.ok(&["render-queue", "status", "--job", job.to_str().unwrap()]);
    assert_eq!(status1["result"]["done_count"], 24);
    assert_eq!(status1["result"]["pending_count"], 72);
    assert_eq!(status1["result"]["failed_count"], 0);

    let first24_hashes: Vec<String> = (0..24)
        .map(|i| sha256_file(&job.join("frames").join(format!("{i:06}.exr"))))
        .collect();
    let first24_mtimes: Vec<_> = (0..24)
        .map(|i| {
            fs::metadata(job.join("frames").join(format!("{i:06}.exr")))
                .unwrap()
                .modified()
                .unwrap()
        })
        .collect();

    // Small sleep so any accidental rewrite would change mtime.
    std::thread::sleep(std::time::Duration::from_millis(20));

    // Resume remaining 72 frames.
    ws.ok(&["render-queue", "run", "--job", job.to_str().unwrap()]);

    let status2 = ws.ok(&["render-queue", "status", "--job", job.to_str().unwrap()]);
    assert_eq!(status2["result"]["done_count"], 96);
    assert_eq!(status2["result"]["pending_count"], 0);
    assert_eq!(status2["result"]["failed_count"], 0);

    for i in 0..24 {
        let p = job.join("frames").join(format!("{i:06}.exr"));
        assert_eq!(sha256_file(&p), first24_hashes[i], "frame {i} hash changed");
        assert_eq!(
            fs::metadata(&p).unwrap().modified().unwrap(),
            first24_mtimes[i],
            "frame {i} mtime changed"
        );
    }

    // Verify all 96 frames and check multi-layer EXR contains color, depth, object_id.
    let verify = ws.ok(&["render-queue", "verify", "--job", job.to_str().unwrap()]);
    assert_eq!(verify["result"]["passed"], true);
    let ml = read_multilayer_exr(&job.join("frames/000000.exr"), "").unwrap();
    let layer_names: Vec<&str> = ml.layers.iter().map(|l| l.name.as_str()).collect();
    assert!(
        layer_names.contains(&"color"),
        "got layers: {layer_names:?}"
    );
    assert!(
        layer_names.contains(&"depth"),
        "got layers: {layer_names:?}"
    );
    assert!(
        layer_names.contains(&"object_id"),
        "got layers: {layer_names:?}"
    );
}

#[test]
fn ac2_interrupted_rerun_matches_single_pass_hashes() {
    let ws = Workspace::new();
    let project = ws.init_film_project("film.formora", 16);
    let job_full = ws.path("job_full");
    let job_split = ws.path("job_split");

    for job in [&job_full, &job_split] {
        ws.ok(&[
            "render-queue",
            "create",
            "--project",
            project.to_str().unwrap(),
            "--sequence",
            "main",
            "--output",
            job.to_str().unwrap(),
            "--width",
            "32",
            "--height",
            "18",
            "--passes",
            "color",
            "--format",
            "exr",
        ]);
    }

    ws.ok(&["render-queue", "run", "--job", job_full.to_str().unwrap()]);
    // Simulate interruption after 5, then 11, then finish.
    ws.ok(&[
        "render-queue",
        "run",
        "--job",
        job_split.to_str().unwrap(),
        "--max-frames",
        "5",
    ]);
    ws.ok(&[
        "render-queue",
        "run",
        "--job",
        job_split.to_str().unwrap(),
        "--max-frames",
        "6",
    ]);
    ws.ok(&["render-queue", "run", "--job", job_split.to_str().unwrap()]);

    for i in 0..16 {
        let h_full = sha256_file(&job_full.join("frames").join(format!("{i:06}.exr")));
        let h_split = sha256_file(&job_split.join("frames").join(format!("{i:06}.exr")));
        assert_eq!(h_full, h_split, "frame {i} diverged after resume");
    }
}

#[test]
fn ac3_verify_detects_missing_and_corrupted_frame_exit_2_and_run_rerenders_only_that_frame() {
    let ws = Workspace::new();
    let project = ws.init_film_project("film.formora", 12);
    let job = ws.path("job_verify");

    ws.ok(&[
        "render-queue",
        "create",
        "--project",
        project.to_str().unwrap(),
        "--sequence",
        "main",
        "--output",
        job.to_str().unwrap(),
        "--width",
        "32",
        "--height",
        "18",
        "--passes",
        "color",
        "--format",
        "png",
    ]);
    ws.ok(&["render-queue", "run", "--job", job.to_str().unwrap()]);

    let frame10 = job.join("frames/000010.png");
    let orig_hash10 = sha256_file(&frame10);
    let other_mtimes: Vec<_> = (0..12)
        .filter(|&i| i != 10)
        .map(|i| {
            fs::metadata(job.join("frames").join(format!("{i:06}.png")))
                .unwrap()
                .modified()
                .unwrap()
        })
        .collect();

    // Corrupt frame 10.
    let mut bad = fs::read(&frame10).unwrap();
    bad[0] ^= 0xFF;
    fs::write(&frame10, &bad).unwrap();

    let verify_corrupt = ws.run_exit(
        &["render-queue", "verify", "--job", job.to_str().unwrap()],
        2,
    );
    assert_eq!(verify_corrupt["ok"], true);
    assert_eq!(verify_corrupt["result"]["passed"], false);
    assert_eq!(verify_corrupt["result"]["bad_frames"], json!([10]));

    std::thread::sleep(std::time::Duration::from_millis(20));

    // Re-running must re-render ONLY frame 10.
    let rerun = ws.ok(&["render-queue", "run", "--job", job.to_str().unwrap()]);
    assert_eq!(rerun["result"]["rendered_frames"], json!([10]));
    assert_eq!(sha256_file(&frame10), orig_hash10);

    for (k, i) in (0..12).filter(|&i| i != 10).enumerate() {
        let mt = fs::metadata(job.join("frames").join(format!("{i:06}.png")))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(mt, other_mtimes[k], "untouched frame {i} was rewritten");
    }

    // Delete frame 10 and verify exit 2 again.
    fs::remove_file(&frame10).unwrap();
    let verify_missing = ws.run_exit(
        &["render-queue", "verify", "--job", job.to_str().unwrap()],
        2,
    );
    assert_eq!(verify_missing["result"]["passed"], false);
    assert_eq!(verify_missing["result"]["missing_frames"], json!([10]));
}

#[test]
fn ac4_encode_and_probe_96_frames_24fps_with_4s_48khz_wav() {
    let ws = Workspace::new();
    let frames_dir = ws.path("frames");
    fs::create_dir_all(&frames_dir).unwrap();
    for i in 0..96u32 {
        let rgb = make_gradient_rgb8(32, 24, i);
        write_png_rgb8(&frames_dir.join(format!("{i:06}.png")), 32, 24, &rgb);
    }
    let wav_path = ws.path("mix.wav");
    fs::write(&wav_path, synth_sine_wav_pcm16(1000.0, 4.0, 48_000, 0.5)).unwrap();

    let avi_path = ws.path("short.avi");
    ws.ok(&[
        "video",
        "encode",
        "--dir",
        frames_dir.to_str().unwrap(),
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--audio",
        wav_path.to_str().unwrap(),
        "--codec",
        "mjpeg",
        "--quality",
        "90",
        "--output",
        avi_path.to_str().unwrap(),
    ]);

    let probe = ws.ok(&["video", "probe", "--file", avi_path.to_str().unwrap()]);
    let r = &probe["result"];
    assert_eq!(r["container"], "avi");
    assert_eq!(r["codec"], "mjpeg");
    assert_eq!(r["width"], 32);
    assert_eq!(r["height"], 24);
    assert_eq!(r["frames"], 96);
    assert_eq!(r["fps_num"], 24);
    assert_eq!(r["fps_den"], 1);
    assert_eq!(r["has_audio"], true);
    assert_eq!(r["sample_rate"], 48_000);
    assert_eq!(r["samples"], 192_000);
    assert!((r["duration"].as_f64().unwrap() - 4.0).abs() < 1e-6);
}

#[test]
fn ac5_png_roundtrip_zero_diff_and_mjpeg_q90_psnr_ge_35db() {
    let ws = Workspace::new();
    let w = 64u32;
    let h = 48u32;
    let frames_dir = ws.path("src_frames");
    fs::create_dir_all(&frames_dir).unwrap();
    let mut originals = Vec::new();
    for i in 0..4u32 {
        let rgb = make_gradient_rgb8(w, h, i);
        write_png_rgb8(&frames_dir.join(format!("{i:06}.png")), w, h, &rgb);
        originals.push(rgb);
    }

    // PNG lossless round-trip
    let png_avi = ws.path("lossless.avi");
    let png_out = ws.path("extracted_png");
    ws.ok(&[
        "video",
        "encode",
        "--dir",
        frames_dir.to_str().unwrap(),
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--codec",
        "png",
        "--output",
        png_avi.to_str().unwrap(),
    ]);
    ws.ok(&[
        "video",
        "extract-frames",
        "--file",
        png_avi.to_str().unwrap(),
        "--output",
        png_out.to_str().unwrap(),
    ]);
    for (i, orig) in originals.iter().enumerate() {
        let (ew, eh, got) = read_png_rgb8(&png_out.join(format!("{i:06}.png")));
        assert_eq!((ew, eh), (w, h));
        assert_eq!(&got, orig, "PNG codec frame {i} had non-zero pixel diff");
    }

    // MJPEG quality 90 PSNR >= 35 dB
    let mjpg_avi = ws.path("q90.avi");
    let mjpg_out = ws.path("extracted_mjpg");
    ws.ok(&[
        "video",
        "encode",
        "--dir",
        frames_dir.to_str().unwrap(),
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--codec",
        "mjpeg",
        "--quality",
        "90",
        "--output",
        mjpg_avi.to_str().unwrap(),
    ]);
    ws.ok(&[
        "video",
        "extract-frames",
        "--file",
        mjpg_avi.to_str().unwrap(),
        "--output",
        mjpg_out.to_str().unwrap(),
    ]);
    for (i, orig) in originals.iter().enumerate() {
        let (_, _, got) = read_png_rgb8(&mjpg_out.join(format!("{i:06}.png")));
        let psnr = compute_psnr(orig, &got);
        assert!(
            psnr >= 35.0,
            "MJPEG q90 frame {i} PSNR {psnr:.2} dB < 35 dB"
        );
    }
}

#[test]
fn ac6_motion_blur_180_deg_16_samples_matches_half_frame_displacement() {
    let ws = Workspace::new();
    let project = ws.path("blur.formora");
    ws.ok(&["project", "init", "--project", project.to_str().unwrap()]);
    // White square translating horizontally along +X from x=-2 to x=+2 over 2 seconds (48 frames -> +1/12 m per frame).
    ws.batch(
        &project,
        json!([
            {"operation": "material.create", "input": {"id": "white", "model": "layered"}},
            {"operation": "material.set_graph", "input": {
                "id": "white",
                "nodes": {
                    "c": {"type": "constant", "params": {"value": [1.0, 1.0, 1.0]}},
                    "e": {"type": "constant", "params": {"value": [1.0, 1.0, 1.0]}}
                },
                "outputs": {"base_color": "c", "emission": "e"}
            }},
            {"operation": "scene.create", "input": {"id": "sq", "kind": "cube", "size": [0.4, 0.2, 0.4], "material": "white"}},
            {"operation": "scene.set_transform", "input": {"id": "sq", "translation": [-2.0, 0.0, 0.0]}},
            {"operation": "scene.create", "input": {"id": "cam", "kind": "camera", "vertical_fov_degrees": 45.0}},
            {"operation": "scene.set_transform", "input": {"id": "cam", "translation": [0.0, -4.0, 0.0]}},
            {"operation": "light.add", "input": {"id": "sun", "type": "directional", "direction": [0.0, 1.0, -0.2], "irradiance": 5.0}},
            {"operation": "sequence.create", "input": {"id": "main", "fps_num": 24, "fps_den": 1, "frames": 4}},
            {"operation": "sequence.set_cuts", "input": {"sequence": "main", "cuts": [{"frame": 0, "camera": "cam"}]}},
            {"operation": "camera.set_rig", "input": {"sequence": "main", "camera": "cam", "look_at": "sq"}},
            {"operation": "anim.action_create", "input": {"action": "slide", "fps": 24, "start": 0.0, "end": 1.0, "loop": false}},
            {"operation": "anim.key_set", "input": {"action": "slide", "target": "/entities/sq/translation/0", "keys": [
                {"time": 0.0, "value": -1.0, "interpolation": "linear"},
                {"time": 0.125, "value": 1.0, "interpolation": "linear"}
            ]}},
            {"operation": "sequence.bind_action", "input": {"sequence": "main", "action": "slide", "at": 0}}
        ]),
    );
    // Keep camera static looking at origin [0, 0, 0] instead of tracking moving square.
    ws.batch(
        &project,
        json!([
            {"operation": "scene.create", "input": {"id": "origin", "kind": "empty"}},
            {"operation": "camera.set_rig", "input": {"sequence": "main", "camera": "cam", "look_at": "origin"}}
        ]),
    );

    let job_sharp = ws.path("job_sharp");
    let job_blur = ws.path("job_blur");
    for (job, samples) in [(&job_sharp, "1"), (&job_blur, "16")] {
        ws.ok(&[
            "render-queue",
            "create",
            "--project",
            project.to_str().unwrap(),
            "--sequence",
            "main",
            "--output",
            job.to_str().unwrap(),
            "--width",
            "256",
            "--height",
            "128",
            "--start",
            "1",
            "--end",
            "3",
            "--passes",
            "color",
            "--format",
            "exr",
            "--samples-per-frame",
            samples,
            "--shutter-degrees",
            "180",
        ]);
        ws.ok(&["render-queue", "run", "--job", job.to_str().unwrap()]);
    }

    // Measure horizontal luminance span along center row.
    let span_of = |path: &Path| -> (usize, usize) {
        let ml = read_multilayer_exr(path, "").unwrap();
        let color = ml.layers.iter().find(|l| l.name == "color").unwrap();
        let r = &color.channels.iter().find(|c| c.name == "R").unwrap().data;
        let w = ml.width as usize;
        let row = (ml.height as usize) / 2;
        let bg = r[row * w];
        let threshold = bg + 0.01;
        let first = (0..w).find(|&x| r[row * w + x] > threshold).unwrap();
        let last = (0..w).rev().find(|&x| r[row * w + x] > threshold).unwrap();
        (first, last)
    };

    let (s1_l, s1_r) = span_of(&job_sharp.join("frames/000001.exr"));
    let (s2_l, _s2_r) = span_of(&job_sharp.join("frames/000002.exr"));
    let (b1_l, b1_r) = span_of(&job_blur.join("frames/000001.exr"));
    let sharp_width = (s1_r - s1_l) as f64;
    let frame_disp = (s2_l as f64 - s1_l as f64).abs();
    let blur_width = (b1_r - b1_l) as f64;
    let expected_blur_band = 0.5 * frame_disp;
    let actual_blur_band = blur_width - sharp_width;
    assert!(
        frame_disp >= 10.0,
        "expected noticeable displacement, got {frame_disp}"
    );
    assert!(
        (actual_blur_band - expected_blur_band).abs() <= 2.0,
        "blur band {actual_blur_band:.2} px != expected 0.5 * {frame_disp:.2} = {expected_blur_band:.2} px (sharp={sharp_width}, blur={blur_width})"
    );
}

#[test]
fn ac7_truncated_avi_probe_returns_video_corrupt_without_panic() {
    let ws = Workspace::new();
    let trunc = ws.path("trunc.avi");
    fs::write(&trunc, b"RIFF\x00\x10\x00\x00AVI LIST\x00\x04\x00\x00hdrl").unwrap();
    let resp = ws.run_exit(&["video", "probe", "--file", trunc.to_str().unwrap()], 1);
    assert_eq!(resp["ok"], false);
    assert_eq!(resp["error"]["code"], "video.corrupt");
}

#[test]
fn invalid_settings_and_unsupported_pass_format_errors() {
    let ws = Workspace::new();
    let project = ws.init_film_project("film.formora", 8);
    let bad_pass = ws.run_exit(
        &[
            "render-queue",
            "create",
            "--project",
            project.to_str().unwrap(),
            "--sequence",
            "main",
            "--output",
            ws.path("j1").to_str().unwrap(),
            "--width",
            "32",
            "--height",
            "32",
            "--passes",
            "color,depth",
            "--format",
            "png",
        ],
        1,
    );
    assert_eq!(
        bad_pass["error"]["code"],
        "render_queue.unsupported_pass_format"
    );

    let bad_dim = ws.run_exit(
        &[
            "render-queue",
            "create",
            "--project",
            project.to_str().unwrap(),
            "--sequence",
            "main",
            "--output",
            ws.path("j2").to_str().unwrap(),
            "--width",
            "0",
            "--height",
            "32",
        ],
        1,
    );
    assert_eq!(bad_dim["error"]["code"], "render_queue.invalid_setting");

    let missing_job = ws.run_exit(
        &[
            "render-queue",
            "status",
            "--job",
            ws.path("nope").to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(missing_job["error"]["code"], "render_queue.not_found");
}
