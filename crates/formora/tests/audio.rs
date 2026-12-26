//! Integration tests for `formora-audio` and `audio.*` operations (#179).
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

struct Workdir(PathBuf);

impl Workdir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "formora-audio-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .output()
        .unwrap()
}

fn run_json(args: &[&str], expected_exit: i32) -> Value {
    let out = run_cli(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(expected_exit),
        "args={args:?}\nstdout={stdout}\nstderr={stderr}"
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("invalid JSON: {e}\nstdout={stdout}\nstderr={stderr}"))
}

fn run_op(project: &Path, op: &str, input: &Value, expected_exit: i32) -> Value {
    let proj_s = project.to_string_lossy();
    let input_s = input.to_string();
    run_json(
        &["ops", "run", op, "--project", &proj_s, "--input", &input_s],
        expected_exit,
    )
}

fn init_scene_with_listener(dir: &Workdir, src_pos: [f64; 3]) -> PathBuf {
    init_named_scene_with_listener(dir, "scene.formora", src_pos)
}

fn init_named_scene_with_listener(dir: &Workdir, name: &str, src_pos: [f64; 3]) -> PathBuf {
    let proj = dir.path(name);
    let proj_s = proj.to_string_lossy();
    run_json(&["project", "init", "--project", &proj_s], 0);
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "cam", "kind": "camera", "translation": [0.0, 0.0, 0.0]}),
        0,
    );
    run_op(&proj, "scene.set_active_camera", &json!({"id": "cam"}), 0);
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "src", "kind": "empty", "translation": src_pos}),
        0,
    );
    proj
}

/// Writes a canonical PCM16 mono sine WAV for test inputs.
fn write_sine_pcm16_wav(path: &Path, freq_hz: f64, duration_s: f64, sample_rate: u32, amp: f64) {
    let frames = (duration_s * f64::from(sample_rate)).round() as usize;
    let data_bytes = (frames * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let t = (i as f64) / f64::from(sample_rate);
        let sample = (2.0 * PI * freq_hz * t).sin() * amp;
        let clamped = sample.clamp(-1.0, 1.0);
        let pcm = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

/// Writes a canonical PCM24 mono WAV.
fn write_sine_pcm24_wav(path: &Path, freq_hz: f64, duration_s: f64, sample_rate: u32, amp: f64) {
    let frames = (duration_s * f64::from(sample_rate)).round() as usize;
    let data_bytes = (frames * 3) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 3).to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let t = (i as f64) / f64::from(sample_rate);
        let s = ((2.0 * PI * freq_hz * t).sin() * amp).clamp(-1.0, 1.0);
        let v = (s * 8_388_607.0).round() as i32;
        let b = v.to_le_bytes();
        out.extend_from_slice(&b[0..3]);
    }
    std::fs::write(path, out).unwrap();
}

/// Writes a canonical IEEE float32 stereo WAV.
fn write_sine_f32_stereo_wav(
    path: &Path,
    freq_hz: f64,
    duration_s: f64,
    sample_rate: u32,
    amp: f64,
) {
    let frames = (duration_s * f64::from(sample_rate)).round() as usize;
    let data_bytes = (frames * 8) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 8).to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let t = (i as f64) / f64::from(sample_rate);
        let s = ((2.0 * PI * freq_hz * t).sin() * amp) as f32;
        out.extend_from_slice(&s.to_le_bytes());
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

fn write_input_emit(path: &Path, tick: u64, name: &str, entity: &str) {
    let doc = json!({
        "schema_version": 1,
        "events": [
            {
                "tick": tick,
                "action": "emit_event",
                "entity": entity,
                "value": { "name": name }
            }
        ]
    });
    std::fs::write(path, serde_json::to_vec(&doc).unwrap()).unwrap();
}

/// Finds the first non-zero stereo sample frame in a canonical 48 kHz PCM16 WAV file.
fn first_nonzero_frame_pcm16(path: &Path) -> Option<usize> {
    let bytes = std::fs::read(path).unwrap();
    let data = &bytes[44..];
    for (frame, chunk) in data.chunks_exact(4).enumerate() {
        let l = i16::from_le_bytes([chunk[0], chunk[1]]);
        let r = i16::from_le_bytes([chunk[2], chunk[3]]);
        if l != 0 || r != 0 {
            return Some(frame);
        }
    }
    None
}

