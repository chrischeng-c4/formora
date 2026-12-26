//! Relative shape keys (morph targets), sparse binary delta storage, and topology hashing.
//! See `docs/animation.md`.
use crate::error::{Code, Error, quoted};
use crate::mesh::MeshAsset;
use crate::operation;
use crate::project::{AssetId, assets};
use crate::scene::{self, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Maximum shape keys allowed on one mesh asset.
pub const MAX_SHAPE_KEYS_PER_MESH: usize = 256;
/// Hard minimum allowed for a shape key's `min` bound and value.
pub const HARD_MIN_VALUE: f64 = -10.0;
/// Hard maximum allowed for a shape key's `max` bound and value.
pub const HARD_MAX_VALUE: f64 = 10.0;
/// Default minimum blend weight.
pub const DEFAULT_MIN_VALUE: f64 = 0.0;
/// Default maximum blend weight.
pub const DEFAULT_MAX_VALUE: f64 = 1.0;

/// Magic header for sparse binary shape-key delta assets.
pub const DELTA_MAGIC: &[u8; 8] = b"FORSKEY\0";
/// Format version for sparse binary shape-key delta assets.
pub const DELTA_VERSION: u32 = 1;
/// Header size in bytes: magic (8) + version (4) + basis_vertex_count (4) + entry_count (4).
pub const DELTA_HEADER_BYTES: usize = 20;
/// Entry size in bytes: vertex_index (4) + dx (8) + dy (8) + dz (8).
pub const DELTA_ENTRY_BYTES: usize = 28;

const TOPO_MAGIC: &[u8; 8] = b"FORTOPO\0";
const TOPO_VERSION: u32 = 1;

fn default_min() -> f64 {
    DEFAULT_MIN_VALUE
}

fn default_max() -> f64 {
    DEFAULT_MAX_VALUE
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Normalizes `-0.0` to `+0.0` so content hashes stay canonical.
pub fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Returns true when all components of `delta` are exactly zero.
pub fn is_zero_delta(delta: [f64; 3]) -> bool {
    delta[0] == 0.0 && delta[1] == 0.0 && delta[2] == 0.0
}

/// One sparse non-zero vertex displacement in mesh-local metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SparseDelta {
    /// Zero-based index into the basis mesh's sorted vertex ID order.
    pub vertex: u32,
    /// Relative displacement `[dx, dy, dz]` in metres (finite, non-zero).
    pub delta: [f64; 3],
}

/// Decoded contents of a sparse binary shape-key delta asset.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeKeyDeltaData {
    /// Vertex count of the basis mesh when the key was created.
    pub basis_vertex_count: u32,
    /// Strictly ascending non-zero vertex displacements.
    pub deltas: Vec<SparseDelta>,
}

fn corrupt_delta(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, message)
        .hint("restore the asset file or recreate the shape key")
}

/// Encodes validated sparse non-zero deltas into canonical little-endian binary bytes.
pub fn encode_deltas(basis_vertex_count: u32, deltas: &[SparseDelta]) -> Result<Vec<u8>, Error> {
    let mut prev: Option<u32> = None;
    for entry in deltas {
        if entry.vertex >= basis_vertex_count {
            return Err(Error::new(
                Code::ShapekeyVertexOutOfRange,
                "/offsets",
                format!(
                    "vertex index {} is outside basis vertex count {basis_vertex_count}",
                    entry.vertex
                ),
            ));
        }
        if let Some(p) = prev {
            if entry.vertex <= p {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/offsets",
                    "sparse delta vertex indices must be strictly ascending",
                ));
            }
        }
        prev = Some(entry.vertex);
        if !entry.delta.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::ShapekeyValueNotFinite,
                "/offsets",
                "shape key delta must be finite",
            ));
        }
        if is_zero_delta(entry.delta) {
            return Err(Error::new(
                Code::InputInvalid,
                "/offsets",
                "sparse delta asset stores only non-zero displacements",
            ));
        }
    }
    let entry_count = u32::try_from(deltas.len()).map_err(|_| {
        Error::new(
            Code::LimitExceeded,
            "/offsets",
            "shape key delta count exceeds u32 range",
        )
    })?;
    let total = DELTA_HEADER_BYTES
        .checked_add(
            deltas
                .len()
                .checked_mul(DELTA_ENTRY_BYTES)
                .ok_or_else(|| Error::new(Code::LimitExceeded, "", "delta asset size overflow"))?,
        )
        .ok_or_else(|| Error::new(Code::LimitExceeded, "", "delta asset size overflow"))?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(DELTA_MAGIC);
    out.extend_from_slice(&DELTA_VERSION.to_le_bytes());
    out.extend_from_slice(&basis_vertex_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    for entry in deltas {
        out.extend_from_slice(&entry.vertex.to_le_bytes());
        for c in entry.delta {
            out.extend_from_slice(&normalize_zero(c).to_le_bytes());
        }
    }
    Ok(out)
}

