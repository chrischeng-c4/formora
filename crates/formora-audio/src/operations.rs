//! Registered `audio.*` operations: `audio.import`, `audio.set_bus`, `audio.set_event`, `audio.measure`.
use crate::dsp::{MeasureReport, measure_buffer};
use crate::wav::{read_wav_file, read_wav_file_with_bytes};
use formora_core::audio::{
    AttenuationMode, AudioBus, AudioEventBinding, DEFAULT_MAX_DISTANCE, DEFAULT_MAX_VOICES,
    DEFAULT_REF_DISTANCE, MASTER_BUS, MAX_AUDIO_BUSES, MAX_AUDIO_EVENTS, MAX_AUDIO_SOUNDS,
    MAX_BUS_GAIN_DB, MAX_VOICES_LIMIT, MIN_BUS_GAIN_DB, SoundAsset, check_bus_cycle,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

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
            [(
                "audio.import",
                json!({"id": "beep", "file": "audio/beep.wav"}),
            )],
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

// ---- audio.import ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioImportInput {
    /// Sound asset ID.
    id: String,
    /// Path to a local WAV file (PCM16, PCM24, or IEEE float32; mono or stereo; <= 256 MiB).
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

fn audio_import(cx: &mut EditContext, input: AudioImportInput) -> Result<AudioImportOutput> {
    check_new_id("/id", &input.id)?;
    if !cx.scene().audio.sounds.contains_key(&input.id)
        && cx.scene().audio.sounds.len() >= MAX_AUDIO_SOUNDS
    {
        return Err(Error::new(
            Code::LimitExceeded,
            "/id",
            format!("at most {MAX_AUDIO_SOUNDS} sound assets allowed"),
        ));
    }
    let (buf, bytes) = read_wav_file_with_bytes(Path::new(&input.file), "/file")?;
    let size_bytes = bytes.len() as u64;
    let asset_id = cx.add_asset(bytes)?;
    let asset = asset_id.to_string();
    let frames = buf.frames as u64;
    let duration_seconds = (buf.frames as f64) / f64::from(buf.sample_rate);
    let meta = SoundAsset {
        asset: asset.clone(),
        size_bytes,
        sample_rate: buf.sample_rate,
        channels: buf.channels,
        frames,
        duration_seconds,
    };
    cx.scene_mut().audio.sounds.insert(input.id.clone(), meta);
    Ok(AudioImportOutput {
        id: input.id,
        asset,
        size_bytes,
        sample_rate: buf.sample_rate,
        channels: buf.channels,
        frames,
        duration_seconds,
    })
}

// ---- audio.set_bus ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioSetBusInput {
    /// Bus ID (e.g. `"sfx"` or `"master"`).
    id: String,
    /// Optional parent bus ID (defaults to `"master"` for non-master buses).
    parent: Option<String>,
    /// Gain adjustment in decibels (`-120.0..=24.0`). Defaults to `0.0`.
    #[serde(default)]
    gain_db: f64,
    /// Remove the bus definition when true.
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

fn audio_set_bus(cx: &mut EditContext, input: AudioSetBusInput) -> Result<AudioSetBusOutput> {
    check_new_id("/id", &input.id)?;
    if input.remove {
        cx.scene_mut().audio.buses.remove(&input.id);
        return Ok(AudioSetBusOutput {
            id: input.id,
            parent: None,
            gain_db: 0.0,
            removed: true,
        });
    }
    if !input.gain_db.is_finite() || !(MIN_BUS_GAIN_DB..=MAX_BUS_GAIN_DB).contains(&input.gain_db) {
        return Err(Error::new(
            Code::InputInvalid,
            "/gain_db",
            format!("gain_db must be finite and within {MIN_BUS_GAIN_DB}..={MAX_BUS_GAIN_DB}"),
        ));
    }
    if !cx.scene().audio.buses.contains_key(&input.id)
        && cx.scene().audio.buses.len() >= MAX_AUDIO_BUSES
    {
        return Err(Error::new(
            Code::LimitExceeded,
            "/id",
            format!("at most {MAX_AUDIO_BUSES} audio buses allowed"),
        ));
    }
    let parent = if input.id == MASTER_BUS {
        input.parent
    } else {
        input.parent.or_else(|| Some(MASTER_BUS.to_owned()))
    };
    if let Some(p) = &parent {
        check_new_id("/parent", p)?;
    }
    if let Err(msg) = check_bus_cycle(&cx.scene().audio.buses, &input.id, parent.as_deref()) {
        return Err(Error::new(Code::AudioBusCycle, "/parent", msg)
            .hint("break the parent cycle or route the bus to master"));
    }
    let bus = AudioBus {
        parent: parent.clone(),
        gain_db: if input.gain_db == 0.0 {
            0.0
        } else {
            input.gain_db
        },
    };
    let gain_db = bus.gain_db;
    cx.scene_mut().audio.buses.insert(input.id.clone(), bus);
    Ok(AudioSetBusOutput {
        id: input.id,
        parent,
        gain_db,
        removed: false,
    })
}

// ---- audio.set_event ----

fn default_master_bus() -> String {
    MASTER_BUS.to_owned()
}
fn default_ref_distance() -> f64 {
    DEFAULT_REF_DISTANCE
}
fn default_max_distance() -> f64 {
    DEFAULT_MAX_DISTANCE
}
fn default_max_voices() -> usize {
    DEFAULT_MAX_VOICES
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioSetEventInput {
    /// Game event name to bind (e.g. `"door.opened"`).
    on: String,
    /// Imported sound asset ID (required unless `remove: true`).
    sound: Option<String>,
    /// Target mixing bus ID. Defaults to `"master"`.
    #[serde(default = "default_master_bus")]
    bus: String,
    /// Distance attenuation mode: `inverse` (default), `linear`, or `none`.
    #[serde(default)]
    attenuation: AttenuationMode,
    /// Reference distance in metres (`> 0`). Defaults to `1.0`.
    #[serde(default = "default_ref_distance")]
    ref_distance: f64,
    /// Maximum distance in metres for linear attenuation (`> 0`). Defaults to `100.0`.
    #[serde(default = "default_max_distance")]
    max_distance: f64,
    /// Per-event gain adjustment in dB (`-120.0..=24.0`). Defaults to `0.0`.
    #[serde(default)]
    gain_db: f64,
    /// Maximum concurrent voices for this event (`1..=256`). Defaults to `8`.
    #[serde(default = "default_max_voices")]
    max_voices: usize,
    /// Remove the event binding when true.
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

fn audio_set_event(cx: &mut EditContext, input: AudioSetEventInput) -> Result<AudioSetEventOutput> {
    if input.on.trim().is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/on",
            "event name must not be empty",
        ));
    }
    if input.remove {
        cx.scene_mut().audio.events.remove(&input.on);
        return Ok(AudioSetEventOutput {
            on: input.on,
            sound: None,
            bus: input.bus,
            attenuation: input.attenuation,
            ref_distance: input.ref_distance,
            max_distance: input.max_distance,
            gain_db: input.gain_db,
            max_voices: input.max_voices,
            removed: true,
        });
    }
    let Some(sound) = input.sound else {
        return Err(Error::new(
            Code::InputInvalid,
            "/sound",
            "sound ID is required when binding an audio event",
        ));
    };
    if !cx.scene().audio.sounds.contains_key(&sound) {
        return Err(Error::new(
            Code::AudioUnknownSound,
            "/sound",
            format!("unknown audio sound {}", quoted(&sound)),
        )
        .hint("import the sound first with audio.import"));
    }
    check_new_id("/bus", &input.bus)?;
    if !input.ref_distance.is_finite() || input.ref_distance <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/ref_distance",
            "ref_distance must be finite and > 0.0 metres",
        ));
    }
    if !input.max_distance.is_finite() || input.max_distance <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/max_distance",
            "max_distance must be finite and > 0.0 metres",
        ));
    }
    if !input.gain_db.is_finite() || !(MIN_BUS_GAIN_DB..=MAX_BUS_GAIN_DB).contains(&input.gain_db) {
        return Err(Error::new(
            Code::InputInvalid,
            "/gain_db",
            format!("gain_db must be finite and within {MIN_BUS_GAIN_DB}..={MAX_BUS_GAIN_DB}"),
        ));
    }
    if input.max_voices == 0 || input.max_voices > MAX_VOICES_LIMIT {
        return Err(Error::new(
            Code::InputInvalid,
            "/max_voices",
            format!("max_voices must be in 1..={MAX_VOICES_LIMIT}"),
        ));
    }
    if !cx.scene().audio.events.contains_key(&input.on)
        && cx.scene().audio.events.len() >= MAX_AUDIO_EVENTS
    {
        return Err(Error::new(
            Code::LimitExceeded,
            "/on",
            format!("at most {MAX_AUDIO_EVENTS} audio event bindings allowed"),
        ));
    }
    let gain_db = if input.gain_db == 0.0 {
        0.0
    } else {
        input.gain_db
    };
    let binding = AudioEventBinding {
        sound: sound.clone(),
        bus: input.bus.clone(),
        attenuation: input.attenuation,
        ref_distance: input.ref_distance,
        max_distance: input.max_distance,
        gain_db,
        max_voices: input.max_voices,
    };
    cx.scene_mut()
        .audio
        .events
        .insert(input.on.clone(), binding);
    Ok(AudioSetEventOutput {
        on: input.on,
        sound: Some(sound),
        bus: input.bus,
        attenuation: input.attenuation,
        ref_distance: input.ref_distance,
        max_distance: input.max_distance,
        gain_db,
        max_voices: input.max_voices,
        removed: false,
    })
}

// ---- audio.measure ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioMeasureInput {
    /// Path to the WAV file to measure.
    file: String,
    /// Window start offset in seconds (default `0.0`).
    #[serde(default)]
    start: f64,
    /// Window duration in seconds (defaults to remainder of file).
    duration: Option<f64>,
}

fn audio_measure(_cx: &mut QueryContext, input: AudioMeasureInput) -> Result<MeasureReport> {
    let buf = read_wav_file(Path::new(&input.file), "/file")?;
    measure_buffer(&input.file, &buf, input.start, input.duration)
}