// AC #1: Inverse attenuation drops RMS by 6.02 dB when distance doubles from 1 m to 2 m (+- 0.1 dB).
#[test]
fn ac1_inverse_attenuation_2m_is_6db_below_1m() {
    let dir = Workdir::new("ac1");
    let wav = dir.path("tone.wav");
    write_sine_pcm16_wav(&wav, 440.0, 0.5, 48_000, 0.5);
    let inputs = dir.path("inputs.json");
    write_input_emit(&inputs, 0, "ping", "src");

    let mut rms = Vec::new();
    for (label, dist) in [("d1", 1.0), ("d2", 2.0)] {
        let proj =
            init_named_scene_with_listener(&dir, &format!("{label}.formora"), [dist, 0.0, 0.0]);
        run_op(
            &proj,
            "audio.import",
            &json!({"id": "tone", "file": wav.to_string_lossy()}),
            0,
        );
        run_op(
            &proj,
            "audio.set_event",
            &json!({"on": "ping", "sound": "tone", "attenuation": "inverse", "ref_distance": 1.0}),
            0,
        );
        let out = dir.path(&format!("mix_{label}.wav"));
        let res = run_op(
            &proj,
            "audio.render",
            &json!({
                "ticks": 30,
                "tick_rate": 60,
                "seed": 1,
                "input_log": inputs.to_string_lossy(),
                "format": "float32",
                "output": out.to_string_lossy()
            }),
            0,
        );
        assert_eq!(res["ok"], true, "{res}");
        rms.push(res["result"]["rms_dbfs"].as_f64().unwrap());
    }
    let diff = rms[0] - rms[1];
    assert!(
        (diff - 6.0206).abs() <= 0.1,
        "expected 6.02 dB drop, got {diff:.4} dB (1m={}, 2m={})",
        rms[0],
        rms[1]
    );
}

// AC #2: Equal-power pan: ahead gives L/R diff < 0.01 dB and each -3.01 dB (+- 0.05 dB);
// due right (-Y in Z-up +X forward) gives L peak < -60 dBFS.
#[test]
fn ac2_equal_power_panning_ahead_and_right() {
    let dir = Workdir::new("ac2");
    let wav = dir.path("tone.wav");
    // Constant amplitude 1.0 sine wave: unpanned mono RMS = -3.0103 dBFS, peak = 0 dBFS.
    // With equal-power pan=0 (gain = -3.0103 dB), each channel peak = -3.0103 dBFS!
    write_sine_pcm16_wav(&wav, 1000.0, 0.5, 48_000, 1.0);
    let inputs = dir.path("inputs.json");
    write_input_emit(&inputs, 0, "ping", "src");

    // Straight ahead (+X)
    let ahead_proj = init_named_scene_with_listener(&dir, "ahead.formora", [1.0, 0.0, 0.0]);
    run_op(
        &ahead_proj,
        "audio.import",
        &json!({"id": "tone", "file": wav.to_string_lossy()}),
        0,
    );
    run_op(
        &ahead_proj,
        "audio.set_event",
        &json!({"on": "ping", "sound": "tone", "attenuation": "inverse", "ref_distance": 1.0}),
        0,
    );
    let ahead_out = dir.path("ahead.wav");
    run_op(
        &ahead_proj,
        "audio.render",
        &json!({
            "ticks": 30,
            "seed": 1,
            "input_log": inputs.to_string_lossy(),
            "format": "float32",
            "output": ahead_out.to_string_lossy()
        }),
        0,
    );
    let m_ahead = run_json(
        &[
            "audio",
            "measure",
            "--file",
            &ahead_out.to_string_lossy(),
            "--start",
            "0",
            "--duration",
            "0.5",
        ],
        0,
    );
    let ch = m_ahead["result"]["channel_metrics"].as_array().unwrap();
    let l_peak = ch[0]["peak_dbfs"].as_f64().unwrap();
    let r_peak = ch[1]["peak_dbfs"].as_f64().unwrap();
    assert!(
        (l_peak - r_peak).abs() < 0.01,
        "L/R diff too large: L={l_peak}, R={r_peak}"
    );
    assert!(
        (l_peak - (-3.0103)).abs() <= 0.05,
        "expected L peak -3.01 dBFS, got {l_peak}"
    );
    assert!(
        (r_peak - (-3.0103)).abs() <= 0.05,
        "expected R peak -3.01 dBFS, got {r_peak}"
    );

    // Due right (-Y in Z-up when forward is +X)
    let right_proj = init_named_scene_with_listener(&dir, "right.formora", [0.0, -1.0, 0.0]);
    run_op(
        &right_proj,
        "audio.import",
        &json!({"id": "tone", "file": wav.to_string_lossy()}),
        0,
    );
    run_op(
        &right_proj,
        "audio.set_event",
        &json!({"on": "ping", "sound": "tone", "attenuation": "inverse", "ref_distance": 1.0}),
        0,
    );
    let right_out = dir.path("right.wav");
    run_op(
        &right_proj,
        "audio.render",
        &json!({
            "ticks": 30,
            "seed": 1,
            "input_log": inputs.to_string_lossy(),
            "format": "float32",
            "output": right_out.to_string_lossy()
        }),
        0,
    );
    let m_right = run_json(
        &[
            "audio",
            "measure",
            "--file",
            &right_out.to_string_lossy(),
            "--start",
            "0",
            "--duration",
            "0.5",
        ],
        0,
    );
    let rch = m_right["result"]["channel_metrics"].as_array().unwrap();
    let rl_peak = rch[0]["peak_dbfs"].as_f64().unwrap();
    let rr_peak = rch[1]["peak_dbfs"].as_f64().unwrap();
    assert!(
        rl_peak < -60.0,
        "expected left channel < -60 dBFS, got {rl_peak}"
    );
    assert!(
        rr_peak > -1.0,
        "expected right channel near 0 dBFS, got {rr_peak}"
    );
}

