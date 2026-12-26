//! Audio DSP helpers: dBFS conversion, Hann-windowed radix-2 FFT, and measurement.
use crate::wav::SoundBuffer;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Floor used when representing silence in dBFS so JSON values stay finite.
pub const SILENCE_DBFS: f64 = -120.0;

/// Maximum FFT window length (1.36 s at 48 kHz -> ~0.73 Hz bin spacing).
const MAX_FFT_WINDOW: usize = 65_536;
const MIN_FFT_SIZE: usize = 2_048;

/// Per-channel audio measurement summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelMeasurement {
    pub channel: u16,
    pub peak_dbfs: f64,
    pub rms_dbfs: f64,
    pub dominant_hz: f64,
}

/// Measurement report returned by `audio.measure`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MeasureReport {
    pub file: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub start_seconds: f64,
    pub duration_seconds: f64,
    pub frames: usize,
    pub peak_dbfs: f64,
    pub rms_dbfs: f64,
    pub dominant_hz: f64,
    pub channel_metrics: Vec<ChannelMeasurement>,
}

/// Converts linear amplitude to dBFS, clamped to [`SILENCE_DBFS`].
pub fn linear_to_dbfs(linear: f64) -> f64 {
    let mag = linear.abs();
    if !mag.is_finite() || mag <= 1e-6 {
        SILENCE_DBFS
    } else {
        (20.0 * libm::log10(mag)).max(SILENCE_DBFS)
    }
}

/// Converts decibels to linear gain using `libm::pow`.
pub fn db_to_linear(db: f64) -> f64 {
    libm::pow(10.0, db / 20.0)
}

