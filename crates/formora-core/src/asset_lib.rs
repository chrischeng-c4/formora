//! Asset libraries, read-only cross-project links, deep-copy append, dependency traversal,
//! and asset checks. See `docs/asset-library.md`.
use crate::error::{Code, Error, quoted};
use crate::files::same_file;
use crate::json::pointer;
use crate::mesh::MeshHandle;
use crate::operation::{EditContext, Operation, QueryContext, Result, Warning};
use crate::project::{AssetId, MAX_ASSET_BYTES, MAX_DOCUMENT_BYTES, document};
use crate::references::{self, Named};
use crate::scene::{
    self, Collection, Entity, EntityKind, Geometry, Material, Scene, Transform, check_new_id, fail,
    valid_id,
};
use crate::transforms::{EulerOrder, from_euler};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

/// Maximum depth for transitive library/dependency traversal and cycle detection.
pub const MAX_DEP_DEPTH: usize = 32;
/// Default page size for `asset.search`.
pub const DEFAULT_SEARCH_LIMIT: usize = 100;
/// Maximum page size for `asset.search`.
pub const MAX_SEARCH_LIMIT: usize = 1000;
/// Maximum number of sibling `.formora` projects scanned during reverse `asset.deps`.
pub const MAX_REVERSE_SCAN_PROJECTS: usize = 256;
/// Maximum byte length of a `--naming` regex pattern.
pub const MAX_PATTERN_BYTES: usize = 256;
/// Maximum number of NFA states compiled for a `--naming` regex pattern.
pub const MAX_NFA_STATES: usize = 512;
/// Maximum asset entries examined in a single recursive hash/copy closure.
const MAX_CLOSURE_ITEMS: usize = 10_000;

/// A registered external `.formora` asset library project folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssetLibrary {
    /// Path relative to the current `.formora` project folder, always normalized with `/`.
    pub path: String,
}

/// Kind of reusable asset inside a `.formora` project.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Entity,
    Mesh,
    Material,
    Collection,
}

impl AssetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entity => "entity",
            Self::Mesh => "mesh",
            Self::Material => "material",
            Self::Collection => "collection",
        }
    }

    pub fn tag_key(self, id: &str) -> String {
        format!("{}/{id}", self.as_str())
    }
}

/// Allowed override fields on a linked asset (`transform`, `material`, `visible`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssetOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<Transform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
}

impl AssetOverrides {
    pub fn is_empty(&self) -> bool {
        self.transform.is_none() && self.material.is_none() && self.visible.is_none()
    }
}

/// A read-only link from a local ID to an asset in an external library project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetLink {
    pub library: String,
    pub source_id: String,
    pub kind: AssetKind,
    pub sha256: String,
    pub cache_asset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<AssetOverrides>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub tags: BTreeSet<String>,
}

/// Validate `asset_libraries`, `asset_links`, and `asset_tags` stored on a `Scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (name, lib) in &scene.asset_libraries {
        if !valid_id(name) {
            return fail(format!("invalid asset library name: {name}"));
        }
        if lib.path.trim().is_empty() {
            return fail(format!("asset library path cannot be empty: {name}"));
        }
        if lib.path.contains('\\') {
            return fail(format!(
                "asset library path must use '/' separators: {name}"
            ));
        }
    }
    for (id, link) in &scene.asset_links {
        if !valid_id(id) {
            return fail(format!("invalid asset link ID: {id}"));
        }
        if !valid_id(&link.library) {
            return fail(format!("invalid asset link library name: {id}"));
        }
        if !valid_id(&link.source_id) {
            return fail(format!("invalid asset link source ID: {id}"));
        }
        if link.sha256.parse::<AssetId>().is_err() {
            return fail(format!("invalid asset link sha256: {id}"));
        }
        if link.cache_asset.parse::<AssetId>().is_err() {
            return fail(format!("invalid asset link cache_asset: {id}"));
        }
        if let Some(overrides) = &link.overrides {
            if let Some(mat) = &overrides.material {
                if !valid_id(mat) {
                    return fail(format!("invalid override material ID: {id}"));
                }
            }
        }
    }
    for (key, tags) in &scene.asset_tags {
        let Some((kind_str, id)) = key.split_once('/') else {
            return fail(format!("invalid asset tag key: {key}"));
        };
        if !matches!(kind_str, "entity" | "mesh" | "material" | "collection") || !valid_id(id) {
            return fail(format!("invalid asset tag key: {key}"));
        }
        if tags.iter().any(|t| t.trim().is_empty()) {
            return fail(format!("empty tag in asset_tags: {key}"));
        }
    }
    Ok(())
}

/// Update `asset_tags` keys and `asset_links` keys when an item is renamed.
pub(crate) fn rename_ids(scene: &mut Scene, kind: AssetKind, renames: &BTreeMap<String, String>) {
    if renames.is_empty() {
        return;
    }
    let prefix = format!("{}/", kind.as_str());
    let mut moved_tags = Vec::new();
    for (old_id, new_id) in renames {
        let old_key = format!("{prefix}{old_id}");
        if let Some(tags) = scene.asset_tags.remove(&old_key) {
            moved_tags.push((format!("{prefix}{new_id}"), tags));
        }
    }
    for (new_key, tags) in moved_tags {
        scene.asset_tags.insert(new_key, tags);
    }

    let mut moved_links = Vec::new();
    for (old_id, new_id) in renames {
        if scene
            .asset_links
            .get(old_id)
            .is_some_and(|link| link.kind == kind)
        {
            if let Some(link) = scene.asset_links.remove(old_id) {
                moved_links.push((new_id.clone(), link));
            }
        }
    }
    for (new_id, link) in moved_links {
        scene.asset_links.insert(new_id, link);
    }
}

// ---- operations registration ----

pub(crate) fn operations() -> Vec<Operation> {
    let add_lib = || {
        (
            "asset.add_library",
            json!({"name": "props", "path": "../props.formora"}),
        )
    };
    let link_chair = || {
        (
            "asset.link",
            json!({"library": "props", "id": "chair", "as": "chair1"}),
        )
    };
    vec![
        Operation::edit(
            "asset.add_library",
            "Register another .formora project folder as a named asset library",
            add_library,
        )
        .example(json!({"name": "props", "path": "../props.formora"})),
        Operation::query(
            "asset.search",
            "Search assets in the project or a registered library by name, kind and tag",
            search,
        )
        .example_after(
            [add_lib()],
            json!({"library": "props", "kind": "entity", "limit": 50}),
        ),
        Operation::edit(
            "asset.link",
            "Create a read-only link to an external library asset with optional overrides",
            link_asset,
        )
        .example_after(
            [add_lib()],
            json!({"library": "props", "id": "chair", "as": "chair1"}),
        ),
        Operation::edit(
            "asset.append",
            "Deep-copy an external library asset and its dependencies as local items",
            append_asset,
        )
        .example_after(
            [add_lib()],
            json!({"library": "props", "id": "chair", "as": "chair_copy"}),
        ),
        Operation::query(
            "asset.deps",
            "List forward or reverse asset dependencies across linked projects",
            deps,
        )
        .example_after(
            [add_lib(), link_chair()],
            json!({"id": "chair1", "direction": "forward", "depth": 8}),
        ),
        Operation::edit(
            "asset.relink",
            "Update a library path, retarget a link ID, or accept upstream source changes",
            relink,
        )
        .example_after(
            [add_lib(), link_chair()],
            json!({"library": "props", "accept_changes": true}),
        ),
        Operation::query(
            "asset.check",
            "Check libraries, links, hashes, cycles, unused assets and naming rules",
            check,
        )
        .unchecked()
        .example_after([add_lib(), link_chair()], json!({})),
    ]
}

// ---- path & read-only library helpers ----

fn normalize_slashes(path: &str) -> String {
    path.replace('\\', "/")
}

fn canonicalize_dir(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok().filter(|p| p.is_dir())
}

/// Compute a portable relative path from `base_dir` to `target_dir`, joined strictly with `/`.
fn relative_slash_path(base_dir: &Path, target_dir: &Path) -> String {
    let base = canonicalize_dir(base_dir).unwrap_or_else(|| base_dir.to_path_buf());
    let target = canonicalize_dir(target_dir).unwrap_or_else(|| target_dir.to_path_buf());
    let base_parts: Vec<Component<'_>> = base.components().collect();
    let target_parts: Vec<Component<'_>> = target.components().collect();

    let mut common = 0usize;
    while common < base_parts.len()
        && common < target_parts.len()
        && base_parts[common] == target_parts[common]
    {
        common += 1;
    }

    // Different prefixes (e.g. Windows drive letters): fall back to slash-normalized absolute path.
    if common == 0 && base_parts.first() != target_parts.first() {
        return normalize_slashes(&target.to_string_lossy());
    }

    let mut out = Vec::new();
    for part in &base_parts[common..] {
        if matches!(part, Component::Normal(_)) {
            out.push("..".to_owned());
        }
    }
    for part in &target_parts[common..] {
        match part {
            Component::Normal(s) => out.push(s.to_string_lossy().into_owned()),
            Component::ParentDir => out.push("..".to_owned()),
            Component::CurDir => {}
            _ => {}
        }
    }
    if out.is_empty() {
        ".".to_owned()
    } else {
        out.join("/")
    }
}

fn resolve_stored_library(project_dir: &Path, stored: &str) -> PathBuf {
    let normalized = normalize_slashes(stored);
    let candidate = Path::new(&normalized);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        project_dir.join(candidate)
    }
}

fn resolve_library_input(project_dir: &Path, raw: &str, path_ptr: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::new(
            Code::AssetLibraryNotFound,
            path_ptr,
            "library path must not be empty",
        ));
    }
    let input_path = Path::new(trimmed);
    let candidate = if input_path.is_absolute() {
        input_path.to_path_buf()
    } else {
        let rel_to_project = project_dir.join(input_path);
        if rel_to_project.join(document::NAME).is_file() {
            rel_to_project
        } else if input_path.join(document::NAME).is_file() {
            input_path.to_path_buf()
        } else {
            rel_to_project
        }
    };
    let doc_path = candidate.join(document::NAME);
    if !candidate.is_dir() || !doc_path.is_file() {
        return Err(Error::new(
            Code::AssetLibraryNotFound,
            path_ptr,
            format!("no .formora project found at {}", quoted(trimmed)),
        )
        .hint("pass the path to an existing .formora project folder"));
    }
    canonicalize_dir(&candidate).ok_or_else(|| {
        Error::new(
            Code::AssetLibraryNotFound,
            path_ptr,
            format!("cannot resolve library path {}", quoted(trimmed)),
        )
    })
}

fn read_file_bounded(path: &Path, limit: u64) -> std::result::Result<Vec<u8>, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    if meta.len() > limit {
        return Err(format!("file exceeds {limit} bytes"));
    }
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    let read = file
        .take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if read as u64 > limit {
        return Err(format!("file exceeds {limit} bytes"));
    }
    Ok(buf)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Read-only view of a `.formora` project loaded without locks or side effects.
#[derive(Clone)]
struct RawLibrary {
    canonical: PathBuf,
    entities: BTreeMap<String, Entity>,
    materials: BTreeMap<String, Material>,
    mesh_assets: BTreeMap<String, String>,
    collections: BTreeMap<String, Collection>,
    asset_libraries: BTreeMap<String, AssetLibrary>,
    asset_links: BTreeMap<String, AssetLink>,
    asset_tags: BTreeMap<String, BTreeSet<String>>,
}