// AC #3: Bus gain -6 dB lowers RMS by 6.00 dB (+- 0.05 dB).
#[test]
fn ac3_bus_gain_minus_6db_lowers_rms_by_6db() {
    let dir = Workdir::new("ac3");
    let wav = dir.path("tone.wav");
    write_sine_pcm16_wav(&wav, 440.0, 0.5, 48_000, 0.5);
    let inputs = dir.path("inputs.json");
    write_input_emit(&inputs, 0, "ping", "src");

    let mut rms = Vec::new();
    for (label, gain_db) in [("g0", 0.0), ("g6", -6.0)] {
        let proj =
            init_named_scene_with_listener(&dir, &format!("{label}.formora"), [1.0, 0.0, 0.0]);
        run_op(
            &proj,
            "audio.import",
            &json!({"id": "tone", "file": wav.to_string_lossy()}),
            0,
        );
        run_op(
            &proj,
            "audio.set_bus",
            &json!({"id": "sfx", "parent": "master", "gain_db": gain_db}),
            0,
        );
        run_op(
            &proj,
            "audio.set_event",
            &json!({"on": "ping", "sound": "tone", "bus": "sfx", "attenuation": "none"}),
            0,
        );
        let out = dir.path(&format!("bus_{label}.wav"));
        let res = run_op(
            &proj,
            "audio.render",
            &json!({
                "ticks": 30,
                "seed": 1,
                "input_log": inputs.to_string_lossy(),
                "format": "float32",
                "output": out.to_string_lossy()
            }),
            0,
        );
        assert_eq!(res["ok"], true, "{res}");
        rms.push(res["result"]["rms_dbfs"].as_f64().unwrap());
    }
    let drop_db = rms[0] - rms[1];
    assert!(
        (drop_db - 6.0).abs() <= 0.05,
        "expected 6.00 dB bus drop, got {drop_db:.4} dB"
    );
}

