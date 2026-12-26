//! Project-scoped WASM plugin manifest, installed record, limits, and validation.
//!
//! Runtime execution lives in `formora-plugin` so `formora-core` stays free of WASM dependencies.
use crate::error::{Code, Error, quoted};
use crate::operation::{MAX_SUMMARY, RESERVED_FIELDS, Result};
use crate::project::AssetId;
use crate::scene::{EntityKind, Geometry, Scene, fail};
use crate::schema;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Current plugin ABI version.
pub const PLUGIN_ABI: u32 = 1;
/// Maximum raw `.wasm` file size (16 MiB).
pub const MAX_PLUGIN_WASM_BYTES: usize = 16 * 1024 * 1024;
/// Maximum manifest JSON file size (256 KiB).
pub const MAX_PLUGIN_MANIFEST_BYTES: usize = 256 * 1024;
/// Per-call `wasmi` fuel limit.
pub const MAX_PLUGIN_FUEL: u64 = 1_000_000_000;
/// Maximum linear memory pages (4096 * 64 KiB = 256 MiB).
pub const MAX_PLUGIN_MEMORY_PAGES: u64 = 4096;
/// Maximum linear memory size in bytes (256 MiB).
pub const MAX_PLUGIN_MEMORY_BYTES: usize = 256 * 1024 * 1024;
/// Maximum UTF-8 JSON output payload size (16 MiB).
pub const MAX_PLUGIN_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum emitted operations per plugin invocation.
pub const MAX_PLUGIN_OPERATIONS: usize = 1_000;
/// Maximum operations declared in one manifest.
pub const MAX_PLUGIN_OPS_PER_MANIFEST: usize = 64;
/// Maximum serialized scene snapshot size passed to a plugin (4 MiB).
pub const MAX_PLUGIN_SCENE_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;

const MAX_PLUGIN_ID_LEN: usize = 64;
const MAX_VERSION_LEN: usize = 64;

/// Reserved top-level CLI commands that a plugin ID may not collide with.
pub const RESERVED_DOMAINS: &[&str] = &[
    "baseline", "help", "mcp", "ops", "parity", "plugin", "preview", "render",
];

/// Effect declared by a plugin operation (`query` or `edit`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PluginEffect {
    Query,
    Edit,
}

/// One operation declared inside a plugin manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginOperationSpec {
    /// Operation verb in snake_case without digits (exposed as `<id>.<verb>`).
    pub verb: String,
    /// Single-line summary of 1 to 120 characters.
    pub summary: String,
    /// Either `query` or `edit`.
    pub effect: PluginEffect,
    /// Draft 2020-12 JSON Schema object describing the input.
    pub input_schema: Value,
    /// Draft 2020-12 JSON Schema object describing the result.
    pub output_schema: Value,
    /// Complete example inputs validated against `input_schema`.
    pub examples: Vec<Value>,
}

/// Manifest JSON document passed to `plugin.install` and `plugin.inspect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    /// Plugin domain ID matching `^[a-z]+$`.
    pub id: String,
    /// Semantic or human-readable version string.
    pub version: String,
    /// Must equal `1`.
    pub abi: u32,
    /// Operations exposed by this plugin.
    pub operations: Vec<PluginOperationSpec>,
}

/// Installed plugin record stored in `project.json` under `plugins`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginRecord {
    /// Plugin domain ID matching `^[a-z]+$`.
    pub id: String,
    /// Plugin version string from the manifest.
    pub version: String,
    /// Plugin ABI version (`1`).
    pub abi: u32,
    /// Lowercase SHA-256 hex digest locking the `.wasm` bytes in `assets/`.
    pub sha256: String,
    /// Sandbox permissions derived deterministically from declared operations.
    pub permissions: Vec<String>,
    /// Sorted, deduplicated effects used by this plugin's operations.
    pub effects: Vec<PluginEffect>,
    /// Declared operations sorted by `verb`.
    pub operations: Vec<PluginOperationSpec>,
}