impl RawLibrary {
    fn from_dir(dir: &Path) -> std::result::Result<Self, String> {
        let canonical = canonicalize_dir(dir).ok_or_else(|| "folder does not exist".to_owned())?;
        let bytes = read_file_bounded(&canonical.join(document::NAME), MAX_DOCUMENT_BYTES)?;
        let doc: Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("invalid JSON: {e}"))?;
        let Some(obj) = doc.as_object() else {
            return Err("project.json is not an object".to_owned());
        };
        let entities = obj
            .get("entities")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| format!("invalid entities: {e}"))?
            .unwrap_or_default();
        let materials = obj
            .get("materials")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| format!("invalid materials: {e}"))?
            .unwrap_or_default();
        let collections = obj
            .get("collections")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| format!("invalid collections: {e}"))?
            .unwrap_or_default();
        let asset_libraries = obj
            .get("asset_libraries")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| format!("invalid asset_libraries: {e}"))?
            .unwrap_or_default();
        let asset_links = obj
            .get("asset_links")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| format!("invalid asset_links: {e}"))?
            .unwrap_or_default();
        let asset_tags = obj
            .get("asset_tags")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| format!("invalid asset_tags: {e}"))?
            .unwrap_or_default();

        let mut mesh_assets = BTreeMap::new();
        if let Some(map) = obj.get("mesh_assets").and_then(Value::as_object) {
            for (id, entry) in map {
                if let Some(sha) = entry.get("asset").and_then(Value::as_str) {
                    mesh_assets.insert(id.clone(), sha.to_owned());
                }
            }
        }
        Ok(Self {
            canonical,
            entities,
            materials,
            mesh_assets,
            collections,
            asset_libraries,
            asset_links,
            asset_tags,
        })
    }

    fn from_scene(folder: &Path, scene: &Scene) -> Self {
        let canonical = canonicalize_dir(folder).unwrap_or_else(|| folder.to_path_buf());
        let mesh_assets = scene
            .mesh_assets
            .iter()
            .map(|(k, v)| (k.clone(), v.id().to_string()))
            .collect();
        Self {
            canonical,
            entities: scene.entities.clone(),
            materials: scene.materials.clone(),
            mesh_assets,
            collections: scene.collections.clone(),
            asset_libraries: scene.asset_libraries.clone(),
            asset_links: scene.asset_links.clone(),
            asset_tags: scene.asset_tags.clone(),
        }
    }

    fn resolve_kind(&self, id: &str, requested: Option<AssetKind>) -> Option<AssetKind> {
        if let Some(kind) = requested {
            return self.has_item(kind, id).then_some(kind);
        }
        [
            AssetKind::Entity,
            AssetKind::Mesh,
            AssetKind::Material,
            AssetKind::Collection,
        ]
        .into_iter()
        .find(|&kind| self.has_item(kind, id))
    }

    fn has_item(&self, kind: AssetKind, id: &str) -> bool {
        match kind {
            AssetKind::Entity => self.entities.contains_key(id),
            AssetKind::Mesh => self.mesh_assets.contains_key(id),
            AssetKind::Material => self.materials.contains_key(id),
            AssetKind::Collection => self.collections.contains_key(id),
        }
    }

    fn tags_for(&self, kind: AssetKind, id: &str) -> BTreeSet<String> {
        let mut tags = self
            .asset_tags
            .get(&kind.tag_key(id))
            .cloned()
            .unwrap_or_default();
        if let Some(link) = self.asset_links.get(id) {
            if link.kind == kind {
                tags.extend(link.tags.iter().cloned());
            }
        }
        tags
    }

    fn read_raw_asset(&self, sha: &str) -> std::result::Result<(Vec<u8>, bool), String> {
        if sha.parse::<AssetId>().is_err() {
            return Err("invalid asset SHA-256".to_owned());
        }
        let path = self.canonical.join("assets").join(sha);
        let bytes = read_file_bounded(&path, MAX_ASSET_BYTES)?;
        let ok = sha256_hex(&bytes) == sha;
        Ok((bytes, ok))
    }

    fn resolve_library_dir(&self, name: &str) -> Option<PathBuf> {
        let lib = self.asset_libraries.get(name)?;
        Some(resolve_stored_library(&self.canonical, &lib.path))
    }
}

fn check_library_cycle(
    current_dir: &Path,
    libraries: &BTreeMap<String, AssetLibrary>,
    error_path: &str,
) -> Result<()> {
    let root = canonicalize_dir(current_dir).unwrap_or_else(|| current_dir.to_path_buf());
    for (name, lib) in libraries {
        let target = resolve_stored_library(&root, &lib.path);
        if same_file(&root, &target) {
            return Err(Error::new(
                Code::AssetCycle,
                error_path,
                format!(
                    "asset library {} refers to the current project",
                    quoted(name)
                ),
            )
            .hint("remove the circular library reference"));
        }
        let mut stack = vec![root.clone()];
        check_library_dfs(&target, &mut stack, 1, error_path)?;
    }
    Ok(())
}

fn check_library_dfs(
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    depth: usize,
    error_path: &str,
) -> Result<()> {
    if depth > MAX_DEP_DEPTH {
        return Err(Error::new(
            Code::AssetCycle,
            error_path,
            format!("asset library dependency depth exceeded limit {MAX_DEP_DEPTH}"),
        )
        .hint("break deep or circular library chains"));
    }
    let Some(canonical) = canonicalize_dir(dir) else {
        return Ok(());
    };
    if stack.iter().any(|p| p == &canonical) {
        return Err(Error::new(
            Code::AssetCycle,
            error_path,
            format!(
                "circular asset library dependency involving {}",
                quoted(&canonical.to_string_lossy())
            ),
        )
        .hint("libraries cannot reference each other in a cycle"));
    }
    let Ok(raw) = RawLibrary::from_dir(&canonical) else {
        return Ok(());
    };
    stack.push(canonical.clone());
    for lib in raw.asset_libraries.values() {
        let next = resolve_stored_library(&canonical, &lib.path);
        check_library_dfs(&next, stack, depth + 1, error_path)?;
    }
    stack.pop();
    Ok(())
}

// ---- canonical asset closure & hashing ----

#[derive(Default)]
struct AssetClosure {
    entities: BTreeMap<String, Entity>,
    materials: BTreeMap<String, Material>,
    mesh_assets: BTreeMap<String, String>,
    mesh_blobs: BTreeMap<String, Vec<u8>>,
    collections: BTreeMap<String, Collection>,
    blob_hash_mismatch: Option<String>,
    missing_blob: Option<String>,
}

impl AssetClosure {
    fn collect(lib: &RawLibrary, kind: AssetKind, id: &str, strict_blobs: bool) -> Result<Self> {
        let mut closure = Self::default();
        let mut visited = BTreeSet::new();
        closure.visit(lib, kind, id, &mut visited, 0, strict_blobs)?;
        Ok(closure)
    }

