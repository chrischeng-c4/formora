//! Per-frame geometry caches stored as content-addressed binary blobs in `assets/<sha256>`.
//! See `docs/fbx-alembic.md`.
use crate::error::{Code, Error};
use crate::evaluated::{EvaluatedMesh, EvaluatedScene, Evaluator, Stage};
use crate::mesh::MeshHandle;
use crate::mesh::topology::{Domain, Mesh, Vertex};
use crate::operation;
use crate::project::{AssetId, assets};
use crate::references::{Named, Referrer};
use crate::scene::{Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Maximum input file size allowed for FBX/Alembic import (512 MiB).
pub const MAX_CACHE_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of frames allowed in one geometry cache.
pub const MAX_CACHE_FRAMES: usize = 10_000;
/// Maximum number of vertices allowed in one mesh or geometry cache frame.
pub const MAX_CACHE_VERTICES: usize = 2_000_000;
/// Maximum number of faces allowed in one geometry cache frame.
pub const MAX_CACHE_FACES: usize = 4_000_000;

/// Magic header for binary geometry cache frame assets.
pub const FRAME_MAGIC: &[u8; 8] = b"FORGCF\0\0";
/// Format version for binary geometry cache frame assets.
pub const FRAME_VERSION: u32 = 1;
/// Header size in bytes: magic (8) + version (4) + vertex_count (4) + face_count (4) + total_indices (4).
pub const FRAME_HEADER_BYTES: usize = 24;

#[inline]
fn norm_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn read_u32(bytes: &[u8], offset: usize, path: &str) -> operation::Result<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| corrupt_frame(path, "geometry cache frame is truncated"))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| corrupt_frame(path, "geometry cache frame is truncated"))?;
    Ok(u32::from_le_bytes(arr))
}

fn read_f64(bytes: &[u8], offset: usize, path: &str) -> operation::Result<f64> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| corrupt_frame(path, "geometry cache frame is truncated"))?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| corrupt_frame(path, "geometry cache frame is truncated"))?;
    Ok(f64::from_le_bytes(arr))
}

fn corrupt_frame(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, message)
        .hint("restore the cache asset file or re-import the Alembic cache")
}

/// Decoded contents of one geometry cache frame asset.
#[derive(Debug, Clone, PartialEq)]
pub struct GeometryCacheFrameData {
    /// Vertex positions in mesh-local metres (right-handed Z-up).
    pub positions: Vec<[f64; 3]>,
    /// Polygon face index lists referencing `positions`.
    pub faces: Vec<Vec<u32>>,
}

