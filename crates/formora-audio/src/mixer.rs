//! Bus hierarchy mixing, spatial attenuation, equal-power stereo panning, and voice stealing.
use crate::wav::{SoundBuffer, WavOutputFormat};
use formora_core::audio::AudioData;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use std::collections::BTreeMap;

/// Snapshot of a listener pose at one tick.
#[derive(Debug, Clone, Copy)]
pub struct ListenerPose {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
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

/// Mixes triggered events into a canonical 48 kHz stereo WAV buffer.
#[expect(clippy::too_many_arguments, reason = "explicit offline render inputs")]
pub fn mix_events(
    _audio: &AudioData,
    _sounds: &BTreeMap<String, SoundBuffer>,
    _events: &[TriggeredSound],
    _listener_by_tick: &[ListenerPose],
    _total_ticks: u64,
    _tick_rate: u32,
    _format: WavOutputFormat,
) -> Result<MixOutput> {
    Err(Error::new(
        Code::InputUnsupported,
        "",
        "audio mixer not yet implemented",
    ))
}
