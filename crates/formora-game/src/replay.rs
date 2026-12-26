//! Input logs and replay files for deterministic headless play.
use formora_core::error::{Code, Error};
use formora_core::game::{
    CHECKPOINT_INTERVAL, INPUT_LOG_SCHEMA_VERSION, MAX_INPUT_EVENTS, MAX_INPUT_LOG_BYTES,
    MAX_REPLAY_BYTES, REPLAY_SCHEMA_VERSION,
};
use formora_core::json::value_from_slice;
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

/// One input event applied at an integer tick index (0-based).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputEvent {
    /// Zero-based tick index at which this input is applied.
    pub tick: u64,
    /// Action name (e.g. set_velocity, add_velocity, set_variable, add_variable, or custom).
    pub action: String,
    /// Optional target entity ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// Optional JSON payload for the action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Ordered input log file document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputLog {
    /// Input log schema version (1).
    pub schema_version: u32,
    /// Input events ordered by non-decreasing tick.
    pub events: Vec<InputEvent>,
}

/// One checkpoint recorded every 60 completed ticks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplayCheckpoint {
    /// Completed tick count (60, 120, 180, ...).
    pub tick: u64,
    /// Lowercase hex SHA-256 of the canonical runtime state at this tick.
    pub state_sha256: String,
}

/// Replay file written by `play.run --record` and checked by `play.replay`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Replay {
    /// Replay format schema version (1).
    pub schema_version: u32,
    /// Project revision that was active when this replay was recorded.
    pub project_revision: u64,
    /// Fixed tick rate in Hz (1..=240).
    pub tick_rate: u32,
    /// Total ticks executed (or completed before an end condition).
    pub ticks: u64,
    /// Explicit seed used during the run.
    pub seed: u64,
    /// Ordered input events applied during the run.
    pub inputs: Vec<InputEvent>,
    /// Canonical state hashes recorded every 60 completed ticks.
    pub checkpoints: Vec<ReplayCheckpoint>,
    /// Canonical state hash after the last completed tick.
    pub final_state_sha256: String,
}

/// Validates that input events are in non-decreasing tick order and within the event count limit.
pub fn validate_input_order(events: &[InputEvent], path: &str) -> Result<()> {
    if events.len() > MAX_INPUT_EVENTS {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!(
                "input log has {} events, limit is {MAX_INPUT_EVENTS}",
                events.len()
            ),
        ));
    }
    let mut prev: Option<u64> = None;
    for (idx, event) in events.iter().enumerate() {
        if let Some(last) = prev {
            if event.tick < last {
                return Err(Error::new(
                    Code::PlayInputUnordered,
                    path,
                    format!(
                        "input event {idx} has tick {} before previous tick {last}",
                        event.tick
                    ),
                )
                .hint("sort input events in non-decreasing tick order"));
            }
        }
        prev = Some(event.tick);
    }
    Ok(())
}

fn read_bounded(path: &Path, limit: u64, field: &str) -> Result<Vec<u8>> {
    let meta = fs::metadata(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            field,
            format!("cannot read {}: {e}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::InputInvalid,
            field,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > limit {
        return Err(Error::new(
            Code::LimitExceeded,
            field,
            format!(
                "{} is {} bytes, limit is {limit} bytes",
                path.display(),
                meta.len()
            ),
        ));
    }
    fs::read(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            field,
            format!("cannot read {}: {e}", path.display()),
        )
    })
}

/// Loads and validates an input log file.
pub fn load_input_log(path: &Path) -> Result<Vec<InputEvent>> {
    let bytes = read_bounded(path, MAX_INPUT_LOG_BYTES, "/input_log")?;
    let raw = value_from_slice(&bytes).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("invalid JSON: {e}"),
        )
    })?;
    let log: InputLog = serde_json::from_value(raw).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("invalid input log: {e}"),
        )
    })?;
    if log.schema_version != INPUT_LOG_SCHEMA_VERSION {
        return Err(Error::new(
            Code::InputInvalid,
            "/input_log",
            format!(
                "unsupported input log schema_version {}, expected {INPUT_LOG_SCHEMA_VERSION}",
                log.schema_version
            ),
        ));
    }
    validate_input_order(&log.events, "/input_log")?;
    Ok(log.events)
}

