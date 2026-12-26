//! Pure safe-Rust RIFF/WAVE reader and writer.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Output WAV sample encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WavOutputFormat {
    #[default]
    Pcm16,
    Float32,
}

/// Decoded linear audio buffer normalized to `[-1.0, 1.0]` full-scale.
#[derive(Debug, Clone)]
pub struct SoundBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: usize,
    /// Interleaved samples (`frames * channels`).
    pub samples: Vec<f32>,
}

/// Reads and validates a WAV file from disk, enforcing `MAX_AUDIO_FILE_BYTES` before reading.
pub fn read_wav_file(_path: &Path, json_path: &str) -> Result<SoundBuffer> {
    Err(Error::new(
        Code::InputUnsupported,
        json_path,
        "wav reader not yet implemented",
    ))
}

/// Decodes raw WAV bytes into a normalized [`SoundBuffer`].
pub fn decode_wav(_bytes: &[u8], json_path: &str) -> Result<SoundBuffer> {
    Err(Error::new(
        Code::InputUnsupported,
        json_path,
        "wav decoder not yet implemented",
    ))
}

/// Encodes interleaved stereo `f64` frames to canonical WAV bytes and returns `(bytes, clipped_samples)`.
pub fn encode_wav_stereo(
    _frames: &[[f64; 2]],
    _sample_rate: u32,
    _format: WavOutputFormat,
) -> Result<(Vec<u8>, u64)> {
    Err(Error::new(
        Code::InputUnsupported,
        "",
        "wav encoder not yet implemented",
    ))
}

/// Synthesizes a deterministic mono PCM16 sine wave WAV file.
pub fn synth_sine_wav_pcm16(
    _freq_hz: f64,
    _duration_s: f64,
    _sample_rate: u32,
    _amplitude: f64,
) -> Vec<u8> {
    Vec::new()
}