    fn visit(
        &mut self,
        lib: &RawLibrary,
        kind: AssetKind,
        id: &str,
        visited: &mut BTreeSet<(AssetKind, String)>,
        depth: usize,
        strict_blobs: bool,
    ) -> Result<()> {
        if depth > MAX_DEP_DEPTH {
            return Err(Error::new(
                Code::AssetCycle,
                "/id",
                format!("asset dependency depth exceeded limit {MAX_DEP_DEPTH}"),
            ));
        }
        if visited.len() >= MAX_CLOSURE_ITEMS {
            return Err(Error::new(
                Code::LimitExceeded,
                "/id",
                format!("asset closure exceeded {MAX_CLOSURE_ITEMS} items"),
            ));
        }
        if !visited.insert((kind, id.to_owned())) {
            return Ok(());
        }
        match kind {
            AssetKind::Entity => {
                let entity = lib.entities.get(id).ok_or_else(|| {
                    Error::new(
                        Code::AssetNotFound,
                        "/id",
                        format!("entity {} does not exist in library", quoted(id)),
                    )
                })?;
                self.entities.insert(id.to_owned(), entity.clone());
                match &entity.content {
                    EntityKind::Mesh { geometry, material } => {
                        if let Geometry::Asset { id: mesh_id } = geometry {
                            self.visit(
                                lib,
                                AssetKind::Mesh,
                                mesh_id,
                                visited,
                                depth + 1,
                                strict_blobs,
                            )?;
                        }
                        if let Some(mat_id) = material {
                            self.visit(
                                lib,
                                AssetKind::Material,
                                mat_id,
                                visited,
                                depth + 1,
                                strict_blobs,
                            )?;
                        }
                    }
                    EntityKind::Instance { collection } => {
                        self.visit(
                            lib,
                            AssetKind::Collection,
                            collection,
                            visited,
                            depth + 1,
                            strict_blobs,
                        )?;
                    }
                    EntityKind::Empty | EntityKind::Camera { .. } | EntityKind::Light { .. } => {}
                }
            }
            AssetKind::Mesh => {
                let sha = lib.mesh_assets.get(id).ok_or_else(|| {
                    Error::new(
                        Code::AssetNotFound,
                        "/id",
                        format!("mesh {} does not exist in library", quoted(id)),
                    )
                })?;
                if sha.parse::<AssetId>().is_err() {
                    if strict_blobs {
                        return Err(Error::new(
                            Code::ProjectCorrupt,
                            format!("/mesh_assets/{id}/asset"),
                            format!("source mesh asset {} has an invalid SHA-256", quoted(id)),
                        ));
                    }
                    if self.blob_hash_mismatch.is_none() {
                        self.blob_hash_mismatch = Some(format!(
                            "source mesh asset {} has an invalid SHA-256",
                            quoted(id)
                        ));
                    }
                    return Ok(());
                }
                self.mesh_assets.insert(id.to_owned(), sha.clone());
                match lib.read_raw_asset(sha) {
                    Ok((bytes, hash_ok)) => {
                        if !hash_ok {
                            if strict_blobs {
                                return Err(Error::new(
                                    Code::ProjectCorrupt,
                                    format!("/assets/{sha}"),
                                    format!(
                                        "source mesh asset {} does not match its SHA-256",
                                        quoted(id)
                                    ),
                                ));
                            }
                            if self.blob_hash_mismatch.is_none() {
                                self.blob_hash_mismatch = Some(format!(
                                    "source asset file assets/{sha} for mesh {} has a modified SHA-256",
                                    quoted(id)
                                ));
                            }
                        }
                        // Inspect material slots inside valid mesh bytes.
                        if hash_ok {
                            if let Ok(mesh) = crate::mesh::from_bytes(&bytes) {
                                for mat_id in mesh.material_slots.iter().flatten() {
                                    if lib.materials.contains_key(mat_id) {
                                        self.visit(
                                            lib,
                                            AssetKind::Material,
                                            mat_id,
                                            visited,
                                            depth + 1,
                                            strict_blobs,
                                        )?;
                                    }
                                }
                            }
                        }
                        self.mesh_blobs.insert(sha.clone(), bytes);
                    }
                    Err(err) => {
                        if strict_blobs {
                            return Err(Error::new(
                                Code::ProjectCorrupt,
                                format!("/assets/{sha}"),
                                format!("cannot read source mesh asset {}: {err}", quoted(id)),
                            ));
                        }
                        if self.missing_blob.is_none() {
                            self.missing_blob = Some(format!(
                                "source asset file assets/{sha} for mesh {} is missing: {err}",
                                quoted(id)
                            ));
                        }
                    }
                }
            }
            AssetKind::Material => {
                let mat = lib.materials.get(id).ok_or_else(|| {
                    Error::new(
                        Code::AssetNotFound,
                        "/id",
                        format!("material {} does not exist in library", quoted(id)),
                    )
                })?;
                self.materials.insert(id.to_owned(), mat.clone());
            }
            AssetKind::Collection => {
                let col = lib.collections.get(id).ok_or_else(|| {
                    Error::new(
                        Code::AssetNotFound,
                        "/id",
                        format!("collection {} does not exist in library", quoted(id)),
                    )
                })?;
                self.collections.insert(id.to_owned(), col.clone());
                for member in &col.entities {
                    self.visit(
                        lib,
                        AssetKind::Entity,
                        member,
                        visited,
                        depth + 1,
                        strict_blobs,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn canonical_json(&self, root_kind: AssetKind, root_id: &str) -> Value {
        let mut blobs_map = Map::new();
        for (sha, bytes) in &self.mesh_blobs {
            blobs_map.insert(sha.clone(), json!(sha256_hex(bytes)));
        }
        let mut v = json!({
            "root_kind": root_kind,
            "root_id": root_id,
            "entities": self.entities,
            "materials": self.materials,
            "mesh_assets": self.mesh_assets,
            "mesh_blob_hashes": Value::Object(blobs_map),
            "collections": self.collections,
        });
        v.sort_all_objects();
        v
    }

    fn canonical_sha256(&self, root_kind: AssetKind, root_id: &str) -> String {
        let v = self.canonical_json(root_kind, root_id);
        let bytes = serde_json::to_vec(&v).unwrap_or_default();
        sha256_hex(&bytes)
    }

    fn snapshot_bytes(&self, root_kind: AssetKind, root_id: &str) -> Vec<u8> {
        let v = self.canonical_json(root_kind, root_id);
        serde_json::to_vec(&v).unwrap_or_default()
    }
}

fn pick_unique_id<F>(base: &str, mut is_taken: F) -> String
where
    F: FnMut(&str) -> bool,
{
    if !is_taken(base) {
        return base.to_owned();
    }
    for i in 2..=100_000_usize {
        let suffix = format!("_{i}");
        let max_base = 128usize.saturating_sub(suffix.len());
        let stem = if base.len() > max_base {
            &base[..max_base]
        } else {
            base
        };
        let candidate = format!("{stem}{suffix}");
        if !is_taken(&candidate) {
            return candidate;
        }
    }
    format!("{base}_dup")
}

#[derive(Default, Serialize, JsonSchema)]
struct CopiedCounts {
    entities: usize,
    meshes: usize,
    materials: usize,
    collections: usize,
    assets: usize,
}

/// Copy closure items into `cx.scene_mut()` and binary blobs into `cx.add_asset(...)`.
/// Returns `(final_root_local_id, copied_counts)`.
fn materialize_closure(
    cx: &mut EditContext,
    closure: &AssetClosure,
    root_kind: AssetKind,
    root_id: &str,
    local_root_id: &str,
    overrides: Option<&AssetOverrides>,
    reuse_identical_deps: bool,
) -> Result<(String, CopiedCounts)> {
    let mut counts = CopiedCounts::default();

    // 1. Build mesh handles (project save writes each unique canonical blob once).
    let mut mesh_handles: BTreeMap<String, MeshHandle> = BTreeMap::new();
    for (src_mesh_id, sha) in &closure.mesh_assets {
        let Some(bytes) = closure.mesh_blobs.get(sha) else {
            return Err(Error::new(
                Code::ProjectCorrupt,
                format!("/assets/{sha}"),
                format!("missing binary bytes for mesh {}", quoted(src_mesh_id)),
            ));
        };
        let handle = if bytes.starts_with(b"FORMESH\0") || bytes.starts_with(b"FORASST\0") {
            let (topo, rest) = crate::mesh::topology_from_bytes(bytes).map_err(|e| {
                Error::new(
                    Code::ProjectCorrupt,
                    format!("/assets/{sha}"),
                    format!("invalid mesh asset {}: {}", quoted(src_mesh_id), e.0),
                )
            })?;
            MeshHandle::from_topology(topo, rest)
        } else {
            let mesh = crate::mesh::from_bytes(bytes).map_err(|e| {
                Error::new(
                    Code::ProjectCorrupt,
                    format!("/assets/{sha}"),
                    format!("invalid mesh asset {}: {}", quoted(src_mesh_id), e.0),
                )
            })?;
            MeshHandle::from(mesh)
        };
        mesh_handles.insert(src_mesh_id.clone(), handle);
        counts.assets += 1;
    }

    // 2. Materials mapping.
    let mut mat_map: BTreeMap<String, String> = BTreeMap::new();
    for (src_mat_id, mat) in &closure.materials {
        let desired = if root_kind == AssetKind::Material && src_mat_id == root_id {
            local_root_id.to_owned()
        } else {
            src_mat_id.clone()
        };
        let scene = cx.scene();
        let target_id = if root_kind == AssetKind::Material && src_mat_id == root_id {
            desired
        } else if reuse_identical_deps && scene.materials.get(&desired) == Some(mat) {
            mat_map.insert(src_mat_id.clone(), desired.clone());
            continue;
        } else {
            pick_unique_id(&desired, |id| scene.materials.contains_key(id))
        };
        mat_map.insert(src_mat_id.clone(), target_id.clone());
        cx.scene_mut().materials.insert(target_id, mat.clone());
        counts.materials += 1;
    }

    // 3. Meshes mapping (rewrite material slots if remapped).
    let mut mesh_map: BTreeMap<String, String> = BTreeMap::new();
    for (src_mesh_id, handle) in &mesh_handles {
        let desired = if root_kind == AssetKind::Mesh && src_mesh_id == root_id {
            local_root_id.to_owned()
        } else {
            src_mesh_id.clone()
        };
        let scene = cx.scene();
        let target_id = if root_kind == AssetKind::Mesh && src_mesh_id == root_id {
            desired
        } else if reuse_identical_deps
            && scene
                .mesh_assets
                .get(&desired)
                .is_some_and(|existing| existing.id() == handle.id())
        {
            mesh_map.insert(src_mesh_id.clone(), desired.clone());
            continue;
        } else {
            pick_unique_id(&desired, |id| scene.mesh_assets.contains_key(id))
        };
        let mut mesh_copy = handle.get()?.clone();
        let mut slot_changed = false;
        for slot in mesh_copy.material_slots.iter_mut().flatten() {
            if let Some(mapped) = mat_map.get(slot.as_str()) {
                if mapped != slot {
                    slot.clone_from(mapped);
                    slot_changed = true;
                }
            }
        }
        let final_handle = if slot_changed {
            MeshHandle::from(mesh_copy)
        } else {
            handle.clone()
        };
        mesh_map.insert(src_mesh_id.clone(), target_id.clone());
        cx.scene_mut().mesh_assets.insert(target_id, final_handle);
        counts.meshes += 1;
    }

    // 4. Entities mapping (two pass for parents & collections).
    let mut entity_map: BTreeMap<String, String> = BTreeMap::new();
    for src_ent_id in closure.entities.keys() {
        let desired = if root_kind == AssetKind::Entity && src_ent_id == root_id {
            local_root_id.to_owned()
        } else {
            src_ent_id.clone()
        };
        let scene = cx.scene();
        let target_id = if root_kind == AssetKind::Entity && src_ent_id == root_id {
            desired
        } else {
            pick_unique_id(&desired, |id| {
                scene.entities.contains_key(id) || entity_map.values().any(|v| v == id)
            })
        };
        entity_map.insert(src_ent_id.clone(), target_id);
    }

    // 5. Collections mapping.
    let mut col_map: BTreeMap<String, String> = BTreeMap::new();
    for src_col_id in closure.collections.keys() {
        let desired = if root_kind == AssetKind::Collection && src_col_id == root_id {
            local_root_id.to_owned()
        } else {
            src_col_id.clone()
        };
        let scene = cx.scene();
        let target_id = if root_kind == AssetKind::Collection && src_col_id == root_id {
            desired
        } else {
            pick_unique_id(&desired, |id| {
                scene.collections.contains_key(id) || col_map.values().any(|v| v == id)
            })
        };
        col_map.insert(src_col_id.clone(), target_id);
    }

    // Insert entities with rewritten references and root overrides.
    for (src_ent_id, src_ent) in &closure.entities {
        let target_id = entity_map
            .get(src_ent_id)
            .cloned()
            .unwrap_or_else(|| src_ent_id.clone());
        let mut ent = src_ent.clone();
        // Keep root entity at root level unless its parent is also in the closure.
        ent.parent = ent.parent.and_then(|p| entity_map.get(&p).cloned());
        match &mut ent.content {
            EntityKind::Mesh { geometry, material } => {
                if let Geometry::Asset { id: mesh_id } = geometry {
                    if let Some(mapped) = mesh_map.get(mesh_id.as_str()) {
                        mesh_id.clone_from(mapped);
                    }
                }
                if let Some(mat_id) = material {
                    if let Some(mapped) = mat_map.get(mat_id.as_str()) {
                        mat_id.clone_from(mapped);
                    }
                }
            }
            EntityKind::Instance { collection } => {
                if let Some(mapped) = col_map.get(collection.as_str()) {
                    collection.clone_from(mapped);
                }
            }
            EntityKind::Empty | EntityKind::Camera { .. } | EntityKind::Light { .. } => {}
        }

        if root_kind == AssetKind::Entity && src_ent_id == root_id {
            if let Some(ovr) = overrides {
                if let Some(transform) = &ovr.transform {
                    ent.transform = transform.clone();
                }
                if let Some(mat_id) = &ovr.material {
                    if let EntityKind::Mesh { material, .. } = &mut ent.content {
                        *material = Some(mat_id.clone());
                    } else {
                        return Err(Error::new(
                            Code::AssetOverrideUnsupported,
                            "/overrides/material",
                            "material override applies only to mesh entities",
                        ));
                    }
                }
            }
        }
        cx.scene_mut().entities.insert(target_id, ent);
        counts.entities += 1;
    }

    // Insert collections with rewritten member entity IDs.
    for (src_col_id, src_col) in &closure.collections {
        let target_id = col_map
            .get(src_col_id)
            .cloned()
            .unwrap_or_else(|| src_col_id.clone());
        let entities = src_col
            .entities
            .iter()
            .filter_map(|m| entity_map.get(m).cloned())
            .collect();
        cx.scene_mut().collections.insert(
            target_id,
            Collection {
                entities,
                visible: src_col.visible,
            },
        );
        counts.collections += 1;
    }

    Ok((local_root_id.to_owned(), counts))
}

fn parse_transform_override(base: &Transform, value: &Value, path: &str) -> Result<Transform> {
    // Full Transform JSON? Try strict deserialization first.
    if let Ok(full) = serde_json::from_value::<Transform>(value.clone()) {
        return Ok(full);
    }
    let Some(obj) = value.as_object() else {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            "transform override must be a JSON object",
        ));
    };
    let mut out = base.clone();
    let mut saw_rot = false;
    let mut saw_euler = false;
    for (key, val) in obj {
        match key.as_str() {
            "translation" => {
                out.translation = serde_json::from_value(val.clone()).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        format!("{path}/translation"),
                        format!("invalid translation: {e}"),
                    )
                })?;
            }
            "rotation" => {
                saw_rot = true;
                let q: [f64; 4] = serde_json::from_value(val.clone()).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        format!("{path}/rotation"),
                        format!("invalid rotation: {e}"),
                    )
                })?;
                out.rotation = q.into();
            }
            "rotation_euler_degrees" => {
                saw_euler = true;
                let deg: [f64; 3] = serde_json::from_value(val.clone()).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        format!("{path}/rotation_euler_degrees"),
                        format!("invalid rotation_euler_degrees: {e}"),
                    )
                })?;
                let rad = deg.map(f64::to_radians);
                out.rotation = from_euler(rad, EulerOrder::Xyz).to_array().into();
            }
            "scale" => {
                out.scale = serde_json::from_value(val.clone()).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        format!("{path}/scale"),
                        format!("invalid scale: {e}"),
                    )
                })?;
            }
            other => {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/{other}"),
                    format!("unknown transform override field {}", quoted(other)),
                ));
            }
        }
    }
    if saw_rot && saw_euler {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            "give either rotation or rotation_euler_degrees",
        ));
    }
    Ok(out)
}

