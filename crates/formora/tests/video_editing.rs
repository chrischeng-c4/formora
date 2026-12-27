//! Acceptance tests for #192 (`0.8-04`: video editing and audio mixing).
use formora_audio::wav::{read_wav_file, synth_sine_wav_pcm16};
use formora_core::image::srgb_to_linear;
use formora_render::exr_io::{ExrChannelData, ExrLayer, MultiLayerExr, write_multilayer_exr};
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
            "formora-edit-test-{}-{}",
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

    fn err(&self, args: &[&str], expected_code: &str) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected exit 1 for {:?}\nstdout: {text}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_str(text.trim()).expect("stdout must be JSON");
        assert_eq!(
            val["error"]["code"], expected_code,
            "expected code {expected_code}, got {val}"
        );
        val
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let project = self.path(name);
        self.ok(&["project", "init", "--project", project.to_str().unwrap()]);
        project
    }

    fn revision(&self, project: &Path) -> u64 {
        let doc: Value =
            serde_json::from_slice(&fs::read(project.join("project.json")).unwrap()).unwrap();
        doc["revision"].as_u64().unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_solid_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) {
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, width, height);
        enc.set_color(ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let data: Vec<u8> = std::iter::repeat_n(rgba, (width * height) as usize)
            .flatten()
            .collect();
        writer.write_image_data(&data).unwrap();
    }
    fs::write(path, buf).unwrap();
}

fn write_png_sequence(dir: &Path, width: u32, height: u32, frames: &[[u8; 4]]) {
    fs::create_dir_all(dir).unwrap();
    for (i, &rgba) in frames.iter().enumerate() {
        write_solid_png(&dir.join(format!("{i:06}.png")), width, height, rgba);
    }
}

fn write_solid_exr(path: &Path, width: u32, height: u32, rgba: [f32; 4]) {
    let n = (width * height) as usize;
    let exr = MultiLayerExr {
        width,
        height,
        layers: vec![ExrLayer {
            name: "color".into(),
            channels: vec![
                ExrChannelData {
                    name: "R".into(),
                    data: vec![rgba[0]; n],
                },
                ExrChannelData {
                    name: "G".into(),
                    data: vec![rgba[1]; n],
                },
                ExrChannelData {
                    name: "B".into(),
                    data: vec![rgba[2]; n],
                },
                ExrChannelData {
                    name: "A".into(),
                    data: vec![rgba[3]; n],
                },
            ],
        }],
    };
    write_multilayer_exr(path, &exr).unwrap();
}

fn decode_png_rgba(path: &Path) -> (u32, u32, Vec<u8>) {
    let bytes = fs::read(path).unwrap();
    let decoder = Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        ColorType::Rgba => raw.to_vec(),
        ColorType::Rgb => raw
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        other => panic!("unexpected color type {other:?}"),
    };
    (info.width, info.height, rgba)
}

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).unwrap();
    format!("{:x}", Sha256::digest(&bytes))
}

fn estimate_freq_zero_crossing(samples: &[f32], channels: usize, sample_rate: u32) -> f64 {
    // Skip first and last 100 samples to avoid boundary/fade transients.
    let total_frames = samples.len() / channels;
    let start = 100.min(total_frames / 4);
    let end = total_frames.saturating_sub(100);
    let mut crossings = 0usize;
    let mut prev = samples[start * channels];
    for i in (start + 1)..end {
        let cur = samples[i * channels];
        if prev < 0.0 && cur >= 0.0 {
            crossings += 1;
        }
        prev = cur;
    }
    let duration_s = ((end - start) as f64) / f64::from(sample_rate);
    (crossings as f64) / duration_s
}

fn write_inverted_sine_wav(path: &Path, freq_hz: f64, duration_s: f64, sample_rate: u32, amp: f64) {
    let frames = (duration_s * f64::from(sample_rate)).round() as usize;
    let data_bytes = (frames * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let t = (i as f64) / f64::from(sample_rate);
        let sample = -(2.0 * std::f64::consts::PI * freq_hz * t).sin() * amp;
        let pcm = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    fs::write(path, out).unwrap();
}

#[test]
fn ac1_split_48_frame_clip_produces_identical_frame_hashes() {
    let ws = Workspace::new();
    let project = ws.init_project("split.formora");
    let p = project.to_str().unwrap();

    // Create 48 distinct frames (varying R and G).
    let frames: Vec<[u8; 4]> = (0..48u8)
        .map(|i| [i.wrapping_mul(5), i.wrapping_mul(3), 40, 255])
        .collect();
    let seq_dir = ws.path("seq48");
    write_png_sequence(&seq_dir, 16, 16, &frames);

    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        seq_dir.to_str().unwrap(),
        "--id",
        "shot",
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--width",
        "16",
        "--height",
        "16",
        "--sample-rate",
        "48000",
    ]);
    let add = ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "c1",
        "--track",
        "v1",
        "--media",
        "shot",
        "--at",
        "0",
        "--source-start",
        "0",
        "--frames",
        "48",
    ]);
    assert_eq!(add["result"]["clip"]["id"], "c1");

    let avi_before = ws.path("before.avi");
    ws.ok(&[
        "edit",
        "render",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        avi_before.to_str().unwrap(),
    ]);
    let out_before = ws.path("frames_before");
    ws.ok(&[
        "video",
        "extract-frames",
        "--file",
        avi_before.to_str().unwrap(),
        "--output",
        out_before.to_str().unwrap(),
    ]);

    let split = ws.ok(&[
        "edit",
        "split-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--clip",
        "c1",
        "--frame",
        "24",
    ]);
    assert_eq!(split["result"]["left"]["frames"], 24);
    assert_eq!(split["result"]["right"]["frames"], 24);
    assert_eq!(split["result"]["right"]["at"], 24);
    assert_eq!(split["result"]["right"]["source_start"], 24);

    let avi_after = ws.path("after.avi");
    ws.ok(&[
        "edit",
        "render",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        avi_after.to_str().unwrap(),
    ]);
    let out_after = ws.path("frames_after");
    ws.ok(&[
        "video",
        "extract-frames",
        "--file",
        avi_after.to_str().unwrap(),
        "--output",
        out_after.to_str().unwrap(),
    ]);

    for i in 0..48 {
        let name = format!("{i:06}.png");
        assert_eq!(
            sha256_file(&out_before.join(&name)),
            sha256_file(&out_after.join(&name)),
            "frame {i} hash differed after split"
        );
    }
}

