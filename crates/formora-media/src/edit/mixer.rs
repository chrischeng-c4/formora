//! Deterministic `f32` audio timeline mixer for `audio.mixdown` and `edit.render`.
//! See `docs/video-editing.md`.
use formora_audio::wav::SoundBuffer;
use formora_core::audio::MAX_AUDIO_FILE_BYTES;
use formora_core::edit_timeline::{
    EditClipDoc, EditTimelineDoc, EditTransitionDoc, MAX_EDIT_FRAMES, TrackKind, TransitionKind,
    frame_to_sample, parse_track_kind,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::Result;
use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, SQRT_2};

/// Output of mixing all audio tracks in an edit timeline.
#[derive(Debug, Clone)]
pub struct MixResult {
    /// Decoded stereo `f32` buffer at `edit.sample_rate`, clamped to `[-1.0, 1.0]`.
    pub buffer: SoundBuffer,
    /// Number of stereo sample frames (`buffer.frames`).
    pub samples: u64,
    /// Peak absolute amplitude after clamping (`0.0..=1.0`).
    pub peak: f64,
    /// Root mean square amplitude after clamping (`0.0..=1.0`).
    pub rms: f64,
    /// Count of individual scalar samples that exceeded `0 dBFS` (`|s| > 1.0`) or were non-finite.
    pub clipped: u64,
}

/// Computes unity-center equal-power stereo pan gains `(gain_l, gain_r)` for `pan` in `[-1.0, 1.0]`.
///
/// At `pan = 0.0`, both gains equal `1.0` so mono amplitude is preserved without a `-3 dB` drop.
/// Across all `pan` values, `gain_l^2 + gain_r^2 == 2.0`.
pub fn equal_power_pan(pan: f64) -> (f64, f64) {
    let clamped = pan.clamp(-1.0, 1.0);
    let angle = (clamped + 1.0) * FRAC_PI_4;
    (SQRT_2 * libm::cos(angle), SQRT_2 * libm::sin(angle))
}

/// Linearly interpolates a single channel of `src` at fractional sample position `pos`.
fn sample_linear(src: &SoundBuffer, pos: f64, channel: usize) -> f64 {
    if !pos.is_finite() || pos < 0.0 || src.frames == 0 {
        return 0.0;
    }
    let idx0 = libm::floor(pos) as usize;
    if idx0 >= src.frames {
        return 0.0;
    }
    let frac = pos - (idx0 as f64);
    let s0 = src.sample(idx0, channel);
    if idx0 + 1 < src.frames {
        let s1 = src.sample(idx0 + 1, channel);
        s0 + (s1 - s0) * frac
    } else {
        s0
    }
}

/// Computes the linear fade envelope for sample offset `rel` within a clip of `clip_len` samples.
fn fade_envelope(rel: usize, clip_len: usize, fade_in: usize, fade_out: usize) -> f64 {
    let mut env = 1.0;
    if fade_in > 0 && rel < fade_in {
        env *= (rel as f64) / (fade_in as f64);
    }
    if fade_out > 0 {
        let remaining = clip_len.saturating_sub(1).saturating_sub(rel);
        if remaining < fade_out {
            env *= (remaining as f64) / (fade_out as f64);
        }
    }
    env
}

/// Computes the equal-power transition weight for `clip_id` at global sample index `sample_idx`.
fn transition_weight(
    clip_id: &str,
    sample_idx: usize,
    transitions: &[(EditTransitionDoc, usize, usize)],
) -> f64 {
    let mut weight = 1.0;
    for (tr, s_start, s_end) in transitions {
        if tr.kind != TransitionKind::AudioCrossfade {
            continue;
        }
        if sample_idx < *s_start || sample_idx >= *s_end {
            continue;
        }
        let len = s_end.saturating_sub(*s_start);
        if len == 0 {
            continue;
        }
        let t = ((sample_idx - *s_start) as f64 + 0.5) / (len as f64);
        if tr.from == clip_id {
            weight *= libm::cos(t * FRAC_PI_2);
        } else if tr.to == clip_id {
            weight *= libm::sin(t * FRAC_PI_2);
        }
    }
    weight
}