/// In-place iterative radix-2 Cooley-Tukey FFT using `libm::cos` / `libm::sin`.
/// `re` and `im` must have equal power-of-two length.
fn fft_in_place(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    if n <= 1 || n != im.len() {
        return;
    }
    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = -2.0 * PI / (len as f64);
        let (wlen_im, wlen_re) = libm::sincos(angle);
        let mut start = 0usize;
        while start < n {
            let mut wr = 1.0;
            let mut wi = 0.0;
            for k in 0..half {
                let u_idx = start + k;
                let v_idx = u_idx + half;
                let ur = re[u_idx];
                let ui = im[u_idx];
                let vr = re[v_idx] * wr - im[v_idx] * wi;
                let vi = re[v_idx] * wi + im[v_idx] * wr;
                re[u_idx] = ur + vr;
                im[u_idx] = ui + vi;
                re[v_idx] = ur - vr;
                im[v_idx] = ui - vi;
                let next_wr = wr * wlen_re - wi * wlen_im;
                wi = wr * wlen_im + wi * wlen_re;
                wr = next_wr;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Estimates dominant frequency in Hz via Hann-windowed FFT + parabolic log-magnitude interpolation.
pub fn dominant_frequency_hz(samples: &[f64], sample_rate: u32) -> f64 {
    let win_len = samples.len().min(MAX_FFT_WINDOW);
    if win_len < 4 || sample_rate == 0 {
        return 0.0;
    }
    let peak = samples[..win_len]
        .iter()
        .fold(0.0f64, |acc, s| acc.max(s.abs()));
    if peak <= 1e-6 {
        return 0.0;
    }

    let n_fft = win_len
        .next_power_of_two()
        .clamp(MIN_FFT_SIZE, MAX_FFT_WINDOW);
    let mut re = vec![0.0f64; n_fft];
    let mut im = vec![0.0f64; n_fft];
    let denom = (win_len - 1) as f64;
    for (i, &s) in samples[..win_len].iter().enumerate() {
        let w = 0.5 * (1.0 - libm::cos(2.0 * PI * (i as f64) / denom));
        re[i] = s * w;
    }
    fft_in_place(&mut re, &mut im);

    let bins = n_fft / 2;
    let mut best_k = 1usize;
    let mut best_mag = -1.0f64;
    for k in 1..bins {
        let mag = re[k] * re[k] + im[k] * im[k];
        if mag > best_mag {
            best_mag = mag;
            best_k = k;
        }
    }
    if best_mag <= 1e-24 {
        return 0.0;
    }

    let mut delta = 0.0;
    if best_k > 1 && best_k + 1 < bins {
        let m_l = re[best_k - 1] * re[best_k - 1] + im[best_k - 1] * im[best_k - 1];
        let m_c = best_mag;
        let m_r = re[best_k + 1] * re[best_k + 1] + im[best_k + 1] * im[best_k + 1];
        if m_l > 0.0 && m_c > 0.0 && m_r > 0.0 {
            let y_l = 0.5 * libm::log(m_l);
            let y_c = 0.5 * libm::log(m_c);
            let y_r = 0.5 * libm::log(m_r);
            let curve = y_l - 2.0 * y_c + y_r;
            if curve.abs() > 1e-12 {
                delta = (0.5 * (y_l - y_r) / curve).clamp(-0.5, 0.5);
            }
        }
    }
    ((best_k as f64) + delta) * f64::from(sample_rate) / (n_fft as f64)
}

/// Measures per-channel peak dBFS, RMS dBFS, and dominant frequency over `[start, start + duration)`.
pub fn measure_buffer(
    file: &str,
    buf: &SoundBuffer,
    start: f64,
    duration: Option<f64>,
) -> Result<MeasureReport> {
    if !start.is_finite() || start < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/start",
            "start must be finite and >= 0.0 seconds",
        ));
    }
    let start_frame = libm::round(start * f64::from(buf.sample_rate)) as usize;
    if buf.frames == 0 || start_frame >= buf.frames {
        return Err(Error::new(
            Code::InputInvalid,
            "/start",
            format!(
                "start {start} s is past end of file ({:.4} s)",
                (buf.frames as f64) / f64::from(buf.sample_rate)
            ),
        ));
    }
    let end_frame = match duration {
        Some(dur) => {
            if !dur.is_finite() || dur <= 0.0 {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/duration",
                    "duration must be finite and > 0.0 seconds",
                ));
            }
            let len = libm::round(dur * f64::from(buf.sample_rate)) as usize;
            start_frame.saturating_add(len.max(1)).min(buf.frames)
        }
        None => buf.frames,
    };
    let count = end_frame.saturating_sub(start_frame);
    if count == 0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/duration",
            "measurement window contains zero samples",
        ));
    }

    let mut channel_metrics = Vec::with_capacity(usize::from(buf.channels));
    let mut global_peak = 0.0f64;
    let mut global_sq_sum = 0.0f64;
    let mut global_count = 0usize;
    let mut best_ch_peak = -1.0f64;
    let mut dominant_hz = 0.0f64;

    let mut scratch = Vec::with_capacity(count.min(MAX_FFT_WINDOW));
    for ch in 0..usize::from(buf.channels) {
        let mut ch_peak = 0.0f64;
        let mut ch_sq = 0.0f64;
        scratch.clear();
        for frame in start_frame..end_frame {
            let s = buf.sample(frame, ch);
            let mag = s.abs();
            if mag > ch_peak {
                ch_peak = mag;
            }
            ch_sq += s * s;
            if scratch.len() < MAX_FFT_WINDOW {
                scratch.push(s);
            }
        }
        let ch_rms = libm::sqrt(ch_sq / (count as f64));
        let ch_hz = dominant_frequency_hz(&scratch, buf.sample_rate);
        if ch_peak > global_peak {
            global_peak = ch_peak;
        }
        global_sq_sum += ch_sq;
        global_count += count;
        if ch_peak > best_ch_peak {
            best_ch_peak = ch_peak;
            dominant_hz = ch_hz;
        }
        channel_metrics.push(ChannelMeasurement {
            channel: ch as u16,
            peak_dbfs: linear_to_dbfs(ch_peak),
            rms_dbfs: linear_to_dbfs(ch_rms),
            dominant_hz: ch_hz,
        });
    }

    let global_rms = if global_count > 0 {
        libm::sqrt(global_sq_sum / (global_count as f64))
    } else {
        0.0
    };

    Ok(MeasureReport {
        file: file.to_owned(),
        sample_rate: buf.sample_rate,
        channels: buf.channels,
        start_seconds: (start_frame as f64) / f64::from(buf.sample_rate),
        duration_seconds: (count as f64) / f64::from(buf.sample_rate),
        frames: count,
        peak_dbfs: linear_to_dbfs(global_peak),
        rms_dbfs: linear_to_dbfs(global_rms),
        dominant_hz,
        channel_metrics,
    })
}