#[test]
fn ac2_cross_dissolve_white_to_black_linear_luminance() {
    let ws = Workspace::new();
    let project = ws.init_project("cross.formora");
    let p = project.to_str().unwrap();

    let white_dir = ws.path("white");
    let black_dir = ws.path("black");
    write_png_sequence(&white_dir, 16, 16, &[[255, 255, 255, 255]; 24]);
    write_png_sequence(&black_dir, 16, 16, &[[0, 0, 0, 255]; 24]);

    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        white_dir.to_str().unwrap(),
        "--id",
        "white",
    ]);
    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        black_dir.to_str().unwrap(),
        "--id",
        "black",
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--width",
        "16",
        "--height",
        "16",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "c1",
        "--track",
        "v1",
        "--media",
        "white",
        "--at",
        "0",
        "--frames",
        "24",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "c2",
        "--track",
        "v1",
        "--media",
        "black",
        "--at",
        "24",
        "--frames",
        "24",
    ]);
    let trans = ws.ok(&[
        "edit",
        "add-transition",
        "--project",
        p,
        "--edit",
        "cut",
        "--from",
        "c1",
        "--to",
        "c2",
        "--kind",
        "cross",
        "--frames",
        "12",
    ]);
    let start_frame = trans["result"]["start_frame"].as_u64().unwrap();

    let avi = ws.path("cross.avi");
    ws.ok(&[
        "edit",
        "render",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        avi.to_str().unwrap(),
        "--codec",
        "png",
    ]);
    let out_dir = ws.path("cross_frames");
    ws.ok(&[
        "video",
        "extract-frames",
        "--file",
        avi.to_str().unwrap(),
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    for k in 0..12u64 {
        let frame_idx = start_frame + k;
        let (_, _, rgba) = decode_png_rgba(&out_dir.join(format!("{frame_idx:06}.png")));
        let lin_r = srgb_to_linear(f64::from(rgba[0]) / 255.0);
        let expected = 1.0 - (k as f64 + 0.5) / 12.0;
        assert!(
            (lin_r - expected).abs() <= 1.0 / 255.0,
            "k={k} (frame {frame_idx}): got linear {lin_r:.6}, expected {expected:.6} (diff {:.6})",
            (lin_r - expected).abs()
        );
    }
}

#[test]
fn ac3_gain_minus_6_0206_db_halves_peak() {
    let ws = Workspace::new();
    let project = ws.init_project("gain.formora");
    let p = project.to_str().unwrap();

    let wav_path = ws.path("sine_05.wav");
    fs::write(&wav_path, synth_sine_wav_pcm16(1000.0, 1.0, 48_000, 0.5)).unwrap();

    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "tone",
        "--file",
        wav_path.to_str().unwrap(),
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--sample-rate",
        "48000",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "a_clip",
        "--track",
        "a1",
        "--media",
        "tone",
        "--at",
        "0",
        "--frames",
        "24",
        "--gain-db",
        "-6.0206",
    ]);

    let mix_wav = ws.path("mix.wav");
    let res = ws.ok(&[
        "audio",
        "mixdown",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        mix_wav.to_str().unwrap(),
    ]);
    let peak = res["result"]["peak"].as_f64().unwrap();
    assert!(
        (peak - 0.25).abs() <= 0.001,
        "expected peak 0.25 ± 0.001, got {peak}"
    );
    assert_eq!(res["result"]["channels"], 2);
    assert_eq!(res["result"]["sample_rate"], 48000);
}