fn build_overrides(
    base_entity: Option<&Entity>,
    scene: &Scene,
    transform: Option<Value>,
    material: Option<String>,
    visible: Option<bool>,
    overrides_map: Option<Map<String, Value>>,
) -> Result<Option<AssetOverrides>> {
    let mut raw_transform = transform;
    let mut raw_material = material;
    let mut raw_visible = visible;

    if let Some(map) = overrides_map {
        for (key, value) in map {
            match key.as_str() {
                "transform" => {
                    if raw_transform.is_some() {
                        return Err(Error::new(
                            Code::InputInvalid,
                            "/overrides/transform",
                            "transform supplied both directly and in overrides",
                        ));
                    }
                    raw_transform = Some(value);
                }
                "material" => {
                    if raw_material.is_some() {
                        return Err(Error::new(
                            Code::InputInvalid,
                            "/overrides/material",
                            "material supplied both directly and in overrides",
                        ));
                    }
                    let mat = value.as_str().ok_or_else(|| {
                        Error::new(
                            Code::InputInvalid,
                            "/overrides/material",
                            "material override must be a string ID",
                        )
                    })?;
                    raw_material = Some(mat.to_owned());
                }
                "visible" => {
                    if raw_visible.is_some() {
                        return Err(Error::new(
                            Code::InputInvalid,
                            "/overrides/visible",
                            "visible supplied both directly and in overrides",
                        ));
                    }
                    let vis = value.as_bool().ok_or_else(|| {
                        Error::new(
                            Code::InputInvalid,
                            "/overrides/visible",
                            "visible override must be a boolean",
                        )
                    })?;
                    raw_visible = Some(vis);
                }
                other => {
                    return Err(Error::new(
                        Code::AssetOverrideUnsupported,
                        pointer("/overrides", other),
                        format!("override field {} is not supported", quoted(other)),
                    )
                    .hint("only transform, material and visible can be overridden"));
                }
            }
        }
    }

    let parsed_transform = match raw_transform {
        Some(value) => {
            let base = base_entity.map(|e| &e.transform).ok_or_else(|| {
                Error::new(
                    Code::AssetOverrideUnsupported,
                    "/transform",
                    "transform override applies only to entity assets",
                )
            })?;
            Some(parse_transform_override(base, &value, "/transform")?)
        }
        None => None,
    };

    if raw_visible.is_some() && base_entity.is_none() {
        return Err(Error::new(
            Code::AssetOverrideUnsupported,
            "/visible",
            "visible override applies only to entity assets",
        ));
    }

    if raw_material.is_some()
        && !matches!(
            base_entity.map(|e| &e.content),
            Some(EntityKind::Mesh { .. })
        )
    {
        return Err(Error::new(
            Code::AssetOverrideUnsupported,
            "/material",
            "material override applies only to mesh entity assets",
        ));
    }

    if let Some(mat_id) = &raw_material {
        if !scene.materials.contains_key(mat_id) {
            return Err(Error::new(
                Code::MaterialNotFound,
                "/material",
                format!("material {} does not exist in this project", quoted(mat_id)),
            )
            .hint("create the material locally before overriding a linked asset"));
        }
    }

    let out = AssetOverrides {
        transform: parsed_transform,
        material: raw_material,
        visible: raw_visible,
    };
    Ok((!out.is_empty()).then_some(out))
}

fn require_registered_library(
    scene: &Scene,
    project_dir: &Path,
    name: &str,
    ptr: &str,
) -> Result<RawLibrary> {
    let lib = scene.asset_libraries.get(name).ok_or_else(|| {
        Error::new(
            Code::AssetLibraryNotFound,
            ptr,
            format!("asset library {} is not registered", quoted(name)),
        )
        .hint("register it with asset.add_library first")
    })?;
    let lib_dir = resolve_stored_library(project_dir, &lib.path);
    RawLibrary::from_dir(&lib_dir).map_err(|err| {
        Error::new(
            Code::AssetLibraryNotFound,
            ptr,
            format!(
                "cannot open asset library {} at {}: {err}",
                quoted(name),
                quoted(&lib.path)
            ),
        )
        .hint("relink the library with asset.relink --path")
    })
}

fn check_local_id_available(scene: &Scene, kind: AssetKind, id: &str, ptr: &str) -> Result<()> {
    if scene.asset_links.contains_key(id) {
        return Err(Error::new(
            Code::EntityExists,
            ptr,
            format!("asset link {} already exists", quoted(id)),
        )
        .hint("choose another local ID with --as"));
    }
    let (exists, code, label) = match kind {
        AssetKind::Entity => (
            scene.entities.contains_key(id),
            Code::EntityExists,
            "entity",
        ),
        AssetKind::Mesh => (scene.mesh_assets.contains_key(id), Code::MeshExists, "mesh"),
        AssetKind::Material => (
            scene.materials.contains_key(id),
            Code::MaterialExists,
            "material",
        ),
        AssetKind::Collection => (
            scene.collections.contains_key(id),
            Code::CollectionExists,
            "collection",
        ),
    };
    if exists {
        return Err(
            Error::new(code, ptr, format!("{label} {} already exists", quoted(id)))
                .hint("choose another local ID with --as"),
        );
    }
    Ok(())
}

// ---- 1. asset.add_library ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddLibrary {
    /// Library name (1..=128 of A-Z a-z 0-9 _ -).
    #[schemars(length(min = 1, max = 128))]
    name: String,
    /// Path to an existing `.formora` project folder (relative to project or absolute).
    #[schemars(length(min = 1))]
    path: String,
}

#[derive(Serialize, JsonSchema)]
struct AddedLibrary {
    name: String,
    /// Stored path relative to the current project folder, using `/` separators.
    path: String,
}

fn add_library(cx: &mut EditContext, input: AddLibrary) -> Result<AddedLibrary> {
    check_new_id("/name", &input.name)?;
    let project_dir = cx.folder()?.path().to_path_buf();
    if cx.scene().asset_libraries.contains_key(&input.name) {
        return Err(Error::new(
            Code::AssetLibraryExists,
            "/name",
            format!("asset library {} already exists", quoted(&input.name)),
        )
        .hint("use asset.relink to change its path"));
    }
    let target_dir = resolve_library_input(&project_dir, &input.path, "/path")?;
    let rel_path = relative_slash_path(&project_dir, &target_dir);

    // Check cycle BEFORE mutating scene (leaving revision unchanged on failure).
    let mut candidate = cx.scene().asset_libraries.clone();
    candidate.insert(
        input.name.clone(),
        AssetLibrary {
            path: rel_path.clone(),
        },
    );
    check_library_cycle(&project_dir, &candidate, "/path")?;

    cx.scene_mut().asset_libraries.insert(
        input.name.clone(),
        AssetLibrary {
            path: rel_path.clone(),
        },
    );
    Ok(AddedLibrary {
        name: input.name,
        path: rel_path,
    })
}

// ---- 2. asset.search ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Search {
    /// Optional registered library name. Omit to search current project and all libraries.
    library: Option<String>,
    /// Case-insensitive substring or glob (`*`, `?`) filter on asset ID or display name.
    name: Option<String>,
    /// Alias for `name`.
    query: Option<String>,
    /// Filter by asset kind.
    kind: Option<AssetKind>,
    /// Filter by exact tag name.
    tag: Option<String>,
    /// Zero-based pagination offset. Default: 0.
    #[serde(default)]
    offset: usize,
    /// Maximum items per page (1..=1000). Default: 100.
    #[schemars(range(min = 1, max = 1000))]
    limit: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
struct SearchItem {
    id: String,
    kind: AssetKind,
    /// Library name, or null for assets in the current project.
    library: Option<String>,
    name: String,
    tags: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
struct SearchResult {
    items: Vec<SearchItem>,
    total: usize,
    offset: usize,
    limit: usize,
    has_more: bool,
    next_offset: Option<usize>,
}

fn glob_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn matches_name_filter(filter: &str, id: &str, display_name: &str) -> bool {
    if filter.contains('*') || filter.contains('?') {
        glob_match_ci(filter, id) || glob_match_ci(filter, display_name)
    } else {
        let needle = filter.to_lowercase();
        id.to_lowercase().contains(&needle) || display_name.to_lowercase().contains(&needle)
    }
}

fn collect_library_items(
    lib: &RawLibrary,
    lib_name: Option<&str>,
    kind_filter: Option<AssetKind>,
    name_filter: Option<&str>,
    tag_filter: Option<&str>,
    out: &mut Vec<SearchItem>,
) {
    let push_if_match = |out: &mut Vec<SearchItem>, kind: AssetKind, id: &str, name: &str| {
        if kind_filter.is_some_and(|k| k != kind) {
            return;
        }
        if name_filter.is_some_and(|f| !matches_name_filter(f, id, name)) {
            return;
        }
        let tags_set = lib.tags_for(kind, id);
        if tag_filter.is_some_and(|t| !tags_set.contains(t)) {
            return;
        }
        out.push(SearchItem {
            id: id.to_owned(),
            kind,
            library: lib_name.map(str::to_owned),
            name: name.to_owned(),
            tags: tags_set.into_iter().collect(),
        });
    };

    for (id, entity) in &lib.entities {
        push_if_match(out, AssetKind::Entity, id, &entity.name);
    }
    for id in lib.mesh_assets.keys() {
        push_if_match(out, AssetKind::Mesh, id, id);
    }
    for id in lib.materials.keys() {
        push_if_match(out, AssetKind::Material, id, id);
    }
    for id in lib.collections.keys() {
        push_if_match(out, AssetKind::Collection, id, id);
    }
}

fn search(cx: &mut QueryContext, input: Search) -> Result<SearchResult> {
    let limit = input.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
    if limit == 0 || limit > MAX_SEARCH_LIMIT {
        return Err(Error::new(
            Code::InputInvalid,
            "/limit",
            format!("limit must be between 1 and {MAX_SEARCH_LIMIT}"),
        ));
    }
    let name_filter = input.name.as_deref().or(input.query.as_deref());
    let tag_filter = input.tag.as_deref();
    let project_dir = cx.folder()?.path().to_path_buf();
    let scene = cx.scene()?;

    let mut found = Vec::new();
    match input.library.as_deref() {
        Some(lib_name) => {
            let lib = require_registered_library(scene, &project_dir, lib_name, "/library")?;
            collect_library_items(
                &lib,
                Some(lib_name),
                input.kind,
                name_filter,
                tag_filter,
                &mut found,
            );
        }
        None => {
            let local = RawLibrary::from_scene(&project_dir, scene);
            collect_library_items(
                &local,
                None,
                input.kind,
                name_filter,
                tag_filter,
                &mut found,
            );
            for (lib_name, lib_def) in &scene.asset_libraries {
                let dir = resolve_stored_library(&project_dir, &lib_def.path);
                if let Ok(lib) = RawLibrary::from_dir(&dir) {
                    collect_library_items(
                        &lib,
                        Some(lib_name),
                        input.kind,
                        name_filter,
                        tag_filter,
                        &mut found,
                    );
                }
            }
        }
    }

    found.sort_by(|a, b| {
        a.id.cmp(&b.id)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.library.cmp(&b.library))
    });

