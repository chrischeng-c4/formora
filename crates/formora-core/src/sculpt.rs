//! Persistent multiresolution subdivision hierarchy and binary displacement storage.
//! See `docs/sculpt.md`.
use crate::error::{Code, Error};
use crate::mesh::topology::{MAX_VERTICES, Mesh};
use crate::operation;
use crate::project::{AssetId, assets};
use crate::scene::{self, Scene, fail};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Maximum Catmull-Clark subdivision levels allowed on a mesh (`0..=6`).
pub const MAX_MULTIRES_LEVELS: u32 = 6;
/// Vertex `f64` attribute layer storing sculpt mask values in `[0.0, 1.0]`.
pub const SCULPT_MASK_LAYER: &str = "sculpt_mask";

/// Magic header for sparse binary multiresolution displacement assets.
pub const MULTIRES_MAGIC: &[u8; 8] = b"FORMULT\0";
/// Format version for sparse binary multiresolution displacement assets.
pub const MULTIRES_VERSION: u32 = 1;
/// Header size in bytes: magic (8) + version (4) + vertex_count (4) + entry_count (4).
pub const MULTIRES_HEADER_BYTES: usize = 20;
/// Entry size in bytes: vertex_index (4) + dt (8) + db (8) + dn (8).
pub const MULTIRES_ENTRY_BYTES: usize = 28;

const TOPO_MAGIC: &[u8; 8] = b"FORMTOP\0";
const TOPO_VERSION: u32 = 1;

/// Normalizes `-0.0` to `+0.0` so content hashes stay canonical.
pub fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Returns true when all components of `delta` are exactly zero.
pub fn is_zero_delta(delta: [f64; 3]) -> bool {
    delta[0] == 0.0 && delta[1] == 0.0 && delta[2] == 0.0
}

/// One sparse non-zero tangent-space vertex displacement `[dt, db, dn]` in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MultiresDispEntry {
    /// Zero-based index into the subdivided level's vertex creation order.
    pub vertex: u32,
    /// Displacement in the vertex's orthonormal `(T, B, N)` tangent frame.
    pub delta: [f64; 3],
}

/// Decoded contents of a sparse binary multiresolution displacement asset.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiresDispData {
    /// Total vertex count of the subdivision level.
    pub vertex_count: u32,
    /// Strictly ascending non-zero tangent-space displacements.
    pub entries: Vec<MultiresDispEntry>,
}

fn corrupt_asset(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, message)
        .hint("restore the asset file or recreate the multiresolution hierarchy")
}

/// Encodes validated sparse non-zero tangent-space displacements into canonical bytes.
pub fn encode_displacements(
    vertex_count: u32,
    entries: &[MultiresDispEntry],
) -> Result<Vec<u8>, Error> {
    if vertex_count as usize > MAX_VERTICES {
        return Err(Error::new(
            Code::SculptLimitExceeded,
            "/multires",
            format!("multires vertex_count {vertex_count} exceeds maximum {MAX_VERTICES}"),
        ));
    }
    if entries.len() > vertex_count as usize {
        return Err(Error::new(
            Code::SculptLimitExceeded,
            "/multires",
            format!(
                "multires displacement entry count {} exceeds vertex_count {vertex_count}",
                entries.len()
            ),
        ));
    }
    let mut prev: Option<u32> = None;
    for entry in entries {
        if entry.vertex >= vertex_count {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/multires",
                format!(
                    "displacement vertex index {} is outside vertex count {vertex_count}",
                    entry.vertex
                ),
            ));
        }
        if let Some(p) = prev {
            if entry.vertex <= p {
                return Err(Error::new(
                    Code::SculptInvalidValue,
                    "/multires",
                    "multires displacement vertex indices must be strictly ascending",
                ));
            }
        }
        prev = Some(entry.vertex);
        if !entry.delta.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/multires",
                "multires displacement must be finite",
            ));
        }
        if is_zero_delta(entry.delta) {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/multires",
                "multires displacement asset stores only non-zero entries",
            ));
        }
    }
    let entry_count = u32::try_from(entries.len()).map_err(|_| {
        Error::new(
            Code::SculptLimitExceeded,
            "/multires",
            "multires displacement entry count exceeds u32 range",
        )
    })?;
    let total = MULTIRES_HEADER_BYTES
        .checked_add(
            entries
                .len()
                .checked_mul(MULTIRES_ENTRY_BYTES)
                .ok_or_else(|| {
                    Error::new(
                        Code::SculptLimitExceeded,
                        "/multires",
                        "multires displacement asset size overflow",
                    )
                })?,
        )
        .ok_or_else(|| {
            Error::new(
                Code::SculptLimitExceeded,
                "/multires",
                "multires displacement asset size overflow",
            )
        })?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(MULTIRES_MAGIC);
    out.extend_from_slice(&MULTIRES_VERSION.to_le_bytes());
    out.extend_from_slice(&vertex_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    for entry in entries {
        out.extend_from_slice(&entry.vertex.to_le_bytes());
        for c in entry.delta {
            out.extend_from_slice(&normalize_zero(c).to_le_bytes());
        }
    }
    Ok(out)
}