#[test]
fn ac4_summing_doubles_peak_and_inversion_cancels() {
    let ws = Workspace::new();
    let project = ws.init_project("phase.formora");
    let p = project.to_str().unwrap();

    let pos_wav = ws.path("pos.wav");
    let neg_wav = ws.path("neg.wav");
    fs::write(&pos_wav, synth_sine_wav_pcm16(1000.0, 0.5, 48_000, 0.25)).unwrap();
    write_inverted_sine_wav(&neg_wav, 1000.0, 0.5, 48_000, 0.25);

    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "pos",
        "--file",
        pos_wav.to_str().unwrap(),
    ]);
    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "neg",
        "--file",
        neg_wav.to_str().unwrap(),
    ]);

    // Single track baseline.
    ws.ok(&["edit", "create", "--project", p, "--id", "single"]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "single",
        "--track",
        "a1",
        "--media",
        "pos",
        "--at",
        "0",
        "--frames",
        "12",
    ]);
    let single_res = ws.ok(&[
        "audio",
        "mixdown",
        "--project",
        p,
        "--edit",
        "single",
        "--output",
        ws.path("single.wav").to_str().unwrap(),
    ]);
    let single_peak = single_res["result"]["peak"].as_f64().unwrap();

    // Two identical tracks sum to 2x peak.
    ws.ok(&["edit", "create", "--project", p, "--id", "double"]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "double",
        "--track",
        "a1",
        "--media",
        "pos",
        "--at",
        "0",
        "--frames",
        "12",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "double",
        "--track",
        "a2",
        "--media",
        "pos",
        "--at",
        "0",
        "--frames",
        "12",
    ]);
    let double_res = ws.ok(&[
        "audio",
        "mixdown",
        "--project",
        p,
        "--edit",
        "double",
        "--output",
        ws.path("double.wav").to_str().unwrap(),
    ]);
    let double_peak = double_res["result"]["peak"].as_f64().unwrap();
    assert!(
        (double_peak - 2.0 * single_peak).abs() <= 1e-4,
        "expected doubled peak {}, got {double_peak}",
        2.0 * single_peak
    );

    // Inverted tracks cancel to RMS < 1e-6.
    ws.ok(&["edit", "create", "--project", p, "--id", "cancel"]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cancel",
        "--track",
        "a1",
        "--media",
        "pos",
        "--at",
        "0",
        "--frames",
        "12",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cancel",
        "--track",
        "a2",
        "--media",
        "neg",
        "--at",
        "0",
        "--frames",
        "12",
    ]);
    let cancel_res = ws.ok(&[
        "audio",
        "mixdown",
        "--project",
        p,
        "--edit",
        "cancel",
        "--output",
        ws.path("cancel.wav").to_str().unwrap(),
    ]);
    let rms = cancel_res["result"]["rms"].as_f64().unwrap();
    assert!(
        rms < 1e-6,
        "expected RMS < 1e-6 for phase cancel, got {rms}"
    );
}

#[test]
fn ac5_exact_sample_count_and_offset() {
    let ws = Workspace::new();
    let project = ws.init_project("timing.formora");
    let p = project.to_str().unwrap();

    let wav_path = ws.path("tone2s.wav");
    fs::write(&wav_path, synth_sine_wav_pcm16(1000.0, 2.0, 48_000, 0.5)).unwrap();

    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "tone2s",
        "--file",
        wav_path.to_str().unwrap(),
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--sample-rate",
        "48000",
    ]);
    // Clip starts at frame 48, runs 48 frames -> ends at frame 96.
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--track",
        "a1",
        "--media",
        "tone2s",
        "--at",
        "48",
        "--frames",
        "48",
    ]);

    let mix_wav = ws.path("timing.wav");
    let res = ws.ok(&[
        "audio",
        "mixdown",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        mix_wav.to_str().unwrap(),
    ]);
    assert_eq!(res["result"]["samples"], 192_000);

    let buf = read_wav_file(&mix_wav, "").unwrap();
    assert_eq!(buf.frames, 192_000);
    assert_eq!(buf.channels, 2);
    assert_eq!(buf.sample_rate, 48_000);

    // Samples strictly before 96_000 must be exact silence.
    let pre_max = buf.samples[..96_000 * 2]
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
    assert_eq!(pre_max, 0.0, "expected silence before sample 96000");

    // At sample 96_000, sine starts at 0.0 and sample 96_001+ is immediately non-zero.
    let post_max = buf.samples[96_000 * 2..96_020 * 2]
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
    assert!(
        post_max > 0.05,
        "expected audio starting at sample 96000, got max {post_max}"
    );
}

#[test]
fn ac6_speed_2x_doubles_frequency() {
    let ws = Workspace::new();
    let project = ws.init_project("speed.formora");
    let p = project.to_str().unwrap();

    let wav_path = ws.path("tone1k.wav");
    fs::write(&wav_path, synth_sine_wav_pcm16(1000.0, 2.0, 48_000, 0.5)).unwrap();

    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "tone1k",
        "--file",
        wav_path.to_str().unwrap(),
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--sample-rate",
        "48000",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--track",
        "a1",
        "--media",
        "tone1k",
        "--at",
        "0",
        "--frames",
        "24",
        "--speed",
        "2.0",
    ]);

    let mix_wav = ws.path("speed2x.wav");
    ws.ok(&[
        "audio",
        "mixdown",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        mix_wav.to_str().unwrap(),
    ]);
    let buf = read_wav_file(&mix_wav, "").unwrap();
    let freq =
        estimate_freq_zero_crossing(&buf.samples, usize::from(buf.channels), buf.sample_rate);
    assert!(
        (freq - 2000.0).abs() <= 20.0,
        "expected 2000 Hz ± 1%, got {freq:.2} Hz"
    );
}