/// Decodes and validates a sparse binary shape-key delta asset, checking all bounds before allocating.
pub fn decode_deltas(bytes: &[u8], path: &str) -> Result<ShapeKeyDeltaData, Error> {
    if bytes.len() < DELTA_HEADER_BYTES {
        return Err(corrupt_delta(path, "shape key delta asset is truncated"));
    }
    if &bytes[0..8] != DELTA_MAGIC {
        return Err(corrupt_delta(path, "shape key delta asset has wrong magic"));
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes"));
    if version != DELTA_VERSION {
        return Err(corrupt_delta(
            path,
            format!("unsupported shape key delta version {version}"),
        ));
    }
    let basis_vertex_count = u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes"));
    let entry_count = u32::from_le_bytes(bytes[16..20].try_into().expect("4 bytes"));
    if entry_count > basis_vertex_count {
        return Err(corrupt_delta(
            path,
            "shape key delta entry_count exceeds basis_vertex_count",
        ));
    }
    let count_usize = usize::try_from(entry_count)
        .map_err(|_| corrupt_delta(path, "shape key delta entry_count overflows"))?;
    let expected_len = count_usize
        .checked_mul(DELTA_ENTRY_BYTES)
        .and_then(|n| n.checked_add(DELTA_HEADER_BYTES))
        .ok_or_else(|| corrupt_delta(path, "shape key delta asset length overflows"))?;
    if bytes.len() != expected_len {
        return Err(corrupt_delta(
            path,
            format!(
                "shape key delta asset has {} bytes, expected {expected_len}",
                bytes.len()
            ),
        ));
    }
    let mut deltas = Vec::with_capacity(count_usize);
    let mut prev: Option<u32> = None;
    let mut cursor = DELTA_HEADER_BYTES;
    for _ in 0..count_usize {
        let vertex = u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().expect("4 bytes"));
        let dx = f64::from_le_bytes(bytes[cursor + 4..cursor + 12].try_into().expect("8 bytes"));
        let dy = f64::from_le_bytes(bytes[cursor + 12..cursor + 20].try_into().expect("8 bytes"));
        let dz = f64::from_le_bytes(bytes[cursor + 20..cursor + 28].try_into().expect("8 bytes"));
        cursor += DELTA_ENTRY_BYTES;
        if vertex >= basis_vertex_count {
            return Err(corrupt_delta(
                path,
                format!("shape key delta vertex {vertex} >= basis_vertex_count"),
            ));
        }
        if let Some(p) = prev {
            if vertex <= p {
                return Err(corrupt_delta(
                    path,
                    "shape key delta vertices are not strictly ascending",
                ));
            }
        }
        prev = Some(vertex);
        let delta = [dx, dy, dz];
        if !delta.iter().all(|c| c.is_finite()) || is_zero_delta(delta) {
            return Err(corrupt_delta(
                path,
                "shape key delta entry must be finite and non-zero",
            ));
        }
        deltas.push(SparseDelta {
            vertex,
            delta: delta.map(normalize_zero),
        });
    }
    Ok(ShapeKeyDeltaData {
        basis_vertex_count,
        deltas,
    })
}

