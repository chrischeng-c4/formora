//! Versioned, checksummed `.fsave` snapshots, atomic writes, inspection, and migration (#181).
//! See `docs/game-save.md`.
use crate::ai::AiSystemSaveState;
use crate::events::{EventFsmScriptSystem, EventSystemSaveState};
use crate::nav_ai_ops::load_navmesh_asset;
use crate::operations::load_script_assets;
use crate::replay::load_input_log;
use crate::runtime::{Runtime, RuntimeSaveState};
use crate::spatial::validate_input_events;
use formora_core::error::{Code, Error};
use formora_core::game::{DEFAULT_TICK_RATE, GameValue, MAX_SAVE_BYTES, SAVE_SCHEMA_VERSION};
use formora_core::operation::{
    ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Magic bytes at offset `0..8` of every `.fsave` file.
pub const SAVE_MAGIC: &[u8; 8] = b"FRMSAVE\0";
/// Envelope framing version at offset `8..12` (u32 little-endian).
pub const ENVELOPE_VERSION: u32 = 1;
/// Fixed header size: 8 (magic) + 4 (envelope_version) + 8 (payload_len) + 32 (sha256).
pub const HEADER_LEN: usize = 52;

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

/// Complete versioned game save payload stored inside a `.fsave` envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameSave {
    pub save_schema_version: u32,
    pub project_id: String,
    pub revision: u64,
    pub tick: u64,
    pub tick_rate: u32,
    pub seed: u64,
    pub runtime: RuntimeSaveState,
    pub events: EventSystemSaveState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai: Option<AiSystemSaveState>,
}

/// Verified save file together with envelope metadata.
#[derive(Debug, Clone)]
pub struct LoadedSave {
    pub save: GameSave,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Summary returned by `save.write`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SaveWriteOutput {
    pub output: String,
    pub save_schema_version: u32,
    pub project_id: String,
    pub revision: u64,
    pub tick: u64,
    pub tick_rate: u32,
    pub seed: u64,
    pub size_bytes: u64,
    pub sha256: String,
    pub state_sha256: String,
    pub variables: BTreeMap<String, GameValue>,
}

/// Summary returned by `save.inspect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SaveInspectOutput {
    pub save_schema_version: u32,
    pub project_id: String,
    pub revision: u64,
    pub tick: u64,
    pub tick_rate: u32,
    pub seed: u64,
    pub size_bytes: u64,
    pub sha256: String,
    pub variables: BTreeMap<String, GameValue>,
    pub has_ai: bool,
    pub entity_count: usize,
}

fn default_tick_rate() -> u32 {
    DEFAULT_TICK_RATE
}

/// Registers `save.write` and `save.inspect`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || ("scene.create", json!({"id": "crate", "kind": "cube"}));
    for operation in [
        Operation::external(
            "save.write",
            "Run to a specified tick and atomically write a versioned, checksummed .fsave snapshot",
            save_write,
        )
        .example_after(
            [cube()],
            json!({"at_tick": 10, "seed": 7, "output": "slot1.fsave"}),
        ),
        Operation::query(
            "save.inspect",
            "Verify a .fsave file's framing and checksum, then return version, tick, size, and variables summary",
            save_inspect,
        )
        .without_project()
        .example(json!({"file": "saves/v1_minimal.fsave"})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

/// Computes a deterministic project identity hash from the canonical scene document
/// with `revision` normalized to `0` (so `project_id` and `revision` are checked separately).
pub fn compute_project_id(scene: &Scene) -> String {
    let mut val = serde_json::to_value(scene).unwrap_or(Value::Null);
    if let Some(obj) = val.as_object_mut() {
        obj.insert("revision".into(), json!(0));
    }
    val.sort_all_objects();
    let bytes = serde_json::to_vec(&val).unwrap_or_default();
    hex_digest(&Sha256::digest(&bytes).into())
}

fn hex_digest(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Frames a canonical JSON save payload with the 52-byte `.fsave` header and SHA-256 digest.
pub fn encode_save(save: &GameSave) -> Result<(Vec<u8>, String)> {
    let mut value = serde_json::to_value(save).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "",
            format!("cannot serialize save: {e}"),
        )
    })?;
    value.sort_all_objects();
    let payload = serde_json::to_vec(&value).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "",
            format!("cannot encode save JSON: {e}"),
        )
    })?;
    let total_u64 = (HEADER_LEN as u64)
        .checked_add(payload.len() as u64)
        .ok_or_else(|| Error::new(Code::SaveTooLarge, "/output", "save file size overflow"))?;
    if total_u64 > MAX_SAVE_BYTES {
        return Err(Error::new(
            Code::SaveTooLarge,
            "/output",
            format!("save file ({total_u64} bytes) exceeds 64 MiB limit ({MAX_SAVE_BYTES} bytes)"),
        ));
    }
    let mut out = Vec::with_capacity(total_u64 as usize);
    out.extend_from_slice(SAVE_MAGIC);
    out.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    let mut hasher = Sha256::new();
    hasher.update(&out[0..20]);
    hasher.update(&payload);
    let digest: [u8; 32] = hasher.finalize().into();
    out.extend_from_slice(&digest);
    out.extend_from_slice(&payload);
    Ok((out, hex_digest(&digest)))
}

