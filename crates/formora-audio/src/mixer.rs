//! Bus hierarchy mixing, spatial attenuation, equal-power stereo panning, and voice stealing.
use crate::dsp::{db_to_linear, linear_to_dbfs};
use crate::wav::{SoundBuffer, WavOutputFormat, encode_wav_stereo};
use formora_core::audio::{
    AttenuationMode, AudioData, MASTER_BUS, MAX_AUDIO_FILE_BYTES, OUTPUT_SAMPLE_RATE,
};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::FRAC_PI_4;

/// Snapshot of a listener pose at one tick.
#[derive(Debug, Clone, Copy)]
pub struct ListenerPose {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
}

impl Default for ListenerPose {
    fn default() -> Self {
        Self {
            position: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// One triggered audio event to mix onto the output timeline.
#[derive(Debug, Clone)]
pub struct TriggeredSound {
    pub tick: u64,
    pub seq: u64,
    pub event_name: String,
    pub source_position: Option<[f64; 3]>,
}

/// Mixed stereo output and summary statistics.
#[derive(Debug, Clone)]
pub struct MixOutput {
    pub wav_bytes: Vec<u8>,
    pub sha256: String,
    pub frames: usize,
    pub duration_seconds: f64,
    pub peak_dbfs: f64,
    pub rms_dbfs: f64,
    pub clipped_samples: u64,
    pub events_triggered: usize,
    pub voices_stolen: usize,
}

#[derive(Debug, Clone)]
struct ScheduledVoice {
    event_name: String,
    sound_id: String,
    start_frame: usize,
    stop_frame: usize,
    bus_gain: f64,
    attenuation: AttenuationMode,
    ref_distance: f64,
    max_distance: f64,
    source_position: Option<[f64; 3]>,
    tick: u64,
}

fn rotate_vec3(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let [qx, qy, qz, qw] = q;
    let norm = libm::sqrt(qx * qx + qy * qy + qz * qz + qw * qw);
    if !norm.is_finite() || norm <= 1e-12 {
        return v;
    }
    let (x, y, z, w) = (qx / norm, qy / norm, qz / norm, qw / norm);
    let tx = 2.0 * (y * v[2] - z * v[1]);
    let ty = 2.0 * (z * v[0] - x * v[2]);
    let tz = 2.0 * (x * v[1] - y * v[0]);
    [
        v[0] + w * tx + (y * tz - z * ty),
        v[1] + w * ty + (z * tx - x * tz),
        v[2] + w * tz + (x * ty - y * tx),
    ]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Computes the combined linear gain for `bus_id` up through its ancestors to `"master"`.
pub fn effective_bus_gain(audio: &AudioData, bus_id: &str) -> Result<f64> {
    let mut visited = BTreeSet::new();
    let mut cur = bus_id;
    let mut total_db = 0.0;
    loop {
        if !visited.insert(cur) {
            return Err(Error::new(
                Code::AudioBusCycle,
                "",
                format!("audio bus cycle detected involving {cur:?}"),
            ));
        }
        let Some(bus) = audio.buses.get(cur) else {
            break;
        };
        total_db += bus.gain_db;
        if cur == MASTER_BUS {
            if bus.parent.is_some() {
                return Err(Error::new(
                    Code::AudioBusCycle,
                    "",
                    "root bus \"master\" cannot have a parent",
                ));
            }
            break;
        }
        match bus.parent.as_deref() {
            Some(parent) => cur = parent,
            None => {
                if let Some(master) = audio.buses.get(MASTER_BUS) {
                    total_db += master.gain_db;
                }
                break;
            }
        }
    }
    Ok(db_to_linear(total_db))
}

/// Computes distance attenuation gain for `mode` at `distance` metres.
pub fn attenuation_gain(
    mode: AttenuationMode,
    distance: f64,
    ref_distance: f64,
    max_distance: f64,
) -> f64 {
    let r = ref_distance.max(1e-6);
    match mode {
        AttenuationMode::None => 1.0,
        AttenuationMode::Inverse => r / distance.max(r),
        AttenuationMode::Linear => {
            if distance <= r {
                1.0
            } else if max_distance <= r || distance >= max_distance {
                0.0
            } else {
                1.0 - (distance - r) / (max_distance - r)
            }
        }
    }
}

/// Computes equal-power stereo `(gain_left, gain_right)` for `pan in [-1.0, 1.0]`.
pub fn equal_power_pan(pan: f64) -> (f64, f64) {
    let clamped = pan.clamp(-1.0, 1.0);
    let angle = (clamped + 1.0) * FRAC_PI_4;
    (libm::cos(angle), libm::sin(angle))
}

/// Computes `(gain_left, gain_right)` for a source relative to a listener in right-handed Z-up
/// (`+X` forward, `-Y` right, `+Z` up at identity rotation).
pub fn spatial_gains(
    source: [f64; 3],
    listener: ListenerPose,
    mode: AttenuationMode,
    ref_distance: f64,
    max_distance: f64,
) -> (f64, f64) {
    let dx = source[0] - listener.position[0];
    let dy = source[1] - listener.position[1];
    let dz = source[2] - listener.position[2];
    let dist = libm::sqrt(dx * dx + dy * dy + dz * dz);
    let atten = attenuation_gain(mode, dist, ref_distance, max_distance);
    if matches!(mode, AttenuationMode::None) {
        return (atten, atten);
    }
    let pan = if dist <= 1e-12 {
        0.0
    } else {
        let right = rotate_vec3(listener.rotation, [0.0, -1.0, 0.0]);
        let dir = [dx / dist, dy / dist, dz / dist];
        dot3(dir, right).clamp(-1.0, 1.0)
    };
    let (gl, gr) = equal_power_pan(pan);
    (atten * gl, atten * gr)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Mixes triggered events into a canonical 48 kHz stereo WAV buffer.
pub fn mix_events(
    audio: &AudioData,
    sounds: &BTreeMap<String, SoundBuffer>,
    events: &[TriggeredSound],
    listener_by_tick: &[ListenerPose],
    total_ticks: u64,
    tick_rate: u32,
    format: WavOutputFormat,
) -> Result<MixOutput> {
    if tick_rate == 0 {
        return Err(Error::new(
            Code::PlayInvalidTickRate,
            "/tick_rate",
            "tick_rate must be at least 1 Hz",
        ));
    }
    let total_frames_f64 =
        libm::round((total_ticks as f64) * f64::from(OUTPUT_SAMPLE_RATE) / f64::from(tick_rate));
    if !total_frames_f64.is_finite() || total_frames_f64 < 0.0 {
        return Err(Error::new(
            Code::AudioTooLarge,
            "/ticks",
            "rendered audio duration overflows",
        ));
    }
    let total_frames_u64 = total_frames_f64 as u64;
    let est_bytes = 44u64
        .saturating_add(total_frames_u64.saturating_mul(format.bytes_per_stereo_frame() as u64));
    if est_bytes > MAX_AUDIO_FILE_BYTES || total_frames_u64 > (u32::MAX as u64 / 8) {
        return Err(Error::new(
            Code::AudioTooLarge,
            "/ticks",
            format!(
                "requested render ({total_frames_u64} frames, ~{est_bytes} bytes) exceeds 256 MiB output limit"
            ),
        )
        .hint("reduce --ticks or use --format pcm16"));
    }
    let total_frames = total_frames_u64 as usize;

    // Sort events deterministically by (tick, seq, event_name).
    let mut ordered: Vec<&TriggeredSound> = events.iter().collect();
    ordered.sort_by(|a, b| {
        a.tick
            .cmp(&b.tick)
            .then_with(|| a.seq.cmp(&b.seq))
            .then_with(|| a.event_name.cmp(&b.event_name))
    });

    // Build voices and enforce per-event `max_voices` by stopping the oldest active voice.
    let mut voices: Vec<ScheduledVoice> = Vec::new();
    let mut active_by_event: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut events_triggered = 0usize;
    let mut voices_stolen = 0usize;

    for ev in ordered {
        let Some(binding) = audio.events.get(&ev.event_name) else {
            continue;
        };
        let Some(buf) = sounds.get(&binding.sound) else {
            return Err(Error::new(
                Code::AudioUnknownSound,
                "",
                format!(
                    "audio event {:?} references missing sound {:?}",
                    ev.event_name, binding.sound
                ),
            ));
        };
        let start_frame =
            libm::round((ev.tick as f64) * f64::from(OUTPUT_SAMPLE_RATE) / f64::from(tick_rate))
                as usize;
        if start_frame >= total_frames || buf.frames == 0 {
            continue;
        }
        let natural_len = libm::ceil(
            (buf.frames as f64) * f64::from(OUTPUT_SAMPLE_RATE) / f64::from(buf.sample_rate),
        ) as usize;
        let stop_frame = start_frame.saturating_add(natural_len).min(total_frames);
        let bus_gain = effective_bus_gain(audio, &binding.bus)? * db_to_linear(binding.gain_db);

        let active = active_by_event.entry(ev.event_name.clone()).or_default();
        active.retain(|&idx| voices[idx].stop_frame > start_frame);
        while active.len() >= binding.max_voices {
            if let Some(oldest_idx) = active.first().copied() {
                active.remove(0);
                voices[oldest_idx].stop_frame = start_frame;
                voices_stolen += 1;
            } else {
                break;
            }
        }
        let new_idx = voices.len();
        voices.push(ScheduledVoice {
            event_name: ev.event_name.clone(),
            sound_id: binding.sound.clone(),
            start_frame,
            stop_frame,
            bus_gain,
            attenuation: binding.attenuation,
            ref_distance: binding.ref_distance,
            max_distance: binding.max_distance,
            source_position: ev.source_position,
            tick: ev.tick,
        });
        active.push(new_idx);
        events_triggered += 1;
    }

    let mut mix: Vec<[f64; 2]> = vec![[0.0, 0.0]; total_frames];
    let default_listener = listener_by_tick.last().copied().unwrap_or_default();

    for voice in &voices {
        let Some(src) = sounds.get(&voice.sound_id) else {
            continue;
        };
        let _ = &voice.event_name;
        let listener = listener_by_tick
            .get(voice.tick as usize)
            .copied()
            .unwrap_or(default_listener);
        let (gain_l, gain_r) = match (voice.source_position, voice.attenuation) {
            (Some(pos), mode) => {
                let (gl, gr) =
                    spatial_gains(pos, listener, mode, voice.ref_distance, voice.max_distance);
                (gl * voice.bus_gain, gr * voice.bus_gain)
            }
            (None, _) => (voice.bus_gain, voice.bus_gain),
        };
        let ratio = f64::from(src.sample_rate) / f64::from(OUTPUT_SAMPLE_RATE);
        let spatialized =
            voice.source_position.is_some() && !matches!(voice.attenuation, AttenuationMode::None);

        for (out_idx, frame) in mix[voice.start_frame..voice.stop_frame]
            .iter_mut()
            .enumerate()
        {
            let src_pos = (out_idx as f64) * ratio;
            let idx = libm::floor(src_pos) as usize;
            if idx >= src.frames {
                break;
            }
            let frac = src_pos - (idx as f64);
            if spatialized || src.channels == 1 {
                let s0 = src.mono_sample(idx);
                let s1 = if idx + 1 < src.frames {
                    src.mono_sample(idx + 1)
                } else {
                    0.0
                };
                let s = s0 + (s1 - s0) * frac;
                frame[0] += s * gain_l;
                frame[1] += s * gain_r;
            } else {
                let l0 = src.sample(idx, 0);
                let l1 = if idx + 1 < src.frames {
                    src.sample(idx + 1, 0)
                } else {
                    0.0
                };
                let r0 = src.sample(idx, 1);
                let r1 = if idx + 1 < src.frames {
                    src.sample(idx + 1, 1)
                } else {
                    0.0
                };
                frame[0] += (l0 + (l1 - l0) * frac) * gain_l;
                frame[1] += (r0 + (r1 - r0) * frac) * gain_r;
            }
        }
    }

    let (wav_bytes, clipped_samples) = encode_wav_stereo(&mix, OUTPUT_SAMPLE_RATE, format)?;
    let sha256 = sha256_hex(&wav_bytes);

    let mut peak = 0.0f64;
    let mut sq_sum = 0.0f64;
    for frame in &mix {
        for &raw in frame {
            let s = match format {
                WavOutputFormat::Pcm16 => raw.clamp(-1.0, 1.0),
                WavOutputFormat::Float32 => raw,
            };
            let mag = s.abs();
            if mag > peak {
                peak = mag;
            }
            sq_sum += s * s;
        }
    }
    let rms = if total_frames > 0 {
        libm::sqrt(sq_sum / ((total_frames as f64) * 2.0))
    } else {
        0.0
    };

    Ok(MixOutput {
        wav_bytes,
        sha256,
        frames: total_frames,
        duration_seconds: (total_frames as f64) / f64::from(OUTPUT_SAMPLE_RATE),
        peak_dbfs: linear_to_dbfs(peak),
        rms_dbfs: linear_to_dbfs(rms),
        clipped_samples,
        events_triggered,
        voices_stolen,
    })
}
