//! Versioned little-endian simulation cache channels, manifest schema, staleness detection,
//! and `EvaluatedScene` cache playback evaluator. See `docs/sim-cache.md`.
use crate::error::{Code, Error};
use crate::evaluated::{
    EvaluatedMesh, EvaluatedScene, EvaluatedVolumeData, Particles, Volume, rows,
};
use crate::mesh::{MeshAsset, MeshHandle, Triangle};
use crate::operation::Result;
use crate::physics::PhysicsShape;
use crate::project::AssetId;
use crate::scene::{EntityKind, Geometry, Scene};
use crate::transforms::world_matrices_validated;
use glam::{DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Magic header bytes for a Formora Simulation Cache channel file.
pub const CHANNEL_MAGIC: &[u8; 4] = b"FSMC";
/// Current binary channel format version.
pub const CHANNEL_VERSION: u32 = 1;
/// Size of the fixed binary header before the payload bytes.
pub const CHANNEL_HEADER_BYTES: usize = 56;
/// Current manifest schema version.
pub const MANIFEST_VERSION: u32 = 1;
/// Default byte budget for a simulation cache (4 GiB).
pub const DEFAULT_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Maximum bytes permitted in a single channel asset (1 GiB).
pub const MAX_CHANNEL_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum length of a channel, entity, or event string identifier.
pub const MAX_ID_BYTES: usize = 1024;
/// Maximum cell count in a single dense voxel grid.
pub const MAX_VOXEL_CELLS: usize = 64_000_000;
/// Maximum element count for a single vector inside a channel payload.
pub const MAX_ELEMENTS: usize = 16_000_000;

/// Channel kind tag written at header bytes `8..12` (little-endian `u32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum ChannelKind {
    RigidBodies = 1,
    VertexPositions = 2,
    VariableMesh = 3,
    Points = 4,
    Voxels = 5,
    Events = 6,
}

impl ChannelKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RigidBodies => "rigid_bodies",
            Self::VertexPositions => "vertex_positions",
            Self::VariableMesh => "variable_mesh",
            Self::Points => "points",
            Self::Voxels => "voxels",
            Self::Events => "events",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "rigid_bodies" => Some(Self::RigidBodies),
            "vertex_positions" => Some(Self::VertexPositions),
            "variable_mesh" => Some(Self::VariableMesh),
            "points" => Some(Self::Points),
            "voxels" => Some(Self::Voxels),
            "events" => Some(Self::Events),
            _ => None,
        }
    }

    fn from_u32(tag: u32) -> Option<Self> {
        match tag {
            1 => Some(Self::RigidBodies),
            2 => Some(Self::VertexPositions),
            3 => Some(Self::VariableMesh),
            4 => Some(Self::Points),
            5 => Some(Self::Voxels),
            6 => Some(Self::Events),
            _ => None,
        }
    }
}

/// One rigid body's state at a cached frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RigidBodySample {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
    pub linear_velocity: [f64; 3],
    pub angular_velocity: [f64; 3],
    pub asleep: bool,
}

/// Variable-topology triangle mesh at a cached frame (e.g. fracture or remeshed fluid surface).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VariableMeshSample {
    pub positions: Vec<[f64; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

/// Point cloud at a cached frame (e.g. particles or splash droplets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PointCloudSample {
    pub positions: Vec<[f64; 3]>,
    pub velocities: Option<Vec<[f64; 3]>>,
    pub radii: Option<Vec<f64>>,
}

/// Dense scalar voxel grid at a cached frame (e.g. smoke/fire density or temperature).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VoxelGridSample {
    pub dims: [u32; 3],
    pub voxel_size: f64,
    pub origin: [f64; 3],
    pub channel: String,
    pub values: Vec<f32>,
}

/// Simulation event recorded during a frame step.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct SimEventSample {
    pub kind: String,
    pub a: String,
    pub b: String,
    pub detail: String,
}

/// Decoded payload of a single simulation cache channel asset.
#[derive(Debug, Clone, PartialEq)]
pub enum ChannelData {
    RigidBodies(BTreeMap<String, RigidBodySample>),
    VertexPositions(BTreeMap<String, Vec<[f64; 3]>>),
    VariableMesh(BTreeMap<String, VariableMeshSample>),
    Points(BTreeMap<String, PointCloudSample>),
    Voxels(BTreeMap<String, VoxelGridSample>),
    Events(Vec<SimEventSample>),
}

impl ChannelData {
    pub const fn kind(&self) -> ChannelKind {
        match self {
            Self::RigidBodies(_) => ChannelKind::RigidBodies,
            Self::VertexPositions(_) => ChannelKind::VertexPositions,
            Self::VariableMesh(_) => ChannelKind::VariableMesh,
            Self::Points(_) => ChannelKind::Points,
            Self::Voxels(_) => ChannelKind::Voxels,
            Self::Events(_) => ChannelKind::Events,
        }
    }
}

/// Manifest describing a baked simulation cache stored in `Scene::sim_caches`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SimCacheManifest {
    pub version: u32,
    pub input_hash: String,
    pub seed: u64,
    pub fps: f64,
    pub substeps: u32,
    pub solver_version: String,
    pub gravity: [f64; 3],
    pub start_frame: u32,
    pub end_frame: u32,
    pub max_bytes: u64,
    pub total_bytes: u64,
    /// Map of `frame -> channel_name -> SHA-256 asset ID`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub frames: BTreeMap<u32, BTreeMap<String, String>>,
    /// Map of `frame -> solver checkpoint SHA-256 asset ID`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checkpoints: BTreeMap<u32, String>,
    /// Gas domain IDs baked into this cache (empty for rigid-body caches).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gas_domains: Vec<String>,
    /// Per-frame solver diagnostics for gas domains: `frame -> domain_id -> stats`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gas_stats: BTreeMap<u32, BTreeMap<String, crate::gas::GasFrameStats>>,
    /// Liquid domain IDs baked into this cache (empty for non-liquid caches).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub liquid_domains: Vec<String>,
    /// Per-frame solver diagnostics for liquid domains: `frame -> domain_id -> stats`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub liquid_stats: BTreeMap<u32, BTreeMap<String, crate::liquid::LiquidFrameStats>>,
}

