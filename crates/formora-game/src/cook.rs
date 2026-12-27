//! Deterministic content cooking, reachability pruning, and manifest generation.
//! See `docs/packaging.md`.
use formora_core::error::{Code, Error, quoted};
use formora_core::material_graph::{GraphNode, MaterialDef};
use formora_core::operation::Result;
use formora_core::project::{AssetId, scene_to_canonical_bytes};
use formora_core::scene::{EntityKind, Geometry, Scene};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Manifest schema version written by `cook.build` and `package.build`.
pub const COOK_SCHEMA_VERSION: u32 = 1;

/// Supported target platform triples.
pub const SUPPORTED_TARGETS: [&str; 4] = [
    "windows-x86_64",
    "linux-x86_64",
    "macos-aarch64",
    "macos-x86_64",
];

/// Maximum size in bytes accepted when reading `manifest.json`.
pub const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

static NEXT_STAGE_ID: AtomicU64 = AtomicU64::new(0);

/// Returns the target triple of the current host binary, if it is a supported target.
pub fn host_target() -> Option<&'static str> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-x86_64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x86_64")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("macos-aarch64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("macos-x86_64")
    } else {
        None
    }
}

/// Validates `target` against [`SUPPORTED_TARGETS`].
pub fn validate_target(target: &str) -> Result<&'static str> {
    SUPPORTED_TARGETS
        .iter()
        .copied()
        .find(|t| *t == target)
        .ok_or_else(|| {
            Error::new(
                Code::CookUnsupportedTarget,
                "/target",
                format!("unsupported target {}", quoted(target)),
            )
            .hint(format!("use one of: {}", SUPPORTED_TARGETS.join(", ")))
        })
}

/// Returns the packaged runner executable filename for `target`.
pub fn runner_filename(target: &str) -> &'static str {
    if target == "windows-x86_64" {
        "formora.exe"
    } else {
        "formora"
    }
}

/// Kind of manifest written to `manifest.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ManifestKind {
    Cooked,
    Package,
}

/// One file entry recorded in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestFile {
    /// Forward-slash relative path inside the cooked or packaged folder.
    pub path: String,
    /// Exact file size in bytes.
    pub bytes: u64,
    /// Lowercase hex SHA-256 of the file contents.
    pub sha256: String,
}

/// Deterministic `manifest.json` describing a cooked or packaged folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Manifest schema version (`1`).
    pub schema_version: u32,
    /// Kind of directory (`"cooked"` or `"package"`).
    pub kind: ManifestKind,
    /// Runtime version (`env!("CARGO_PKG_VERSION")`) that produced this output.
    pub runtime_version: String,
    /// Target triple this output was built for.
    pub target: String,
    /// Packaged runner executable filename (`"formora"` or `"formora.exe"`), only for packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// Sorted list of all files in the output directory excluding `manifest.json`.
    pub files: Vec<ManifestFile>,
}

/// Summary returned by `cook.build`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CookSummary {
    /// Target triple that was cooked for.
    pub target: String,
    /// Output directory path.
    pub output: String,
    /// Manifest filename (`"manifest.json"`).
    pub manifest: String,
    /// Runtime version recorded in the manifest.
    pub runtime_version: String,
    /// Number of files listed in `manifest.json`.
    pub files: usize,
    /// Total bytes across all files listed in `manifest.json`.
    pub bytes: u64,
    /// Number of unused mesh assets pruned.
    pub pruned_meshes: usize,
    /// Number of unused materials pruned.
    pub pruned_materials: usize,
    /// Number of unused textures pruned.
    pub pruned_textures: usize,
    /// Number of unused scripts pruned.
    pub pruned_scripts: usize,
    /// Lowercase hex SHA-256 of `manifest.json`.
    pub manifest_sha256: String,
}

/// In-memory result of cooking a scene before writing files to disk.
pub(crate) struct CookedData {
    pub project_bytes: Vec<u8>,
    pub assets: BTreeMap<AssetId, Arc<[u8]>>,
    pub pruned_meshes: usize,
    pub pruned_materials: usize,
    pub pruned_textures: usize,
    pub pruned_scripts: usize,
}

/// Computes lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(hex_digit(b >> 4));
        out.push(hex_digit(b & 0x0f));
    }
    out
}