/// Decodes and validates a sparse binary multiresolution displacement asset before allocating.
pub fn decode_displacements(bytes: &[u8], path: &str) -> Result<MultiresDispData, Error> {
    if bytes.len() < MULTIRES_HEADER_BYTES {
        return Err(corrupt_asset(
            path,
            "multires displacement asset is truncated",
        ));
    }
    if &bytes[0..8] != MULTIRES_MAGIC {
        return Err(corrupt_asset(
            path,
            "multires displacement asset has wrong magic",
        ));
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes"));
    if version != MULTIRES_VERSION {
        return Err(corrupt_asset(
            path,
            format!("unsupported multires displacement asset version {version}"),
        ));
    }
    let vertex_count = u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes"));
    if vertex_count as usize > MAX_VERTICES {
        return Err(corrupt_asset(
            path,
            format!(
                "multires displacement vertex_count {vertex_count} exceeds limit {MAX_VERTICES}"
            ),
        ));
    }
    let entry_count = u32::from_le_bytes(bytes[16..20].try_into().expect("4 bytes")) as usize;
    if entry_count > vertex_count as usize {
        return Err(corrupt_asset(
            path,
            format!(
                "multires displacement entry_count {entry_count} exceeds vertex_count {vertex_count}"
            ),
        ));
    }
    let payload_bytes = entry_count
        .checked_mul(MULTIRES_ENTRY_BYTES)
        .ok_or_else(|| corrupt_asset(path, "multires displacement entry count overflows size"))?;
    let expected = MULTIRES_HEADER_BYTES
        .checked_add(payload_bytes)
        .ok_or_else(|| corrupt_asset(path, "multires displacement size overflows"))?;
    if bytes.len() != expected {
        return Err(corrupt_asset(
            path,
            format!(
                "multires displacement asset size mismatch: got {}, expected {expected}",
                bytes.len()
            ),
        ));
    }
    let mut entries = Vec::with_capacity(entry_count);
    let mut prev: Option<u32> = None;
    for i in 0..entry_count {
        let off = MULTIRES_HEADER_BYTES + i * MULTIRES_ENTRY_BYTES;
        let vertex = u32::from_le_bytes(bytes[off..off + 4].try_into().expect("4 bytes"));
        let dt = f64::from_le_bytes(bytes[off + 4..off + 12].try_into().expect("8 bytes"));
        let db = f64::from_le_bytes(bytes[off + 12..off + 20].try_into().expect("8 bytes"));
        let dn = f64::from_le_bytes(bytes[off + 20..off + 28].try_into().expect("8 bytes"));
        if vertex >= vertex_count {
            return Err(corrupt_asset(
                path,
                format!("multires displacement vertex {vertex} >= vertex_count {vertex_count}"),
            ));
        }
        if let Some(p) = prev {
            if vertex <= p {
                return Err(corrupt_asset(
                    path,
                    "multires displacement vertices are not strictly ascending",
                ));
            }
        }
        prev = Some(vertex);
        let delta = [dt, db, dn];
        if !delta.iter().all(|c| c.is_finite()) || is_zero_delta(delta) {
            return Err(corrupt_asset(
                path,
                "multires displacement entry must be finite and non-zero",
            ));
        }
        entries.push(MultiresDispEntry {
            vertex,
            delta: delta.map(normalize_zero),
        });
    }
    Ok(MultiresDispData {
        vertex_count,
        entries,
    })
}

/// Content-addressed handle to a sparse binary multiresolution displacement asset.
#[derive(Debug, Clone)]
pub struct MultiresDispHandle(Arc<DispShared>);

#[derive(Debug)]
struct DispShared {
    id: AssetId,
    data: OnceLock<operation::Result<MultiresDispData>>,
    bytes: OnceLock<Arc<[u8]>>,
    folder: Option<Arc<Path>>,
}

impl MultiresDispHandle {
    /// Builds a handle from sparse displacement entries, encoding canonically.
    pub fn from_data(vertex_count: u32, entries: &[MultiresDispEntry]) -> operation::Result<Self> {
        let bytes = encode_displacements(vertex_count, entries)?;
        let id = AssetId::of(&bytes);
        let arc_bytes: Arc<[u8]> = bytes.into();
        let data = MultiresDispData {
            vertex_count,
            entries: entries
                .iter()
                .map(|e| MultiresDispEntry {
                    vertex: e.vertex,
                    delta: e.delta.map(normalize_zero),
                })
                .collect(),
        };
        Ok(Self(Arc::new(DispShared {
            id,
            data: OnceLock::from(Ok(data)),
            bytes: OnceLock::from(arc_bytes),
            folder: None,
        })))
    }

    /// Creates a lazy handle referring to `assets/<id>` inside `folder`.
    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(DispShared {
            id,
            data: OnceLock::new(),
            bytes: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    /// Creates a detached lazy handle pending `attach_folders`.
    pub(crate) fn stored_detached(id: AssetId) -> Self {
        Self(Arc::new(DispShared {
            id,
            data: OnceLock::new(),
            bytes: OnceLock::new(),
            folder: None,
        }))
    }

    /// Returns the content-addressed SHA-256 asset ID.
    pub fn id(&self) -> AssetId {
        self.0.id
    }

    /// Returns decoded sparse displacements, loading from `assets/<id>` if needed.
    pub fn get(&self) -> operation::Result<&MultiresDispData> {
        let res = self.0.data.get_or_init(|| {
            let Some(folder) = self.0.folder.as_deref() else {
                return Err(corrupt_asset(
                    &assets::place(&self.0.id),
                    "multires displacement asset is not loaded",
                ));
            };
            let bytes = assets::read(folder, &self.0.id)?;
            decode_displacements(&bytes, &assets::place(&self.0.id))
        });
        res.as_ref().map_err(Clone::clone)
    }

    /// Expands sparse displacements into a dense `Vec<[f64; 3]>` of length `vertex_count`.
    pub fn to_dense(&self) -> operation::Result<Vec<[f64; 3]>> {
        let data = self.get()?;
        if data.vertex_count as usize > MAX_VERTICES {
            return Err(corrupt_asset(
                &assets::place(&self.0.id),
                format!(
                    "multires displacement vertex_count {} exceeds limit {MAX_VERTICES}",
                    data.vertex_count
                ),
            ));
        }
        let mut dense = vec![[0.0; 3]; data.vertex_count as usize];
        for entry in &data.entries {
            dense[entry.vertex as usize] = entry.delta;
        }
        Ok(dense)
    }

    pub(crate) fn cached_bytes(&self) -> Option<Arc<[u8]>> {
        self.0.bytes.get().cloned()
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }
}

impl PartialEq for MultiresDispHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Serialize for MultiresDispHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.id.to_string())
    }
}