    let total = found.len();
    let offset = input.offset.min(total);
    let end = offset.saturating_add(limit).min(total);
    let items = found[offset..end]
        .iter()
        .map(|i| SearchItem {
            id: i.id.clone(),
            kind: i.kind,
            library: i.library.clone(),
            name: i.name.clone(),
            tags: i.tags.clone(),
        })
        .collect();
    let has_more = end < total;
    let next_offset = has_more.then_some(end);

    Ok(SearchResult {
        items,
        total,
        offset,
        limit,
        has_more,
        next_offset,
    })
}

// ---- 3. asset.link ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LinkInput {
    /// Registered library name.
    library: String,
    /// Asset ID inside the source library.
    id: String,
    /// Local ID for the linked asset. Defaults to `id`.
    #[serde(rename = "as")]
    local_id: Option<String>,
    /// Optional asset kind disambiguation.
    kind: Option<AssetKind>,
    /// Optional transform override (full Transform or partial translation/rotation/rotation_euler_degrees/scale).
    transform: Option<Value>,
    /// Optional local material ID override.
    material: Option<String>,
    /// Optional visibility override.
    visible: Option<bool>,
    /// Optional override map. Only `transform`, `material`, and `visible` are allowed.
    overrides: Option<Map<String, Value>>,
    /// Optional tags stored on the link.
    tags: Option<Vec<String>>,
}

#[derive(Serialize, JsonSchema)]
struct LinkedResult {
    id: String,
    library: String,
    source_id: String,
    kind: AssetKind,
    sha256: String,
    cache_asset: String,
}

fn link_asset(cx: &mut EditContext, input: LinkInput) -> Result<LinkedResult> {
    let project_dir = cx.folder()?.path().to_path_buf();
    let local_id = input.local_id.unwrap_or_else(|| input.id.clone());
    check_new_id("/as", &local_id)?;

    let lib = require_registered_library(cx.scene(), &project_dir, &input.library, "/library")?;
    check_library_cycle(&project_dir, &cx.scene().asset_libraries, "/library")?;

    let kind = lib.resolve_kind(&input.id, input.kind).ok_or_else(|| {
        Error::new(
            Code::AssetNotFound,
            "/id",
            format!(
                "asset {} does not exist in library {}",
                quoted(&input.id),
                quoted(&input.library)
            ),
        )
    })?;
    check_local_id_available(cx.scene(), kind, &local_id, "/as")?;

    let base_entity = (kind == AssetKind::Entity)
        .then(|| lib.entities.get(&input.id))
        .flatten();
    let overrides = build_overrides(
        base_entity,
        cx.scene(),
        input.transform,
        input.material,
        input.visible,
        input.overrides,
    )?;

    let closure = AssetClosure::collect(&lib, kind, &input.id, true)?;
    let sha256 = closure.canonical_sha256(kind, &input.id);
    let snapshot = closure.snapshot_bytes(kind, &input.id);
    let cache_asset_id = cx.add_asset(snapshot)?;

    materialize_closure(
        cx,
        &closure,
        kind,
        &input.id,
        &local_id,
        overrides.as_ref(),
        true,
    )?;

    let mut tags: BTreeSet<String> = lib.tags_for(kind, &input.id);
    if let Some(extra) = input.tags {
        for t in extra {
            if !t.trim().is_empty() {
                tags.insert(t);
            }
        }
    }

    cx.scene_mut().asset_links.insert(
        local_id.clone(),
        AssetLink {
            library: input.library.clone(),
            source_id: input.id.clone(),
            kind,
            sha256: sha256.clone(),
            cache_asset: cache_asset_id.to_string(),
            overrides,
            tags,
        },
    );

    Ok(LinkedResult {
        id: local_id,
        library: input.library,
        source_id: input.id,
        kind,
        sha256,
        cache_asset: cache_asset_id.to_string(),
    })
}

// ---- 4. asset.append ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AppendInput {
    /// Registered library name.
    library: String,
    /// Asset ID inside the source library.
    id: String,
    /// Local ID for the appended copy. Defaults to `id`.
    #[serde(rename = "as")]
    local_id: Option<String>,
    /// Optional asset kind disambiguation.
    kind: Option<AssetKind>,
}

#[derive(Serialize, JsonSchema)]
struct AppendedResult {
    id: String,
    library: String,
    source_id: String,
    kind: AssetKind,
    copied: CopiedCounts,
}

fn append_asset(cx: &mut EditContext, input: AppendInput) -> Result<AppendedResult> {
    let project_dir = cx.folder()?.path().to_path_buf();
    let local_id = input.local_id.unwrap_or_else(|| input.id.clone());
    check_new_id("/as", &local_id)?;

    let lib = require_registered_library(cx.scene(), &project_dir, &input.library, "/library")?;
    check_library_cycle(&project_dir, &cx.scene().asset_libraries, "/library")?;

    let kind = lib.resolve_kind(&input.id, input.kind).ok_or_else(|| {
        Error::new(
            Code::AssetNotFound,
            "/id",
            format!(
                "asset {} does not exist in library {}",
                quoted(&input.id),
                quoted(&input.library)
            ),
        )
    })?;
    check_local_id_available(cx.scene(), kind, &local_id, "/as")?;

    // Append writes ONLY content-addressed binary blobs (no cache snapshot file) so repeated
    // appends of the same asset reuse existing `assets/<sha256>` files cleanly.
    let closure = AssetClosure::collect(&lib, kind, &input.id, true)?;
    let (_, copied) = materialize_closure(cx, &closure, kind, &input.id, &local_id, None, true)?;

    Ok(AppendedResult {
        id: local_id,
        library: input.library,
        source_id: input.id,
        kind,
        copied,
    })
}

// ---- 5. asset.deps ----

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum DepDirection {
    #[default]
    Forward,
    Reverse,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DepsInput {
    /// Asset ID in this project (or `<library>/<source_id>`).
    id: String,
    /// Traversal direction: forward (default) or reverse.
    #[serde(default)]
    direction: DepDirection,
    /// Maximum hop depth (1..=32). Default: 8.
    #[schemars(range(min = 1, max = 32))]
    depth: Option<usize>,
    /// Optional directory scanned read-only for sibling `.formora` projects during reverse lookup.
    scan_dir: Option<String>,
}

#[derive(Clone, Serialize, JsonSchema)]
struct DepNode {
    id: String,
    kind: String,
    library: Option<String>,
    project: String,
    depth: usize,
}

#[derive(Serialize, JsonSchema)]
struct DepsRoot {
    id: String,
    direction: DepDirection,
    max_depth: usize,
}

#[derive(Serialize, JsonSchema)]
struct DepsResult {
    root: DepsRoot,
    layers: Vec<Vec<DepNode>>,
    items: Vec<DepNode>,
    max_reached_depth: usize,
    cycles_checked: bool,
}

fn scan_sibling_projects(base_dir: &Path) -> Vec<RawLibrary> {
    let mut libs = Vec::new();
    let Ok(entries) = fs::read_dir(base_dir) else {
        return libs;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && p.join(document::NAME).is_file())
        .collect();
    paths.sort();
    for path in paths.into_iter().take(MAX_REVERSE_SCAN_PROJECTS) {
        if let Ok(raw) = RawLibrary::from_dir(&path) {
            libs.push(raw);
        }
    }
    libs
}

fn deps(cx: &mut QueryContext, input: DepsInput) -> Result<DepsResult> {
    let max_depth = input.depth.unwrap_or(8);
    if max_depth == 0 || max_depth > MAX_DEP_DEPTH {
        return Err(Error::new(
            Code::InputInvalid,
            "/depth",
            format!("depth must be between 1 and {MAX_DEP_DEPTH}"),
        ));
    }

    let project_dir = cx.folder()?.path().to_path_buf();
    let root_canonical = canonicalize_dir(&project_dir).unwrap_or_else(|| project_dir.clone());
    let scene = cx.scene()?;

    // Verify no cycles in registered library graph before traversing.
    check_library_cycle(&root_canonical, &scene.asset_libraries, "/id")?;

    let root_lib = RawLibrary::from_scene(&root_canonical, scene);
    let mut layers: Vec<Vec<DepNode>> = Vec::new();
    let mut all_items: Vec<DepNode> = Vec::new();

    match input.direction {
        DepDirection::Forward => {
            let mut visited: BTreeSet<(PathBuf, String)> = BTreeSet::new();
            let mut lib_cache: BTreeMap<PathBuf, RawLibrary> = BTreeMap::new();
            lib_cache.insert(root_canonical.clone(), root_lib);

            let start_id = input.id.clone();
            visited.insert((root_canonical.clone(), start_id.clone()));
            let mut frontier: Vec<(PathBuf, String, usize)> =
                vec![(root_canonical.clone(), start_id, 0)];

            while !frontier.is_empty() {
                let mut next_frontier = Vec::new();
                let mut layer = Vec::new();
                for (proj_path, cur_id, cur_depth) in frontier {
                    if cur_depth >= max_depth {
                        continue;
                    }
                    let Some(cur_lib) = lib_cache.get(&proj_path).cloned() else {
                        continue;
                    };
                    let mut edges: Vec<(PathBuf, String, String, Option<String>)> = Vec::new();

                    if let Some(link) = cur_lib.asset_links.get(&cur_id) {
                        // Cross-project link chain: follow link -> target in library project.
                        if let Some(target_dir) = cur_lib.resolve_library_dir(&link.library) {
                            let target_canon = canonicalize_dir(&target_dir).unwrap_or(target_dir);
                            edges.push((
                                target_canon,
                                link.source_id.clone(),
                                link.kind.as_str().to_owned(),
                                Some(link.library.clone()),
                            ));
                        }
                    } else if let Some(ent) = cur_lib.entities.get(&cur_id) {
                        // Native local entity: report direct scene references.
                        match &ent.content {
                            EntityKind::Mesh { geometry, material } => {
                                if let Geometry::Asset { id: mesh_id } = geometry {
                                    edges.push((
                                        proj_path.clone(),
                                        mesh_id.clone(),
                                        "mesh".to_owned(),
                                        None,
                                    ));
                                }
                                if let Some(mat_id) = material {
                                    edges.push((
                                        proj_path.clone(),
                                        mat_id.clone(),
                                        "material".to_owned(),
                                        None,
                                    ));
                                }
                            }
                            EntityKind::Instance { collection } => {
                                edges.push((
                                    proj_path.clone(),
                                    collection.clone(),
                                    "collection".to_owned(),
                                    None,
                                ));
                            }
                            EntityKind::Empty
                            | EntityKind::Camera { .. }
                            | EntityKind::Light { .. } => {}
                        }
                    } else if let Some(col) = cur_lib.collections.get(&cur_id) {
                        for member in &col.entities {
                            edges.push((
                                proj_path.clone(),
                                member.clone(),
                                "entity".to_owned(),
                                None,
                            ));
                        }
                    }

                    for (next_proj, next_id, kind_str, lib_name) in edges {
                        let key = (next_proj.clone(), next_id.clone());
                        if !visited.insert(key) {
                            // Detect cross-project cycles back to an active node.
                            if next_proj == root_canonical && next_id == input.id {
                                return Err(Error::new(
                                    Code::AssetCycle,
                                    "/id",
                                    format!("circular dependency involving {}", quoted(&input.id)),
                                ));
                            }
                            continue;
                        }
                        if !lib_cache.contains_key(&next_proj) {
                            if let Ok(loaded) = RawLibrary::from_dir(&next_proj) {
                                lib_cache.insert(next_proj.clone(), loaded);
                            }
                        }
                        let node = DepNode {
                            id: next_id.clone(),
                            kind: kind_str,
                            library: lib_name,
                            project: relative_slash_path(&root_canonical, &next_proj),
                            depth: cur_depth + 1,
                        };
                        layer.push(node.clone());
                        all_items.push(node);
                        next_frontier.push((next_proj, next_id, cur_depth + 1));
                    }
                }
                if !layer.is_empty() {
                    layer.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.project.cmp(&b.project)));
                    layers.push(layer);
                }
                frontier = next_frontier;
            }
        }
        DepDirection::Reverse => {
            // Collect sibling `.formora` projects read-only for cross-project reverse links.
            let scan_root = input
                .scan_dir
                .as_deref()
                .map(PathBuf::from)
                .or_else(|| root_canonical.parent().map(Path::to_path_buf));
            type DepEdge = (PathBuf, String, String, Option<String>);
            let mut reverse_edges: BTreeMap<(PathBuf, String), Vec<DepEdge>> = BTreeMap::new();

            let mut projects = vec![root_lib];
            if let Some(dir) = scan_root {
                for p in scan_sibling_projects(&dir) {
                    if p.canonical != root_canonical {
                        projects.push(p);
                    }
                }
            }
            for proj in &projects {
                for (local_id, link) in &proj.asset_links {
                    if let Some(target_dir) = proj.resolve_library_dir(&link.library) {
                        let target_canon = canonicalize_dir(&target_dir).unwrap_or(target_dir);
                        reverse_edges
                            .entry((target_canon, link.source_id.clone()))
                            .or_default()
                            .push((
                                proj.canonical.clone(),
                                local_id.clone(),
                                link.kind.as_str().to_owned(),
                                Some(link.library.clone()),
                            ));
                    }
                }
            }

            // Support `<lib>/<source_id>` lookup syntax as well as direct ID.
            let mut start_key = (root_canonical.clone(), input.id.clone());
            if let Some((lib_name, src_id)) = input.id.split_once('/') {
                if let Some(lib_def) = scene.asset_libraries.get(lib_name) {
                    let target = resolve_stored_library(&root_canonical, &lib_def.path);
                    let canon = canonicalize_dir(&target).unwrap_or(target);
                    start_key = (canon, src_id.to_owned());
                }
            }

            // Also include local in-project reverse references for the starting node.
            if start_key.0 == root_canonical {
                for target_kind in [
                    Named::Entity,
                    Named::Mesh,
                    Named::Material,
                    Named::Collection,
                ] {
                    let map = references::of_kind(scene, target_kind);
                    if let Some(refs) = map.get(start_key.1.as_str()) {
                        for r in refs {
                            if let Some((kind_str, ref_id)) = r.split_once('/') {
                                // Skip self-materialized local links that belong to another asset.
                                if kind_str == "entity" && scene.asset_links.contains_key(ref_id) {
                                    continue;
                                }
                                reverse_edges.entry(start_key.clone()).or_default().push((
                                    root_canonical.clone(),
                                    ref_id.to_owned(),
                                    kind_str.to_owned(),
                                    None,
                                ));
                            }
                        }
                    }
                }
            }

            let mut visited: BTreeSet<(PathBuf, String)> = BTreeSet::new();
            visited.insert(start_key.clone());
            let mut queue: VecDeque<(PathBuf, String, usize)> = VecDeque::new();
            queue.push_back((start_key.0.clone(), start_key.1.clone(), 0));

            while let Some((cur_proj, cur_id, cur_depth)) = queue.pop_front() {
                if cur_depth >= max_depth {
                    continue;
                }
                let Some(nexts) = reverse_edges.get(&(cur_proj, cur_id)) else {
                    continue;
                };
                for (next_proj, next_id, kind_str, lib_name) in nexts {
                    let key = (next_proj.clone(), next_id.clone());
                    if !visited.insert(key) {
                        continue;
                    }
                    let d = cur_depth + 1;
                    let node = DepNode {
                        id: next_id.clone(),
                        kind: kind_str.clone(),
                        library: lib_name.clone(),
                        project: relative_slash_path(&root_canonical, next_proj),
                        depth: d,
                    };
                    while layers.len() < d {
                        layers.push(Vec::new());
                    }
                    layers[d - 1].push(node.clone());
                    all_items.push(node);
                    queue.push_back((next_proj.clone(), next_id.clone(), d));
                }
            }
            for layer in &mut layers {
                layer.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.project.cmp(&b.project)));
            }
        }
    }

    all_items.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.project.cmp(&b.project))
    });
    let max_reached_depth = layers.len();

    Ok(DepsResult {
        root: DepsRoot {
            id: input.id,
            direction: input.direction,
            max_depth,
        },
        layers,
        items: all_items,
        max_reached_depth,
        cycles_checked: true,
    })
}