/// Content-addressed handle to a sparse binary shape-key delta asset.
#[derive(Debug, Clone)]
pub struct ShapeKeyDeltaHandle(Arc<DeltaShared>);

#[derive(Debug)]
struct DeltaShared {
    id: AssetId,
    data: OnceLock<operation::Result<ShapeKeyDeltaData>>,
    bytes: OnceLock<Arc<[u8]>>,
    folder: Option<Arc<Path>>,
}

impl ShapeKeyDeltaHandle {
    /// Builds a handle backed directly by encoded canonical binary bytes.
    pub fn from_bytes(bytes: Vec<u8>) -> operation::Result<Self> {
        let id = AssetId::of(&bytes);
        let decoded = decode_deltas(&bytes, &assets::place(&id))?;
        let arc_bytes: Arc<[u8]> = bytes.into();
        Ok(Self(Arc::new(DeltaShared {
            id,
            data: OnceLock::from(Ok(decoded)),
            bytes: OnceLock::from(arc_bytes),
            folder: None,
        })))
    }

    /// Builds a handle from sparse delta data, encoding it canonically.
    pub fn from_data(basis_vertex_count: u32, deltas: &[SparseDelta]) -> operation::Result<Self> {
        let bytes = encode_deltas(basis_vertex_count, deltas)?;
        let id = AssetId::of(&bytes);
        let arc_bytes: Arc<[u8]> = bytes.into();
        let data = ShapeKeyDeltaData {
            basis_vertex_count,
            deltas: deltas
                .iter()
                .map(|d| SparseDelta {
                    vertex: d.vertex,
                    delta: d.delta.map(normalize_zero),
                })
                .collect(),
        };
        Ok(Self(Arc::new(DeltaShared {
            id,
            data: OnceLock::from(Ok(data)),
            bytes: OnceLock::from(arc_bytes),
            folder: None,
        })))
    }

    /// Creates a lazy handle referring to `assets/<id>` inside `folder`.
    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(DeltaShared {
            id,
            data: OnceLock::new(),
            bytes: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    /// Creates a detached lazy handle (used during generic JSON deserialization before a folder is attached).
    pub(crate) fn stored_detached(id: AssetId) -> Self {
        Self(Arc::new(DeltaShared {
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

    /// Returns the decoded sparse deltas, loading and verifying `assets/<id>` if needed.
    pub fn get(&self) -> operation::Result<&ShapeKeyDeltaData> {
        let res = self.0.data.get_or_init(|| {
            let Some(folder) = self.0.folder.as_deref() else {
                return Err(corrupt_delta(
                    &assets::place(&self.0.id),
                    "shape key delta asset is not loaded",
                ));
            };
            let bytes = assets::read(folder, &self.0.id)?;
            decode_deltas(&bytes, &assets::place(&self.0.id))
        });
        res.as_ref().map_err(Clone::clone)
    }

    /// Returns the canonical binary bytes if cached in memory.
    pub(crate) fn cached_bytes(&self) -> Option<Arc<[u8]>> {
        self.0.bytes.get().cloned()
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }
}

impl PartialEq for ShapeKeyDeltaHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Serialize for ShapeKeyDeltaHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.id.to_string())
    }
}

impl<'de> Deserialize<'de> for ShapeKeyDeltaHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let id: AssetId = text.parse().map_err(de::Error::custom)?;
        Ok(Self::stored_detached(id))
    }
}

impl JsonSchema for ShapeKeyDeltaHandle {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("ShapeKeyDeltaAssetId")
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "minLength": 64,
            "maxLength": 64,
            "pattern": "^[0-9a-f]{64}$",
            "description": "SHA-256 hex ID of the sparse binary shape key delta asset in assets/."
        })
    }
}

/// One authored relative shape key on a mesh asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShapeKey {
    /// Content-addressed sparse binary delta asset SHA-256 (`assets/<sha256>`).
    pub asset: ShapeKeyDeltaHandle,
    /// Number of non-zero sparse vertex deltas stored in `asset`.
    pub delta_count: u32,
    /// Current resting blend weight (default `0.0`).
    #[serde(default)]
    pub value: f64,
    /// Minimum allowed weight (default `0.0`, within `[-10.0, 10.0]`).
    #[serde(default = "default_min")]
    pub min: f64,
    /// Maximum allowed weight (default `1.0`, within `[-10.0, 10.0]`).
    #[serde(default = "default_max")]
    pub max: f64,
    /// When true, excluded from evaluation.
    #[serde(default, skip_serializing_if = "is_false")]
    pub muted: bool,
}