impl PluginRecord {
    /// Constructs a canonical installed record from a validated manifest and WASM digest.
    pub fn from_manifest(manifest: &PluginManifest, asset_id: AssetId) -> Self {
        let mut operations = manifest.operations.clone();
        operations.sort_by(|a, b| a.verb.cmp(&b.verb));
        let mut effect_set = BTreeSet::new();
        for op in &operations {
            effect_set.insert(op.effect);
        }
        let effects: Vec<PluginEffect> = effect_set.into_iter().collect();
        let mut permissions = vec!["scene_read".to_owned()];
        if effects.contains(&PluginEffect::Edit) {
            permissions.push("batch_edit".to_owned());
        }
        permissions.sort();
        Self {
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            abi: manifest.abi,
            sha256: asset_id.to_string(),
            permissions,
            effects,
            operations,
        }
    }
}

/// True when `id` matches `^[a-z]+$` and has length `1..=64`.
pub fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_PLUGIN_ID_LEN && id.bytes().all(|b| b.is_ascii_lowercase())
}

/// True when `verb` is lowercase ASCII words separated by single underscores.
pub fn valid_verb(verb: &str) -> bool {
    !verb.is_empty()
        && verb.len() <= MAX_PLUGIN_ID_LEN
        && verb
            .split('_')
            .all(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()))
}

fn valid_summary(summary: &str) -> bool {
    !summary.trim().is_empty()
        && summary.chars().count() <= MAX_SUMMARY
        && !summary.contains(char::is_control)
}