/// Loads and validates a replay file.
pub fn load_replay(path: &Path) -> Result<Replay> {
    let bytes = read_bounded(path, MAX_REPLAY_BYTES, "/replay")?;
    let raw = value_from_slice(&bytes)
        .map_err(|e| Error::new(Code::InputInvalid, "/replay", format!("invalid JSON: {e}")))?;
    let replay: Replay = serde_json::from_value(raw).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/replay",
            format!("invalid replay: {e}"),
        )
    })?;
    if replay.schema_version != REPLAY_SCHEMA_VERSION {
        return Err(Error::new(
            Code::InputInvalid,
            "/replay",
            format!(
                "unsupported replay schema_version {}, expected {REPLAY_SCHEMA_VERSION}",
                replay.schema_version
            ),
        ));
    }
    validate_input_order(&replay.inputs, "/replay")?;
    let expected_checkpoints = (replay.ticks / CHECKPOINT_INTERVAL) as usize;
    if replay.checkpoints.len() != expected_checkpoints {
        return Err(Error::new(
            Code::InputInvalid,
            "/replay",
            format!(
                "expected {expected_checkpoints} checkpoints for {} ticks, got {}",
                replay.ticks,
                replay.checkpoints.len()
            ),
        ));
    }
    for (idx, cp) in replay.checkpoints.iter().enumerate() {
        let expected_tick = (idx as u64 + 1) * CHECKPOINT_INTERVAL;
        if cp.tick != expected_tick {
            return Err(Error::new(
                Code::InputInvalid,
                "/replay",
                format!(
                    "checkpoint {idx} has tick {}, expected {expected_tick}",
                    cp.tick
                ),
            ));
        }
    }
    Ok(replay)
}

/// Atomically writes an input log JSON file to `path` with sorted keys and trailing newline.
pub fn write_input_log(path: &Path, log: &InputLog, overwrite: bool) -> Result<()> {
    if path.exists() && !overwrite {
        return Err(Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("input log file already exists: {}", path.display()),
        )
        .hint("pass overwrite: true or choose a new path"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/input_log",
                format!("cannot create directory {}: {e}", parent.display()),
            )
        })?;
    }
    let mut value = serde_json::to_value(log).expect("input log serializes to JSON");
    value.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&value).expect("JSON value serializes");
    bytes.push(b'\n');
    let name = path
        .file_name()
        .ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/input_log",
                "input log path needs a filename",
            )
        })?
        .to_string_lossy();
    let tmp = parent.join(format!(
        ".{name}.formora-{}-{}.tmp",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/input_log",
                format!("cannot create input log file {}: {e}", path.display()),
            )
        })?;
    let res = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("failed writing input log file {}: {e}", path.display()),
        ));
    }
    Ok(())
}

/// Atomically writes a replay file to `path` with sorted keys and trailing newline.
pub fn write_replay(path: &Path, replay: &Replay, overwrite: bool) -> Result<()> {
    if path.exists() && !overwrite {
        return Err(Error::new(
            Code::InputInvalid,
            "/record",
            format!("replay file already exists: {}", path.display()),
        )
        .hint("pass overwrite: true or choose a new path"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/record",
                format!("cannot create directory {}: {e}", parent.display()),
            )
        })?;
    }
    let mut value = serde_json::to_value(replay).expect("replay serializes to JSON");
    value.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&value).expect("JSON value serializes");
    bytes.push(b'\n');
    let name = path
        .file_name()
        .ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/record",
                "record path needs a filename",
            )
        })?
        .to_string_lossy();
    let tmp = parent.join(format!(
        ".{name}.formora-{}-{}.tmp",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/record",
                format!("cannot create replay file {}: {e}", path.display()),
            )
        })?;
    let res = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(Error::new(
            Code::InputInvalid,
            "/record",
            format!("failed writing replay file {}: {e}", path.display()),
        ));
    }
    Ok(())
}