/// Encodes validated geometry cache frame data into canonical little-endian binary bytes.
pub fn encode_frame(positions: &[[f64; 3]], faces: &[Vec<u32>]) -> operation::Result<Vec<u8>> {
    if positions.len() > MAX_CACHE_VERTICES {
        return Err(Error::new(
            Code::LimitExceeded,
            "",
            format!(
                "geometry cache frame has {} vertices; limit is {MAX_CACHE_VERTICES}",
                positions.len()
            ),
        ));
    }
    if faces.len() > MAX_CACHE_FACES {
        return Err(Error::new(
            Code::LimitExceeded,
            "",
            format!(
                "geometry cache frame has {} faces; limit is {MAX_CACHE_FACES}",
                faces.len()
            ),
        ));
    }
    let vertex_count = u32::try_from(positions.len()).map_err(|_| {
        Error::new(
            Code::LimitExceeded,
            "",
            "geometry cache frame vertex count exceeds u32 range",
        )
    })?;
    let face_count = u32::try_from(faces.len()).map_err(|_| {
        Error::new(
            Code::LimitExceeded,
            "",
            "geometry cache frame face count exceeds u32 range",
        )
    })?;
    let mut total_indices_usize = 0usize;
    for face in faces {
        if face.len() < 3 {
            return Err(Error::new(
                Code::InputInvalid,
                "",
                "geometry cache face must have at least 3 vertices",
            ));
        }
        for &idx in face {
            if idx >= vertex_count {
                return Err(Error::new(
                    Code::InputInvalid,
                    "",
                    format!(
                        "geometry cache face index {idx} out of bounds for {vertex_count} vertices"
                    ),
                ));
            }
        }
        total_indices_usize = total_indices_usize.checked_add(face.len()).ok_or_else(|| {
            Error::new(
                Code::LimitExceeded,
                "",
                "geometry cache index count overflow",
            )
        })?;
    }
    let total_indices = u32::try_from(total_indices_usize).map_err(|_| {
        Error::new(
            Code::LimitExceeded,
            "",
            "geometry cache frame index count exceeds u32 range",
        )
    })?;
    for p in positions {
        if !p.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::InputInvalid,
                "",
                "geometry cache vertex position must be finite",
            ));
        }
    }
    let pos_bytes = positions
        .len()
        .checked_mul(24)
        .ok_or_else(|| Error::new(Code::LimitExceeded, "", "geometry cache size overflow"))?;
    let counts_bytes = faces
        .len()
        .checked_mul(4)
        .ok_or_else(|| Error::new(Code::LimitExceeded, "", "geometry cache size overflow"))?;
    let idx_bytes = total_indices_usize
        .checked_mul(4)
        .ok_or_else(|| Error::new(Code::LimitExceeded, "", "geometry cache size overflow"))?;
    let total_bytes = FRAME_HEADER_BYTES
        .checked_add(pos_bytes)
        .and_then(|n| n.checked_add(counts_bytes))
        .and_then(|n| n.checked_add(idx_bytes))
        .ok_or_else(|| Error::new(Code::LimitExceeded, "", "geometry cache size overflow"))?;

    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(FRAME_MAGIC);
    out.extend_from_slice(&FRAME_VERSION.to_le_bytes());
    out.extend_from_slice(&vertex_count.to_le_bytes());
    out.extend_from_slice(&face_count.to_le_bytes());
    out.extend_from_slice(&total_indices.to_le_bytes());
    for p in positions {
        for &c in p {
            out.extend_from_slice(&norm_zero(c).to_le_bytes());
        }
    }
    for face in faces {
        out.extend_from_slice(&(face.len() as u32).to_le_bytes());
    }
    for face in faces {
        for &idx in face {
            out.extend_from_slice(&idx.to_le_bytes());
        }
    }
    Ok(out)
}