// AC #4: Event emitted at tick 60 (60 Hz) starts at sample frame 48000 +- 1.
#[test]
fn ac4_tick_60_event_starts_at_sample_48000() {
    let dir = Workdir::new("ac4");
    let wav = dir.path("impulse.wav");
    // Start with a non-zero sample immediately at frame 0.
    let frames = 4800usize;
    let data_bytes = (frames * 2) as u32;
    let mut raw = Vec::with_capacity(44 + data_bytes as usize);
    raw.extend_from_slice(b"RIFF");
    raw.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    raw.extend_from_slice(b"WAVE");
    raw.extend_from_slice(b"fmt ");
    raw.extend_from_slice(&16u32.to_le_bytes());
    raw.extend_from_slice(&1u16.to_le_bytes());
    raw.extend_from_slice(&1u16.to_le_bytes());
    raw.extend_from_slice(&48_000u32.to_le_bytes());
    raw.extend_from_slice(&(48_000u32 * 2).to_le_bytes());
    raw.extend_from_slice(&2u16.to_le_bytes());
    raw.extend_from_slice(&16u16.to_le_bytes());
    raw.extend_from_slice(b"data");
    raw.extend_from_slice(&data_bytes.to_le_bytes());
    for _ in 0..frames {
        raw.extend_from_slice(&16000i16.to_le_bytes());
    }
    std::fs::write(&wav, raw).unwrap();

    let proj = init_scene_with_listener(&dir, [1.0, 0.0, 0.0]);
    run_op(
        &proj,
        "audio.import",
        &json!({"id": "imp", "file": wav.to_string_lossy()}),
        0,
    );
    run_op(
        &proj,
        "audio.set_event",
        &json!({"on": "boom", "sound": "imp", "attenuation": "none"}),
        0,
    );
    let inputs = dir.path("inputs.json");
    write_input_emit(&inputs, 60, "boom", "src");

    let out = dir.path("timing.wav");
    run_op(
        &proj,
        "audio.render",
        &json!({
            "ticks": 120,
            "tick_rate": 60,
            "seed": 7,
            "input_log": inputs.to_string_lossy(),
            "format": "pcm16",
            "output": out.to_string_lossy()
        }),
        0,
    );
    let first = first_nonzero_frame_pcm16(&out).expect("expected non-zero sample");
    assert!(
        first.abs_diff(48_000) <= 1,
        "expected first non-zero sample at 48000 +- 1, got {first}"
    );
}

// AC #5: 1 kHz 44.1 kHz source resampled to 48 kHz measures dominant frequency 1000 Hz +- 2 Hz.
#[test]
fn ac5_resample_44100_1khz_measures_1000hz() {
    let dir = Workdir::new("ac5");
    let wav = dir.path("sine44k.wav");
    write_sine_pcm16_wav(&wav, 1000.0, 1.0, 44_100, 0.5);
    let proj = init_scene_with_listener(&dir, [1.0, 0.0, 0.0]);
    run_op(
        &proj,
        "audio.import",
        &json!({"id": "sine", "file": wav.to_string_lossy()}),
        0,
    );
    run_op(
        &proj,
        "audio.set_event",
        &json!({"on": "tone", "sound": "sine", "attenuation": "none"}),
        0,
    );
    let inputs = dir.path("inputs.json");
    write_input_emit(&inputs, 0, "tone", "src");
    let out = dir.path("resampled.wav");
    run_op(
        &proj,
        "audio.render",
        &json!({
            "ticks": 60,
            "tick_rate": 60,
            "seed": 1,
            "input_log": inputs.to_string_lossy(),
            "format": "float32",
            "output": out.to_string_lossy()
        }),
        0,
    );
    let measured = run_json(
        &[
            "audio",
            "measure",
            "--file",
            &out.to_string_lossy(),
            "--start",
            "0",
            "--duration",
            "1",
        ],
        0,
    );
    assert_eq!(measured["result"]["sample_rate"], 48_000);
    let hz = measured["result"]["dominant_hz"].as_f64().unwrap();
    assert!(
        (hz - 1000.0).abs() <= 2.0,
        "expected dominant_hz 1000 +- 2 Hz, got {hz}"
    );
}

// AC #6: Rendering the same input twice yields identical WAV SHA-256.
#[test]
fn ac6_repeated_render_is_byte_identical() {
    let dir = Workdir::new("ac6");
    let wav = dir.path("tone.wav");
    write_sine_pcm16_wav(&wav, 440.0, 0.25, 48_000, 0.4);
    let proj = init_scene_with_listener(&dir, [1.5, -0.5, 0.0]);
    run_op(
        &proj,
        "audio.import",
        &json!({"id": "tone", "file": wav.to_string_lossy()}),
        0,
    );
    run_op(
        &proj,
        "audio.set_event",
        &json!({"on": "ping", "sound": "tone", "attenuation": "inverse"}),
        0,
    );
    let inputs = dir.path("inputs.json");
    write_input_emit(&inputs, 10, "ping", "src");

    let out1 = dir.path("a.wav");
    let out2 = dir.path("b.wav");
    let r1 = run_op(
        &proj,
        "audio.render",
        &json!({"ticks": 60, "seed": 42, "input_log": inputs.to_string_lossy(), "output": out1.to_string_lossy()}),
        0,
    );
    let r2 = run_op(
        &proj,
        "audio.render",
        &json!({"ticks": 60, "seed": 42, "input_log": inputs.to_string_lossy(), "output": out2.to_string_lossy()}),
        0,
    );
    let h1 = sha256_hex(&std::fs::read(&out1).unwrap());
    let h2 = sha256_hex(&std::fs::read(&out2).unwrap());
    assert_eq!(h1, h2);
    assert_eq!(r1["result"]["sha256"], h1);
    assert_eq!(r2["result"]["sha256"], h2);
}