impl<'de> Deserialize<'de> for MultiresDispHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let id: AssetId = text.parse().map_err(de::Error::custom)?;
        Ok(Self::stored_detached(id))
    }
}

impl JsonSchema for MultiresDispHandle {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("MultiresDispAssetId")
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "minLength": 64,
            "maxLength": 64,
            "pattern": "^[0-9a-f]{64}$",
            "description": "SHA-256 hex ID of the sparse binary multires displacement asset in assets/."
        })
    }
}

/// Content-addressed handle to the level-0 base `FORMESH\0` mesh binary asset.
#[derive(Debug, Clone)]
pub struct MultiresBaseHandle(Arc<BaseShared>);

#[derive(Debug)]
struct BaseShared {
    id: AssetId,
    mesh: OnceLock<operation::Result<Mesh>>,
    bytes: OnceLock<Arc<[u8]>>,
    folder: Option<Arc<Path>>,
}

impl MultiresBaseHandle {
    /// Builds a handle storing the canonical `FORMESH\0` encoding of `mesh`.
    pub fn from_mesh(mesh: &Mesh) -> Self {
        let bytes = mesh.encode();
        let id = AssetId::of(&bytes);
        let arc_bytes: Arc<[u8]> = bytes.into();
        Self(Arc::new(BaseShared {
            id,
            mesh: OnceLock::from(Ok(mesh.clone())),
            bytes: OnceLock::from(arc_bytes),
            folder: None,
        }))
    }

    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(BaseShared {
            id,
            mesh: OnceLock::new(),
            bytes: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    pub(crate) fn stored_detached(id: AssetId) -> Self {
        Self(Arc::new(BaseShared {
            id,
            mesh: OnceLock::new(),
            bytes: OnceLock::new(),
            folder: None,
        }))
    }

    /// Returns the content-addressed SHA-256 asset ID.
    pub fn id(&self) -> AssetId {
        self.0.id
    }

    /// Returns the decoded level-0 base mesh, loading from `assets/<id>` if needed.
    pub fn get(&self) -> operation::Result<&Mesh> {
        let res = self.0.mesh.get_or_init(|| {
            let Some(folder) = self.0.folder.as_deref() else {
                return Err(corrupt_asset(
                    &assets::place(&self.0.id),
                    "multires base mesh asset is not loaded",
                ));
            };
            let bytes = assets::read(folder, &self.0.id)?;
            Mesh::decode(&bytes)
                .map_err(|err| corrupt_asset(&assets::place(&self.0.id), err.message))
        });
        res.as_ref().map_err(Clone::clone)
    }

    pub(crate) fn cached_bytes(&self) -> Option<Arc<[u8]>> {
        self.0.bytes.get().cloned()
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }
}

impl PartialEq for MultiresBaseHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Serialize for MultiresBaseHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.id.to_string())
    }
}