#[test]
fn ac7_same_track_overlap_returns_error_and_preserves_revision() {
    let ws = Workspace::new();
    let project = ws.init_project("overlap.formora");
    let p = project.to_str().unwrap();

    let dir = ws.path("frames");
    write_png_sequence(&dir, 8, 8, &[[100, 100, 100, 255]; 24]);
    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        dir.to_str().unwrap(),
        "--id",
        "m1",
    ]);
    ws.ok(&["edit", "create", "--project", p, "--id", "cut"]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "c1",
        "--track",
        "v1",
        "--media",
        "m1",
        "--at",
        "0",
        "--frames",
        "20",
    ]);

    let rev_before = ws.revision(&project);
    ws.err(
        &[
            "edit",
            "add-clip",
            "--project",
            p,
            "--edit",
            "cut",
            "--id",
            "c2",
            "--track",
            "v1",
            "--media",
            "m1",
            "--at",
            "10",
            "--frames",
            "10",
        ],
        "edit.overlap",
    );
    assert_eq!(
        ws.revision(&project),
        rev_before,
        "revision must not change on edit.overlap"
    );
}

#[test]
fn exr_overlay_alpha_over_gap_black_clipping_warning_and_errors() {
    let ws = Workspace::new();
    let project = ws.init_project("full.formora");
    let p = project.to_str().unwrap();

    // Unsupported format
    let bad_file = ws.path("bad.txt");
    fs::write(&bad_file, "not media").unwrap();
    ws.err(
        &[
            "media",
            "import",
            "--project",
            p,
            "--file",
            bad_file.to_str().unwrap(),
            "--id",
            "bad",
        ],
        "media.unsupported_format",
    );

    // EXR sequence (blue background, 8 frames) and PNG overlay (50% red, 4 frames)
    let exr_dir = ws.path("exr_seq");
    fs::create_dir_all(&exr_dir).unwrap();
    for i in 0..8 {
        write_solid_exr(
            &exr_dir.join(format!("{i:06}.exr")),
            8,
            8,
            [0.0, 0.0, 1.0, 1.0],
        );
    }
    let ov_dir = ws.path("ov_seq");
    write_png_sequence(&ov_dir, 8, 8, &[[255, 0, 0, 128]; 4]);

    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        exr_dir.to_str().unwrap(),
        "--id",
        "bg",
    ]);
    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        ov_dir.to_str().unwrap(),
        "--id",
        "ov",
    ]);
    // Duplicate media ID
    ws.err(
        &[
            "media",
            "import",
            "--project",
            p,
            "--file",
            ov_dir.to_str().unwrap(),
            "--id",
            "ov",
        ],
        "media.exists",
    );

    // Loud audio for clipping warning
    let loud = ws.path("loud.wav");
    fs::write(&loud, synth_sine_wav_pcm16(440.0, 0.5, 48_000, 0.9)).unwrap();
    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "loud",
        "--file",
        loud.to_str().unwrap(),
    ]);

    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--width",
        "8",
        "--height",
        "8",
    ]);
    // Duplicate edit ID
    ws.err(
        &["edit", "create", "--project", p, "--id", "cut"],
        "edit.exists",
    );
    // Missing edit
    ws.err(
        &[
            "audio",
            "mixdown",
            "--project",
            p,
            "--edit",
            "missing",
            "--output",
            ws.path("x.wav").to_str().unwrap(),
        ],
        "edit.not_found",
    );
    // Missing media
    ws.err(
        &[
            "edit",
            "add-clip",
            "--project",
            p,
            "--edit",
            "cut",
            "--track",
            "v1",
            "--media",
            "ghost",
            "--at",
            "0",
            "--frames",
            "4",
        ],
        "media.not_found",
    );
    // Source out of range
    ws.err(
        &[
            "edit",
            "add-clip",
            "--project",
            p,
            "--edit",
            "cut",
            "--track",
            "v1",
            "--media",
            "bg",
            "--at",
            "0",
            "--source-start",
            "4",
            "--frames",
            "8",
        ],
        "edit.source_out_of_range",
    );

    // Background at 0..8, overlay on v2 at 2..6 (leaving 0..2 pure blue, 2..6 blended, 6..8 pure blue),
    // and another bg clip at 10..12 (leaving gap at 8..10 which must render black!).
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "b1",
        "--track",
        "v1",
        "--media",
        "bg",
        "--at",
        "0",
        "--frames",
        "8",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "b2",
        "--track",
        "v1",
        "--media",
        "bg",
        "--at",
        "10",
        "--frames",
        "2",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "o1",
        "--track",
        "v2",
        "--media",
        "ov",
        "--at",
        "2",
        "--frames",
        "4",
    ]);
    // Missing clip update
    ws.err(
        &[
            "edit",
            "update-clip",
            "--project",
            p,
            "--edit",
            "cut",
            "--clip",
            "nope",
            "--gain-db",
            "-3",
        ],
        "edit.clip_not_found",
    );

    // Update audio clip with +6 dB gain -> clips and emits audio.clipped warning
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "a1",
        "--track",
        "a1",
        "--media",
        "loud",
        "--at",
        "0",
        "--frames",
        "12",
    ]);
    ws.ok(&[
        "edit",
        "update-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--clip",
        "a1",
        "--gain-db",
        "6",
        "--fade-in-frames",
        "2",
        "--fade-out-frames",
        "2",
    ]);
    let mix = ws.ok(&[
        "audio",
        "mixdown",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        ws.path("clipped.wav").to_str().unwrap(),
    ]);
    assert!(mix["result"]["clipped"].as_u64().unwrap() > 0);
    let warnings = mix["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "audio.clipped"),
        "expected audio.clipped warning, got {warnings:?}"
    );

    // Render AVI with audio and verify frames & audio probe
    let avi = ws.path("short.avi");
    ws.ok(&[
        "edit",
        "render",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        avi.to_str().unwrap(),
        "--codec",
        "png",
    ]);
    let probe = ws.ok(&["video", "probe", "--file", avi.to_str().unwrap()]);
    assert_eq!(probe["result"]["frames"], 12);
    assert_eq!(probe["result"]["has_audio"], true);
    assert_eq!(probe["result"]["sample_rate"], 48000);
    assert_eq!(probe["result"]["samples"], 24000);

    let extracted = ws.path("ext");
    ws.ok(&[
        "video",
        "extract-frames",
        "--file",
        avi.to_str().unwrap(),
        "--output",
        extracted.to_str().unwrap(),
    ]);
    // Frame 0: pure blue
    let (_, _, f0) = decode_png_rgba(&extracted.join("000000.png"));
    assert!(f0[2] > 250 && f0[0] < 5);
    // Frame 3: alpha-over red/blue blend
    let (_, _, f3) = decode_png_rgba(&extracted.join("000003.png"));
    assert!(
        f3[0] > 100 && f3[2] > 100,
        "expected blended red+blue, got {f3:?}"
    );
    // Frame 8: gap -> black
    let (_, _, f8) = decode_png_rgba(&extracted.join("000008.png"));
    assert_eq!(&f8[0..3], &[0, 0, 0]);

    // Also confirm deterministic re-render produces identical AVI hash
    let avi2 = ws.path("short2.avi");
    ws.ok(&[
        "edit",
        "render",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        avi2.to_str().unwrap(),
        "--codec",
        "png",
    ]);
    assert_eq!(sha256_file(&avi), sha256_file(&avi2));

    // Also confirm ops run JSON path works identically for edit.render mjpeg
    let avi_jpg = ws.path("short_mjpg.avi");
    ws.ok(&[
        "ops",
        "run",
        "edit.render",
        "--project",
        p,
        "--input",
        &json!({"edit": "cut", "output": avi_jpg, "codec": "mjpeg", "quality": 90}).to_string(),
    ]);
    let probe_jpg = ws.ok(&["video", "probe", "--file", avi_jpg.to_str().unwrap()]);
    assert_eq!(probe_jpg["result"]["codec"], "mjpeg");
    assert_eq!(probe_jpg["result"]["frames"], 12);
}