/// Computes a canonical SHA-256 hex digest over every physics input that determines the cache.
///
/// Any change to a rigid body's mass, density, kind, velocities, collider, joint, field,
/// or world transform changes the returned hash.
pub fn physics_input_hash(
    scene: &Scene,
    fps: f64,
    substeps: u32,
    gravity: [f64; 3],
    seed: u64,
    solver_version: &str,
) -> Result<String> {
    let worlds = world_matrices_validated(scene).ok();
    let mut bodies = BTreeMap::new();
    for (id, body) in &scene.physics_bodies {
        let matrix = worlds
            .as_ref()
            .and_then(|map| map.get(id))
            .map(|m| m.transpose().to_cols_array_2d());
        let entity_mesh_asset = scene
            .entities
            .get(id)
            .and_then(|entity| match &entity.content {
                EntityKind::Mesh {
                    geometry: Geometry::Asset { id: mesh_id },
                    ..
                } => scene.mesh_assets.get(mesh_id).map(|h| h.id().to_string()),
                _ => None,
            });
        let collider = scene.physics_colliders.get(id).map(|col| {
            let needs_mesh = matches!(
                col.shape,
                PhysicsShape::ConvexHull { points: None }
                    | PhysicsShape::Trimesh {
                        vertices: None,
                        triangles: None
                    }
            );
            json!({
                "collider": col,
                "derived_mesh_asset": if needs_mesh { entity_mesh_asset.clone() } else { None },
            })
        });
        bodies.insert(
            id.clone(),
            json!({
                "body": body,
                "collider": collider,
                "world_matrix": matrix,
            }),
        );
    }
    let mut cloth = BTreeMap::new();
    for (id, cfg) in &scene.cloth {
        let matrix = worlds
            .as_ref()
            .and_then(|map| map.get(id))
            .map(|m| m.transpose().to_cols_array_2d());
        let (entity_mesh_asset, primitive_geometry) =
            match scene.entities.get(id).map(|e| &e.content) {
                Some(EntityKind::Mesh {
                    geometry: Geometry::Asset { id: mesh_id },
                    ..
                }) => (
                    scene.mesh_assets.get(mesh_id).map(|h| h.id().to_string()),
                    None,
                ),
                Some(EntityKind::Mesh {
                    geometry: geom @ (Geometry::Plane { .. } | Geometry::Cube { .. }),
                    ..
                }) => (None, Some(geom.clone())),
                _ => (None, None),
            };
        cloth.insert(
            id.clone(),
            json!({
                "config": cfg,
                "mesh_asset": entity_mesh_asset,
                "primitive_geometry": primitive_geometry,
                "world_matrix": matrix,
            }),
        );
    }
    let mut softbodies = BTreeMap::new();
    for (id, cfg) in &scene.softbodies {
        let matrix = worlds
            .as_ref()
            .and_then(|map| map.get(id))
            .map(|m| m.transpose().to_cols_array_2d());
        let (entity_mesh_asset, primitive_geometry) =
            match scene.entities.get(id).map(|e| &e.content) {
                Some(EntityKind::Mesh {
                    geometry: Geometry::Asset { id: mesh_id },
                    ..
                }) => (
                    scene.mesh_assets.get(mesh_id).map(|h| h.id().to_string()),
                    None,
                ),
                Some(EntityKind::Mesh {
                    geometry: geom @ (Geometry::Plane { .. } | Geometry::Cube { .. }),
                    ..
                }) => (None, Some(geom.clone())),
                _ => (None, None),
            };
        softbodies.insert(
            id.clone(),
            json!({
                "config": cfg,
                "mesh_asset": entity_mesh_asset,
                "primitive_geometry": primitive_geometry,
                "world_matrix": matrix,
            }),
        );
    }
    let mut canonical = json!({
        "solver_version": solver_version,
        "fps": fps,
        "substeps": substeps,
        "gravity": gravity,
        "seed": seed,
        "bodies": bodies,
        "joints": scene.physics_joints,
        "fields": scene.physics_fields,
        "cloth": cloth,
        "softbodies": softbodies,
    });
    if !scene.particle_systems.is_empty() {
        canonical["particle_systems"] = json!(scene.particle_systems);
        let mut mesh_refs = BTreeMap::new();
        for (sys_id, sys) in &scene.particle_systems {
            let mut emitter_refs = BTreeMap::new();
            for (ei, em) in sys.emitters.iter().enumerate() {
                if let crate::particles::EmitterShape::MeshSurface { entity, mesh } = &em.shape {
                    let ent_matrix = entity.as_deref().and_then(|eid| {
                        worlds
                            .as_ref()
                            .and_then(|m| m.get(eid))
                            .map(|mat| mat.transpose().to_cols_array_2d())
                    });
                    let ent_asset = entity.as_deref().and_then(|eid| {
                        scene.entities.get(eid).and_then(|ent| match &ent.content {
                            EntityKind::Mesh {
                                geometry: Geometry::Asset { id: mid },
                                ..
                            } => scene.mesh_assets.get(mid).map(|h| h.id().to_string()),
                            _ => None,
                        })
                    });
                    let mesh_asset = mesh
                        .as_deref()
                        .and_then(|mid| scene.mesh_assets.get(mid).map(|h| h.id().to_string()));
                    emitter_refs.insert(
                        ei.to_string(),
                        json!({
                            "entity_world_matrix": ent_matrix,
                            "entity_mesh_asset": ent_asset,
                            "mesh_asset": mesh_asset,
                        }),
                    );
                }
            }
            if !emitter_refs.is_empty() {
                mesh_refs.insert(sys_id.clone(), emitter_refs);
            }
        }
        if !mesh_refs.is_empty() {
            canonical["particle_mesh_refs"] = json!(mesh_refs);
        }
    }
    if !scene.fractures.is_empty() {
        canonical["fractures"] = json!(scene.fractures);
    }
    let bytes = serde_json::to_vec(&canonical).map_err(|e| {
        Error::new(
            Code::SimCacheCorrupt,
            "/input_hash",
            format!("cannot serialize physics inputs: {e}"),
        )
    })?;
    Ok(hex_sha256(&bytes))
}

/// Computes a canonical SHA-256 hex digest over gas domains and static/kinematic obstacle inputs.
/// Intentionally excludes thread count so `1` vs `8` thread bakes share identical `input_hash`.
pub fn gas_input_hash(
    scene: &Scene,
    domain_ids: &[String],
    fps: f64,
    substeps: u32,
    gravity: [f64; 3],
    seed: u64,
    solver_version: &str,
) -> Result<String> {
    let worlds = world_matrices_validated(scene).ok();
    let mut domains = BTreeMap::new();
    for id in domain_ids {
        if let Some(d) = scene.gas_domains.get(id) {
            domains.insert(id.clone(), d);
        }
    }
    let mut obstacles = BTreeMap::new();
    for (id, body) in &scene.physics_bodies {
        if body.kind == crate::physics::PhysicsBodyKind::Dynamic || !body.enabled {
            continue;
        }
        let matrix = worlds
            .as_ref()
            .and_then(|map| map.get(id))
            .map(|m| m.transpose().to_cols_array_2d());
        let collider = scene.physics_colliders.get(id);
        obstacles.insert(
            id.clone(),
            json!({
                "kind": body.kind,
                "collider": collider,
                "world_matrix": matrix,
            }),
        );
    }
    let canonical = json!({
        "solver_version": solver_version,
        "fps": fps,
        "substeps": substeps,
        "gravity": gravity,
        "seed": seed,
        "gas_domains": domains,
        "obstacles": obstacles,
    });
    let bytes = serde_json::to_vec(&canonical).map_err(|e| {
        Error::new(
            Code::SimCacheCorrupt,
            "/input_hash",
            format!("cannot serialize gas inputs: {e}"),
        )
    })?;
    Ok(hex_sha256(&bytes))
}