// AC #7 + Error codes: audio.truncated, audio.bus_cycle, audio.unsupported_format, audio.unknown_sound, audio.too_large.
#[test]
fn ac7_error_codes_truncated_cycle_unsupported_unknown_too_large() {
    let dir = Workdir::new("ac7");
    let proj = init_scene_with_listener(&dir, [1.0, 0.0, 0.0]);

    // Truncated WAV
    let trunc = dir.path("trunc.wav");
    let valid = dir.path("valid.wav");
    write_sine_pcm16_wav(&valid, 440.0, 0.1, 48_000, 0.5);
    let bytes = std::fs::read(&valid).unwrap();
    std::fs::write(&trunc, &bytes[..bytes.len() / 2]).unwrap();
    let e_trunc = run_op(
        &proj,
        "audio.import",
        &json!({"id": "bad", "file": trunc.to_string_lossy()}),
        1,
    );
    assert_eq!(e_trunc["error"]["code"], "audio.truncated", "{e_trunc}");

    // Bus cycle
    run_op(
        &proj,
        "audio.set_bus",
        &json!({"id": "bus_a", "parent": "bus_b", "gain_db": 0.0}),
        0,
    );
    let e_cycle = run_op(
        &proj,
        "audio.set_bus",
        &json!({"id": "bus_b", "parent": "bus_a", "gain_db": 0.0}),
        1,
    );
    assert_eq!(e_cycle["error"]["code"], "audio.bus_cycle", "{e_cycle}");

    // Unsupported format (e.g. non-WAV compressed bytes)
    let ogg = dir.path("fake.ogg");
    std::fs::write(&ogg, b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00").unwrap();
    let e_fmt = run_op(
        &proj,
        "audio.import",
        &json!({"id": "ogg", "file": ogg.to_string_lossy()}),
        1,
    );
    assert_eq!(
        e_fmt["error"]["code"], "audio.unsupported_format",
        "{e_fmt}"
    );

    // Unknown sound
    let e_unk = run_op(
        &proj,
        "audio.set_event",
        &json!({"on": "door.opened", "sound": "missing"}),
        1,
    );
    assert_eq!(e_unk["error"]["code"], "audio.unknown_sound", "{e_unk}");

    // Too large (> 256 MiB sparse file metadata check before reading)
    let big = dir.path("big.wav");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(256 * 1024 * 1024 + 1).unwrap();
    drop(f);
    let e_big = run_op(
        &proj,
        "audio.import",
        &json!({"id": "big", "file": big.to_string_lossy()}),
        1,
    );
    assert_eq!(e_big["error"]["code"], "audio.too_large", "{e_big}");
}

// PCM16, PCM24, and IEEE float32 stereo imports all succeed.
#[test]
fn supports_pcm16_pcm24_and_float32_stereo_import() {
    let dir = Workdir::new("formats");
    let proj = init_scene_with_listener(&dir, [1.0, 0.0, 0.0]);
    let w16 = dir.path("s16.wav");
    let w24 = dir.path("s24.wav");
    let wf32 = dir.path("sf32.wav");
    write_sine_pcm16_wav(&w16, 440.0, 0.05, 48_000, 0.5);
    write_sine_pcm24_wav(&w24, 440.0, 0.05, 48_000, 0.5);
    write_sine_f32_stereo_wav(&wf32, 440.0, 0.05, 44_100, 0.5);
    for (id, p) in [("s16", &w16), ("s24", &w24), ("sf32", &wf32)] {
        let res = run_op(
            &proj,
            "audio.import",
            &json!({"id": id, "file": p.to_string_lossy()}),
            0,
        );
        assert_eq!(res["ok"], true, "{res}");
    }
}

// Linear attenuation reaches silence at max_distance, voice stealing works, and clipping warns.
#[test]
fn linear_attenuation_voice_stealing_and_clipping_warning() {
    let dir = Workdir::new("misc");
    let wav = dir.path("loud.wav");
    write_sine_pcm16_wav(&wav, 440.0, 0.5, 48_000, 1.0);

    // Linear attenuation at max_distance -> silence.
    let proj_lin = init_named_scene_with_listener(&dir, "lin.formora", [10.0, 0.0, 0.0]);
    run_op(
        &proj_lin,
        "audio.import",
        &json!({"id": "loud", "file": wav.to_string_lossy()}),
        0,
    );
    run_op(
        &proj_lin,
        "audio.set_event",
        &json!({"on": "ping", "sound": "loud", "attenuation": "linear", "ref_distance": 1.0, "max_distance": 10.0}),
        0,
    );
    let inputs = dir.path("inputs.json");
    write_input_emit(&inputs, 0, "ping", "src");
    let lin_out = dir.path("lin.wav");
    let r_lin = run_op(
        &proj_lin,
        "audio.render",
        &json!({"ticks": 30, "seed": 1, "input_log": inputs.to_string_lossy(), "output": lin_out.to_string_lossy()}),
        0,
    );
    assert!(
        r_lin["result"]["peak_dbfs"].as_f64().unwrap() < -60.0,
        "{r_lin}"
    );

    // Voice stealing + clipping warning with max_voices: 1 and +6 dB bus gain.
    let proj_clip = init_named_scene_with_listener(&dir, "clip.formora", [1.0, 0.0, 0.0]);
    run_op(
        &proj_clip,
        "audio.import",
        &json!({"id": "loud", "file": wav.to_string_lossy()}),
        0,
    );
    run_op(
        &proj_clip,
        "audio.set_bus",
        &json!({"id": "hot", "parent": "master", "gain_db": 6.0}),
        0,
    );
    run_op(
        &proj_clip,
        "audio.set_event",
        &json!({"on": "ping", "sound": "loud", "bus": "hot", "attenuation": "none", "max_voices": 1}),
        0,
    );
    let two_events = dir.path("two.json");
    std::fs::write(
        &two_events,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "events": [
                {"tick": 0, "action": "emit_event", "entity": "src", "value": {"name": "ping"}},
                {"tick": 5, "action": "emit_event", "entity": "src", "value": {"name": "ping"}}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let clip_out = dir.path("clip.wav");
    let r_clip = run_op(
        &proj_clip,
        "audio.render",
        &json!({"ticks": 30, "seed": 1, "input_log": two_events.to_string_lossy(), "format": "pcm16", "output": clip_out.to_string_lossy()}),
        0,
    );
    assert!(
        r_clip["result"]["voices_stolen"].as_u64().unwrap() >= 1,
        "{r_clip}"
    );
    assert!(
        r_clip["result"]["clipped_samples"].as_u64().unwrap() > 0,
        "{r_clip}"
    );
    let warnings = r_clip["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "audio.clipped"),
        "expected audio.clipped warning, got {warnings:?}"
    );
}

// Epic #7 Step 6: robot_course template renders full 60.0 s (+- 0.02 s) with peak > -40 dBFS.
#[test]
fn robot_course_renders_60s_with_audible_peak() {
    let dir = Workdir::new("course");
    let proj = dir.path("course.formora");
    let inputs = dir.path("inputs.json");
    run_json(
        &[
            "game",
            "template",
            "--name",
            "robot_course",
            "--project",
            &proj.to_string_lossy(),
            "--input-log",
            &inputs.to_string_lossy(),
        ],
        0,
    );
    let out = dir.path("mix.wav");
    let rendered = run_json(
        &[
            "audio",
            "render",
            "--project",
            &proj.to_string_lossy(),
            "--ticks",
            "3600",
            "--seed",
            "7",
            "--input-log",
            &inputs.to_string_lossy(),
            "--output",
            &out.to_string_lossy(),
        ],
        0,
    );
    assert_eq!(rendered["ok"], true, "{rendered}");
    let dur = rendered["result"]["duration_seconds"].as_f64().unwrap();
    let peak = rendered["result"]["peak_dbfs"].as_f64().unwrap();
    assert!(
        (dur - 60.0).abs() <= 0.02,
        "expected duration 60.0 +- 0.02 s even after win, got {dur}"
    );
    assert!(peak > -40.0, "expected peak > -40 dBFS, got {peak}");
}