#[test]
fn epic_08_steps_7_to_10_end_to_end_96_frames_4s() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let p = project.to_str().unwrap();

    // Create 96-frame sequence (0..48 red, 48..96 blue) + 4s 48kHz 1kHz WAV.
    let mut frames = Vec::with_capacity(96);
    frames.extend(std::iter::repeat_n([230, 30, 30, 255], 48));
    frames.extend(std::iter::repeat_n([30, 30, 230, 255], 48));
    let comp_dir = ws.path("comp");
    write_png_sequence(&comp_dir, 32, 18, &frames);

    let wav_path = ws.path("music.wav");
    fs::write(&wav_path, synth_sine_wav_pcm16(1000.0, 4.0, 48_000, 0.5)).unwrap();

    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "music",
        "--file",
        wav_path.to_str().unwrap(),
    ]);
    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        comp_dir.to_str().unwrap(),
        "--id",
        "comp",
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--width",
        "32",
        "--height",
        "18",
        "--sample-rate",
        "48000",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--track",
        "v1",
        "--media",
        "comp",
        "--at",
        "0",
        "--frames",
        "96",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--track",
        "a1",
        "--media",
        "music",
        "--at",
        "0",
        "--frames",
        "96",
        "--fade-in-frames",
        "12",
    ]);

    let avi = ws.path("short.avi");
    ws.ok(&[
        "edit",
        "render",
        "--project",
        p,
        "--edit",
        "cut",
        "--output",
        avi.to_str().unwrap(),
    ]);
    let probe = ws.ok(&["video", "probe", "--file", avi.to_str().unwrap()]);
    assert_eq!(probe["result"]["frames"], 96);
    assert_eq!(probe["result"]["sample_rate"], 48_000);
    assert_eq!(probe["result"]["samples"], 192_000);
    assert!((probe["result"]["duration"].as_f64().unwrap() - 4.0).abs() < 1e-6);

    let extracted = ws.path("extracted");
    ws.ok(&[
        "video",
        "extract-frames",
        "--file",
        avi.to_str().unwrap(),
        "--output",
        extracted.to_str().unwrap(),
    ]);
    let (_, _, f47) = decode_png_rgba(&extracted.join("000047.png"));
    let (_, _, f48) = decode_png_rgba(&extracted.join("000048.png"));
    let mse: f64 = f47
        .iter()
        .zip(f48.iter())
        .map(|(&a, &b)| {
            let d = (f64::from(a) - f64::from(b)) / 255.0;
            d * d
        })
        .sum::<f64>()
        / (f47.len() as f64);
    let rmse = mse.sqrt();
    assert!(rmse > 0.05, "expected cut RMSE > 0.05, got {rmse}");

    let audio = read_wav_file(&extracted.join("audio.wav"), "").unwrap();
    let peak = audio
        .samples
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
    assert!(
        peak > 0.1,
        "expected extracted audio peak > 0.1, got {peak}"
    );
}