impl<'de> Deserialize<'de> for MultiresBaseHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let id: AssetId = text.parse().map_err(de::Error::custom)?;
        Ok(Self::stored_detached(id))
    }
}

impl JsonSchema for MultiresBaseHandle {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("MultiresBaseAssetId")
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "minLength": 64,
            "maxLength": 64,
            "pattern": "^[0-9a-f]{64}$",
            "description": "SHA-256 hex ID of the level-0 base FORMESH asset in assets/."
        })
    }
}

/// One subdivided multiresolution level (`1..=6`) holding tangent-space displacements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MultiresLevel {
    /// Subdivision level index (`1..=6`).
    pub level: u32,
    /// Number of vertices at this subdivision level.
    pub vertex_count: u32,
    /// Content-addressed sparse tangent-space displacement asset.
    pub displacements: MultiresDispHandle,
}

/// Multiresolution subdivision hierarchy attached to one mesh asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MultiresHierarchy {
    /// Currently active subdivision level stored in `scene.mesh_assets[mesh]` (`0..=max_level`).
    pub active_level: u32,
    /// Highest subdivision level currently created (`1..=6`).
    pub max_level: u32,
    /// Deterministic SHA-256 of the level-0 mesh connectivity (excluding vertex positions).
    pub base_topology_sha256: String,
    /// Content-addressed level-0 base mesh (`FORMESH\0`).
    pub base_asset: MultiresBaseHandle,
    /// Subdivision level displacement records for levels `1..=max_level`.
    pub levels: Vec<MultiresLevel>,
}

