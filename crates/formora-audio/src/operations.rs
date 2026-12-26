//! Registered `audio.*` operations: `audio.import`, `audio.set_bus`, `audio.set_event`, `audio.measure`.
use crate::dsp::MeasureReport;
use formora_core::audio::AttenuationMode;
use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Registers `audio.import`, `audio.set_bus`, `audio.set_event`, and `audio.measure`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for operation in [
        Operation::edit(
            "audio.import",
            "Validate and import a WAV sound file into content-addressed project assets",
            audio_import,
        )
        .example(json!({"id": "beep", "file": "audio/beep.wav"})),
        Operation::edit(
            "audio.set_bus",
            "Configure an audio mixing bus parent and gain in dB",
            audio_set_bus,
        )
        .example(json!({"id": "sfx", "parent": "master", "gain_db": -6.0})),
        Operation::edit(
            "audio.set_event",
            "Bind a game event name to a sound asset, bus, attenuation, and voice limit",
            audio_set_event,
        )
        .example_after(
            [("audio.import", json!({"id": "beep", "file": "audio/beep.wav"}))],
            json!({
                "on": "door.opened",
                "sound": "beep",
                "bus": "sfx",
                "attenuation": "inverse",
                "max_voices": 8
            }),
        ),
        Operation::query(
            "audio.measure",
            "Measure per-channel peak dBFS, RMS dBFS, and dominant Hz over a WAV window",
            audio_measure,
        )
        .without_project()
        .example(json!({"file": "audio/beep.wav", "start": 0.0, "duration": 0.05})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioImportInput {
    id: String,
    file: String,
}

#[derive(Serialize, JsonSchema)]
struct AudioImportOutput {
    id: String,
    asset: String,
    size_bytes: u64,
    sample_rate: u32,
    channels: u16,
    frames: u64,
    duration_seconds: f64,
}

fn audio_import(_cx: &mut EditContext, _input: AudioImportInput) -> Result<AudioImportOutput> {
    Err(Error::new(
        Code::InputUnsupported,
        "",
        "audio.import not yet implemented",
    ))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioSetBusInput {
    id: String,
    parent: Option<String>,
    #[serde(default)]
    gain_db: f64,
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct AudioSetBusOutput {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    gain_db: f64,
    removed: bool,
}

fn audio_set_bus(_cx: &mut EditContext, _input: AudioSetBusInput) -> Result<AudioSetBusOutput> {
    Err(Error::new(
        Code::InputUnsupported,
        "",
        "audio.set_bus not yet implemented",
    ))
}

fn default_master_bus() -> String {
    formora_core::audio::MASTER_BUS.to_owned()
}
fn default_ref_distance() -> f64 {
    formora_core::audio::DEFAULT_REF_DISTANCE
}
fn default_max_distance() -> f64 {
    formora_core::audio::DEFAULT_MAX_DISTANCE
}
fn default_max_voices() -> usize {
    formora_core::audio::DEFAULT_MAX_VOICES
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioSetEventInput {
    on: String,
    sound: Option<String>,
    #[serde(default = "default_master_bus")]
    bus: String,
    #[serde(default)]
    attenuation: AttenuationMode,
    #[serde(default = "default_ref_distance")]
    ref_distance: f64,
    #[serde(default = "default_max_distance")]
    max_distance: f64,
    #[serde(default)]
    gain_db: f64,
    #[serde(default = "default_max_voices")]
    max_voices: usize,
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct AudioSetEventOutput {
    on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sound: Option<String>,
    bus: String,
    attenuation: AttenuationMode,
    ref_distance: f64,
    max_distance: f64,
    gain_db: f64,
    max_voices: usize,
    removed: bool,
}

fn audio_set_event(
    _cx: &mut EditContext,
    _input: AudioSetEventInput,
) -> Result<AudioSetEventOutput> {
    Err(Error::new(
        Code::InputUnsupported,
        "",
        "audio.set_event not yet implemented",
    ))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioMeasureInput {
    file: String,
    #[serde(default)]
    start: f64,
    duration: Option<f64>,
}

fn audio_measure(_cx: &mut QueryContext, _input: AudioMeasureInput) -> Result<MeasureReport> {
    Err(Error::new(
        Code::InputUnsupported,
        "",
        "audio.measure not yet implemented",
    ))
}