/// Decodes and validates a binary geometry cache frame asset, checking all limits before allocating.
pub fn decode_frame(bytes: &[u8], path: &str) -> operation::Result<GeometryCacheFrameData> {
    if bytes.len() < FRAME_HEADER_BYTES {
        return Err(corrupt_frame(path, "geometry cache frame is truncated"));
    }
    if &bytes[0..8] != FRAME_MAGIC {
        return Err(corrupt_frame(path, "geometry cache frame has wrong magic"));
    }
    let version = read_u32(bytes, 8, path)?;
    if version != FRAME_VERSION {
        return Err(corrupt_frame(
            path,
            format!("unsupported geometry cache frame version {version}"),
        ));
    }
    let vertex_count = read_u32(bytes, 12, path)? as usize;
    let face_count = read_u32(bytes, 16, path)? as usize;
    let total_indices = read_u32(bytes, 20, path)? as usize;

    if vertex_count > MAX_CACHE_VERTICES {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!(
                "geometry cache frame declares {vertex_count} vertices; limit is {MAX_CACHE_VERTICES}"
            ),
        ));
    }
    if face_count > MAX_CACHE_FACES {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!("geometry cache frame declares {face_count} faces; limit is {MAX_CACHE_FACES}"),
        ));
    }
    let pos_bytes = vertex_count
        .checked_mul(24)
        .ok_or_else(|| corrupt_frame(path, "vertex byte count overflow"))?;
    let counts_bytes = face_count
        .checked_mul(4)
        .ok_or_else(|| corrupt_frame(path, "face count byte size overflow"))?;
    let idx_bytes = total_indices
        .checked_mul(4)
        .ok_or_else(|| corrupt_frame(path, "face index byte size overflow"))?;
    let expected = FRAME_HEADER_BYTES
        .checked_add(pos_bytes)
        .and_then(|n| n.checked_add(counts_bytes))
        .and_then(|n| n.checked_add(idx_bytes))
        .ok_or_else(|| corrupt_frame(path, "frame byte size overflow"))?;
    if bytes.len() != expected {
        return Err(corrupt_frame(
            path,
            format!(
                "geometry cache frame has {} bytes, expected {expected}",
                bytes.len()
            ),
        ));
    }

    let mut cursor = FRAME_HEADER_BYTES;
    let mut positions = Vec::with_capacity(vertex_count);
    for _ in 0..vertex_count {
        let x = read_f64(bytes, cursor, path)?;
        let y = read_f64(bytes, cursor + 8, path)?;
        let z = read_f64(bytes, cursor + 16, path)?;
        cursor += 24;
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return Err(corrupt_frame(
                path,
                "geometry cache frame contains non-finite position",
            ));
        }
        positions.push([norm_zero(x), norm_zero(y), norm_zero(z)]);
    }

    let mut counts = Vec::with_capacity(face_count);
    let mut sum_counts = 0usize;
    for _ in 0..face_count {
        let c = read_u32(bytes, cursor, path)? as usize;
        cursor += 4;
        if c < 3 {
            return Err(corrupt_frame(
                path,
                "geometry cache face has fewer than 3 vertices",
            ));
        }
        sum_counts = sum_counts
            .checked_add(c)
            .ok_or_else(|| corrupt_frame(path, "face count sum overflow"))?;
        counts.push(c);
    }
    if sum_counts != total_indices {
        return Err(corrupt_frame(
            path,
            "geometry cache face counts do not match total_indices",
        ));
    }

    let mut faces = Vec::with_capacity(face_count);
    for c in counts {
        let mut face = Vec::with_capacity(c);
        for _ in 0..c {
            let idx = read_u32(bytes, cursor, path)?;
            cursor += 4;
            if idx as usize >= vertex_count {
                return Err(corrupt_frame(
                    path,
                    format!("geometry cache face index {idx} out of bounds"),
                ));
            }
            face.push(idx);
        }
        faces.push(face);
    }

    Ok(GeometryCacheFrameData { positions, faces })
}

/// Content-addressed handle to a binary geometry cache frame asset.
#[derive(Debug, Clone)]
pub struct GeometryCacheFrameHandle(Arc<FrameShared>);

#[derive(Debug)]
struct FrameShared {
    id: AssetId,
    data: OnceLock<operation::Result<GeometryCacheFrameData>>,
    bytes: OnceLock<Arc<[u8]>>,
    folder: Option<Arc<Path>>,
}

impl GeometryCacheFrameHandle {
    /// Builds a handle from encoded canonical binary bytes.
    pub fn from_bytes(bytes: Vec<u8>) -> operation::Result<Self> {
        let id = AssetId::of(&bytes);
        let decoded = decode_frame(&bytes, &assets::place(&id))?;
        Ok(Self(Arc::new(FrameShared {
            id,
            data: OnceLock::from(Ok(decoded)),
            bytes: OnceLock::from(Arc::from(bytes)),
            folder: None,
        })))
    }