/// Computes a deterministic SHA-256 digest of a topology `Mesh`'s connectivity (ignoring positions).
///
/// Includes vertex count, edge endpoint index pairs, face corner counts, and face corner vertex
/// indices in mesh creation order. Position edits preserve this digest.
pub fn topology_sha256(mesh: &Mesh) -> String {
    use crate::mesh::topology::Domain;
    let mut hasher = Sha256::new();
    hasher.update(TOPO_MAGIC);
    hasher.update(TOPO_VERSION.to_le_bytes());
    let verts: Vec<_> = mesh.vertices().collect();
    let v_count = mesh.count(Domain::Vertex) as u64;
    hasher.update(v_count.to_le_bytes());
    let mut v_idx = vec![u32::MAX; mesh.places(Domain::Vertex)];
    for (i, v) in verts.iter().enumerate() {
        v_idx[v.index()] = i as u32;
    }
    hasher.update((mesh.count(Domain::Edge) as u64).to_le_bytes());
    for e in mesh.edges() {
        let [a, b] = mesh.edge_vertices(e);
        hasher.update(v_idx[a.index()].to_le_bytes());
        hasher.update(v_idx[b.index()].to_le_bytes());
    }
    hasher.update((mesh.count(Domain::Face) as u64).to_le_bytes());
    for f in mesh.faces() {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        hasher.update((corners.len() as u32).to_le_bytes());
        for c in corners {
            let v = mesh.corner_vertex(c);
            hasher.update(v_idx[v.index()].to_le_bytes());
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn is_lower_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Validates a single `multires` entry against `scene`.
pub fn validate_entry(
    scene: &Scene,
    mesh_id: &str,
    hierarchy: &MultiresHierarchy,
) -> scene::Result<()> {
    if !scene.mesh_assets.contains_key(mesh_id) {
        return fail(format!("multires refers to missing mesh asset: {mesh_id}"));
    }
    if hierarchy.max_level == 0 || hierarchy.max_level > MAX_MULTIRES_LEVELS {
        return fail(format!(
            "multires/{mesh_id}: max_level {} must be in 1..={MAX_MULTIRES_LEVELS}",
            hierarchy.max_level
        ));
    }
    if hierarchy.active_level > hierarchy.max_level {
        return fail(format!(
            "multires/{mesh_id}: active_level {} exceeds max_level {}",
            hierarchy.active_level, hierarchy.max_level
        ));
    }
    if !is_lower_hex64(&hierarchy.base_topology_sha256) {
        return fail(format!(
            "multires/{mesh_id}: base_topology_sha256 must be 64 lowercase hex chars"
        ));
    }
    if hierarchy.levels.len() != hierarchy.max_level as usize {
        return fail(format!(
            "multires/{mesh_id}: expected {} level records, got {}",
            hierarchy.max_level,
            hierarchy.levels.len()
        ));
    }
    for (idx, level) in hierarchy.levels.iter().enumerate() {
        let expected = (idx + 1) as u32;
        if level.level != expected {
            return fail(format!(
                "multires/{mesh_id}: expected level {expected} at index {idx}, got {}",
                level.level
            ));
        }
        if level.vertex_count == 0 || level.vertex_count as usize > MAX_VERTICES {
            return fail(format!(
                "multires/{mesh_id}/levels/{idx}: vertex_count must be in 1..={MAX_VERTICES}"
            ));
        }
    }
    Ok(())
}

/// Validates all `multires` entries on `scene`.
pub fn validate(scene: &Scene) -> scene::Result<()> {
    for (mesh_id, hierarchy) in &scene.multires {
        validate_entry(scene, mesh_id, hierarchy)?;
    }
    Ok(())
}

/// Attaches the project folder to lazy multires asset handles loaded from `project.json`.
pub(crate) fn attach_folders(scene: &mut Scene, folder: &Arc<Path>) {
    if scene.multires.is_empty() {
        return;
    }
    for hierarchy in scene.multires.values_mut() {
        if hierarchy.base_asset.0.folder.is_none() && hierarchy.base_asset.0.bytes.get().is_none() {
            hierarchy.base_asset =
                MultiresBaseHandle::stored(Arc::clone(folder), hierarchy.base_asset.id());
        }
        for level in &mut hierarchy.levels {
            if level.displacements.0.folder.is_none() && level.displacements.0.bytes.get().is_none()
            {
                level.displacements =
                    MultiresDispHandle::stored(Arc::clone(folder), level.displacements.id());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_displacements_rejects_oversized_vertex_count_before_allocating() {
        let mut bytes = Vec::with_capacity(MULTIRES_HEADER_BYTES);
        bytes.extend_from_slice(MULTIRES_MAGIC);
        bytes.extend_from_slice(&MULTIRES_VERSION.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        let err = decode_displacements(&bytes, "assets/test").unwrap_err();
        assert_eq!(err.code, Code::ProjectCorrupt);
    }

    #[test]
    fn encode_displacements_rejects_oversized_vertex_count() {
        let err = encode_displacements(u32::MAX, &[]).unwrap_err();
        assert_eq!(err.code, Code::SculptLimitExceeded);
    }
}