/// Computes a canonical SHA-256 hex digest over liquid domains and static/kinematic obstacle inputs.
/// Intentionally excludes thread count so `1` vs `8` thread bakes share identical `input_hash`.
pub fn liquid_input_hash(
    scene: &Scene,
    domain_ids: &[String],
    fps: f64,
    substeps: u32,
    gravity: [f64; 3],
    seed: u64,
    solver_version: &str,
) -> Result<String> {
    let worlds = world_matrices_validated(scene).ok();
    let mut domains = BTreeMap::new();
    for id in domain_ids {
        if let Some(d) = scene.liquid_domains.get(id) {
            domains.insert(id.clone(), d);
        }
    }
    let mut obstacles = BTreeMap::new();
    for (id, body) in &scene.physics_bodies {
        if body.kind == crate::physics::PhysicsBodyKind::Dynamic || !body.enabled {
            continue;
        }
        let matrix = worlds
            .as_ref()
            .and_then(|map| map.get(id))
            .map(|m| m.transpose().to_cols_array_2d());
        let collider = scene.physics_colliders.get(id);
        obstacles.insert(
            id.clone(),
            json!({
                "kind": body.kind,
                "collider": collider,
                "world_matrix": matrix,
            }),
        );
    }
    let canonical = json!({
        "solver_version": solver_version,
        "fps": fps,
        "substeps": substeps,
        "gravity": gravity,
        "seed": seed,
        "liquid_domains": domains,
        "obstacles": obstacles,
    });
    let bytes = serde_json::to_vec(&canonical).map_err(|e| {
        Error::new(
            Code::SimCacheCorrupt,
            "/input_hash",
            format!("cannot serialize liquid inputs: {e}"),
        )
    })?;
    Ok(hex_sha256(&bytes))
}

/// Returns true if `manifest` no longer matches the authored scene's simulation inputs.
pub fn is_manifest_stale(scene: &Scene, manifest: &SimCacheManifest) -> bool {
    let hash_res = if !manifest.gas_domains.is_empty() {
        gas_input_hash(
            scene,
            &manifest.gas_domains,
            manifest.fps,
            manifest.substeps,
            manifest.gravity,
            manifest.seed,
            &manifest.solver_version,
        )
    } else if !manifest.liquid_domains.is_empty() {
        liquid_input_hash(
            scene,
            &manifest.liquid_domains,
            manifest.fps,
            manifest.substeps,
            manifest.gravity,
            manifest.seed,
            &manifest.solver_version,
        )
    } else {
        physics_input_hash(
            scene,
            manifest.fps,
            manifest.substeps,
            manifest.gravity,
            manifest.seed,
            &manifest.solver_version,
        )
    };
    match hash_res {
        Ok(current) => current != manifest.input_hash,
        Err(_) => true,
    }
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Maps asset read errors (missing, truncated, SHA-256 mismatch) into `sim.cache_corrupt`.
pub fn map_corrupt(path: impl Into<String>, error: Error) -> Error {
    match error.code {
        Code::ProjectCorrupt | Code::LimitExceeded => {
            Error::new(Code::SimCacheCorrupt, path.into(), error.message)
                .hint("re-bake the simulation cache with sim.bake --overwrite true")
        }
        _ => error,
    }
}

fn corrupt(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::SimCacheCorrupt, path, message.into())
        .hint("re-bake the simulation cache with sim.bake --overwrite true")
}

/// Parses a 64-character SHA-256 hex string into an [`AssetId`], returning `sim.cache_corrupt` on failure.
pub fn parse_cache_asset_id(text: &str, path: &str) -> Result<AssetId> {
    text.parse::<AssetId>().map_err(|e| map_corrupt(path, e))
}

// ---- Encoding ----