/// Upgrades older save schema payloads (`< SAVE_SCHEMA_VERSION`) to the current schema.
pub fn migrate_save(mut raw: Value, from_version: u32) -> Result<Value> {
    if from_version == SAVE_SCHEMA_VERSION {
        return Ok(raw);
    }
    if from_version == 0 {
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("save_schema_version".into(), json!(SAVE_SCHEMA_VERSION));
            if !obj.contains_key("tick_rate") {
                obj.insert("tick_rate".into(), json!(DEFAULT_TICK_RATE));
            }
            if !obj.contains_key("events") {
                obj.insert(
                    "events".into(),
                    serde_json::to_value(EventSystemSaveState::default()).unwrap_or(json!({})),
                );
            }
            return Ok(raw);
        }
    }
    Err(Error::new(
        Code::SaveVersionUnsupported,
        "/file",
        format!(
            "save schema version {from_version} is not supported (current is {SAVE_SCHEMA_VERSION})"
        ),
    ))
}

/// Validates framing, size limit, SHA-256 checksum, and schema version before deserializing.
pub fn load_save_file(path: &Path, field: &str) -> Result<LoadedSave> {
    let meta = fs::metadata(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            field,
            format!("cannot read save file {}: {e}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::InputInvalid,
            field,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let size_bytes = meta.len();
    // Enforce size cap BEFORE reading or allocating any buffer.
    if size_bytes > MAX_SAVE_BYTES {
        return Err(Error::new(
            Code::SaveTooLarge,
            field,
            format!(
                "save file {} is {size_bytes} bytes, exceeding 64 MiB limit ({MAX_SAVE_BYTES} bytes)",
                path.display()
            ),
        ));
    }
    let bytes = fs::read(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            field,
            format!("cannot read save file {}: {e}", path.display()),
        )
    })?;
    decode_save_bytes(&bytes, size_bytes, field)
}