// ---- 6. asset.relink ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RelinkInput {
    /// Registered library name.
    library: String,
    /// Optional new `.formora` project folder path for the library.
    path: Option<String>,
    /// Optional local link ID to retarget.
    id: Option<String>,
    /// Optional new source ID inside the library (requires `id`).
    source_id: Option<String>,
    /// Accept upstream source changes and refresh locked SHA-256 and cached snapshot.
    #[serde(default)]
    accept_changes: bool,
}

#[derive(Serialize, JsonSchema)]
struct RelinkResult {
    library: String,
    path: String,
    updated_links: Vec<String>,
    warnings_count: usize,
}

fn relink(cx: &mut EditContext, input: RelinkInput) -> Result<RelinkResult> {
    if input.path.is_none() && input.source_id.is_none() && !input.accept_changes {
        return Err(Error::new(
            Code::InputInvalid,
            "",
            "give at least one of path, source_id or accept_changes",
        ));
    }
    if input.source_id.is_some() && input.id.is_none() {
        return Err(Error::new(
            Code::InputInvalid,
            "/source_id",
            "source_id requires id",
        ));
    }
    let project_dir = cx.folder()?.path().to_path_buf();
    let Some(existing_lib) = cx.scene().asset_libraries.get(&input.library).cloned() else {
        return Err(Error::new(
            Code::AssetLibraryNotFound,
            "/library",
            format!("asset library {} is not registered", quoted(&input.library)),
        ));
    };

    let new_rel_path = if let Some(raw_path) = &input.path {
        let target_dir = resolve_library_input(&project_dir, raw_path, "/path")?;
        let rel = relative_slash_path(&project_dir, &target_dir);
        let mut candidate = cx.scene().asset_libraries.clone();
        candidate.insert(input.library.clone(), AssetLibrary { path: rel.clone() });
        check_library_cycle(&project_dir, &candidate, "/path")?;
        cx.scene_mut()
            .asset_libraries
            .insert(input.library.clone(), AssetLibrary { path: rel.clone() });
        rel
    } else {
        existing_lib.path
    };

    let lib_dir = resolve_stored_library(&project_dir, &new_rel_path);
    let lib = RawLibrary::from_dir(&lib_dir).map_err(|err| {
        Error::new(
            Code::AssetLibraryNotFound,
            "/path",
            format!(
                "cannot open asset library {} at {}: {err}",
                quoted(&input.library),
                quoted(&new_rel_path)
            ),
        )
    })?;

    let target_link_ids: Vec<String> = match &input.id {
        Some(local_id) => {
            let Some(link) = cx.scene().asset_links.get(local_id) else {
                return Err(Error::new(
                    Code::AssetNotFound,
                    "/id",
                    format!("asset link {} does not exist", quoted(local_id)),
                ));
            };
            if link.library != input.library {
                return Err(Error::new(
                    Code::AssetNotFound,
                    "/id",
                    format!(
                        "asset link {} belongs to library {}, not {}",
                        quoted(local_id),
                        quoted(&link.library),
                        quoted(&input.library)
                    ),
                ));
            }
            vec![local_id.clone()]
        }
        None => cx
            .scene()
            .asset_links
            .iter()
            .filter(|(_, link)| link.library == input.library)
            .map(|(id, _)| id.clone())
            .collect(),
    };

    let mut updated_links = Vec::new();
    let mut warnings_count = 0usize;

    for local_id in target_link_ids {
        let Some(old_link) = cx.scene().asset_links.get(&local_id).cloned() else {
            continue;
        };
        let new_src_id = if input.id.as_deref() == Some(local_id.as_str()) {
            input
                .source_id
                .clone()
                .unwrap_or_else(|| old_link.source_id.clone())
        } else {
            old_link.source_id.clone()
        };
        let retargeted = new_src_id != old_link.source_id;
        let kind = lib
            .resolve_kind(&new_src_id, Some(old_link.kind))
            .ok_or_else(|| {
                Error::new(
                    Code::AssetNotFound,
                    if retargeted { "/source_id" } else { "/id" },
                    format!(
                        "asset {} does not exist in library {}",
                        quoted(&new_src_id),
                        quoted(&input.library)
                    ),
                )
            })?;

        let closure = AssetClosure::collect(&lib, kind, &new_src_id, true)?;
        let new_sha = closure.canonical_sha256(kind, &new_src_id);
        let changed = new_sha != old_link.sha256;

        if changed && !input.accept_changes && !retargeted {
            cx.warn(Warning {
                code: Code::AssetSourceChanged,
                path: pointer("/asset_links", &local_id),
                message: format!(
                    "linked asset {} changed in library {}; run asset.relink --accept-changes to update",
                    quoted(&local_id),
                    quoted(&input.library)
                ),
            });
            warnings_count += 1;
            continue;
        }

        if changed || retargeted {
            // Remember any mesh previously owned by this linked entity so retargeting doesn't
            // leave an orphaned mesh asset behind.
            let old_mesh_id = if retargeted && old_link.kind == AssetKind::Entity {
                match cx.scene().entities.get(&local_id).map(|e| &e.content) {
                    Some(EntityKind::Mesh {
                        geometry: Geometry::Asset { id },
                        ..
                    }) => Some(id.clone()),
                    _ => None,
                }
            } else {
                None
            };
            let snapshot = closure.snapshot_bytes(kind, &new_src_id);
            let cache_asset = cx.add_asset(snapshot)?;
            // Refresh materialized local entity preserving overrides.
            let old_overrides = old_link.overrides.clone();
            materialize_closure(
                cx,
                &closure,
                kind,
                &new_src_id,
                &local_id,
                old_overrides.as_ref(),
                true,
            )?;
            cx.scene_mut().asset_links.insert(
                local_id.clone(),
                AssetLink {
                    library: input.library.clone(),
                    source_id: new_src_id,
                    kind,
                    sha256: new_sha,
                    cache_asset: cache_asset.to_string(),
                    overrides: old_overrides,
                    tags: old_link.tags,
                },
            );
            if let Some(old_mesh) = old_mesh_id {
                let still_used = cx.scene().entities.values().any(|e| {
                    matches!(
                        &e.content,
                        EntityKind::Mesh {
                            geometry: Geometry::Asset { id },
                            ..
                        } if id == &old_mesh
                    )
                }) || cx
                    .scene()
                    .asset_links
                    .get(&old_mesh)
                    .is_some_and(|l| l.kind == AssetKind::Mesh);
                if !still_used {
                    cx.scene_mut().mesh_assets.remove(&old_mesh);
                }
            }
            updated_links.push(local_id);
        }
    }

    Ok(RelinkResult {
        library: input.library,
        path: new_rel_path,
        updated_links,
        warnings_count,
    })
}

// ---- 7. asset.check ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CheckInput {
    /// Optional bounded regex pattern checked against entity, mesh, material, collection and link IDs.
    naming: Option<String>,
}

#[derive(Default, Serialize, JsonSchema)]
struct CheckCounts {
    missing_file: usize,
    hash_mismatch: usize,
    missing_id: usize,
    cycle: usize,
    unused: usize,
    naming: usize,
}