#[test]
fn avi_import_wipe_transition_audio_crossfade_and_equal_power_pan() {
    let ws = Workspace::new();
    let project = ws.init_project("extra.formora");
    let p = project.to_str().unwrap();

    // Build a 16-frame AVI from PNGs and import it via media.import.
    let src_frames_dir = ws.path("src_red");
    write_png_sequence(&src_frames_dir, 16, 8, &[[255, 0, 0, 255]; 16]);
    let src_avi = ws.path("src_red.avi");
    ws.ok(&[
        "video",
        "encode",
        "--dir",
        src_frames_dir.to_str().unwrap(),
        "--fps-num",
        "24",
        "--fps-den",
        "1",
        "--codec",
        "png",
        "--output",
        src_avi.to_str().unwrap(),
    ]);
    let imp = ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        src_avi.to_str().unwrap(),
        "--id",
        "red_avi",
    ]);
    assert_eq!(imp["result"]["kind"], "avi");
    assert_eq!(imp["result"]["frames"], 16);

    let blue_dir = ws.path("src_blue");
    write_png_sequence(&blue_dir, 16, 8, &[[0, 0, 255, 255]; 16]);
    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        blue_dir.to_str().unwrap(),
        "--id",
        "blue_seq",
    ]);

    let wav_path = ws.path("tone.wav");
    fs::write(&wav_path, synth_sine_wav_pcm16(1000.0, 2.0, 48_000, 0.5)).unwrap();
    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "tone",
        "--file",
        wav_path.to_str().unwrap(),
    ]);

    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "wipe_cut",
        "--width",
        "16",
        "--height",
        "8",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "wipe_cut",
        "--id",
        "v1a",
        "--track",
        "v1",
        "--media",
        "red_avi",
        "--at",
        "0",
        "--frames",
        "16",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "wipe_cut",
        "--id",
        "v1b",
        "--track",
        "v1",
        "--media",
        "blue_seq",
        "--at",
        "16",
        "--frames",
        "16",
    ]);
    let wipe_tr = ws.ok(&[
        "edit",
        "add-transition",
        "--project",
        p,
        "--edit",
        "wipe_cut",
        "--from",
        "v1a",
        "--to",
        "v1b",
        "--kind",
        "wipe",
        "--frames",
        "8",
    ]);
    let wipe_start = wipe_tr["result"]["start_frame"].as_u64().unwrap();

    // Audio crossfade + hard-right pan test
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "wipe_cut",
        "--id",
        "a1a",
        "--track",
        "a1",
        "--media",
        "tone",
        "--at",
        "0",
        "--frames",
        "16",
        "--pan",
        "1.0",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "wipe_cut",
        "--id",
        "a1b",
        "--track",
        "a1",
        "--media",
        "tone",
        "--at",
        "16",
        "--frames",
        "16",
        "--pan",
        "1.0",
    ]);
    ws.ok(&[
        "edit",
        "add-transition",
        "--project",
        p,
        "--edit",
        "wipe_cut",
        "--from",
        "a1a",
        "--to",
        "a1b",
        "--kind",
        "audio_crossfade",
        "--frames",
        "8",
    ]);

    // Invalid track kind and transition kind mismatch
    ws.err(
        &[
            "edit",
            "add-clip",
            "--project",
            p,
            "--edit",
            "wipe_cut",
            "--track",
            "x1",
            "--media",
            "red_avi",
            "--at",
            "0",
            "--frames",
            "4",
        ],
        "edit.invalid_parameter",
    );
    ws.err(
        &[
            "edit",
            "add-transition",
            "--project",
            p,
            "--edit",
            "wipe_cut",
            "--from",
            "v1a",
            "--to",
            "v1b",
            "--kind",
            "audio_crossfade",
            "--frames",
            "4",
        ],
        "edit.invalid_parameter",
    );

    let out_avi = ws.path("wipe.avi");
    ws.ok(&[
        "edit",
        "render",
        "--project",
        p,
        "--edit",
        "wipe_cut",
        "--output",
        out_avi.to_str().unwrap(),
    ]);
    let ext = ws.path("wipe_ext");
    ws.ok(&[
        "video",
        "extract-frames",
        "--file",
        out_avi.to_str().unwrap(),
        "--output",
        ext.to_str().unwrap(),
    ]);

    // Midpoint of wipe (k=4, t = 4.5 / 8 = 0.5625): left pixels blue, right pixels red.
    let (w, _h, mid) = decode_png_rgba(&ext.join(format!("{:06}.png", wipe_start + 4)));
    assert_eq!(w, 16);
    assert!(
        mid[2] > 200 && mid[0] < 10,
        "left edge should be blue: {:?}",
        &mid[0..4]
    );
    let right_off = 15 * 4;
    assert!(
        mid[right_off] > 200 && mid[right_off + 2] < 10,
        "right edge should be red: {:?}",
        &mid[right_off..right_off + 4]
    );

    // Hard-right pan: left channel is silent, right channel carries signal.
    let audio = read_wav_file(&ext.join("audio.wav"), "").unwrap();
    let mut left_max = 0.0f32;
    let mut right_max = 0.0f32;
    for pair in audio.samples.chunks_exact(2) {
        left_max = left_max.max(pair[0].abs());
        right_max = right_max.max(pair[1].abs());
    }
    assert!(
        left_max < 1e-4,
        "expected silent left channel at pan=1.0, got {left_max}"
    );
    assert!(
        right_max > 0.5,
        "expected audible right channel at pan=1.0, got {right_max}"
    );
}