fn valid_version(version: &str) -> bool {
    !version.trim().is_empty()
        && version.len() <= MAX_VERSION_LEN
        && version.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// Parses manifest JSON bytes with size check and duplicate-key rejection.
pub fn parse_manifest_bytes(bytes: &[u8]) -> Result<PluginManifest> {
    if bytes.len() > MAX_PLUGIN_MANIFEST_BYTES {
        return Err(Error::new(
            Code::PluginTooLarge,
            "/manifest",
            format!(
                "manifest size {} bytes exceeds limit of {MAX_PLUGIN_MANIFEST_BYTES} bytes",
                bytes.len()
            ),
        ));
    }
    let value = crate::json::value_from_slice(bytes).map_err(|e| {
        Error::new(
            Code::PluginInvalidManifest,
            "/manifest",
            format!("manifest is not valid JSON: {e}"),
        )
    })?;
    serde_json::from_value(value).map_err(|e| {
        Error::new(
            Code::PluginInvalidManifest,
            "/manifest",
            format!("invalid plugin manifest: {e}"),
        )
    })
}

/// Validates a plugin manifest structure, schemas, examples, and domain uniqueness.
pub fn validate_manifest(
    manifest: &PluginManifest,
    is_reserved_domain: impl Fn(&str) -> bool,
) -> Result<()> {
    let invalid = |path: &str, msg: String| Error::new(Code::PluginInvalidManifest, path, msg);
    if !valid_plugin_id(&manifest.id) {
        return Err(invalid(
            "/manifest/id",
            format!(
                "plugin id {} must match ^[a-z]+$ (1 to {MAX_PLUGIN_ID_LEN} lowercase ASCII letters)",
                quoted(&manifest.id)
            ),
        ));
    }
    if RESERVED_DOMAINS.contains(&manifest.id.as_str()) || is_reserved_domain(&manifest.id) {
        return Err(invalid(
            "/manifest/id",
            format!(
                "plugin id {} collides with a built-in domain or command",
                quoted(&manifest.id)
            ),
        )
        .hint("choose a plugin id that does not match any built-in domain or alias"));
    }
    if !valid_version(&manifest.version) {
        return Err(invalid(
            "/manifest/version",
            format!(
                "plugin version {} must be 1 to {MAX_VERSION_LEN} printable non-space ASCII characters",
                quoted(&manifest.version)
            ),
        ));
    }
    if manifest.abi != PLUGIN_ABI {
        return Err(invalid(
            "/manifest/abi",
            format!(
                "unsupported plugin ABI {}; expected {PLUGIN_ABI}",
                manifest.abi
            ),
        ));
    }
    if manifest.operations.is_empty() || manifest.operations.len() > MAX_PLUGIN_OPS_PER_MANIFEST {
        return Err(invalid(
            "/manifest/operations",
            format!(
                "plugin must declare 1 to {MAX_PLUGIN_OPS_PER_MANIFEST} operations, got {}",
                manifest.operations.len()
            ),
        ));
    }
    let mut seen_verbs = BTreeSet::new();
    for (i, op) in manifest.operations.iter().enumerate() {
        let base = format!("/manifest/operations/{i}");
        if !valid_verb(&op.verb) {
            return Err(invalid(
                &format!("{base}/verb"),
                format!("operation verb {} must be snake_case", quoted(&op.verb)),
            ));
        }
        if !seen_verbs.insert(op.verb.as_str()) {
            return Err(invalid(
                &format!("{base}/verb"),
                format!("duplicate operation verb {}", quoted(&op.verb)),
            ));
        }
        if !valid_summary(&op.summary) {
            return Err(invalid(
                &format!("{base}/summary"),
                format!(
                    "summary for {}.{} must be one line of 1 to {MAX_SUMMARY} characters",
                    manifest.id, op.verb
                ),
            ));
        }
        validate_input_schema(&op.input_schema, &format!("{base}/input_schema"))?;
        if !op.output_schema.is_object() {
            return Err(invalid(
                &format!("{base}/output_schema"),
                "output_schema must be a JSON Schema object".to_owned(),
            ));
        }
        let unknown_out = schema::unknown_keywords(&op.output_schema);
        if let Some(kw) = unknown_out.first() {
            return Err(invalid(
                &format!("{base}/output_schema{kw}"),
                format!("output_schema uses unsupported keyword {kw}"),
            ));
        }
        if op.examples.is_empty() {
            return Err(invalid(
                &format!("{base}/examples"),
                format!(
                    "operation {}.{} needs at least one example",
                    manifest.id, op.verb
                ),
            ));
        }
        for (ex_idx, ex) in op.examples.iter().enumerate() {
            schema::check(&op.input_schema, ex).map_err(|err| {
                invalid(
                    &format!("{base}/examples/{ex_idx}{}", err.path),
                    format!(
                        "example {ex_idx} does not match input_schema: {}",
                        err.message
                    ),
                )
            })?;
        }
    }
    Ok(())
}

fn validate_input_schema(input_schema: &Value, base: &str) -> Result<()> {
    let invalid = |path: String, msg: String| Error::new(Code::PluginInvalidManifest, path, msg);
    if !input_schema.is_object() || input_schema.get("type") != Some(&json!("object")) {
        return Err(invalid(
            base.to_owned(),
            "input_schema must be a JSON Schema object with \"type\": \"object\"".to_owned(),
        ));
    }
    let unknown = schema::unknown_keywords(input_schema);
    if let Some(kw) = unknown.first() {
        return Err(invalid(
            format!("{base}{kw}"),
            format!("input_schema uses unsupported keyword {kw}"),
        ));
    }
    if let Some(props) = input_schema.get("properties").and_then(Value::as_object) {
        for (field, prop_schema) in props {
            let is_snake = field.split('_').all(|w| {
                !w.is_empty()
                    && w.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            });
            if !is_snake {
                return Err(invalid(
                    format!("{base}/properties/{field}"),
                    format!("input field {} must be snake_case", quoted(field)),
                ));
            }
            if RESERVED_FIELDS.contains(&field.as_str()) {
                return Err(invalid(
                    format!("{base}/properties/{field}"),
                    format!("input field {} is reserved", quoted(field)),
                ));
            }
            if prop_schema
                .get("description")
                .and_then(Value::as_str)
                .is_none_or(|d| d.trim().is_empty())
            {
                return Err(invalid(
                    format!("{base}/properties/{field}/description"),
                    format!(
                        "input field {} needs a non-empty description",
                        quoted(field)
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Validates every plugin record stored in `scene.plugins`.
pub(crate) fn validate(scene: &Scene) -> crate::scene::Result<()> {
    for (id, record) in &scene.plugins {
        validate_record(id, record)?;
    }
    Ok(())
}

/// Validates a single stored plugin record.
pub(crate) fn validate_record(id: &str, record: &PluginRecord) -> crate::scene::Result<()> {
    if id != record.id || !valid_plugin_id(id) || RESERVED_DOMAINS.contains(&id) {
        return fail(format!("invalid or reserved plugin id: {id}"));
    }
    if !valid_version(&record.version) {
        return fail(format!("invalid plugin version for {id}"));
    }
    if record.abi != PLUGIN_ABI {
        return fail(format!("unsupported plugin ABI for {id}: {}", record.abi));
    }
    if record.sha256.parse::<AssetId>().is_err() {
        return fail(format!("invalid plugin sha256 for {id}"));
    }
    if record.operations.is_empty() || record.operations.len() > MAX_PLUGIN_OPS_PER_MANIFEST {
        return fail(format!("invalid plugin operation count for {id}"));
    }
    let mut seen = BTreeSet::new();
    for op in &record.operations {
        if !valid_verb(&op.verb) || !seen.insert(op.verb.as_str()) {
            return fail(format!(
                "invalid or duplicate plugin verb for {id}: {}",
                op.verb
            ));
        }
        if !valid_summary(&op.summary) {
            return fail(format!("invalid plugin summary for {id}.{}", op.verb));
        }
        if !op.input_schema.is_object() || !op.output_schema.is_object() {
            return fail(format!("invalid plugin schema for {id}.{}", op.verb));
        }
        if op.examples.is_empty() {
            return fail(format!("missing plugin example for {id}.{}", op.verb));
        }
    }
    Ok(())
}

/// Fills missing top-level object properties from `"default"` values in `input_schema`.
pub fn apply_defaults(input_schema: &Value, input: &mut Value) {
    let (Some(obj), Some(props)) = (
        input.as_object_mut(),
        input_schema.get("properties").and_then(Value::as_object),
    ) else {
        return;
    };
    for (key, prop) in props {
        if !obj.contains_key(key) {
            if let Some(default) = prop.get("default") {
                obj.insert(key.clone(), default.clone());
            }
        }
    }
}

/// Extracts an explicit deterministic `seed` integer from the input object, defaulting to `0`.
pub fn extract_seed(input: &Value) -> u64 {
    input.get("seed").and_then(Value::as_u64).unwrap_or(0)
}

/// Builds a bounded, deterministic JSON query snapshot of `scene` for plugin input.
pub fn scene_snapshot(scene: &Scene) -> Value {
    let entities: Vec<Value> = scene
        .entities
        .iter()
        .map(|(id, e)| {
            let kind = match &e.content {
                EntityKind::Empty => "empty",
                EntityKind::Mesh {
                    geometry: Geometry::Cube { .. },
                    ..
                } => "cube",
                EntityKind::Mesh {
                    geometry: Geometry::Plane { .. },
                    ..
                } => "plane",
                EntityKind::Mesh {
                    geometry: Geometry::Asset { .. },
                    ..
                } => "mesh",
                EntityKind::Camera { .. } => "camera",
                EntityKind::Light { .. } => "light",
                EntityKind::Instance { .. } => "instance",
            };
            let mut item = Map::new();
            item.insert("id".into(), json!(id));
            item.insert("name".into(), json!(e.name));
            item.insert("kind".into(), json!(kind));
            item.insert("parent".into(), json!(e.parent));
            item.insert("translation".into(), json!(e.transform.translation));
            item.insert("scale".into(), json!(e.transform.scale));
            Value::Object(item)
        })
        .collect();
    let materials: Vec<Value> = scene
        .materials
        .iter()
        .map(|(id, m)| {
            json!({
                "id": id,
                "base_color": m.base_color,
                "roughness": m.roughness,
                "metallic": m.metallic
            })
        })
        .collect();
    let meshes: Vec<String> = scene.mesh_assets.keys().cloned().collect();
    let collections: Vec<Value> = scene
        .collections
        .iter()
        .map(|(id, c)| {
            json!({
                "id": id,
                "visible": c.visible,
                "entities": c.entities
            })
        })
        .collect();

    let mut snap = json!({
        "revision": scene.revision,
        "time_seconds": scene.time_seconds,
        "entities": entities,
        "materials": materials,
        "meshes": meshes,
        "collections": collections
    });
    if serde_json::to_vec(&snap).is_ok_and(|b| b.len() > MAX_PLUGIN_SCENE_SNAPSHOT_BYTES) {
        snap = json!({
            "revision": scene.revision,
            "time_seconds": scene.time_seconds,
            "entity_count": scene.entities.len(),
            "material_count": scene.materials.len(),
            "mesh_count": scene.mesh_assets.len(),
            "collection_count": scene.collections.len(),
            "truncated": true
        });
    }
    snap.sort_all_objects();
    snap
}