/// Shape-key collection attached to one mesh asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MeshShapeKeys {
    /// Basis mesh vertex count when the shape keys were created.
    pub basis_vertex_count: u32,
    /// Deterministic SHA-256 of mesh topology (vertex count and face corner vertex indices).
    pub topology_sha256: String,
    /// Named shape keys on this mesh in deterministic ID order.
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub keys: BTreeMap<String, ShapeKey>,
}

/// Computes the deterministic topology digest of a mesh asset.
///
/// Includes vertex count and face corner vertex indices (in sorted polygon then triangle order,
/// indexing vertices by sorted vertex ID order). Excludes vertex positions and custom attributes
/// so non-topology edits do not invalidate existing shape keys.
pub fn topology_sha256(asset: &MeshAsset) -> String {
    let mut hasher = Sha256::new();
    hasher.update(TOPO_MAGIC);
    hasher.update(TOPO_VERSION.to_le_bytes());
    hasher.update((asset.vertices.len() as u64).to_le_bytes());

    let vertex_index: BTreeMap<&str, u32> = asset
        .vertices
        .keys()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i as u32))
        .collect();

    let face_count = (asset.polygons.len() + asset.triangles.len()) as u64;
    hasher.update(face_count.to_le_bytes());
    for polygon in asset.polygons.values() {
        hasher.update((polygon.vertices.len() as u32).to_le_bytes());
        for vid in &polygon.vertices {
            let idx = vertex_index.get(vid.as_str()).copied().unwrap_or(u32::MAX);
            hasher.update(idx.to_le_bytes());
        }
    }
    for tri in asset.triangles.values() {
        hasher.update(3_u32.to_le_bytes());
        for vid in &tri.vertices {
            let idx = vertex_index.get(vid.as_str()).copied().unwrap_or(u32::MAX);
            hasher.update(idx.to_le_bytes());
        }
    }
    let digest: [u8; 32] = hasher.finalize().into();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Validates that `mesh_keys` still matches `asset`'s topology, returning `shapekey.stale` if not.
pub fn check_not_stale(
    mesh_id: &str,
    asset: &MeshAsset,
    mesh_keys: &MeshShapeKeys,
) -> operation::Result<()> {
    let current_hash = topology_sha256(asset);
    if asset.vertices.len() != mesh_keys.basis_vertex_count as usize
        || current_hash != mesh_keys.topology_sha256
    {
        return Err(Error::new(
            Code::ShapekeyStale,
            format!("/shape_keys/{mesh_id}"),
            format!(
                "shape keys on mesh {} are stale because its topology changed",
                quoted(mesh_id)
            ),
        )
        .hint("remove the stale shape keys with shapekey.remove and recreate them for the new topology"));
    }
    Ok(())
}

/// Validates shape-key `(value, min, max)` bounds and finiteness.
pub fn check_value_and_range(value: f64, min: f64, max: f64) -> operation::Result<()> {
    if !min.is_finite() {
        return Err(Error::new(
            Code::ShapekeyValueNotFinite,
            "/min",
            "shape key min bound must be finite",
        ));
    }
    if !max.is_finite() {
        return Err(Error::new(
            Code::ShapekeyValueNotFinite,
            "/max",
            "shape key max bound must be finite",
        ));
    }
    if !value.is_finite() {
        return Err(Error::new(
            Code::ShapekeyValueNotFinite,
            "/value",
            "shape key value must be finite",
        ));
    }
    if !(HARD_MIN_VALUE..=HARD_MAX_VALUE).contains(&min)
        || !(HARD_MIN_VALUE..=HARD_MAX_VALUE).contains(&max)
        || min > max
    {
        return Err(Error::new(
            Code::ShapekeyValueOutOfRange,
            "/min",
            format!(
                "shape key range [{min}, {max}] must satisfy {HARD_MIN_VALUE} <= min <= max <= {HARD_MAX_VALUE}"
            ),
        ));
    }
    if !(min..=max).contains(&value) {
        return Err(Error::new(
            Code::ShapekeyValueOutOfRange,
            "/value",
            format!("shape key value {value} is outside permitted range [{min}, {max}]"),
        )
        .hint("adjust value or widen min/max within [-10.0, 10.0]"));
    }
    Ok(())
}