#[derive(Serialize, JsonSchema)]
struct CheckIssue {
    kind: String,
    code: String,
    path: String,
    id: String,
    message: String,
    hint: String,
}

#[derive(Serialize, JsonSchema)]
struct CheckResult {
    passed: bool,
    total_issues: usize,
    counts: CheckCounts,
    issues: Vec<CheckIssue>,
}

fn check(cx: &mut QueryContext, input: CheckInput) -> Result<CheckResult> {
    let matcher = match &input.naming {
        Some(pattern) => Some(Regex::compile(pattern)?),
        None => None,
    };

    let project_dir = cx.folder()?.path().to_path_buf();
    let root_canonical = canonicalize_dir(&project_dir).unwrap_or_else(|| project_dir.clone());
    let scene = cx.scene()?;
    let mut counts = CheckCounts::default();
    let mut issues = Vec::new();

    let mut add_issue =
        |kind: &str, code: &str, path: String, id: String, message: String, hint: &str| {
            match kind {
                "missing_file" => counts.missing_file += 1,
                "hash_mismatch" => counts.hash_mismatch += 1,
                "missing_id" => counts.missing_id += 1,
                "cycle" => counts.cycle += 1,
                "unused" => counts.unused += 1,
                "naming" => counts.naming += 1,
                _ => {}
            }
            issues.push(CheckIssue {
                kind: kind.to_owned(),
                code: code.to_owned(),
                path,
                id,
                message,
                hint: hint.to_owned(),
            });
        };

    // 1. Check registered libraries exist & load.
    let mut loaded_libs: BTreeMap<String, RawLibrary> = BTreeMap::new();
    for (lib_name, lib_def) in &scene.asset_libraries {
        let dir = resolve_stored_library(&root_canonical, &lib_def.path);
        match RawLibrary::from_dir(&dir) {
            Ok(raw) => {
                loaded_libs.insert(lib_name.clone(), raw);
            }
            Err(err) => {
                add_issue(
                    "missing_file",
                    "asset.library_not_found",
                    pointer("/asset_libraries", lib_name),
                    lib_name.clone(),
                    format!(
                        "library {} at {} cannot be read: {err}",
                        quoted(lib_name),
                        quoted(&lib_def.path)
                    ),
                    "restore the library folder or run asset.relink --path",
                );
            }
        }
    }

    // 2. Check library graph cycles.
    if let Err(err) =
        check_library_cycle(&root_canonical, &scene.asset_libraries, "/asset_libraries")
    {
        add_issue(
            "cycle",
            err.code.as_str(),
            "/asset_libraries".to_owned(),
            String::new(),
            err.message,
            "break circular library references",
        );
    }

    // 3. Check local binary assets referenced by mesh_assets and asset_links.
    type AddIssueFn<'a> = dyn FnMut(&str, &str, String, String, String, &str) + 'a;
    let check_local_blob = |sha: &str, path: String, id: String, add: &mut AddIssueFn<'_>| {
        if sha.parse::<AssetId>().is_err() {
            add(
                "hash_mismatch",
                "project.corrupt",
                path,
                id,
                format!("local asset hash {} is not a valid SHA-256", quoted(sha)),
                "restore the asset reference",
            );
            return;
        }
        let file = root_canonical.join("assets").join(sha);
        match read_file_bounded(&file, MAX_ASSET_BYTES) {
            Ok(bytes) => {
                if sha256_hex(&bytes) != sha {
                    add(
                        "hash_mismatch",
                        "project.corrupt",
                        path,
                        id,
                        format!("local asset file assets/{sha} does not match its SHA-256"),
                        "restore the asset file",
                    );
                }
            }
            Err(err) => {
                add(
                    "missing_file",
                    "project.corrupt",
                    path,
                    id,
                    format!("local asset file assets/{sha} is missing: {err}"),
                    "restore the asset file or relink from source",
                );
            }
        }
    };

    for (mesh_id, handle) in &scene.mesh_assets {
        let sha = handle.id().to_string();
        check_local_blob(
            &sha,
            pointer("/mesh_assets", mesh_id),
            mesh_id.clone(),
            &mut add_issue,
        );
    }

    // 4. Check asset_links: cache blob, library registration, source ID, source hash / tamper.
    for (link_id, link) in &scene.asset_links {
        check_local_blob(
            &link.cache_asset,
            pointer("/asset_links", link_id),
            link_id.clone(),
            &mut add_issue,
        );
        if !scene.asset_libraries.contains_key(&link.library) {
            add_issue(
                "missing_id",
                "asset.library_not_found",
                pointer("/asset_links", link_id),
                link_id.clone(),
                format!(
                    "link {} references unregistered library {}",
                    quoted(link_id),
                    quoted(&link.library)
                ),
                "register the library with asset.add_library",
            );
            continue;
        }
        let Some(lib) = loaded_libs.get(&link.library) else {
            // Missing library folder already reported above under missing_file.
            continue;
        };
        if !lib.has_item(link.kind, &link.source_id) {
            add_issue(
                "missing_id",
                "asset.not_found",
                pointer("/asset_links", link_id),
                link_id.clone(),
                format!(
                    "link {} references missing {} {} in library {}",
                    quoted(link_id),
                    link.kind.as_str(),
                    quoted(&link.source_id),
                    quoted(&link.library)
                ),
                "relink with asset.relink --source-id",
            );
            continue;
        }
        match AssetClosure::collect(lib, link.kind, &link.source_id, false) {
            Ok(closure) => {
                // Report at most ONE hash_mismatch per link even if both raw blob and canonical hash changed.
                let new_sha = closure.canonical_sha256(link.kind, &link.source_id);
                if let Some(blob_err) = closure.blob_hash_mismatch {
                    cx.warn(Warning {
                        code: Code::AssetSourceChanged,
                        path: pointer("/asset_links", link_id),
                        message: blob_err.clone(),
                    });
                    add_issue(
                        "hash_mismatch",
                        "asset.source_changed",
                        pointer("/asset_links", link_id),
                        link_id.clone(),
                        blob_err,
                        "restore the source asset file or accept changes with asset.relink",
                    );
                } else if let Some(missing_err) = closure.missing_blob {
                    add_issue(
                        "missing_file",
                        "asset.not_found",
                        pointer("/asset_links", link_id),
                        link_id.clone(),
                        missing_err,
                        "restore the missing source asset file",
                    );
                } else if new_sha != link.sha256 {
                    let old_prefix: String = link.sha256.chars().take(8).collect();
                    let new_prefix: String = new_sha.chars().take(8).collect();
                    let msg = format!(
                        "linked asset {} changed in library {} (locked {}, now {})",
                        quoted(link_id),
                        quoted(&link.library),
                        old_prefix,
                        new_prefix
                    );
                    cx.warn(Warning {
                        code: Code::AssetSourceChanged,
                        path: pointer("/asset_links", link_id),
                        message: msg.clone(),
                    });
                    add_issue(
                        "hash_mismatch",
                        "asset.source_changed",
                        pointer("/asset_links", link_id),
                        link_id.clone(),
                        msg,
                        "run asset.relink --accept-changes to accept the upstream change",
                    );
                }
            }
            Err(err) => {
                let kind = if err.code == Code::AssetCycle {
                    "cycle"
                } else {
                    "missing_id"
                };
                add_issue(
                    kind,
                    err.code.as_str(),
                    pointer("/asset_links", link_id),
                    link_id.clone(),
                    err.message,
                    "inspect and repair the source asset",
                );
            }
        }
    }

    // 5. Check missing local references (entities -> meshes/materials, collections -> entities).
    for (ent_id, ent) in &scene.entities {
        if let EntityKind::Mesh { geometry, material } = &ent.content {
            if let Geometry::Asset { id: mesh_id } = geometry {
                if !scene.mesh_assets.contains_key(mesh_id) {
                    add_issue(
                        "missing_id",
                        "mesh.not_found",
                        pointer("/entities", ent_id),
                        mesh_id.clone(),
                        format!(
                            "entity {} references missing mesh {}",
                            quoted(ent_id),
                            quoted(mesh_id)
                        ),
                        "restore or relink the mesh asset",
                    );
                }
            }
            if let Some(mat_id) = material {
                if !scene.materials.contains_key(mat_id) {
                    add_issue(
                        "missing_id",
                        "material.not_found",
                        pointer("/entities", ent_id),
                        mat_id.clone(),
                        format!(
                            "entity {} references missing material {}",
                            quoted(ent_id),
                            quoted(mat_id)
                        ),
                        "create or relink the material",
                    );
                }
            }
        }
    }

    // 6. Check unused local mesh assets and materials.
    let mesh_refs = references::of_kind(scene, Named::Mesh);
    for mesh_id in scene.mesh_assets.keys() {
        let linked_directly = scene
            .asset_links
            .get(mesh_id)
            .is_some_and(|l| l.kind == AssetKind::Mesh);
        if !linked_directly && !mesh_refs.contains_key(mesh_id.as_str()) {
            add_issue(
                "unused",
                "asset.unused",
                pointer("/mesh_assets", mesh_id),
                mesh_id.clone(),
                format!(
                    "mesh asset {} is not referenced by any entity",
                    quoted(mesh_id)
                ),
                "assign it to an entity or remove it",
            );
        }
    }
    let mat_refs = references::of_materials(scene).unwrap_or_default();
    for mat_id in scene.materials.keys() {
        let linked_directly = scene
            .asset_links
            .get(mat_id)
            .is_some_and(|l| l.kind == AssetKind::Material);
        if !linked_directly && !mat_refs.contains_key(mat_id.as_str()) {
            add_issue(
                "unused",
                "asset.unused",
                pointer("/materials", mat_id),
                mat_id.clone(),
                format!(
                    "material {} is not referenced by any entity or mesh slot",
                    quoted(mat_id)
                ),
                "assign it or remove it",
            );
        }
    }

    // 7. Optional naming regex check.
    if let Some(regex) = &matcher {
        let mut ids_to_check: Vec<(&str, &str, String)> = Vec::new();
        for id in scene.entities.keys() {
            ids_to_check.push(("entity", id, pointer("/entities", id)));
        }
        for id in scene.mesh_assets.keys() {
            ids_to_check.push(("mesh", id, pointer("/mesh_assets", id)));
        }
        for id in scene.materials.keys() {
            ids_to_check.push(("material", id, pointer("/materials", id)));
        }
        for id in scene.collections.keys() {
            ids_to_check.push(("collection", id, pointer("/collections", id)));
        }
        for id in scene.asset_links.keys() {
            if !scene.entities.contains_key(id)
                && !scene.mesh_assets.contains_key(id)
                && !scene.materials.contains_key(id)
                && !scene.collections.contains_key(id)
            {
                ids_to_check.push(("asset_link", id, pointer("/asset_links", id)));
            }
        }
        for (kind_label, id, path) in ids_to_check {
            if !regex.is_match(id) {
                add_issue(
                    "naming",
                    "asset.naming",
                    path,
                    id.to_owned(),
                    format!(
                        "{kind_label} ID {} does not match naming pattern",
                        quoted(id)
                    ),
                    "rename the item to match --naming",
                );
            }
        }
    }

    issues.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.id.cmp(&b.id))
    });
    let total_issues = issues.len();
    let passed = total_issues == 0;

    Ok(CheckResult {
        passed,
        total_issues,
        counts,
        issues,
    })
}

// ---- Bounded safe-Rust Thompson NFA regex matcher ----