    /// Builds a handle from vertex positions and polygon face index lists.
    pub fn from_data(positions: &[[f64; 3]], faces: &[Vec<u32>]) -> operation::Result<Self> {
        let bytes = encode_frame(positions, faces)?;
        let id = AssetId::of(&bytes);
        let data = GeometryCacheFrameData {
            positions: positions.iter().map(|p| p.map(norm_zero)).collect(),
            faces: faces.to_vec(),
        };
        Ok(Self(Arc::new(FrameShared {
            id,
            data: OnceLock::from(Ok(data)),
            bytes: OnceLock::from(Arc::from(bytes)),
            folder: None,
        })))
    }

    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(FrameShared {
            id,
            data: OnceLock::new(),
            bytes: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    pub(crate) fn stored_detached(id: AssetId) -> Self {
        Self(Arc::new(FrameShared {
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

    /// Returns the decoded frame data, loading and verifying `assets/<id>` if needed.
    pub fn get(&self) -> operation::Result<&GeometryCacheFrameData> {
        let res = self.0.data.get_or_init(|| {
            let Some(folder) = self.0.folder.as_deref() else {
                return Err(corrupt_frame(
                    &assets::place(&self.0.id),
                    "geometry cache frame asset is not loaded",
                ));
            };
            let bytes = assets::read(folder, &self.0.id)?;
            decode_frame(&bytes, &assets::place(&self.0.id))
        });
        res.as_ref().map_err(Clone::clone)
    }

    /// Returns the canonical binary bytes if cached in memory.
    pub fn cached_bytes(&self) -> Option<Arc<[u8]>> {
        self.0.bytes.get().cloned()
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }
}

impl PartialEq for GeometryCacheFrameHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Serialize for GeometryCacheFrameHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.id.to_string())
    }
}

impl<'de> Deserialize<'de> for GeometryCacheFrameHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let id: AssetId = text.parse().map_err(de::Error::custom)?;
        Ok(Self::stored_detached(id))
    }
}

impl JsonSchema for GeometryCacheFrameHandle {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("GeometryCacheFrameAssetId")
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "minLength": 64,
            "maxLength": 64,
            "pattern": "^[0-9a-f]{64}$",
            "description": "SHA-256 hex ID of the binary geometry cache frame asset in assets/."
        })
    }
}

/// Per-entity animated geometry cache referencing content-addressed frame blobs in `assets/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GeometryCacheDoc {
    /// Mesh asset ID whose evaluated geometry is driven by this cache.
    pub mesh: String,
    /// Start time of frame 0 in seconds.
    pub start_time: f64,
    /// Uniform playback frame rate in frames per second (> 0).
    pub fps: f64,
    /// Ordered frame handles stored in `assets/<sha256>`.
    pub frames: Vec<GeometryCacheFrameHandle>,
}

impl GeometryCacheDoc {
    /// Resolves the clamped frame index at `time_seconds`.
    pub fn frame_index_at(&self, time_seconds: f64) -> usize {
        if self.frames.is_empty() || !time_seconds.is_finite() {
            return 0;
        }
        let max_idx = (self.frames.len() - 1) as f64;
        let rel = libm::round((time_seconds - self.start_time) * self.fps);
        if !rel.is_finite() || rel <= 0.0 {
            0
        } else if rel >= max_idx {
            self.frames.len() - 1
        } else {
            rel as usize
        }
    }
}

fn build_mesh_handle_from_frame(
    frame: &GeometryCacheFrameData,
    base: Option<&MeshHandle>,
) -> operation::Result<MeshHandle> {
    if let Some(base_handle) = base {
        if let Ok((topo_ref, rest_ref)) = base_handle.topology() {
            if topo_ref.count(Domain::Vertex) == frame.positions.len() {
                let mut topo = topo_ref.clone();
                let verts: Vec<Vertex> = topo.vertices().collect();
                for (vh, &pos) in verts.iter().zip(frame.positions.iter()) {
                    topo.set_position(*vh, pos)
                        .map_err(|e| Error::new(Code::SceneInvalid, "", e.message))?;
                }
                return Ok(MeshHandle::from_topology(topo, rest_ref.clone()));
            }
        }
    }
    let mesh = Mesh::from_faces(&frame.positions, &frame.faces)
        .map_err(|e| Error::new(Code::SceneInvalid, "", e.message))?;
    Ok(MeshHandle::from_topology(mesh, Default::default()))
}