fn hex_digit(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'a' + (n - 10)) as char,
    }
}

/// Encodes `manifest` as canonical sorted pretty JSON with LF line endings and trailing newline.
pub fn manifest_to_bytes(manifest: &Manifest) -> Result<Vec<u8>> {
    let mut sorted = manifest.clone();
    sorted.files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut value = serde_json::to_value(sorted).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "",
            format!("cannot serialize manifest: {err}"),
        )
    })?;
    value.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&value).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "",
            format!("cannot encode manifest JSON: {err}"),
        )
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn missing_asset(chain: Vec<String>, reason: &str) -> Error {
    let joined = chain.join(" -> ");
    let mut details = Map::new();
    details.insert("chain".into(), json!(chain));
    Error::new(
        Code::CookMissingAsset,
        "",
        format!("missing or corrupt asset ({joined}): {reason}"),
    )
    .hint("restore the missing asset file or remove the broken reference")
    .details(details)
}

fn load_asset_checked(
    load: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
    id: &AssetId,
    mut chain: Vec<String>,
) -> Result<Arc<[u8]>> {
    chain.push(format!("assets/{id}"));
    match load(id) {
        Ok(bytes) => {
            if AssetId::of(&bytes) != *id {
                return Err(missing_asset(chain, "SHA-256 content mismatch"));
            }
            Ok(bytes)
        }
        Err(err) => Err(missing_asset(chain, &err.message)),
    }
}

fn collect_node_textures(
    nodes: &BTreeMap<String, GraphNode>,
    mat_chain: &[String],
    out: &mut BTreeMap<String, Vec<String>>,
) {
    for (node_id, node) in nodes {
        if node.node_type == "texture" {
            if let Some(tex_id) = node.params.get("texture").and_then(Value::as_str) {
                let mut chain = mat_chain.to_vec();
                chain.push(format!("node/{node_id}"));
                chain.push(format!("texture/{tex_id}"));
                out.entry(tex_id.to_owned()).or_insert(chain);
            }
        }
    }
}