fn push_str(out: &mut Vec<u8>, value: &str, path: &str) -> Result<()> {
    if value.len() > MAX_ID_BYTES {
        return Err(corrupt(
            path,
            format!("string exceeds {MAX_ID_BYTES} bytes"),
        ));
    }
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn push_vec3(out: &mut Vec<u8>, v: [f64; 3]) {
    for c in v {
        out.extend_from_slice(&c.to_le_bytes());
    }
}

fn push_vec4(out: &mut Vec<u8>, v: [f64; 4]) {
    for c in v {
        out.extend_from_slice(&c.to_le_bytes());
    }
}

/// Encodes a [`ChannelData`] value into the versioned little-endian `FSMC` binary format.
pub fn encode_channel(data: &ChannelData) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    match data {
        ChannelData::RigidBodies(bodies) => {
            payload.extend_from_slice(&(bodies.len() as u32).to_le_bytes());
            for (id, s) in bodies {
                push_str(&mut payload, id, "/rigid_bodies")?;
                push_vec3(&mut payload, s.position);
                push_vec4(&mut payload, s.rotation);
                push_vec3(&mut payload, s.linear_velocity);
                push_vec3(&mut payload, s.angular_velocity);
                payload.push(u8::from(s.asleep));
            }
        }
        ChannelData::VertexPositions(targets) => {
            payload.extend_from_slice(&(targets.len() as u32).to_le_bytes());
            for (id, verts) in targets {
                push_str(&mut payload, id, "/vertex_positions")?;
                payload.extend_from_slice(&(verts.len() as u32).to_le_bytes());
                for p in verts {
                    push_vec3(&mut payload, *p);
                }
            }
        }
        ChannelData::VariableMesh(targets) => {
            payload.extend_from_slice(&(targets.len() as u32).to_le_bytes());
            for (id, mesh) in targets {
                push_str(&mut payload, id, "/variable_mesh")?;
                payload.extend_from_slice(&(mesh.positions.len() as u32).to_le_bytes());
                for p in &mesh.positions {
                    push_vec3(&mut payload, *p);
                }
                payload.extend_from_slice(&(mesh.triangles.len() as u32).to_le_bytes());
                for t in &mesh.triangles {
                    for idx in t {
                        payload.extend_from_slice(&idx.to_le_bytes());
                    }
                }
            }
        }
        ChannelData::Points(clouds) => {
            payload.extend_from_slice(&(clouds.len() as u32).to_le_bytes());
            for (id, cloud) in clouds {
                push_str(&mut payload, id, "/points")?;
                let count = cloud.positions.len();
                let has_vel = cloud.velocities.as_ref().is_some_and(|v| v.len() == count);
                let has_rad = cloud.radii.as_ref().is_some_and(|r| r.len() == count);
                payload.extend_from_slice(&(count as u32).to_le_bytes());
                payload.push(u8::from(has_vel));
                payload.push(u8::from(has_rad));
                for p in &cloud.positions {
                    push_vec3(&mut payload, *p);
                }
                if let Some(velocities) = cloud.velocities.as_ref().filter(|v| v.len() == count) {
                    for v in velocities {
                        push_vec3(&mut payload, *v);
                    }
                }
                if let Some(radii) = cloud.radii.as_ref().filter(|r| r.len() == count) {
                    for r in radii {
                        payload.extend_from_slice(&r.to_le_bytes());
                    }
                }
            }
        }
        ChannelData::Voxels(grids) => {
            payload.extend_from_slice(&(grids.len() as u32).to_le_bytes());
            for (id, grid) in grids {
                push_str(&mut payload, id, "/voxels")?;
                for d in grid.dims {
                    payload.extend_from_slice(&d.to_le_bytes());
                }
                payload.extend_from_slice(&grid.voxel_size.to_le_bytes());
                push_vec3(&mut payload, grid.origin);
                push_str(&mut payload, &grid.channel, "/voxels/channel")?;
                let expected = (grid.dims[0] as usize)
                    .checked_mul(grid.dims[1] as usize)
                    .and_then(|v| v.checked_mul(grid.dims[2] as usize))
                    .ok_or_else(|| corrupt("/voxels/dims", "voxel dimensions overflow"))?;
                if expected > MAX_VOXEL_CELLS || grid.values.len() != expected {
                    return Err(corrupt(
                        "/voxels/values",
                        "voxel value count does not match dimensions",
                    ));
                }
                for v in &grid.values {
                    payload.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        ChannelData::Events(events) => {
            payload.extend_from_slice(&(events.len() as u32).to_le_bytes());
            for ev in events {
                push_str(&mut payload, &ev.kind, "/events/kind")?;
                push_str(&mut payload, &ev.a, "/events/a")?;
                push_str(&mut payload, &ev.b, "/events/b")?;
                push_str(&mut payload, &ev.detail, "/events/detail")?;
            }
        }
    }
    if payload.len() as u64 > MAX_CHANNEL_BYTES {
        return Err(Error::new(
            Code::SimCacheBudgetExceeded,
            "",
            format!("channel exceeds {MAX_CHANNEL_BYTES} bytes"),
        ));
    }
    let digest = Sha256::digest(&payload);
    let mut out = Vec::with_capacity(CHANNEL_HEADER_BYTES + payload.len());
    out.extend_from_slice(CHANNEL_MAGIC);
    out.extend_from_slice(&CHANNEL_VERSION.to_le_bytes());
    out.extend_from_slice(&(data.kind() as u32).to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&digest);
    out.extend_from_slice(&payload);
    Ok(out)
}

// ---- Decoding (bounds-checked before every allocation) ----

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    path: &'a str,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.remaining() {
            return Err(corrupt(
                self.path,
                "unexpected end of cache channel payload",
            ));
        }
        let slice = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f32(&mut self) -> Result<f32> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f64(&mut self) -> Result<f64> {
        let b = self.take(8)?;
        Ok(f64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_vec3(&mut self) -> Result<[f64; 3]> {
        Ok([self.read_f64()?, self.read_f64()?, self.read_f64()?])
    }

    fn read_vec4(&mut self) -> Result<[f64; 4]> {
        Ok([
            self.read_f64()?,
            self.read_f64()?,
            self.read_f64()?,
            self.read_f64()?,
        ])
    }

    fn read_str(&mut self) -> Result<String> {
        let len = self.read_u32()? as usize;
        if len > MAX_ID_BYTES || len > self.remaining() {
            return Err(corrupt(self.path, "invalid string length in cache channel"));
        }
        let raw = self.take(len)?;
        std::str::from_utf8(raw)
            .map(ToOwned::to_owned)
            .map_err(|_| corrupt(self.path, "invalid UTF-8 string in cache channel"))
    }

    fn read_checked_count(&mut self, item_bytes: usize, max: usize) -> Result<usize> {
        let count = self.read_u32()? as usize;
        if count > max {
            return Err(corrupt(self.path, "element count exceeds limit"));
        }
        let min_bytes = count
            .checked_mul(item_bytes)
            .ok_or_else(|| corrupt(self.path, "element byte size overflows"))?;
        if min_bytes > self.remaining() {
            return Err(corrupt(
                self.path,
                "element count exceeds remaining cache payload bytes",
            ));
        }
        Ok(count)
    }
}

/// Validates header, payload length, SHA-256 checksum, and decodes a binary `FSMC` channel.
/// Never panics and never allocates from unchecked counts.
pub fn decode_channel(bytes: &[u8], path: &str) -> Result<ChannelData> {
    if bytes.len() < CHANNEL_HEADER_BYTES {
        return Err(corrupt(
            path,
            "cache channel file is truncated before header",
        ));
    }
    if &bytes[0..4] != CHANNEL_MAGIC {
        return Err(corrupt(path, "invalid cache channel magic bytes"));
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != CHANNEL_VERSION {
        return Err(corrupt(
            path,
            format!("unsupported cache channel version {version}"),
        ));
    }
    let kind_tag = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let kind = ChannelKind::from_u32(kind_tag)
        .ok_or_else(|| corrupt(path, format!("unknown cache channel kind {kind_tag}")))?;
    let flags = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if flags != 0 {
        return Err(corrupt(
            path,
            format!("unsupported cache channel flags {flags}"),
        ));
    }
    let payload_len = u64::from_le_bytes([
        bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
    ]);
    if payload_len > MAX_CHANNEL_BYTES {
        return Err(corrupt(path, "cache channel payload exceeds limit"));
    }
    let payload = &bytes[CHANNEL_HEADER_BYTES..];
    if payload_len != payload.len() as u64 {
        return Err(corrupt(
            path,
            "cache channel payload length does not match file size",
        ));
    }
    let expected_hash = &bytes[24..56];
    let actual_hash = Sha256::digest(payload);
    if actual_hash.as_slice() != expected_hash {
        return Err(corrupt(path, "cache channel SHA-256 checksum mismatch"));
    }

    let mut r = Reader {
        bytes: payload,
        pos: 0,
        path,
    };
    let data = match kind {
        ChannelKind::RigidBodies => {
            let count = r.read_checked_count(4 + 24 + 32 + 24 + 24 + 1, MAX_ELEMENTS)?;
            let mut out = BTreeMap::new();
            for _ in 0..count {
                let id = r.read_str()?;
                let position = r.read_vec3()?;
                let rotation = r.read_vec4()?;
                let linear_velocity = r.read_vec3()?;
                let angular_velocity = r.read_vec3()?;
                if !position.iter().all(|v| v.is_finite())
                    || !rotation.iter().all(|v| v.is_finite())
                    || !linear_velocity.iter().all(|v| v.is_finite())
                    || !angular_velocity.iter().all(|v| v.is_finite())
                {
                    return Err(corrupt(
                        path,
                        "non-finite rigid body value in cache channel",
                    ));
                }
                let asleep = match r.read_u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(corrupt(path, "invalid asleep flag")),
                };
                out.insert(
                    id,
                    RigidBodySample {
                        position,
                        rotation,
                        linear_velocity,
                        angular_velocity,
                        asleep,
                    },
                );
            }
            ChannelData::RigidBodies(out)
        }
        ChannelKind::VertexPositions => {
            let count = r.read_checked_count(8, MAX_ELEMENTS)?;
            let mut out = BTreeMap::new();
            for _ in 0..count {
                let id = r.read_str()?;
                let vc = r.read_checked_count(24, MAX_ELEMENTS)?;
                let mut verts = Vec::with_capacity(vc);
                for _ in 0..vc {
                    verts.push(r.read_vec3()?);
                }
                out.insert(id, verts);
            }
            ChannelData::VertexPositions(out)
        }
        ChannelKind::VariableMesh => {
            let count = r.read_checked_count(12, MAX_ELEMENTS)?;
            let mut out = BTreeMap::new();
            for _ in 0..count {
                let id = r.read_str()?;
                let vc = r.read_checked_count(24, MAX_ELEMENTS)?;
                let mut positions = Vec::with_capacity(vc);
                for _ in 0..vc {
                    positions.push(r.read_vec3()?);
                }
                let tc = r.read_checked_count(12, MAX_ELEMENTS)?;
                let mut triangles = Vec::with_capacity(tc);
                for _ in 0..tc {
                    let tri = [r.read_u32()?, r.read_u32()?, r.read_u32()?];
                    if tri.iter().any(|&idx| (idx as usize) >= positions.len()) {
                        return Err(corrupt(path, "variable mesh triangle index out of range"));
                    }
                    triangles.push(tri);
                }
                out.insert(
                    id,
                    VariableMeshSample {
                        positions,
                        triangles,
                    },
                );
            }
            ChannelData::VariableMesh(out)
        }
        ChannelKind::Points => {
            let count = r.read_checked_count(10, MAX_ELEMENTS)?;
            let mut out = BTreeMap::new();
            for _ in 0..count {
                let id = r.read_str()?;
                let pc = r.read_checked_count(24, MAX_ELEMENTS)?;
                let has_vel = match r.read_u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(corrupt(path, "invalid velocity flag")),
                };
                let has_rad = match r.read_u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(corrupt(path, "invalid radius flag")),
                };
                let mut positions = Vec::with_capacity(pc);
                for _ in 0..pc {
                    positions.push(r.read_vec3()?);
                }
                let velocities = if has_vel {
                    if pc.checked_mul(24).is_none_or(|b| b > r.remaining()) {
                        return Err(corrupt(path, "truncated point velocities"));
                    }
                    let mut v = Vec::with_capacity(pc);
                    for _ in 0..pc {
                        v.push(r.read_vec3()?);
                    }
                    Some(v)
                } else {
                    None
                };
                let radii = if has_rad {
                    if pc.checked_mul(8).is_none_or(|b| b > r.remaining()) {
                        return Err(corrupt(path, "truncated point radii"));
                    }
                    let mut rad = Vec::with_capacity(pc);
                    for _ in 0..pc {
                        rad.push(r.read_f64()?);
                    }
                    Some(rad)
                } else {
                    None
                };
                out.insert(
                    id,
                    PointCloudSample {
                        positions,
                        velocities,
                        radii,
                    },
                );
            }
            ChannelData::Points(out)
        }
        ChannelKind::Voxels => {
            let count = r.read_checked_count(48, MAX_ELEMENTS)?;
            let mut out = BTreeMap::new();
            for _ in 0..count {
                let id = r.read_str()?;
                let dims = [r.read_u32()?, r.read_u32()?, r.read_u32()?];
                let voxel_size = r.read_f64()?;
                let origin = r.read_vec3()?;
                if !voxel_size.is_finite()
                    || voxel_size <= 0.0
                    || !origin.iter().all(|v| v.is_finite())
                {
                    return Err(corrupt(
                        path,
                        "invalid voxel size or origin in cache channel",
                    ));
                }
                let channel = r.read_str()?;
                let cells = (dims[0] as usize)
                    .checked_mul(dims[1] as usize)
                    .and_then(|v| v.checked_mul(dims[2] as usize))
                    .ok_or_else(|| corrupt(path, "voxel dimensions overflow"))?;
                if cells > MAX_VOXEL_CELLS {
                    return Err(corrupt(path, "voxel cell count exceeds limit"));
                }
                let bytes_needed = cells
                    .checked_mul(4)
                    .ok_or_else(|| corrupt(path, "voxel byte count overflows"))?;
                if bytes_needed > r.remaining() {
                    return Err(corrupt(path, "truncated voxel grid values"));
                }
                let mut values = Vec::with_capacity(cells);
                for _ in 0..cells {
                    let val = r.read_f32()?;
                    if !val.is_finite() {
                        return Err(corrupt(path, "non-finite voxel value in cache channel"));
                    }
                    values.push(val);
                }
                out.insert(
                    id,
                    VoxelGridSample {
                        dims,
                        voxel_size,
                        origin,
                        channel,
                        values,
                    },
                );
            }
            ChannelData::Voxels(out)
        }
        ChannelKind::Events => {
            let count = r.read_checked_count(16, MAX_ELEMENTS)?;
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                let kind = r.read_str()?;
                let a = r.read_str()?;
                let b = r.read_str()?;
                let detail = r.read_str()?;
                out.push(SimEventSample { kind, a, b, detail });
            }
            ChannelData::Events(out)
        }
    };
    if r.remaining() != 0 {
        return Err(corrupt(path, "trailing bytes in cache channel payload"));
    }
    Ok(data)
}