fn evaluate(scene: &Scene, evaluated: &mut EvaluatedScene) -> operation::Result<()> {
    if scene.geometry_caches.is_empty() {
        return Ok(());
    }
    for cache in scene.geometry_caches.values() {
        if cache.frames.is_empty() {
            continue;
        }
        let fi = cache.frame_index_at(scene.time_seconds);
        let frame = cache.frames[fi].get()?;
        let base = evaluated.meshes.get(&cache.mesh).map(|em| &em.mesh);
        let handle = build_mesh_handle_from_frame(frame, base)?;
        let previous_positions = scene.previous_time_seconds.and_then(|prev_t| {
            let pfi = cache.frame_index_at(prev_t);
            let pframe = cache.frames[pfi].get().ok()?;
            let cur_asset = handle.get().ok()?;
            if pframe.positions.len() != cur_asset.vertices.len() {
                return None;
            }
            let map: BTreeMap<String, [f64; 3]> = cur_asset
                .vertices
                .keys()
                .zip(pframe.positions.iter())
                .map(|(vid, &pos)| (vid.clone(), pos))
                .collect();
            Some(map)
        });
        evaluated.meshes.insert(
            cache.mesh.clone(),
            EvaluatedMesh {
                mesh: handle,
                previous_positions,
            },
        );
    }
    Ok(())
}

/// Returns the `Stage::SimulationCache` evaluator for per-frame geometry caches.
pub fn evaluator() -> Evaluator {
    Evaluator {
        stage: Stage::SimulationCache,
        name: "geometry_cache",
        run: evaluate,
    }
}

/// Validates a single geometry cache entry against `scene`.
pub(crate) fn validate_entry(
    scene: &Scene,
    entity_id: &str,
    cache: &GeometryCacheDoc,
) -> crate::scene::Result<()> {
    if !valid_id(entity_id) {
        return fail(format!("invalid geometry cache entity ID: {entity_id}"));
    }
    if !scene.entities.contains_key(entity_id) {
        return fail(format!(
            "geometry_caches refers to missing entity: {entity_id}"
        ));
    }
    if !scene.mesh_assets.contains_key(&cache.mesh) {
        return fail(format!(
            "geometry_caches/{entity_id} refers to missing mesh asset: {}",
            cache.mesh
        ));
    }
    if !cache.start_time.is_finite() {
        return fail(format!(
            "geometry_caches/{entity_id}: start_time must be finite"
        ));
    }
    if !cache.fps.is_finite() || cache.fps <= 0.0 {
        return fail(format!(
            "geometry_caches/{entity_id}: fps must be finite and > 0"
        ));
    }
    if cache.frames.len() > MAX_CACHE_FRAMES {
        return fail(format!(
            "geometry_caches/{entity_id}: frame count {} exceeds limit {MAX_CACHE_FRAMES}",
            cache.frames.len()
        ));
    }
    Ok(())
}

/// Validates all `geometry_caches` entries on `scene`.
pub(crate) fn validate(scene: &Scene) -> crate::scene::Result<()> {
    for (entity_id, cache) in &scene.geometry_caches {
        validate_entry(scene, entity_id, cache)?;
    }
    Ok(())
}

/// Attaches the project folder to all stored detached geometry cache frame handles.
pub(crate) fn attach_folders(scene: &mut Scene, folder: &Arc<Path>) {
    if scene.geometry_caches.is_empty() {
        return;
    }
    for cache in scene.geometry_caches.values_mut() {
        for frame in &mut cache.frames {
            if frame.0.folder.is_none() && frame.0.bytes.get().is_none() {
                *frame = GeometryCacheFrameHandle::stored(Arc::clone(folder), frame.0.id);
            }
        }
    }
}

/// Reports entity and mesh references held by `scene.geometry_caches`.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    visit: &mut impl FnMut(Referrer<'a>, Named, &'a str),
) {
    for (entity_id, cache) in &scene.geometry_caches {
        visit(
            Referrer::GeometryCache(entity_id),
            Named::Entity,
            entity_id.as_str(),
        );
        visit(
            Referrer::GeometryCache(entity_id),
            Named::Mesh,
            cache.mesh.as_str(),
        );
    }
}

/// Updates mesh IDs referenced by `scene.geometry_caches`.
pub(crate) fn rename_mesh_refs(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for cache in scene.geometry_caches.values_mut() {
        if let Some(new_id) = renames.get(cache.mesh.as_str()) {
            cache.mesh.clone_from(new_id);
        }
    }
}