/// Validates a shape key's structural invariants inside `Scene::validate` / `delta::validate`.
///
/// Intentionally does NOT reject stale mesh topology so projects remain inspectable and
/// repairable via `shapekey.remove` (stale topology returns `shapekey.stale` during evaluation,
/// query, and mutation).
pub(crate) fn validate_entry(
    scene: &Scene,
    mesh_id: &str,
    mesh_keys: &MeshShapeKeys,
) -> scene::Result<()> {
    if !scene.mesh_assets.contains_key(mesh_id) {
        return fail(format!(
            "shape_keys refers to missing mesh asset: {mesh_id}"
        ));
    }
    if mesh_keys.topology_sha256.len() != 64
        || !mesh_keys
            .topology_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return fail(format!(
            "shape_keys/{mesh_id}: topology_sha256 must be 64 lowercase hex chars"
        ));
    }
    if mesh_keys.keys.len() > MAX_SHAPE_KEYS_PER_MESH {
        return fail(format!(
            "shape_keys/{mesh_id}: exceeds {MAX_SHAPE_KEYS_PER_MESH} shape keys"
        ));
    }
    for (key_name, key) in &mesh_keys.keys {
        if !valid_id(key_name) {
            return fail(format!(
                "shape_keys/{mesh_id}: invalid shape key name {key_name}"
            ));
        }
        check_value_and_range(key.value, key.min, key.max).map_err(|e| {
            scene::SceneError(format!(
                "shape_keys/{mesh_id}/keys/{key_name}: {}",
                e.message
            ))
        })?;
        if key.delta_count > mesh_keys.basis_vertex_count {
            return fail(format!(
                "shape_keys/{mesh_id}/keys/{key_name}: delta_count exceeds basis_vertex_count"
            ));
        }
    }
    Ok(())
}

/// Validates all `shape_keys` entries on `scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (mesh_id, mesh_keys) in &scene.shape_keys {
        validate_entry(scene, mesh_id, mesh_keys)?;
    }
    Ok(())
}