// ---- EvaluatedScene playback ----

fn world_matrix_preserving_scale(current: DMat4, position: [f64; 3], rotation: [f64; 4]) -> DMat4 {
    let (scale, _, _) = current.to_scale_rotation_translation();
    let quat = DQuat::from_xyzw(rotation[0], rotation[1], rotation[2], rotation[3]);
    let normalized = if quat.is_finite() && quat.length_squared() > 0.0 {
        quat.normalize()
    } else {
        DQuat::IDENTITY
    };
    DMat4::from_scale_rotation_translation(scale, normalized, DVec3::from_array(position))
}

/// Applies decoded simulation cache channels for a frame onto an [`EvaluatedScene`].
/// If `previous` is provided, populates `previous_world` / `previous_positions` for motion vectors.
pub fn apply_channels_to_evaluated(
    evaluated: &mut EvaluatedScene,
    channels: &[ChannelData],
    previous: Option<&[ChannelData]>,
) -> Result<()> {
    let prev_rigid = previous.and_then(|list| {
        list.iter().find_map(|c| match c {
            ChannelData::RigidBodies(m) => Some(m),
            _ => None,
        })
    });
    let prev_verts = previous.and_then(|list| {
        list.iter().find_map(|c| match c {
            ChannelData::VertexPositions(m) => Some(m),
            _ => None,
        })
    });
    let prev_points = previous.and_then(|list| {
        list.iter().find_map(|c| match c {
            ChannelData::Points(m) => Some(m),
            _ => None,
        })
    });

    for channel in channels {
        match channel {
            ChannelData::RigidBodies(bodies) => {
                for (id, sample) in bodies {
                    if let Some(element) = evaluated.elements.get_mut(id) {
                        let base_world = element.world_matrix();
                        let new_world = world_matrix_preserving_scale(
                            base_world,
                            sample.position,
                            sample.rotation,
                        );
                        element.world = rows(new_world);
                        if let Some(prev) = prev_rigid.and_then(|m| m.get(id)) {
                            let prev_world = world_matrix_preserving_scale(
                                base_world,
                                prev.position,
                                prev.rotation,
                            );
                            element.previous_world = Some(rows(prev_world));
                        }
                    }
                }
            }
            ChannelData::VertexPositions(targets) => {
                for (entity_id, positions) in targets {
                    let Some((geometry, material)) =
                        evaluated
                            .elements
                            .get(entity_id)
                            .and_then(|e| match &e.content {
                                EntityKind::Mesh { geometry, material } => {
                                    Some((geometry.clone(), material.clone()))
                                }
                                _ => None,
                            })
                    else {
                        continue;
                    };
                    let mut asset = match &geometry {
                        Geometry::Asset { id: mesh_id } => {
                            let Some(eval_mesh) = evaluated.meshes.get(mesh_id) else {
                                continue;
                            };
                            eval_mesh.mesh.get()?.clone()
                        }
                        Geometry::Plane { .. } => {
                            let corners = geometry.corners();
                            let mut a = MeshAsset::default();
                            for (i, pos) in corners.iter().enumerate() {
                                a.vertices.insert(format!("v{i}"), *pos);
                            }
                            for (ti, tri) in [[0, 1, 3], [0, 3, 2]].iter().enumerate() {
                                a.triangles.insert(
                                    format!("t{ti}"),
                                    Triangle {
                                        vertices: tri.map(|i| format!("v{i}")),
                                        uv_layers: BTreeMap::new(),
                                        corner_normals: None,
                                        corner_colors: None,
                                        material_slot: None,
                                    },
                                );
                            }
                            a
                        }
                        Geometry::Cube { .. } => {
                            let corners = geometry.corners();
                            let mut a = MeshAsset::default();
                            for (i, pos) in corners.iter().enumerate() {
                                a.vertices.insert(format!("v{i}"), *pos);
                            }
                            let tris = [
                                [0, 2, 3],
                                [0, 3, 1],
                                [4, 5, 7],
                                [4, 7, 6],
                                [0, 1, 5],
                                [0, 5, 4],
                                [2, 6, 7],
                                [2, 7, 3],
                                [0, 4, 6],
                                [0, 6, 2],
                                [1, 3, 7],
                                [1, 7, 5],
                            ];
                            for (ti, tri) in tris.iter().enumerate() {
                                a.triangles.insert(
                                    format!("t{ti:02}"),
                                    Triangle {
                                        vertices: tri.map(|i| format!("v{i}")),
                                        uv_layers: BTreeMap::new(),
                                        corner_normals: None,
                                        corner_colors: None,
                                        material_slot: None,
                                    },
                                );
                            }
                            a
                        }
                    };
                    let keys: Vec<String> = asset.vertices.keys().cloned().collect();
                    let prev_map = prev_verts.and_then(|m| m.get(entity_id)).map(|prev_pos| {
                        keys.iter()
                            .zip(prev_pos.iter())
                            .map(|(k, p)| (k.clone(), *p))
                            .collect::<BTreeMap<_, _>>()
                    });
                    for (key, pos) in keys.iter().zip(positions.iter()) {
                        if let Some(v) = asset.vertices.get_mut(key) {
                            *v = *pos;
                        }
                    }
                    // Store under a unique per-entity key so shared meshes are never mutated,
                    // and reset element world transform to identity because cached vertex positions
                    // are already in world space.
                    let cache_mesh_key = format!("__sim_cache_vp_{entity_id}");
                    evaluated.meshes.insert(
                        cache_mesh_key.clone(),
                        EvaluatedMesh {
                            mesh: MeshHandle::from(asset),
                            previous_positions: prev_map,
                        },
                    );
                    if let Some(element) = evaluated.elements.get_mut(entity_id) {
                        element.content = EntityKind::Mesh {
                            geometry: Geometry::Asset { id: cache_mesh_key },
                            material,
                        };
                        element.world = rows(DMat4::IDENTITY);
                        element.previous_world = Some(rows(DMat4::IDENTITY));
                    }
                }
            }
            ChannelData::VariableMesh(targets) => {
                for (entity_id, sample) in targets {
                    let mesh_id = if let Some(elem) = evaluated.elements.get(entity_id) {
                        match &elem.content {
                            EntityKind::Mesh {
                                geometry: Geometry::Asset { id },
                                ..
                            } => id.clone(),
                            _ => continue,
                        }
                    } else {
                        let synthesized_mesh_id = format!("__sim_variable_mesh_{entity_id}");
                        let identity = rows(DMat4::IDENTITY);
                        evaluated.elements.insert(
                            entity_id.clone(),
                            crate::evaluated::Element {
                                entity: entity_id.clone(),
                                name: std::sync::Arc::from(entity_id.as_str()),
                                parent: None,
                                local: identity,
                                world: identity,
                                previous_world: None,
                                visible: true,
                                content: EntityKind::Mesh {
                                    geometry: Geometry::Asset {
                                        id: synthesized_mesh_id.clone(),
                                    },
                                    material: None,
                                },
                            },
                        );
                        synthesized_mesh_id
                    };
                    let mut vertices = BTreeMap::new();
                    for (idx, pos) in sample.positions.iter().enumerate() {
                        vertices.insert(format!("v{idx:06}"), *pos);
                    }
                    let mut triangles = BTreeMap::new();
                    for (idx, tri) in sample.triangles.iter().enumerate() {
                        triangles.insert(
                            format!("t{idx:06}"),
                            Triangle {
                                vertices: [
                                    format!("v{:06}", tri[0]),
                                    format!("v{:06}", tri[1]),
                                    format!("v{:06}", tri[2]),
                                ],
                                uv_layers: BTreeMap::new(),
                                corner_normals: None,
                                corner_colors: None,
                                material_slot: None,
                            },
                        );
                    }
                    let asset = MeshAsset {
                        vertices,
                        triangles,
                        ..MeshAsset::default()
                    };
                    let eval_mesh = EvaluatedMesh {
                        mesh: MeshHandle::from(asset),
                        previous_positions: None,
                    };
                    evaluated.meshes.insert(mesh_id, eval_mesh);
                }
            }
            ChannelData::Points(clouds) => {
                for (id, cloud) in clouds {
                    evaluated.particles.insert(
                        id.clone(),
                        Particles {
                            positions: cloud.positions.clone(),
                            previous_positions: prev_points
                                .and_then(|m| m.get(id))
                                .map(|c| c.positions.clone()),
                            velocities: cloud.velocities.clone(),
                            radii: cloud.radii.clone(),
                            colors: None,
                            render_mode: None,
                            mesh_asset: None,
                        },
                    );
                }
            }
            ChannelData::Voxels(grids) => {
                let prev_density_for = |id: &str| -> Option<Vec<f32>> {
                    previous?.iter().find_map(|c| match c {
                        ChannelData::Voxels(m) => m
                            .get(id)
                            .filter(|g| g.channel == "density")
                            .map(|g| g.values.clone()),
                        _ => None,
                    })
                };
                for (id, grid) in grids {
                    let world = DMat4::from_translation(DVec3::from_array(grid.origin));
                    let entry = evaluated
                        .volumes
                        .entry(id.clone())
                        .or_insert_with(|| Volume {
                            world: rows(world),
                            previous_world: None,
                            data: Some(EvaluatedVolumeData {
                                dims: grid.dims,
                                voxel_size: grid.voxel_size,
                                origin: grid.origin,
                                density: None,
                                temperature: None,
                                flame: None,
                                previous_density: None,
                            }),
                        });
                    entry.world = rows(world);
                    if let Some(data) = entry.data.as_mut() {
                        data.dims = grid.dims;
                        data.voxel_size = grid.voxel_size;
                        data.origin = grid.origin;
                        match grid.channel.as_str() {
                            "density" => {
                                data.density = Some(grid.values.clone());
                                if data.previous_density.is_none() {
                                    data.previous_density = prev_density_for(id);
                                }
                            }
                            "temperature" => data.temperature = Some(grid.values.clone()),
                            "flame" => data.flame = Some(grid.values.clone()),
                            _ => {}
                        }
                    }
                }
            }
            ChannelData::Events(_) => {}
        }
    }
    Ok(())
}