/// Decodes and verifies framed `.fsave` bytes without allocating from untrusted header lengths.
pub fn decode_save_bytes(bytes: &[u8], size_bytes: u64, field: &str) -> Result<LoadedSave> {
    if bytes.len() as u64 > MAX_SAVE_BYTES {
        return Err(Error::new(
            Code::SaveTooLarge,
            field,
            format!("save file exceeds 64 MiB limit ({MAX_SAVE_BYTES} bytes)"),
        ));
    }
    if bytes.len() < HEADER_LEN {
        return Err(Error::new(
            Code::SaveTruncated,
            field,
            format!(
                "save file is truncated ({} bytes; expected at least {HEADER_LEN}-byte header)",
                bytes.len()
            ),
        ));
    }
    let mut len_bytes = [0u8; 8];
    len_bytes.copy_from_slice(&bytes[12..20]);
    let payload_len = u64::from_le_bytes(len_bytes);
    let expected_total = (HEADER_LEN as u64).checked_add(payload_len);
    if expected_total != Some(bytes.len() as u64) {
        return Err(Error::new(
            Code::SaveTruncated,
            field,
            format!(
                "save file length {} does not match framed header length ({HEADER_LEN} + {payload_len})",
                bytes.len()
            ),
        ));
    }

    // Verify SHA-256 BEFORE inspecting magic or save_schema_version.
    let mut hasher = Sha256::new();
    hasher.update(&bytes[0..20]);
    hasher.update(&bytes[HEADER_LEN..]);
    let computed: [u8; 32] = hasher.finalize().into();
    if computed.as_slice() != &bytes[20..52] {
        return Err(Error::new(
            Code::SaveChecksumMismatch,
            field,
            "save file SHA-256 checksum does not match its contents",
        )
        .hint("restore an uncorrupted save file or write a new one"));
    }
    if &bytes[0..8] != SAVE_MAGIC {
        return Err(Error::new(
            Code::SaveChecksumMismatch,
            field,
            "save file header magic is invalid",
        ));
    }
    let mut ver_bytes = [0u8; 4];
    ver_bytes.copy_from_slice(&bytes[8..12]);
    let env_ver = u32::from_le_bytes(ver_bytes);
    if env_ver != ENVELOPE_VERSION {
        return Err(Error::new(
            Code::SaveVersionUnsupported,
            field,
            format!("unsupported save envelope version {env_ver}; expected {ENVELOPE_VERSION}"),
        ));
    }

    let raw: Value = serde_json::from_slice(&bytes[HEADER_LEN..]).map_err(|e| {
        Error::new(
            Code::SaveChecksumMismatch,
            field,
            format!("save payload is not valid JSON: {e}"),
        )
    })?;
    let schema_ver = raw
        .get("save_schema_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| {
            Error::new(
                Code::SaveChecksumMismatch,
                field,
                "save payload is missing integer field save_schema_version",
            )
        })?;
    if schema_ver > SAVE_SCHEMA_VERSION {
        return Err(Error::new(
            Code::SaveVersionUnsupported,
            field,
            format!(
                "save schema version {schema_ver} is newer than supported version {SAVE_SCHEMA_VERSION}"
            ),
        )
        .hint("upgrade Formora to read saves created by a newer version"));
    }
    let migrated = if schema_ver < SAVE_SCHEMA_VERSION {
        migrate_save(raw, schema_ver)?
    } else {
        raw
    };
    let save: GameSave = serde_json::from_value(migrated).map_err(|e| {
        Error::new(
            Code::SaveChecksumMismatch,
            field,
            format!("save payload does not match schema v{SAVE_SCHEMA_VERSION}: {e}"),
        )
    })?;
    Ok(LoadedSave {
        save,
        size_bytes,
        sha256: hex_digest(&computed),
    })
}

/// Atomically writes bytes to `path` via sibling temp file, `sync_all`, and `rename`.
pub fn write_save_atomic(path: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
    if path.exists() && !overwrite {
        return Err(Error::new(
            Code::SaveExists,
            "/output",
            format!("save file already exists: {}", path.display()),
        )
        .hint("pass overwrite: true or choose a new output path"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/output",
                format!("cannot create directory {}: {e}", parent.display()),
            )
        })?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/output",
                "output path needs a filename",
            )
        })?
        .to_string_lossy();
    let tmp = parent.join(format!(
        ".{name}.formora-save-{}-{}.tmp",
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
                "/output",
                format!("cannot create temporary save file {}: {e}", tmp.display()),
            )
        })?;
    let res = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            format!("failed writing save file {}: {e}", path.display()),
        ));
    }
    Ok(())
}

/// Validates that `save` belongs to `scene` (both `project_id` and `revision` must match).
pub fn verify_save_matches_scene(save: &GameSave, scene: &Scene, field: &str) -> Result<()> {
    let expected_id = compute_project_id(scene);
    if save.project_id != expected_id || save.revision != scene.revision {
        let saved_prefix: String = save.project_id.chars().take(12).collect();
        let expected_prefix: String = expected_id.chars().take(12).collect();
        return Err(Error::new(
            Code::SaveProjectMismatch,
            field,
            format!(
                "save belongs to project {saved_prefix} (revision {}), but current project is {expected_prefix} (revision {})",
                save.revision,
                scene.revision
            ),
        )
        .hint("load this save against the exact project revision that created it"));
    }
    Ok(())
}