/// Attaches the project folder to every detached `ShapeKeyDeltaHandle` on `scene`.
pub(crate) fn attach_folders(scene: &mut Scene, folder: &Arc<Path>) {
    if scene.shape_keys.is_empty() {
        return;
    }
    for mesh_keys in scene.shape_keys.values_mut() {
        for key in mesh_keys.keys.values_mut() {
            if key.asset.0.folder.is_none() && key.asset.0.bytes.get().is_none() {
                key.asset = ShapeKeyDeltaHandle::stored(Arc::clone(folder), key.asset.id());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::Triangle;

    fn tri_asset(z2: f64) -> MeshAsset {
        MeshAsset {
            vertices: BTreeMap::from([
                ("v0".into(), [0.0, 0.0, 0.0]),
                ("v1".into(), [1.0, 0.0, 0.0]),
                ("v2".into(), [0.0, 1.0, z2]),
            ]),
            triangles: BTreeMap::from([(
                "t0".into(),
                Triangle {
                    vertices: ["v0".into(), "v1".into(), "v2".into()],
                    uv_layers: BTreeMap::new(),
                    corner_normals: None,
                    corner_colors: None,
                    material_slot: None,
                },
            )]),
            ..MeshAsset::default()
        }
    }

    #[test]
    fn binary_delta_codec_roundtrip_and_bounds_checks() {
        let deltas = vec![
            SparseDelta {
                vertex: 0,
                delta: [-0.0, 0.5, 0.0],
            },
            SparseDelta {
                vertex: 2,
                delta: [0.0, 0.0, 0.01],
            },
        ];
        let encoded = encode_deltas(3, &deltas).unwrap();
        assert_eq!(encoded.len(), DELTA_HEADER_BYTES + 2 * DELTA_ENTRY_BYTES);
        let decoded = decode_deltas(&encoded, "/assets/test").unwrap();
        assert_eq!(decoded.basis_vertex_count, 3);
        assert_eq!(decoded.deltas.len(), 2);
        assert_eq!(decoded.deltas[0].delta[0].to_bits(), 0.0_f64.to_bits());

        // Truncated header.
        assert_eq!(
            decode_deltas(&encoded[..10], "/a").unwrap_err().code,
            Code::ProjectCorrupt
        );
        // Bad magic.
        let mut bad = encoded.clone();
        bad[0] = b'X';
        assert_eq!(
            decode_deltas(&bad, "/a").unwrap_err().code,
            Code::ProjectCorrupt
        );
        // Bad version.
        let mut bad = encoded.clone();
        bad[8..12].copy_from_slice(&99_u32.to_le_bytes());
        assert_eq!(
            decode_deltas(&bad, "/a").unwrap_err().code,
            Code::ProjectCorrupt
        );
        // Huge entry_count rejected BEFORE allocation.
        let mut bad = vec![0_u8; DELTA_HEADER_BYTES];
        bad[0..8].copy_from_slice(DELTA_MAGIC);
        bad[8..12].copy_from_slice(&DELTA_VERSION.to_le_bytes());
        bad[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        bad[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            decode_deltas(&bad, "/a").unwrap_err().code,
            Code::ProjectCorrupt
        );
        // entry_count > basis_vertex_count.
        let mut bad = encoded.clone();
        bad[12..16].copy_from_slice(&1_u32.to_le_bytes());
        assert_eq!(
            decode_deltas(&bad, "/a").unwrap_err().code,
            Code::ProjectCorrupt
        );
        // Trailing byte.
        let mut bad = encoded.clone();
        bad.push(0);
        assert_eq!(
            decode_deltas(&bad, "/a").unwrap_err().code,
            Code::ProjectCorrupt
        );
        // Encode error paths.
        assert_eq!(
            encode_deltas(
                2,
                &[SparseDelta {
                    vertex: 2,
                    delta: [1.0, 0.0, 0.0]
                }]
            )
            .unwrap_err()
            .code,
            Code::ShapekeyVertexOutOfRange
        );
        assert_eq!(
            encode_deltas(
                3,
                &[
                    SparseDelta {
                        vertex: 1,
                        delta: [1.0, 0.0, 0.0]
                    },
                    SparseDelta {
                        vertex: 1,
                        delta: [1.0, 0.0, 0.0]
                    },
                ]
            )
            .unwrap_err()
            .code,
            Code::InputInvalid
        );
        assert_eq!(
            encode_deltas(
                3,
                &[SparseDelta {
                    vertex: 0,
                    delta: [f64::NAN, 0.0, 0.0]
                }]
            )
            .unwrap_err()
            .code,
            Code::ShapekeyValueNotFinite
        );
        assert_eq!(
            encode_deltas(
                3,
                &[SparseDelta {
                    vertex: 0,
                    delta: [0.0, 0.0, 0.0]
                }]
            )
            .unwrap_err()
            .code,
            Code::InputInvalid
        );
    }

    #[test]
    fn topology_hash_ignores_positions_and_detects_connectivity_changes() {
        let a = tri_asset(0.0);
        let b = tri_asset(5.0);
        assert_eq!(topology_sha256(&a), topology_sha256(&b));

        let mut c = tri_asset(0.0);
        c.triangles.get_mut("t0").unwrap().vertices = ["v0".into(), "v2".into(), "v1".into()];
        assert_ne!(topology_sha256(&a), topology_sha256(&c));

        let mut d = tri_asset(0.0);
        d.vertices.insert("v3".into(), [1.0, 1.0, 0.0]);
        assert_ne!(topology_sha256(&a), topology_sha256(&d));
    }

    #[test]
    fn range_and_value_validation() {
        assert!(check_value_and_range(0.5, 0.0, 1.0).is_ok());
        assert!(check_value_and_range(-10.0, -10.0, 10.0).is_ok());
        assert_eq!(
            check_value_and_range(f64::NAN, 0.0, 1.0).unwrap_err().code,
            Code::ShapekeyValueNotFinite
        );
        assert_eq!(
            check_value_and_range(0.0, f64::NEG_INFINITY, 1.0)
                .unwrap_err()
                .code,
            Code::ShapekeyValueNotFinite
        );
        assert_eq!(
            check_value_and_range(0.0, 0.0, f64::INFINITY)
                .unwrap_err()
                .code,
            Code::ShapekeyValueNotFinite
        );
        assert_eq!(
            check_value_and_range(2.0, 0.0, 1.0).unwrap_err().code,
            Code::ShapekeyValueOutOfRange
        );
        assert_eq!(
            check_value_and_range(0.0, -11.0, 1.0).unwrap_err().code,
            Code::ShapekeyValueOutOfRange
        );
        assert_eq!(
            check_value_and_range(0.0, 1.0, 0.0).unwrap_err().code,
            Code::ShapekeyValueOutOfRange
        );
    }

    #[test]
    fn delta_handle_serde_and_detached_error() {
        let handle = ShapeKeyDeltaHandle::from_data(
            3,
            &[SparseDelta {
                vertex: 1,
                delta: [0.0, 0.0, 0.1],
            }],
        )
        .unwrap();
        let bytes = handle.cached_bytes().unwrap();
        let handle2 = ShapeKeyDeltaHandle::from_bytes(bytes.to_vec()).unwrap();
        assert_eq!(handle, handle2);
        assert_eq!(handle.id(), handle2.id());

        let json = serde_json::to_string(&handle).unwrap();
        let detached: ShapeKeyDeltaHandle = serde_json::from_str(&json).unwrap();
        assert_eq!(detached.id(), handle.id());
        assert_eq!(detached.get().unwrap_err().code, Code::ProjectCorrupt);

        // Default min/max deserialization and JsonSchema generation.
        let minimal = format!(r#"{{"asset":{json},"delta_count":1}}"#);
        let sk: ShapeKey = serde_json::from_str(&minimal).unwrap();
        assert_eq!(sk.min, DEFAULT_MIN_VALUE);
        assert_eq!(sk.max, DEFAULT_MAX_VALUE);
        assert_eq!(sk.value, 0.0);
        let _schema = schemars::schema_for!(ShapeKeyDeltaHandle);
    }

    #[test]
    fn decode_rejects_corrupt_entries_and_polygon_hash_and_validate_errors() {
        let make_raw = |basis: u32, vertex: u32, delta: [f64; 3]| {
            let mut buf = Vec::with_capacity(DELTA_HEADER_BYTES + DELTA_ENTRY_BYTES);
            buf.extend_from_slice(DELTA_MAGIC);
            buf.extend_from_slice(&DELTA_VERSION.to_le_bytes());
            buf.extend_from_slice(&basis.to_le_bytes());
            buf.extend_from_slice(&1_u32.to_le_bytes());
            buf.extend_from_slice(&vertex.to_le_bytes());
            for c in delta {
                buf.extend_from_slice(&c.to_le_bytes());
            }
            buf
        };
        // vertex >= basis_vertex_count
        assert_eq!(
            decode_deltas(&make_raw(2, 5, [1.0, 0.0, 0.0]), "/a")
                .unwrap_err()
                .code,
            Code::ProjectCorrupt
        );
        // non-finite delta
        assert_eq!(
            decode_deltas(&make_raw(2, 0, [f64::NAN, 0.0, 0.0]), "/a")
                .unwrap_err()
                .code,
            Code::ProjectCorrupt
        );
        // zero delta
        assert_eq!(
            decode_deltas(&make_raw(2, 0, [0.0, 0.0, 0.0]), "/a")
                .unwrap_err()
                .code,
            Code::ProjectCorrupt
        );
        // non-ascending vertices
        let mut dup = Vec::with_capacity(DELTA_HEADER_BYTES + 2 * DELTA_ENTRY_BYTES);
        dup.extend_from_slice(DELTA_MAGIC);
        dup.extend_from_slice(&DELTA_VERSION.to_le_bytes());
        dup.extend_from_slice(&4_u32.to_le_bytes());
        dup.extend_from_slice(&2_u32.to_le_bytes());
        for v in [2_u32, 1_u32] {
            dup.extend_from_slice(&v.to_le_bytes());
            for c in [1.0_f64, 0.0, 0.0] {
                dup.extend_from_slice(&c.to_le_bytes());
            }
        }
        assert_eq!(
            decode_deltas(&dup, "/a").unwrap_err().code,
            Code::ProjectCorrupt
        );

        // Polygon topology hashing.
        let mut poly_mesh = MeshAsset {
            vertices: BTreeMap::from([
                ("v0".into(), [0.0, 0.0, 0.0]),
                ("v1".into(), [1.0, 0.0, 0.0]),
                ("v2".into(), [1.0, 1.0, 0.0]),
                ("v3".into(), [0.0, 1.0, 0.0]),
            ]),
            ..MeshAsset::default()
        };
        poly_mesh.polygons.insert(
            "p0".into(),
            crate::mesh::Polygon {
                vertices: vec!["v0".into(), "v1".into(), "v2".into(), "v3".into()],
                ..crate::mesh::Polygon::default()
            },
        );
        let h1 = topology_sha256(&poly_mesh);
        poly_mesh.polygons.get_mut("p0").unwrap().vertices.reverse();
        assert_ne!(h1, topology_sha256(&poly_mesh));

        // validate_entry error paths.
        let handle = ShapeKeyDeltaHandle::from_data(
            3,
            &[SparseDelta {
                vertex: 0,
                delta: [0.0, 0.0, 0.1],
            }],
        )
        .unwrap();
        let valid_hash = "0".repeat(64);
        let mk_key = |delta_count: u32, value: f64| ShapeKey {
            asset: handle.clone(),
            delta_count,
            value,
            min: 0.0,
            max: 1.0,
            muted: false,
        };
        let mut scene = Scene::default();
        let missing_entry = MeshShapeKeys {
            basis_vertex_count: 3,
            topology_sha256: valid_hash.clone(),
            keys: BTreeMap::new(),
        };
        assert!(validate_entry(&scene, "missing", &missing_entry).is_err());

        scene.mesh_assets.insert("m".into(), tri_asset(0.0).into());
        let bad_hash = MeshShapeKeys {
            basis_vertex_count: 3,
            topology_sha256: "short".into(),
            keys: BTreeMap::new(),
        };
        assert!(validate_entry(&scene, "m", &bad_hash).is_err());

        let too_many = MeshShapeKeys {
            basis_vertex_count: 3,
            topology_sha256: valid_hash.clone(),
            keys: (0..=MAX_SHAPE_KEYS_PER_MESH)
                .map(|i| (format!("k{i:03}"), mk_key(1, 0.0)))
                .collect(),
        };
        assert!(validate_entry(&scene, "m", &too_many).is_err());

        let bad_name = MeshShapeKeys {
            basis_vertex_count: 3,
            topology_sha256: valid_hash.clone(),
            keys: BTreeMap::from([("bad id".into(), mk_key(1, 0.0))]),
        };
        assert!(validate_entry(&scene, "m", &bad_name).is_err());

        let bad_val = MeshShapeKeys {
            basis_vertex_count: 3,
            topology_sha256: valid_hash.clone(),
            keys: BTreeMap::from([("k".into(), mk_key(1, 5.0))]),
        };
        assert!(validate_entry(&scene, "m", &bad_val).is_err());

        let bad_count = MeshShapeKeys {
            basis_vertex_count: 3,
            topology_sha256: valid_hash,
            keys: BTreeMap::from([("k".into(), mk_key(99, 0.0))]),
        };
        assert!(validate_entry(&scene, "m", &bad_count).is_err());
    }
}
