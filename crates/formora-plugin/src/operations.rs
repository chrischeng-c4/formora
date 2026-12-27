//! The `plugin.*` operations registered once in Formora's operation registry.
use crate::sandbox::{ModuleInspection, inspect_module_bytes};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::plugin::{
    MAX_PLUGIN_MANIFEST_BYTES, MAX_PLUGIN_WASM_BYTES, PluginEffect, PluginManifest,
    PluginOperationSpec, PluginRecord, parse_manifest_bytes, validate_manifest,
};
use formora_core::project::AssetId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Registers `plugin.install`, `plugin.list`, `plugin.remove`, and `plugin.inspect`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for operation in [
        Operation::edit(
            "plugin.install",
            "Validate and install a sandboxed WASM plugin into the project",
            install,
        )
        .example(json!({
            "file": "plugins/stairs.wasm",
            "manifest": "plugins/stairs.json"
        })),
        Operation::query(
            "plugin.list",
            "List installed plugins with their SHA-256 hashes, permissions, and operations",
            list,
        )
        .example(json!({})),
        Operation::edit(
            "plugin.remove",
            "Remove an installed plugin from the project",
            remove,
        )
        .example_after(
            [(
                "plugin.install",
                json!({"file": "plugins/stairs.wasm", "manifest": "plugins/stairs.json"}),
            )],
            json!({"id": "stairs"}),
        ),
        Operation::query(
            "plugin.inspect",
            "Validate a plugin manifest and WASM module without installing it",
            inspect,
        )
        .without_project()
        .example(json!({
            "file": "plugins/stairs.wasm",
            "manifest": "plugins/stairs.json"
        })),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

fn read_bounded(path: &Path, field: &str, max_bytes: usize, bad_code: Code) -> Result<Vec<u8>> {
    let mut file = File::open(path).map_err(|e| {
        Error::new(
            bad_code,
            field,
            format!("cannot read {}: {e}", path.display()),
        )
    })?;
    let meta = file.metadata().map_err(|e| {
        Error::new(
            bad_code,
            field,
            format!("cannot inspect {}: {e}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            bad_code,
            field,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > max_bytes as u64 {
        return Err(Error::new(
            Code::PluginTooLarge,
            field,
            format!(
                "{} is {} bytes, exceeding limit of {max_bytes} bytes",
                path.display(),
                meta.len()
            ),
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.by_ref()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            Error::new(
                bad_code,
                field,
                format!("cannot read {}: {e}", path.display()),
            )
        })?;
    if bytes.len() > max_bytes {
        return Err(Error::new(
            Code::PluginTooLarge,
            field,
            format!("{} exceeds limit of {max_bytes} bytes", path.display()),
        ));
    }
    Ok(bytes)
}

fn validate_pair(
    registry: &Registry,
    wasm_path: &Path,
    manifest_path: &Path,
) -> Result<(PluginManifest, Vec<u8>, ModuleInspection)> {
    let manifest_bytes = read_bounded(
        manifest_path,
        "/manifest",
        MAX_PLUGIN_MANIFEST_BYTES,
        Code::PluginInvalidManifest,
    )?;
    let manifest = parse_manifest_bytes(&manifest_bytes)?;
    validate_manifest(&manifest, |domain| registry.has_domain(domain))?;
    let wasm_bytes = read_bounded(
        wasm_path,
        "/file",
        MAX_PLUGIN_WASM_BYTES,
        Code::PluginInvalidModule,
    )?;
    let inspection = inspect_module_bytes(&wasm_bytes)?;
    Ok((manifest, wasm_bytes, inspection))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InstallInput {
    /// Path to the compiled WebAssembly plugin module (`.wasm`, max 16 MiB).
    #[schemars(length(min = 1))]
    file: PathBuf,
    /// Path to the plugin manifest JSON document (max 256 KiB).
    #[schemars(length(min = 1))]
    manifest: PathBuf,
}

#[derive(Serialize, JsonSchema)]
struct PluginSummary {
    id: String,
    version: String,
    abi: u32,
    sha256: String,
    permissions: Vec<String>,
    effects: Vec<PluginEffect>,
    operations: Vec<PluginOperationSpec>,
}

impl From<&PluginRecord> for PluginSummary {
    fn from(r: &PluginRecord) -> Self {
        Self {
            id: r.id.clone(),
            version: r.version.clone(),
            abi: r.abi,
            sha256: r.sha256.clone(),
            permissions: r.permissions.clone(),
            effects: r.effects.clone(),
            operations: r.operations.clone(),
        }
    }
}

fn install(cx: &mut EditContext, input: InstallInput) -> Result<PluginSummary> {
    let (manifest, wasm_bytes, _) = validate_pair(cx.registry(), &input.file, &input.manifest)?;
    if cx.scene().plugins.contains_key(&manifest.id) {
        return Err(Error::new(
            Code::PluginAlreadyExists,
            "/manifest/id",
            format!("plugin {} is already installed", quoted(&manifest.id)),
        )
        .hint("remove it first with plugin.remove"));
    }
    let asset_id = cx.add_asset(wasm_bytes)?;
    let record = PluginRecord::from_manifest(&manifest, asset_id);
    let summary = PluginSummary::from(&record);
    cx.scene_mut().plugins.insert(manifest.id, record);
    Ok(summary)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Serialize, JsonSchema)]
struct ListOutput {
    plugins: Vec<PluginSummary>,
}

fn list(cx: &mut QueryContext, _input: Empty) -> Result<ListOutput> {
    let plugins = cx
        .scene()?
        .plugins
        .values()
        .map(PluginSummary::from)
        .collect();
    Ok(ListOutput { plugins })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveInput {
    /// ID of the installed plugin to remove.
    #[schemars(length(min = 1))]
    id: String,
}

#[derive(Serialize, JsonSchema)]
struct RemoveOutput {
    id: String,
    removed: bool,
}

fn remove(cx: &mut EditContext, input: RemoveInput) -> Result<RemoveOutput> {
    if cx.scene_mut().plugins.remove(&input.id).is_none() {
        return Err(Error::new(
            Code::PluginNotFound,
            "/id",
            format!("plugin {} is not installed", quoted(&input.id)),
        )
        .hint("list installed plugins with plugin.list"));
    }
    Ok(RemoveOutput {
        id: input.id,
        removed: true,
    })
}

#[derive(Serialize, JsonSchema)]
struct InspectOutput {
    id: String,
    version: String,
    abi: u32,
    sha256: String,
    size_bytes: usize,
    permissions: Vec<String>,
    effects: Vec<PluginEffect>,
    imports: Vec<String>,
    exports: Vec<String>,
    operations: Vec<PluginOperationSpec>,
}

fn inspect(cx: &mut QueryContext, input: InstallInput) -> Result<InspectOutput> {
    let (manifest, wasm_bytes, inspection) =
        validate_pair(cx.registry(), &input.file, &input.manifest)?;
    let asset_id = AssetId::of(&wasm_bytes);
    let record = PluginRecord::from_manifest(&manifest, asset_id);
    Ok(InspectOutput {
        id: record.id,
        version: record.version,
        abi: record.abi,
        sha256: record.sha256,
        size_bytes: inspection.size_bytes,
        permissions: record.permissions,
        effects: record.effects,
        imports: inspection.imports,
        exports: inspection.exports,
        operations: record.operations,
    })
}