/// Captures a complete [`GameSave`] snapshot from live runtime and subsystem state.
pub fn snapshot_game(scene: &Scene, runtime: &Runtime, sys: &EventFsmScriptSystem) -> GameSave {
    GameSave {
        save_schema_version: SAVE_SCHEMA_VERSION,
        project_id: compute_project_id(scene),
        revision: scene.revision,
        tick: runtime.completed_ticks(),
        tick_rate: runtime.tick_rate(),
        seed: runtime.seed(),
        runtime: runtime.save_state(),
        events: sys.save_state(),
        ai: runtime.ai().and_then(|ai| ai.save_state()),
    }
}

/// Restores live runtime and subsystem state from a [`GameSave`] snapshot.
pub fn restore_game(
    save: &GameSave,
    runtime: &mut Runtime,
    sys: &mut EventFsmScriptSystem,
) -> Result<()> {
    sys.restore_state(&save.events)?;
    runtime.restore_state(save.tick, &save.runtime)?;
    if let (Some(ai_state), Some(ai)) = (&save.ai, runtime.ai_mut()) {
        ai.restore_state(ai_state);
    }
    Ok(())
}

// ---- save.write ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveWriteInput {
    /// Completed tick index to run to before saving (0..=1,000,000).
    at_tick: u64,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to a JSON input log file.
    input_log: Option<String>,
    /// Output `.fsave` path (must be outside the project folder).
    output: String,
    /// Allow overwriting an existing save file. Defaults to false.
    #[serde(default)]
    overwrite: bool,
}

fn save_write(cx: &mut ExternalContext, input: SaveWriteInput) -> Result<SaveWriteOutput> {
    let out_path = Path::new(&input.output);
    if cx.is_in_project(out_path) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "save output path must be outside the project folder",
        )
        .hint("choose a path outside --project"));
    }
    if out_path.exists() && !input.overwrite {
        return Err(Error::new(
            Code::SaveExists,
            "/output",
            format!("save file already exists: {}", out_path.display()),
        )
        .hint("pass overwrite: true or choose a new output path"));
    }
    let scene = cx.scene()?;
    let mut runtime = Runtime::from_scene(scene, input.tick_rate, input.seed, input.at_tick)?;
    let navmesh = load_navmesh_asset(scene, |id| cx.asset(id))?;
    runtime.attach_ai(scene, navmesh);
    let events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    validate_input_events(runtime.input_map(), &events, "/input_log")?;
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    let use_sys = sys.has_active_components()
        || runtime.has_spatial()
        || runtime.has_ai()
        || events.iter().any(|e| e.action == "emit_event");
    if use_sys {
        let _ = sys.run_ticks(&mut runtime, input.at_tick, &events)?;
    } else {
        let _ = runtime.run(input.at_tick, &events)?;
    }
    let save = snapshot_game(scene, &runtime, &sys);
    let (bytes, sha256) = encode_save(&save)?;
    write_save_atomic(out_path, &bytes, input.overwrite)?;
    Ok(SaveWriteOutput {
        output: input.output,
        save_schema_version: save.save_schema_version,
        project_id: save.project_id,
        revision: save.revision,
        tick: save.tick,
        tick_rate: save.tick_rate,
        seed: save.seed,
        size_bytes: bytes.len() as u64,
        sha256,
        state_sha256: runtime.state_sha256(),
        variables: save.runtime.variables,
    })
}

// ---- save.inspect ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveInspectInput {
    /// Path to the `.fsave` file to inspect.
    file: String,
}

fn save_inspect(_cx: &mut QueryContext, input: SaveInspectInput) -> Result<SaveInspectOutput> {
    let loaded = load_save_file(Path::new(&input.file), "/file")?;
    let s = loaded.save;
    Ok(SaveInspectOutput {
        save_schema_version: s.save_schema_version,
        project_id: s.project_id,
        revision: s.revision,
        tick: s.tick,
        tick_rate: s.tick_rate,
        seed: s.seed,
        size_bytes: loaded.size_bytes,
        sha256: loaded.sha256,
        variables: s.runtime.variables,
        has_ai: s.ai.is_some(),
        entity_count: s.runtime.entities.len(),
    })
}