#[test]
fn regression_376_at_bounds_and_in_project_output_guard() {
    let ws = Workspace::new();
    let project = ws.init_project("bounds.formora");
    let p = project.to_str().unwrap();

    let dir = ws.path("frames");
    write_png_sequence(&dir, 8, 8, &[[100, 100, 100, 255]; 4]);
    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        dir.to_str().unwrap(),
        "--id",
        "m1",
    ]);
    let wav = ws.path("tone.wav");
    fs::write(&wav, synth_sine_wav_pcm16(440.0, 0.5, 48_000, 0.5)).unwrap();
    ws.ok(&[
        "audio",
        "import",
        "--project",
        p,
        "--id",
        "tone",
        "--file",
        wav.to_str().unwrap(),
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--width",
        "8",
        "--height",
        "8",
    ]);

    // Huge `at` exceeding MAX_EDIT_FRAMES (1_000_000) must be rejected immediately.
    ws.err(
        &[
            "edit",
            "add-clip",
            "--project",
            p,
            "--edit",
            "cut",
            "--track",
            "v1",
            "--media",
            "m1",
            "--at",
            "1000000000",
            "--frames",
            "1",
        ],
        "edit.invalid_parameter",
    );

    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "v1",
        "--track",
        "v1",
        "--media",
        "m1",
        "--at",
        "0",
        "--frames",
        "2",
    ]);
    ws.err(
        &[
            "edit",
            "update-clip",
            "--project",
            p,
            "--edit",
            "cut",
            "--clip",
            "v1",
            "--at",
            "1000000",
        ],
        "edit.invalid_parameter",
    );
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "a1",
        "--track",
        "a1",
        "--media",
        "tone",
        "--at",
        "0",
        "--frames",
        "2",
    ]);

    // Writing mixdown or render outputs inside the project folder must fail with input.invalid.
    let inside_wav = project.join("mix.wav");
    ws.err(
        &[
            "audio",
            "mixdown",
            "--project",
            p,
            "--edit",
            "cut",
            "--output",
            inside_wav.to_str().unwrap(),
        ],
        "input.invalid",
    );
    let inside_avi = project.join("out.avi");
    ws.err(
        &[
            "edit",
            "render",
            "--project",
            p,
            "--edit",
            "cut",
            "--output",
            inside_avi.to_str().unwrap(),
        ],
        "input.invalid",
    );
}