/// Mixes all audio tracks in `edit` into a deterministic stereo `f32` buffer at `edit.sample_rate`.
pub fn mix_edit_audio(
    edit: &EditTimelineDoc,
    sources: &BTreeMap<String, SoundBuffer>,
) -> Result<MixResult> {
    let total_frames = edit.total_frames();
    if total_frames > MAX_EDIT_FRAMES {
        return Err(Error::new(
            Code::AudioTooLarge,
            "",
            format!("timeline length {total_frames} exceeds limit {MAX_EDIT_FRAMES}"),
        ));
    }
    let total_stereo_frames_u64 =
        frame_to_sample(total_frames, edit.sample_rate, edit.fps_num, edit.fps_den);
    let total_scalars_u64 = total_stereo_frames_u64.checked_mul(2).ok_or_else(|| {
        Error::new(
            Code::AudioTooLarge,
            "",
            "mixed audio buffer length overflows",
        )
    })?;
    let total_bytes_u64 = total_scalars_u64
        .checked_mul(4)
        .ok_or_else(|| Error::new(Code::AudioTooLarge, "", "mixed audio buffer bytes overflow"))?;
    if total_bytes_u64 > MAX_AUDIO_FILE_BYTES {
        return Err(Error::new(
            Code::AudioTooLarge,
            "",
            format!(
                "mixed audio buffer ({total_bytes_u64} bytes) exceeds 256 MiB limit ({MAX_AUDIO_FILE_BYTES} bytes)"
            ),
        ));
    }
    let total_stereo_frames = total_stereo_frames_u64 as usize;
    let total_scalars = total_scalars_u64 as usize;

    // Collect audio clips in deterministic order.
    let audio_clips: Vec<&EditClipDoc> = edit
        .clips
        .values()
        .filter(|c| parse_track_kind(&c.track) == Some(TrackKind::Audio))
        .collect();

    // Precompute sample windows for audio crossfade transitions.
    let tr_windows: Vec<(EditTransitionDoc, usize, usize)> = edit
        .transitions
        .iter()
        .filter(|t| t.kind == TransitionKind::AudioCrossfade)
        .map(|t| {
            let s0 = frame_to_sample(t.start_frame, edit.sample_rate, edit.fps_num, edit.fps_den)
                as usize;
            let s1 =
                frame_to_sample(t.end_frame, edit.sample_rate, edit.fps_num, edit.fps_den) as usize;
            (t.clone(), s0, s1)
        })
        .collect();

    let mut mix = vec![0.0_f32; total_scalars];

    for clip in audio_clips {
        let Some(src) = sources.get(&clip.media) else {
            return Err(Error::new(
                Code::MediaNotFound,
                "/media",
                format!("audio asset {} is not loaded", quoted(&clip.media)),
            ));
        };
        let clip_start =
            frame_to_sample(clip.at, edit.sample_rate, edit.fps_num, edit.fps_den) as usize;
        let clip_end = (frame_to_sample(clip.end(), edit.sample_rate, edit.fps_num, edit.fps_den)
            as usize)
            .min(total_stereo_frames);
        if clip_end <= clip_start {
            continue;
        }
        let clip_len = clip_end - clip_start;
        let src_start_edit_samples = frame_to_sample(
            clip.source_start,
            edit.sample_rate,
            edit.fps_num,
            edit.fps_den,
        ) as f64;
        let rate_ratio = f64::from(src.sample_rate) / f64::from(edit.sample_rate);
        let gain_amp = libm::pow(10.0, clip.gain_db / 20.0);
        let (pan_l, pan_r) = equal_power_pan(clip.pan);
        let fade_in = frame_to_sample(
            clip.fade_in_frames,
            edit.sample_rate,
            edit.fps_num,
            edit.fps_den,
        ) as usize;
        let fade_out = frame_to_sample(
            clip.fade_out_frames,
            edit.sample_rate,
            edit.fps_num,
            edit.fps_den,
        ) as usize;

        // Extend active render span for centered audio_crossfade windows referencing this clip.
        let mut win_start = clip_start;
        let mut win_end = clip_end;
        for (tr, s0, s1) in &tr_windows {
            if tr.from == clip.id || tr.to == clip.id {
                win_start = win_start.min(*s0);
                win_end = win_end.max((*s1).min(total_stereo_frames));
            }
        }

        for out_idx in win_start..win_end {
            let rel_signed = (out_idx as i128) - (clip_start as i128);
            let src_pos = (src_start_edit_samples + (rel_signed as f64) * clip.speed) * rate_ratio;
            let (in_l, in_r) = if src.channels == 1 {
                let s = sample_linear(src, src_pos, 0);
                (s, s)
            } else {
                (
                    sample_linear(src, src_pos, 0),
                    sample_linear(src, src_pos, 1),
                )
            };
            let fade = if rel_signed >= 0 && (rel_signed as usize) < clip_len {
                fade_envelope(rel_signed as usize, clip_len, fade_in, fade_out)
            } else {
                1.0
            };
            let tr_w = transition_weight(&clip.id, out_idx, &tr_windows);
            let scale = gain_amp * fade * tr_w;
            let l = (in_l * scale * pan_l) as f32;
            let r = (in_r * scale * pan_r) as f32;
            mix[out_idx * 2] += l;
            mix[out_idx * 2 + 1] += r;
        }
    }

    let mut clipped = 0u64;
    let mut peak = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    for sample in &mut mix {
        let s = if sample.is_finite() {
            *sample
        } else {
            clipped += 1;
            0.0
        };
        if s.abs() > 1.0 {
            clipped += 1;
        }
        let clamped = s.clamp(-1.0, 1.0);
        *sample = clamped;
        let abs = f64::from(clamped.abs());
        if abs > peak {
            peak = abs;
        }
        let v = f64::from(clamped);
        sum_sq += v * v;
    }
    let rms = if mix.is_empty() {
        0.0
    } else {
        libm::sqrt(sum_sq / (mix.len() as f64))
    };

    Ok(MixResult {
        buffer: SoundBuffer {
            sample_rate: edit.sample_rate,
            channels: 2,
            frames: total_stereo_frames,
            samples: mix,
        },
        samples: total_stereo_frames as u64,
        peak,
        rms,
        clipped,
    })
}