/// Checks for unresolved merge conflicts, walks reachable assets, verifies SHA-256 digests,
/// prunes unreferenced data, and returns deterministic cooked `project.json` bytes + assets.
pub(crate) fn cook_scene(
    scene: &Scene,
    load_asset: impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<CookedData> {
    if !scene.conflicts.is_empty() {
        let mut keys: Vec<&str> = scene.conflicts.keys().map(String::as_str).collect();
        keys.sort();
        let first = keys[0];
        let mut details = Map::new();
        details.insert("conflict_count".into(), json!(scene.conflicts.len()));
        details.insert("conflicts".into(), json!(keys));
        return Err(Error::new(
            Code::MergeUnresolved,
            "",
            format!(
                "cannot cook project with {} unresolved merge conflict(s) (first: {first})",
                scene.conflicts.len()
            ),
        )
        .hint("resolve all conflicts with merge.resolve before cooking")
        .details(details));
    }

    // 1. Collect reachable collections, mesh assets, materials, and scripts across the scene
    // (including actions, drivers, constraints, modifiers, and procedural bindings).
    let refs = formora_core::scene::referenced_assets(scene);
    let mut reachable_collections = refs.collections;
    let mut mesh_chains: BTreeMap<String, Vec<String>> = refs
        .meshes
        .into_iter()
        .map(|(id, from)| (id.clone(), vec![from, format!("mesh_asset/{id}")]))
        .collect();
    let mut mat_chains: BTreeMap<String, Vec<String>> = refs
        .materials
        .into_iter()
        .map(|(id, from)| (id.clone(), vec![from, format!("material/{id}")]))
        .collect();
    let mut script_chains: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (eid, entity) in &scene.entities {
        if let EntityKind::Instance { collection } = &entity.content {
            reachable_collections.insert(collection.clone());
        }
        if let EntityKind::Mesh { geometry, material } = &entity.content {
            if let Geometry::Asset { id } = geometry {
                mesh_chains
                    .entry(id.clone())
                    .or_insert_with(|| vec![format!("entity/{eid}"), format!("mesh_asset/{id}")]);
            }
            if let Some(mat_id) = material {
                mat_chains
                    .entry(mat_id.clone())
                    .or_insert_with(|| vec![format!("entity/{eid}"), format!("material/{mat_id}")]);
            }
        }
    }

    // Include scripts bound to entities in game components.
    for (eid, comps) in &scene.game.components {
        if let Some(script_id) = &comps.script {
            script_chains
                .entry(script_id.clone())
                .or_insert_with(|| vec![format!("entity/{eid}"), format!("script/{script_id}")]);
        }
    }

    // 2. Verify and load reachable mesh assets, shape keys, and discover material slots.
    let mut assets: BTreeMap<AssetId, Arc<[u8]>> = BTreeMap::new();
    for (mesh_id, chain) in &mesh_chains {
        let Some(handle) = scene.mesh_assets.get(mesh_id) else {
            return Err(missing_asset(
                chain.clone(),
                "referenced mesh asset is not defined in mesh_assets",
            ));
        };
        let asset_id = handle.id();
        let bytes = load_asset_checked(&load_asset, &asset_id, chain.clone())?;
        let decoded = formora_core::mesh::from_bytes(&bytes).map_err(|err| {
            missing_asset(chain.clone(), &format!("cannot decode mesh asset: {err}"))
        })?;
        for mat_id in decoded.material_slots.into_iter().flatten() {
            mat_chains.entry(mat_id.clone()).or_insert_with(|| {
                let mut mc = chain.clone();
                mc.push(format!("material/{mat_id}"));
                mc
            });
        }
        assets.insert(asset_id, bytes);

        // Verify shape keys attached to this reachable mesh.
        if let Some(mesh_keys) = scene.shape_keys.get(mesh_id) {
            for (key_name, entry) in &mesh_keys.keys {
                let sk_id = entry.asset.id();
                let mut sk_chain = chain.clone();
                sk_chain.push(format!("shape_key/{key_name}"));
                let sk_bytes = load_asset_checked(&load_asset, &sk_id, sk_chain)?;
                assets.insert(sk_id, sk_bytes);
            }
        }
    }

    // 3. Transitively resolve reachable materials and material node graphs -> textures.
    let mut tex_chains: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut visited_mats = BTreeSet::new();
    let mut mat_queue: VecDeque<String> = mat_chains.keys().cloned().collect();
    while let Some(mat_id) = mat_queue.pop_front() {
        if !visited_mats.insert(mat_id.clone()) {
            continue;
        }
        let mat_chain = mat_chains
            .get(&mat_id)
            .cloned()
            .unwrap_or_else(|| vec![format!("material/{mat_id}")]);
        if let Some(def) = scene.material_graphs.get(&mat_id) {
            match def {
                MaterialDef::Graph { graph, .. } => {
                    collect_node_textures(&graph.nodes, &mat_chain, &mut tex_chains);
                    for (fn_name, func) in &graph.functions {
                        let mut fn_chain = mat_chain.clone();
                        fn_chain.push(format!("function/{fn_name}"));
                        collect_node_textures(&func.nodes, &fn_chain, &mut tex_chains);
                    }
                }
                MaterialDef::Instance { parent, .. } => {
                    if !mat_chains.contains_key(parent) {
                        let mut pchain = mat_chain.clone();
                        pchain.push(format!("material/{parent}"));
                        mat_chains.insert(parent.clone(), pchain);
                    }
                    mat_queue.push_back(parent.clone());
                }
            }
        }
    }

    // 4. Verify and load reachable texture blobs (all UDIM tiles).
    for (tex_id, chain) in &tex_chains {
        let Some(tex) = scene.textures.get(tex_id) else {
            return Err(missing_asset(
                chain.clone(),
                "referenced texture asset is not defined in textures",
            ));
        };
        for (tile, handle) in &tex.tiles {
            let tid = handle.id();
            let mut tchain = chain.clone();
            tchain.push(format!("tile/{tile}"));
            let tbytes = load_asset_checked(&load_asset, &tid, tchain)?;
            assets.insert(tid, tbytes);
        }
    }

    // 5. Verify and load images stored on the scene (no separate material graph edge).
    for (img_id, img) in &scene.images {
        let iid = img.asset.id();
        let chain = vec![format!("image/{img_id}")];
        let ibytes = load_asset_checked(&load_asset, &iid, chain)?;
        assets.insert(iid, ibytes);
    }

    // 6. Verify and load reachable WASM scripts.
    for (script_id, chain) in &script_chains {
        let Some(meta) = scene.game.scripts.get(script_id) else {
            return Err(missing_asset(
                chain.clone(),
                "referenced script is not defined in game.scripts",
            ));
        };
        let sid: AssetId = meta
            .asset
            .parse()
            .map_err(|err: Error| missing_asset(chain.clone(), &err.message))?;
        let sbytes = load_asset_checked(&load_asset, &sid, chain.clone())?;
        assets.insert(sid, sbytes);
    }

    // 7. Verify asset_link cache blobs before stripping external links for self-contained output.
    for (link_id, link) in &scene.asset_links {
        let chain = vec![format!("asset_link/{link_id}")];
        let cid: AssetId = link
            .cache_asset
            .parse()
            .map_err(|err: Error| missing_asset(chain.clone(), &err.message))?;
        let _ = load_asset_checked(&load_asset, &cid, chain)?;
    }

    // 8. Build pruned, self-contained cooked Scene.
    let mut cooked = scene.clone();
    let orig_meshes = cooked.mesh_assets.len();
    let orig_mats = cooked.materials.len();
    let orig_tex = cooked.textures.len();
    let orig_scripts = cooked.game.scripts.len();

    cooked
        .mesh_assets
        .retain(|id, _| mesh_chains.contains_key(id));
    cooked
        .mesh_selections
        .retain(|id, _| mesh_chains.contains_key(id));
    cooked
        .shape_keys
        .retain(|id, _| mesh_chains.contains_key(id));
    cooked
        .skin_bindings
        .retain(|id, _| mesh_chains.contains_key(id));
    cooked.materials.retain(|id, _| visited_mats.contains(id));
    cooked
        .material_graphs
        .retain(|id, _| visited_mats.contains(id));
    cooked.textures.retain(|id, _| tex_chains.contains_key(id));
    cooked
        .collections
        .retain(|id, _| reachable_collections.contains(id));
    cooked
        .game
        .scripts
        .retain(|id, _| script_chains.contains_key(id));

    // Strip external links and editor authoring metadata so zero host paths leak.
    cooked.asset_libraries.clear();
    cooked.asset_links.clear();
    cooked.authoring_context = None;

    let pruned_meshes = orig_meshes.saturating_sub(cooked.mesh_assets.len());
    let pruned_materials = orig_mats.saturating_sub(cooked.materials.len());
    let pruned_textures = orig_tex.saturating_sub(cooked.textures.len());
    let pruned_scripts = orig_scripts.saturating_sub(cooked.game.scripts.len());

    cooked
        .validate()
        .map_err(|err| Error::new(Code::SceneInvalid, "", err.0))?;
    let project_bytes = scene_to_canonical_bytes(&cooked)?;
    Ok(CookedData {
        project_bytes,
        assets,
        pruned_meshes,
        pruned_materials,
        pruned_textures,
        pruned_scripts,
    })
}

/// Computes deterministic cooked payload byte size and per-file byte breakdown in memory
/// without writing any files or temporary directories to disk.
pub fn measure_cooked_bytes(
    scene: &Scene,
    load_asset: impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<(u64, BTreeMap<String, u64>)> {
    let cooked = cook_scene(scene, load_asset)?;
    let mut breakdown = BTreeMap::new();
    let project_len = cooked.project_bytes.len() as u64;
    breakdown.insert("project.json".to_owned(), project_len);
    let mut total = project_len;
    for (id, bytes) in &cooked.assets {
        let len = bytes.len() as u64;
        breakdown.insert(format!("assets/{id}"), len);
        total = total.saturating_add(len);
    }
    Ok((total, breakdown))
}

/// Checks whether `dir` looks like a directory previously created by `cook.build` or `package.build`.
fn is_existing_cook_or_package_dir(dir: &Path) -> bool {
    let manifest_path = dir.join("manifest.json");
    let Ok(meta) = manifest_path.symlink_metadata() else {
        return false;
    };
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return false;
    }
    let Ok(bytes) = fs::read(&manifest_path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    let has_version = obj.get("schema_version").and_then(Value::as_u64).is_some();
    let has_kind = matches!(
        obj.get("kind").and_then(Value::as_str),
        Some("cooked") | Some("package")
    );
    has_version && has_kind
}

/// Validates output directory path and overwrite constraints before staging.
pub(crate) fn check_output_dir(output: &Path, overwrite: bool, in_project: bool) -> Result<()> {
    if output.as_os_str().is_empty() || output.file_name().is_none() {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "output path needs a directory name",
        ));
    }
    if in_project {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "output directory must be outside the project folder",
        )
        .hint("choose a directory outside --project"));
    }
    match output.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot inspect output {}: {err}", output.display()),
        )),
        Ok(meta) if !meta.is_dir() => Err(Error::new(
            Code::CookOutputNotEmpty,
            "/output",
            format!(
                "output {} already exists and is not a directory",
                output.display()
            ),
        )
        .hint("choose a new directory path")),
        Ok(_) => {
            let is_empty = fs::read_dir(output)
                .map_err(|err| {
                    Error::new(
                        Code::ProjectIo,
                        "/output",
                        format!("cannot read output {}: {err}", output.display()),
                    )
                })?
                .next()
                .is_none();
            if is_empty {
                return Ok(());
            }
            if !overwrite {
                return Err(Error::new(
                    Code::CookOutputNotEmpty,
                    "/output",
                    format!("output directory {} is not empty", output.display()),
                )
                .hint("pass overwrite: true (only replaces an existing cooked/package directory) or choose a new path"));
            }
            if !is_existing_cook_or_package_dir(output) {
                return Err(Error::new(
                    Code::CookOutputNotEmpty,
                    "/output",
                    format!(
                        "refusing to overwrite {}: directory is not a cooked or packaged Formora output",
                        output.display()
                    ),
                )
                .hint("choose an empty directory or a previous cook.build/package.build output"));
            }
            Ok(())
        }
    }
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn temp_sibling(output: &Path, label: &str) -> PathBuf {
    let parent = parent_dir(output);
    let name = output.file_name().unwrap_or_default().to_string_lossy();
    let seq = NEXT_STAGE_ID.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{name}.{label}-{}-{seq}.tmp", std::process::id()))
}