#[test]
fn regression_376_split_fractional_speed_and_transition_repointing() {
    let ws = Workspace::new();
    let project = ws.init_project("split_tr.formora");
    let p = project.to_str().unwrap();

    // 9-frame media clip with 6 timeline frames at speed 1.5 -> ceil(6 * 1.5) = 9 (exact fit).
    // Splitting at frame 1 must NOT round src_offset up to 2 (2 + ceil(5 * 1.5) = 10 > 9).
    let dir9 = ws.path("seq9");
    write_png_sequence(&dir9, 8, 8, &[[120, 40, 200, 255]; 9]);
    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        dir9.to_str().unwrap(),
        "--id",
        "m9",
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--width",
        "8",
        "--height",
        "8",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "c1",
        "--track",
        "v1",
        "--media",
        "m9",
        "--at",
        "0",
        "--frames",
        "6",
        "--speed",
        "1.5",
    ]);
    let split = ws.ok(&[
        "edit",
        "split-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--clip",
        "c1",
        "--frame",
        "1",
    ]);
    assert_eq!(split["result"]["right"]["source_start"], 1);

    // Adjacent clips with a transition: splitting inside transition window must fail,
    // and splitting cleanly before transition must re-point `tr.from` to the new right clip.
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "trcut",
        "--width",
        "8",
        "--height",
        "8",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "trcut",
        "--id",
        "a",
        "--track",
        "v1",
        "--media",
        "m9",
        "--at",
        "0",
        "--frames",
        "8",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "trcut",
        "--id",
        "b",
        "--track",
        "v1",
        "--media",
        "m9",
        "--at",
        "8",
        "--frames",
        "8",
    ]);
    ws.ok(&[
        "edit",
        "add-transition",
        "--project",
        p,
        "--edit",
        "trcut",
        "--from",
        "a",
        "--to",
        "b",
        "--kind",
        "cross",
        "--frames",
        "4",
    ]);
    // Duplicate transition on same pair must fail with edit.overlap.
    ws.err(
        &[
            "edit",
            "add-transition",
            "--project",
            p,
            "--edit",
            "trcut",
            "--from",
            "a",
            "--to",
            "b",
            "--kind",
            "cross",
            "--frames",
            "4",
        ],
        "edit.overlap",
    );
    // Split inside transition window [6, 10) must fail.
    ws.err(
        &[
            "edit",
            "split-clip",
            "--project",
            p,
            "--edit",
            "trcut",
            "--clip",
            "a",
            "--frame",
            "7",
        ],
        "edit.invalid_parameter",
    );
    // Split cleanly before transition window at frame 2 must succeed and re-point `tr.from`.
    let sp = ws.ok(&[
        "edit",
        "split-clip",
        "--project",
        p,
        "--edit",
        "trcut",
        "--clip",
        "a",
        "--frame",
        "2",
    ]);
    let right_id = sp["result"]["right"]["id"].as_str().unwrap().to_owned();
    let doc: Value =
        serde_json::from_slice(&fs::read(project.join("project.json")).unwrap()).unwrap();
    assert_eq!(doc["edits"]["trcut"]["transitions"][0]["from"], right_id);
}

#[test]
fn regression_376_overlapping_transitions_on_same_track_rejected() {
    let ws = Workspace::new();
    let project = ws.init_project("ovtr.formora");
    let p = project.to_str().unwrap();

    let dir = ws.path("frames");
    write_png_sequence(&dir, 8, 8, &[[50, 150, 200, 255]; 8]);
    ws.ok(&[
        "media",
        "import",
        "--project",
        p,
        "--file",
        dir.to_str().unwrap(),
        "--id",
        "m",
    ]);
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "cut",
        "--width",
        "8",
        "--height",
        "8",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "c1",
        "--track",
        "v1",
        "--media",
        "m",
        "--at",
        "0",
        "--frames",
        "4",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "c2",
        "--track",
        "v1",
        "--media",
        "m",
        "--at",
        "4",
        "--frames",
        "4",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "cut",
        "--id",
        "c3",
        "--track",
        "v1",
        "--media",
        "m",
        "--at",
        "8",
        "--frames",
        "4",
    ]);
    // First transition covers [2, 6).
    ws.ok(&[
        "edit",
        "add-transition",
        "--project",
        p,
        "--edit",
        "cut",
        "--from",
        "c1",
        "--to",
        "c2",
        "--kind",
        "cross",
        "--frames",
        "4",
    ]);
    // Second transition would cover [6, 10) -> non-overlapping, OK.
    // Instead test a 4-frame transition on c2->c3? Wait: [6, 10) touches 6 (half-open disjoint!).
    // Test a 6-frame transition on c2->c3? No, max is 4. Use a 6-frame clip so [5, 11) overlaps [2, 6).
    ws.ok(&[
        "edit",
        "create",
        "--project",
        p,
        "--id",
        "ov",
        "--width",
        "8",
        "--height",
        "8",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "ov",
        "--id",
        "x1",
        "--track",
        "v1",
        "--media",
        "m",
        "--at",
        "0",
        "--frames",
        "4",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "ov",
        "--id",
        "x2",
        "--track",
        "v1",
        "--media",
        "m",
        "--at",
        "4",
        "--frames",
        "4",
    ]);
    ws.ok(&[
        "edit",
        "add-clip",
        "--project",
        p,
        "--edit",
        "ov",
        "--id",
        "x3",
        "--track",
        "v1",
        "--media",
        "m",
        "--at",
        "8",
        "--frames",
        "4",
    ]);
    // Transition on x1->x2 of 4 frames covers [2, 6).
    ws.ok(&[
        "edit",
        "add-transition",
        "--project",
        p,
        "--edit",
        "ov",
        "--from",
        "x1",
        "--to",
        "x2",
        "--kind",
        "cross",
        "--frames",
        "4",
    ]);
    // Duplicate transition on x1->x2 of 2 frames covers [3, 5) which overlaps [2, 6).
    ws.err(
        &[
            "edit",
            "add-transition",
            "--project",
            p,
            "--edit",
            "ov",
            "--from",
            "x1",
            "--to",
            "x2",
            "--kind",
            "wipe",
            "--frames",
            "2",
        ],
        "edit.overlap",
    );
}