/// Validates that a cache ID is non-empty and within limits.
pub fn check_cache_id(id: &str, path: &str) -> Result<()> {
    if id.is_empty() || id.len() > MAX_ID_BYTES {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            format!("cache id must be 1 to {MAX_ID_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// Convenience helper returning `sim.cache_not_found`.
pub fn cache_not_found(id: &str, path: &str) -> Error {
    Error::new(
        Code::SimCacheNotFound,
        path,
        format!("simulation cache \"{id}\" does not exist"),
    )
    .hint("run sim.bake first, or check sim.status")
}

/// Convenience helper returning `sim.cache_stale`.
pub fn cache_stale(id: &str, path: &str) -> Error {
    Error::new(
        Code::SimCacheStale,
        path,
        format!("simulation cache \"{id}\" is stale because scene or physics parameters changed"),
    )
    .hint("re-bake with sim.bake --overwrite true, or pass allow_stale: true")
}

/// Convenience helper returning `sim.frame_missing`.
pub fn frame_missing(id: &str, frame: u32, path: &str) -> Error {
    Error::new(
        Code::SimFrameMissing,
        path,
        format!("frame {frame} is not in simulation cache \"{id}\""),
    )
    .hint("check the available range with sim.status")
}

/// Serializes a small JSON summary for `Value`-typed outputs.
pub fn json_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_channel_kinds() {
        let mut rb = BTreeMap::new();
        rb.insert(
            "cube".into(),
            RigidBodySample {
                position: [1.0, 2.0, 3.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                linear_velocity: [0.1, -0.2, 0.3],
                angular_velocity: [0.0, 0.5, 0.0],
                asleep: false,
            },
        );
        let mut vp = BTreeMap::new();
        vp.insert("cloth".into(), vec![[0.0, 0.0, 1.0], [1.0, 0.0, 1.0]]);
        let mut vm = BTreeMap::new();
        vm.insert(
            "shard".into(),
            VariableMeshSample {
                positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                triangles: vec![[0, 1, 2]],
            },
        );
        let mut pts = BTreeMap::new();
        pts.insert(
            "spray".into(),
            PointCloudSample {
                positions: vec![[0.0, 1.0, 2.0]],
                velocities: Some(vec![[1.0, 0.0, -1.0]]),
                radii: Some(vec![0.05]),
            },
        );
        let mut vox = BTreeMap::new();
        vox.insert(
            "smoke".into(),
            VoxelGridSample {
                dims: [2, 2, 2],
                voxel_size: 0.25,
                origin: [0.0, 0.0, 0.0],
                channel: "density".into(),
                values: vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8],
            },
        );
        let evs = vec![SimEventSample {
            kind: "ContactStarted".into(),
            a: "cube".into(),
            b: "floor".into(),
            detail: String::new(),
        }];

        for data in [
            ChannelData::RigidBodies(rb),
            ChannelData::VertexPositions(vp),
            ChannelData::VariableMesh(vm),
            ChannelData::Points(pts),
            ChannelData::Voxels(vox),
            ChannelData::Events(evs),
        ] {
            let bytes = encode_channel(&data).unwrap();
            let decoded = decode_channel(&bytes, "/test").unwrap();
            assert_eq!(decoded, data);
        }
    }

    #[test]
    fn truncated_and_corrupt_channels_never_panic() {
        let mut rb = BTreeMap::new();
        rb.insert(
            "a".into(),
            RigidBodySample {
                position: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                linear_velocity: [0.0; 3],
                angular_velocity: [0.0; 3],
                asleep: true,
            },
        );
        let bytes = encode_channel(&ChannelData::RigidBodies(rb)).unwrap();
        for len in 0..bytes.len() {
            let err = decode_channel(&bytes[..len], "/test").unwrap_err();
            assert_eq!(err.code, Code::SimCacheCorrupt);
        }
        let mut flipped = bytes.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0xff;
        assert_eq!(
            decode_channel(&flipped, "/test").unwrap_err().code,
            Code::SimCacheCorrupt
        );
    }

    #[test]
    fn forged_huge_count_rejected_before_allocation() {
        let payload = u32::MAX.to_le_bytes();
        let hash = Sha256::digest(payload);
        let mut buf = Vec::new();
        buf.extend_from_slice(CHANNEL_MAGIC);
        buf.extend_from_slice(&CHANNEL_VERSION.to_le_bytes());
        buf.extend_from_slice(&(ChannelKind::RigidBodies as u32).to_le_bytes());
        buf.extend_from_slice(&0_u32.to_le_bytes());
        buf.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        buf.extend_from_slice(&hash);
        buf.extend_from_slice(&payload);
        assert_eq!(
            decode_channel(&buf, "/test").unwrap_err().code,
            Code::SimCacheCorrupt
        );
    }

    #[test]
    fn variable_mesh_out_of_range_index_and_non_finite_values_rejected() {
        let mut vm = BTreeMap::new();
        vm.insert(
            "bad".into(),
            VariableMeshSample {
                positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                triangles: vec![[0, 1, 99]],
            },
        );
        let vm_bytes = encode_channel(&ChannelData::VariableMesh(vm)).unwrap();
        assert_eq!(
            decode_channel(&vm_bytes, "/test").unwrap_err().code,
            Code::SimCacheCorrupt
        );

        let mut rb = BTreeMap::new();
        rb.insert(
            "nan_body".into(),
            RigidBodySample {
                position: [f64::NAN, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                linear_velocity: [0.0; 3],
                angular_velocity: [0.0; 3],
                asleep: false,
            },
        );
        let rb_bytes = encode_channel(&ChannelData::RigidBodies(rb)).unwrap();
        assert_eq!(
            decode_channel(&rb_bytes, "/test").unwrap_err().code,
            Code::SimCacheCorrupt
        );

        let mut vox = BTreeMap::new();
        vox.insert(
            "bad_vox".into(),
            VoxelGridSample {
                dims: [1, 1, 1],
                voxel_size: 0.0,
                origin: [0.0; 3],
                channel: "density".into(),
                values: vec![1.0],
            },
        );
        let vox_bytes = encode_channel(&ChannelData::Voxels(vox)).unwrap();
        assert_eq!(
            decode_channel(&vox_bytes, "/test").unwrap_err().code,
            Code::SimCacheCorrupt
        );
    }

    #[test]
    fn regression_vertex_positions_avoids_double_transform_and_handles_primitives() {
        use crate::scene::{Entity, Transform};

        let mut asset = MeshAsset::default();
        asset.vertices.insert("v0".into(), [0.0, 0.0, 0.0]);
        asset.vertices.insert("v1".into(), [1.0, 0.0, 0.0]);
        asset.vertices.insert("v2".into(), [0.0, 1.0, 0.0]);
        asset.triangles.insert(
            "t0".into(),
            Triangle {
                vertices: ["v0".into(), "v1".into(), "v2".into()],
                uv_layers: BTreeMap::new(),
                corner_normals: None,
                corner_colors: None,
                material_slot: None,
            },
        );
        let mut scene = Scene::default();
        scene
            .mesh_assets
            .insert("shared".into(), MeshHandle::from(asset));
        scene.entities.insert(
            "cloth_a".into(),
            Entity {
                name: "cloth_a".into(),
                parent: None,
                transform: Transform {
                    translation: [0.0, 0.0, 0.65],
                    ..Transform::default()
                },
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset {
                        id: "shared".into(),
                    },
                    material: None,
                },
            },
        );
        scene.entities.insert(
            "static_b".into(),
            Entity {
                name: "static_b".into(),
                parent: None,
                transform: Transform {
                    translation: [0.0, 0.0, 0.65],
                    ..Transform::default()
                },
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset {
                        id: "shared".into(),
                    },
                    material: None,
                },
            },
        );
        scene.entities.insert(
            "plane_c".into(),
            Entity {
                name: "plane_c".into(),
                parent: None,
                transform: Transform {
                    translation: [0.0, 0.0, 2.0],
                    ..Transform::default()
                },
                content: EntityKind::Mesh {
                    geometry: Geometry::Plane { size: [1.0, 1.0] },
                    material: None,
                },
            },
        );
        let registry = crate::operation::Registry::new();
        let mut evaluated = registry.evaluate(&scene).unwrap();

        let mut vp = BTreeMap::new();
        vp.insert(
            "cloth_a".into(),
            vec![[0.0, 0.0, 0.65], [1.0, 0.0, 0.65], [0.0, 1.0, 0.65]],
        );
        vp.insert(
            "plane_c".into(),
            vec![
                [-0.5, -0.5, 1.2],
                [0.5, -0.5, 1.2],
                [-0.5, 0.5, 1.2],
                [0.5, 0.5, 1.2],
            ],
        );
        apply_channels_to_evaluated(&mut evaluated, &[ChannelData::VertexPositions(vp)], None)
            .unwrap();

        // cloth_a must render at exact world Z = 0.65 (not double-transformed to Z = 1.30).
        let elem_a = &evaluated.elements["cloth_a"];
        let mesh_id_a = match &elem_a.content {
            EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                ..
            } => id.clone(),
            other => panic!("expected mesh asset for cloth_a, got {other:?}"),
        };
        let v0_a = evaluated.meshes[&mesh_id_a].mesh.get().unwrap().vertices["v0"];
        let world_v0_a = elem_a
            .world_matrix()
            .transform_point3(DVec3::from_array(v0_a));
        assert!(
            (world_v0_a.z - 0.65).abs() < 1e-12,
            "double transform: {world_v0_a:?}"
        );

        // static_b sharing "shared" must remain untouched (local Z = 0.0).
        let v0_shared = evaluated.meshes["shared"].mesh.get().unwrap().vertices["v0"];
        assert_eq!(v0_shared[2], 0.0, "shared mesh asset was clobbered");

        // Primitive Plane cloth_c must have its baked world positions applied (world Z = 1.2).
        let elem_c = &evaluated.elements["plane_c"];
        let mesh_id_c = match &elem_c.content {
            EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                ..
            } => id.clone(),
            other => panic!("expected asset mesh after playback for plane_c, got {other:?}"),
        };
        let v0_c = evaluated.meshes[&mesh_id_c].mesh.get().unwrap().vertices["v0"];
        let world_v0_c = elem_c
            .world_matrix()
            .transform_point3(DVec3::from_array(v0_c));
        assert!(
            (world_v0_c.z - 1.2).abs() < 1e-12,
            "plane_c wrong world pos: {world_v0_c:?}"
        );
    }
}
