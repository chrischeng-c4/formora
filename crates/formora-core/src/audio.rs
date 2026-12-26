//! Authored audio assets, mixing buses, and event bindings stored in a [`Scene`].
//! Units: metres, seconds, decibels (`gain_db`).
use crate::scene::{Scene, SceneError, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MASTER_BUS: &str = "master";
pub const OUTPUT_SAMPLE_RATE: u32 = 48_000;
pub const OUTPUT_CHANNELS: u16 = 2;
pub const MAX_AUDIO_FILE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_AUDIO_SAMPLE_RATE: u32 = 384_000;
pub const MAX_AUDIO_SOUNDS: usize = 1_024;
pub const MAX_AUDIO_BUSES: usize = 256;
pub const MAX_AUDIO_EVENTS: usize = 1_024;
pub const DEFAULT_REF_DISTANCE: f64 = 1.0;
pub const DEFAULT_MAX_DISTANCE: f64 = 100.0;
pub const DEFAULT_MAX_VOICES: usize = 8;
pub const MAX_VOICES_LIMIT: usize = 256;
pub const MIN_BUS_GAIN_DB: f64 = -120.0;
pub const MAX_BUS_GAIN_DB: f64 = 24.0;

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

/// Distance attenuation curve for spatialized audio events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttenuationMode {
    #[default]
    Inverse,
    Linear,
    None,
}

/// Imported WAV sound asset metadata stored in `project.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SoundAsset {
    /// Content-addressed asset ID (`assets/<sha256>`) holding the raw WAV file.
    pub asset: String,
    /// Size of the stored WAV file in bytes.
    pub size_bytes: u64,
    /// Source sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count (1 = mono, 2 = stereo).
    pub channels: u16,
    /// Total sample frames in the source file.
    pub frames: u64,
    /// Duration in seconds (`frames / sample_rate`).
    pub duration_seconds: f64,
}

/// Mixing bus node in the audio bus hierarchy rooted at `"master"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioBus {
    /// Parent bus ID. Defaults to `"master"` for non-master buses; must be `None` for `"master"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Bus gain in decibels (`-120.0..=24.0`). Defaults to `0.0`.
    #[serde(default)]
    pub gain_db: f64,
}

/// Binding from a game event name to a sound asset and mixing parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioEventBinding {
    /// Sound asset ID in `audio.sounds`.
    pub sound: String,
    /// Target mixing bus ID. Defaults to `"master"`.
    #[serde(default = "default_master_bus")]
    pub bus: String,
    /// Distance attenuation mode (`inverse`, `linear`, or `none`).
    #[serde(default)]
    pub attenuation: AttenuationMode,
    /// Reference distance in metres for `inverse` / `linear` attenuation (default `1.0`).
    #[serde(default = "default_ref_distance")]
    pub ref_distance: f64,
    /// Maximum distance in metres for `linear` attenuation (default `100.0`).
    #[serde(default = "default_max_distance")]
    pub max_distance: f64,
    /// Per-event gain adjustment in decibels (default `0.0`).
    #[serde(default)]
    pub gain_db: f64,
    /// Maximum concurrent voices for this event (default `8`). Oldest voice is stolen.
    #[serde(default = "default_max_voices")]
    pub max_voices: usize,
}

/// The top-level `audio` section of `project.json`. Omitted when empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioData {
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub sounds: BTreeMap<String, SoundAsset>,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub buses: BTreeMap<String, AudioBus>,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub events: BTreeMap<String, AudioEventBinding>,
}

impl AudioData {
    pub fn is_empty(&self) -> bool {
        self.sounds.is_empty() && self.buses.is_empty() && self.events.is_empty()
    }
}

/// Checks whether assigning `parent` to bus `id` introduces a cycle or reparents `"master"`.
pub fn check_bus_cycle(
    buses: &BTreeMap<String, AudioBus>,
    id: &str,
    parent: Option<&str>,
) -> std::result::Result<(), String> {
    if id == MASTER_BUS && parent.is_some() {
        return Err(format!("root bus {MASTER_BUS:?} cannot have a parent"));
    }
    let Some(mut cur) = parent else {
        return Ok(());
    };
    let mut visited = BTreeSet::new();
    visited.insert(id.to_owned());
    loop {
        if !visited.insert(cur.to_owned()) {
            return Err(format!("bus cycle detected involving {id:?} and {cur:?}"));
        }
        if cur == MASTER_BUS {
            return Ok(());
        }
        match buses.get(cur).and_then(|b| b.parent.as_deref()) {
            Some(next) => cur = next,
            None => return Ok(()),
        }
    }
}

pub(crate) fn validate(scene: &Scene) -> std::result::Result<(), SceneError> {
    let audio = &scene.audio;
    if audio.sounds.len() > MAX_AUDIO_SOUNDS {
        return fail(format!(
            "too many audio sounds: {}, limit is {MAX_AUDIO_SOUNDS}",
            audio.sounds.len()
        ));
    }
    for (id, sound) in &audio.sounds {
        if !valid_id(id)
            || sound.asset.parse::<crate::project::AssetId>().is_err()
            || sound.size_bytes > MAX_AUDIO_FILE_BYTES
            || !(1..=MAX_AUDIO_SAMPLE_RATE).contains(&sound.sample_rate)
            || !matches!(sound.channels, 1 | 2)
            || !sound.duration_seconds.is_finite()
            || sound.duration_seconds < 0.0
        {
            return fail(format!("invalid audio sound asset: {id}"));
        }
    }
    if audio.buses.len() > MAX_AUDIO_BUSES {
        return fail(format!(
            "too many audio buses: {}, limit is {MAX_AUDIO_BUSES}",
            audio.buses.len()
        ));
    }
    for (id, bus) in &audio.buses {
        if !valid_id(id) {
            return fail(format!("invalid audio bus ID: {id}"));
        }
        if !bus.gain_db.is_finite()
            || !(MIN_BUS_GAIN_DB..=MAX_BUS_GAIN_DB).contains(&bus.gain_db)
        {
            return fail(format!("invalid audio bus gain_db for {id}"));
        }
        if let Some(parent) = &bus.parent {
            if !valid_id(parent) {
                return fail(format!("invalid audio bus parent ID: {parent}"));
            }
        }
        if let Err(msg) = check_bus_cycle(&audio.buses, id, bus.parent.as_deref()) {
            return fail(msg);
        }
    }
    if audio.events.len() > MAX_AUDIO_EVENTS {
        return fail(format!(
            "too many audio event bindings: {}, limit is {MAX_AUDIO_EVENTS}",
            audio.events.len()
        ));
    }
    for (event_name, binding) in &audio.events {
        if event_name.trim().is_empty() {
            return fail("audio event name must not be empty");
        }
        if !audio.sounds.contains_key(&binding.sound) {
            return fail(format!(
                "audio event {event_name:?} references unknown sound {:?}",
                binding.sound
            ));
        }
        if !valid_id(&binding.bus) {
            return fail(format!(
                "audio event {event_name:?} has invalid bus ID {:?}",
                binding.bus
            ));
        }
        if !binding.ref_distance.is_finite()
            || binding.ref_distance <= 0.0
            || !binding.max_distance.is_finite()
            || binding.max_distance <= 0.0
            || !binding.gain_db.is_finite()
            || !(MIN_BUS_GAIN_DB..=MAX_BUS_GAIN_DB).contains(&binding.gain_db)
            || binding.max_voices == 0
            || binding.max_voices > MAX_VOICES_LIMIT
        {
            return fail(format!("invalid audio event binding: {event_name}"));
        }
    }
    Ok(())
}