#[derive(Clone)]
enum CharClass {
    Any,
    Literal(char),
    Set {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl CharClass {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Any => ch != '\n',
            Self::Literal(c) => ch == *c,
            Self::Set { negated, ranges } => {
                let hit = ranges.iter().any(|(lo, hi)| ch >= *lo && ch <= *hi);
                if *negated { !hit } else { hit }
            }
        }
    }
}

#[derive(Clone)]
enum NfaState {
    Match(CharClass, usize),
    Split(usize, usize),
    Accept,
}

#[derive(Clone)]
struct Fragment {
    start: usize,
    ends: Vec<usize>,
}

struct Regex {
    states: Vec<NfaState>,
    start: usize,
    anchored_start: bool,
    anchored_end: bool,
}

fn invalid_pattern(msg: impl Into<String>) -> Error {
    Error::new(Code::AssetInvalidPattern, "/naming", msg)
        .hint("use a valid bounded regex such as ^[a-z0-9_]+$")
}

impl Regex {
    fn compile(raw: &str) -> Result<Self> {
        if raw.is_empty() {
            return Err(invalid_pattern("naming pattern must not be empty"));
        }
        if raw.len() > MAX_PATTERN_BYTES {
            return Err(invalid_pattern(format!(
                "naming pattern exceeds {MAX_PATTERN_BYTES} bytes"
            )));
        }
        let mut s = raw;
        let anchored_start = if let Some(rest) = s.strip_prefix('^') {
            s = rest;
            true
        } else {
            false
        };
        let anchored_end = if s.ends_with('$') && !is_escaped_tail(s) {
            s = &s[..s.len() - 1];
            true
        } else {
            false
        };

        let mut compiler = NfaCompiler {
            chars: s.chars().collect(),
            pos: 0,
            states: Vec::new(),
            depth: 0,
        };
        let frag = compiler.parse_alt()?;
        if compiler.pos != compiler.chars.len() {
            return Err(invalid_pattern("unexpected closing parenthesis ')'"));
        }
        let accept = compiler.push_state(NfaState::Accept)?;
        compiler.patch(&frag.ends, accept);
        Ok(Self {
            states: compiler.states,
            start: frag.start,
            anchored_start,
            anchored_end,
        })
    }

    fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let starts: std::ops::RangeInclusive<usize> = if self.anchored_start {
            0..=0
        } else {
            0..=chars.len()
        };
        let mut current = vec![false; self.states.len()];
        let mut next = vec![false; self.states.len()];
        let mut stack = Vec::new();

        for start_pos in starts {
            current.fill(false);
            self.add_epsilon(self.start, &mut current, &mut stack);
            if (start_pos == chars.len() || !self.anchored_end) && self.has_accept(&current) {
                return true;
            }
            for (idx, &ch) in chars[start_pos..].iter().enumerate() {
                next.fill(false);
                let mut any = false;
                for (si, &active) in current.iter().enumerate() {
                    if !active {
                        continue;
                    }
                    if let NfaState::Match(class, target) = &self.states[si] {
                        if class.matches(ch) {
                            self.add_epsilon(*target, &mut next, &mut stack);
                            any = true;
                        }
                    }
                }
                if !any {
                    break;
                }
                std::mem::swap(&mut current, &mut next);
                let at_end = start_pos + idx + 1 == chars.len();
                if (!self.anchored_end || at_end) && self.has_accept(&current) {
                    return true;
                }
            }
        }
        false
    }

    fn has_accept(&self, active: &[bool]) -> bool {
        active
            .iter()
            .enumerate()
            .any(|(i, &on)| on && matches!(self.states[i], NfaState::Accept))
    }

    fn add_epsilon(&self, state: usize, set: &mut [bool], stack: &mut Vec<usize>) {
        stack.push(state);
        while let Some(s) = stack.pop() {
            if s >= self.states.len() || set[s] {
                continue;
            }
            set[s] = true;
            if let NfaState::Split(a, b) = self.states[s] {
                stack.push(a);
                stack.push(b);
            }
        }
    }
}

fn is_escaped_tail(s: &str) -> bool {
    let mut backslashes = 0usize;
    let bytes = s.as_bytes();
    let mut i = bytes.len().saturating_sub(1);
    while i > 0 {
        i -= 1;
        if bytes[i] == b'\\' {
            backslashes += 1;
        } else {
            break;
        }
    }
    backslashes % 2 == 1
}

struct NfaCompiler {
    chars: Vec<char>,
    pos: usize,
    states: Vec<NfaState>,
    depth: usize,
}

impl NfaCompiler {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn push_state(&mut self, state: NfaState) -> Result<usize> {
        if self.states.len() >= MAX_NFA_STATES {
            return Err(invalid_pattern(format!(
                "naming pattern exceeds {MAX_NFA_STATES} NFA states"
            )));
        }
        let idx = self.states.len();
        self.states.push(state);
        Ok(idx)
    }

    fn patch(&mut self, ends: &[usize], target: usize) {
        for &idx in ends {
            match &mut self.states[idx] {
                NfaState::Match(_, t) => *t = target,
                NfaState::Split(a, b) => {
                    if *a == usize::MAX && *b == usize::MAX {
                        *a = target;
                        *b = target;
                    } else if *a == usize::MAX {
                        *a = target;
                    } else if *b == usize::MAX {
                        *b = target;
                    }
                }
                NfaState::Accept => {}
            }
        }
    }

    fn parse_alt(&mut self) -> Result<Fragment> {
        let mut left = self.parse_concat()?;
        while self.peek() == Some('|') {
            self.pos += 1;
            let right = self.parse_concat()?;
            let split = self.push_state(NfaState::Split(left.start, right.start))?;
            let mut ends = left.ends;
            ends.extend(right.ends);
            left = Fragment { start: split, ends };
        }
        Ok(left)
    }

    fn parse_concat(&mut self) -> Result<Fragment> {
        let mut result: Option<Fragment> = None;
        while let Some(ch) = self.peek() {
            if ch == ')' || ch == '|' {
                break;
            }
            let atom = self.parse_quantified()?;
            result = Some(match result {
                None => atom,
                Some(prev) => {
                    self.patch(&prev.ends, atom.start);
                    Fragment {
                        start: prev.start,
                        ends: atom.ends,
                    }
                }
            });
        }
        match result {
            Some(frag) => Ok(frag),
            None => {
                // Empty alternative: epsilon split patched to next.
                let s = self.push_state(NfaState::Split(usize::MAX, usize::MAX))?;
                Ok(Fragment {
                    start: s,
                    ends: vec![s],
                })
            }
        }
    }

    fn parse_quantified(&mut self) -> Result<Fragment> {
        let atom = self.parse_atom()?;
        match self.peek() {
            Some('*') => {
                self.pos += 1;
                let split = self.push_state(NfaState::Split(atom.start, usize::MAX))?;
                self.patch(&atom.ends, split);
                Ok(Fragment {
                    start: split,
                    ends: vec![split],
                })
            }
            Some('+') => {
                self.pos += 1;
                let split = self.push_state(NfaState::Split(atom.start, usize::MAX))?;
                self.patch(&atom.ends, split);
                Ok(Fragment {
                    start: atom.start,
                    ends: vec![split],
                })
            }
            Some('?') => {
                self.pos += 1;
                let split = self.push_state(NfaState::Split(atom.start, usize::MAX))?;
                let mut ends = atom.ends;
                ends.push(split);
                Ok(Fragment { start: split, ends })
            }
            _ => Ok(atom),
        }
    }

    fn parse_atom(&mut self) -> Result<Fragment> {
        let ch = self
            .peek()
            .ok_or_else(|| invalid_pattern("unexpected end of pattern"))?;
        let class = match ch {
            '(' => {
                self.pos += 1;
                self.depth += 1;
                if self.depth > MAX_DEP_DEPTH {
                    return Err(invalid_pattern("pattern nesting too deep"));
                }
                let inner = self.parse_alt()?;
                self.depth -= 1;
                if self.peek() != Some(')') {
                    return Err(invalid_pattern("unclosed '(' in naming pattern"));
                }
                self.pos += 1;
                return Ok(inner);
            }
            '*' | '+' | '?' => {
                return Err(invalid_pattern(format!(
                    "quantifier '{ch}' has no preceding atom"
                )));
            }
            '.' => {
                self.pos += 1;
                CharClass::Any
            }
            '[' => self.parse_class()?,
            '\\' => self.parse_escape()?,
            ')' | '|' => {
                return Err(invalid_pattern(format!(
                    "unexpected '{ch}' in naming pattern"
                )));
            }
            c => {
                self.pos += 1;
                CharClass::Literal(c)
            }
        };
        let state = self.push_state(NfaState::Match(class, usize::MAX))?;
        Ok(Fragment {
            start: state,
            ends: vec![state],
        })
    }

    fn parse_escape(&mut self) -> Result<CharClass> {
        self.pos += 1;
        let ch = self
            .peek()
            .ok_or_else(|| invalid_pattern("trailing '\\' in naming pattern"))?;
        self.pos += 1;
        match ch {
            'd' => Ok(CharClass::Set {
                negated: false,
                ranges: vec![('0', '9')],
            }),
            'w' => Ok(CharClass::Set {
                negated: false,
                ranges: vec![('0', '9'), ('A', 'Z'), ('a', 'z'), ('_', '_')],
            }),
            's' => Ok(CharClass::Set {
                negated: false,
                ranges: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')],
            }),
            '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '|' | '-' => {
                Ok(CharClass::Literal(ch))
            }
            other => Err(invalid_pattern(format!("unsupported escape '\\{other}'"))),
        }
    }

    fn parse_class(&mut self) -> Result<CharClass> {
        self.pos += 1; // skip '['
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut ranges = Vec::new();
        let mut first = true;
        while let Some(ch) = self.peek() {
            if ch == ']' && !first {
                self.pos += 1;
                return Ok(CharClass::Set { negated, ranges });
            }
            first = false;
            let start = self.parse_class_char()?;
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).copied() != Some(']') {
                self.pos += 1;
                let end = self.parse_class_char()?;
                if end < start {
                    return Err(invalid_pattern(format!(
                        "character range '{start}-{end}' is reversed"
                    )));
                }
                ranges.push((start, end));
            } else {
                ranges.push((start, start));
            }
        }
        Err(invalid_pattern("unclosed '[' in naming pattern"))
    }

    fn parse_class_char(&mut self) -> Result<char> {
        let ch = self
            .peek()
            .ok_or_else(|| invalid_pattern("unclosed '[' in naming pattern"))?;
        self.pos += 1;
        if ch == '\\' {
            let esc = self
                .peek()
                .ok_or_else(|| invalid_pattern("trailing '\\' in character class"))?;
            self.pos += 1;
            Ok(esc)
        } else {
            Ok(ch)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_matches_and_rejects_bad_patterns() {
        let r = Regex::compile("^[a-z][a-z0-9_]*$").unwrap();
        assert!(r.is_match("chair_1"));
        assert!(!r.is_match("Chair_1"));
        assert!(!r.is_match("1chair"));

        let alt = Regex::compile("^(table|chair)(_\\d+)?$").unwrap();
        assert!(alt.is_match("table"));
        assert!(alt.is_match("chair_42"));
        assert!(!alt.is_match("lamp"));

        let neg = Regex::compile("^[^0-9]+$").unwrap();
        assert!(neg.is_match("abc"));
        assert!(!neg.is_match("ab1"));

        for bad in ["", "[unclosed", "(abc", "a)", "*abc", "a**", "a\\", "[z-a]"] {
            assert!(Regex::compile(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn relative_slash_path_uses_forward_slashes() {
        let base = Path::new("/tmp/ws/game.formora");
        let target = Path::new("/tmp/ws/props.formora");
        assert_eq!(relative_slash_path(base, target), "../props.formora");
    }
}