fn write_file_sync(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create(path).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot create {}: {err}", path.display()),
        )
    })?;
    file.write_all(bytes).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot write {}: {err}", path.display()),
        )
    })?;
    file.sync_all().map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot sync {}: {err}", path.display()),
        )
    })?;
    Ok(())
}

/// Stages cooked files (and optional runner) into a sibling temp directory, writes `manifest.json`,
/// and atomically moves it into `output`. Cleans up temp files on any error.
pub(crate) fn commit_staged_output(
    output: &Path,
    overwrite: bool,
    kind: ManifestKind,
    target: &str,
    runner: Option<(&str, &[u8])>,
    cooked: &CookedData,
) -> Result<(Manifest, String)> {
    let parent = parent_dir(output);
    if !parent.is_dir() {
        fs::create_dir_all(parent).map_err(|err| {
            Error::new(
                Code::ProjectIo,
                "/output",
                format!("cannot create parent directory {}: {err}", parent.display()),
            )
        })?;
    }
    let stage = temp_sibling(output, "stage");
    fs::create_dir(&stage).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot create staging directory {}: {err}", stage.display()),
        )
    })?;

    let write_res = (|| -> Result<(Manifest, String)> {
        let mut files: Vec<ManifestFile> = Vec::new();

        // project.json
        write_file_sync(&stage.join("project.json"), &cooked.project_bytes)?;
        files.push(ManifestFile {
            path: "project.json".to_owned(),
            bytes: cooked.project_bytes.len() as u64,
            sha256: sha256_hex(&cooked.project_bytes),
        });

        // assets/<sha256>
        if !cooked.assets.is_empty() {
            let assets_dir = stage.join("assets");
            fs::create_dir(&assets_dir).map_err(|err| {
                Error::new(
                    Code::ProjectIo,
                    "/output",
                    format!("cannot create assets directory: {err}"),
                )
            })?;
            for (id, bytes) in &cooked.assets {
                let rel = format!("assets/{id}");
                write_file_sync(&assets_dir.join(id.to_string()), bytes)?;
                files.push(ManifestFile {
                    path: rel,
                    bytes: bytes.len() as u64,
                    sha256: id.to_string(),
                });
            }
        }

        // Optional runner executable.
        let runner_name = if let Some((name, bytes)) = runner {
            let runner_path = stage.join(name);
            write_file_sync(&runner_path, bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perms = fs::Permissions::from_mode(0o755);
                fs::set_permissions(&runner_path, perms).map_err(|err| {
                    Error::new(
                        Code::ProjectIo,
                        "/output",
                        format!("cannot set executable permissions on {name}: {err}"),
                    )
                })?;
            }
            files.push(ManifestFile {
                path: name.to_owned(),
                bytes: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            });
            Some(name.to_owned())
        } else {
            None
        };

        files.sort_by(|a, b| a.path.cmp(&b.path));
        let manifest = Manifest {
            schema_version: COOK_SCHEMA_VERSION,
            kind,
            runtime_version: env!("CARGO_PKG_VERSION").to_owned(),
            target: target.to_owned(),
            runner: runner_name,
            files,
        };
        let manifest_bytes = manifest_to_bytes(&manifest)?;
        let manifest_sha256 = sha256_hex(&manifest_bytes);
        write_file_sync(&stage.join("manifest.json"), &manifest_bytes)?;
        Ok((manifest, manifest_sha256))
    })();

    let (manifest, manifest_sha256) = match write_res {
        Ok(ok) => ok,
        Err(err) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(err);
        }
    };

    // Swap staged directory into output safely.
    let had_existing = output.symlink_metadata().is_ok();
    if had_existing {
        let backup = temp_sibling(output, "backup");
        if overwrite
            || fs::read_dir(output)
                .map(|mut i| i.next().is_none())
                .unwrap_or(false)
        {
            if let Err(err) = fs::rename(output, &backup) {
                let _ = fs::remove_dir_all(&stage);
                return Err(Error::new(
                    Code::ProjectIo,
                    "/output",
                    format!("cannot replace {}: {err}", output.display()),
                ));
            }
            if let Err(err) = fs::rename(&stage, output) {
                let _ = fs::rename(&backup, output);
                let _ = fs::remove_dir_all(&stage);
                return Err(Error::new(
                    Code::ProjectIo,
                    "/output",
                    format!("cannot move output into {}: {err}", output.display()),
                ));
            }
            let _ = fs::remove_dir_all(&backup);
        } else {
            let _ = fs::remove_dir_all(&stage);
            return Err(Error::new(
                Code::CookOutputNotEmpty,
                "/output",
                format!("output directory {} is not empty", output.display()),
            ));
        }
    } else if let Err(err) = fs::rename(&stage, output) {
        let _ = fs::remove_dir_all(&stage);
        return Err(Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot move output into {}: {err}", output.display()),
        ));
    }

    Ok((manifest, manifest_sha256))
}

/// Cooks `scene` into `output` for `target`.
pub fn build_cooked(
    scene: &Scene,
    load_asset: impl Fn(&AssetId) -> Result<Arc<[u8]>>,
    target: &str,
    output: &Path,
    overwrite: bool,
    in_project: bool,
) -> Result<CookSummary> {
    let target = validate_target(target)?;
    check_output_dir(output, overwrite, in_project)?;
    let cooked = cook_scene(scene, load_asset)?;
    let (manifest, manifest_sha256) = commit_staged_output(
        output,
        overwrite,
        ManifestKind::Cooked,
        target,
        None,
        &cooked,
    )?;
    let total_bytes: u64 = manifest.files.iter().map(|f| f.bytes).sum();
    Ok(CookSummary {
        target: target.to_owned(),
        output: output.to_string_lossy().into_owned(),
        manifest: "manifest.json".to_owned(),
        runtime_version: manifest.runtime_version,
        files: manifest.files.len(),
        bytes: total_bytes,
        pruned_meshes: cooked.pruned_meshes,
        pruned_materials: cooked.pruned_materials,
        pruned_textures: cooked.pruned_textures,
        pruned_scripts: cooked.pruned_scripts,
        manifest_sha256,
    })
}
