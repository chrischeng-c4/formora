//! Audio DSP helpers: dBFS conversion, resampling, FFT, and measurement.
use crate::wav::SoundBuffer;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Floor used when representing silence in dBFS so JSON values stay finite.
pub const SILENCE_DBFS: f64 = -120.0;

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

/// Measures per-channel peak dBFS, RMS dBFS, and dominant frequency over `[start, start + duration)`.
pub fn measure_buffer(
    _file: &str,
    _buf: &SoundBuffer,
    _start: f64,
    _duration: Option<f64>,
) -> Result<MeasureReport> {
    Err(Error::new(
        Code::InputUnsupported,
        "",
        "audio measurement not yet implemented",
    ))
}
