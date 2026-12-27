//! World partition metadata, cell index records, HLOD manifest types,
//! decoded resident byte formulas, and runtime streaming evaluation state.
//! See `docs/world-streaming.md`.
use crate::project::AssetId;
use crate::scene::{Result, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Default square cell edge length in meters.
pub const DEFAULT_CELL_SIZE_M: f64 = 256.0;
/// Minimum allowed cell edge length in meters.
pub const MIN_CELL_SIZE_M: f64 = 32.0;
/// Maximum allowed cell edge length in meters.
pub const MAX_CELL_SIZE_M: f64 = 4096.0;
/// Maximum number of populated cells permitted per partition.
pub const MAX_WORLD_CELLS: u64 = 65_536;
/// Default hysteresis multiplier for `unload_radius_m = load_radius_m * 1.25`.
pub const DEFAULT_UNLOAD_RADIUS_FACTOR: f64 = 1.25;
/// Default HLOD hierarchy level count.
pub const DEFAULT_HLOD_LEVELS: u32 = 2;
/// Maximum allowed HLOD hierarchy levels.
pub const MAX_HLOD_LEVELS: u32 = 4;
/// Default HLOD level-1 target triangle ratio.
pub const DEFAULT_HLOD_TRIANGLE_RATIO: f64 = 0.1;
/// Minimum allowed HLOD target triangle ratio.
pub const MIN_HLOD_TRIANGLE_RATIO: f64 = 0.001;
/// Default fixed streaming simulation tick rate in Hz.
pub const DEFAULT_TICK_RATE: u32 = 60;
/// Maximum allowed streaming simulation tick rate in Hz.
pub const MAX_TICK_RATE: u32 = 240;
/// Default per-tick streaming load budget (128 MiB).
pub const DEFAULT_MAX_LOAD_BYTES_PER_TICK: u64 = 128 * 1024 * 1024;
/// Maximum allowed resident memory budget in MiB (16 GiB).
pub const MAX_BUDGET_MIB: f64 = 16_384.0;
/// Maximum allowed resident memory budget in bytes (16 GiB).
pub const MAX_BUDGET_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// Maximum allowed flight path JSON file size in bytes (64 MiB).
pub const MAX_FLIGHT_FILE_BYTES: u64 = crate::project::MAX_DOCUMENT_BYTES;
/// Maximum allowed waypoints in a flight path JSON document.
pub const MAX_FLIGHT_WAYPOINTS: usize = 100_000;
/// Peak heap safety allowance added on top of `budget * 1.25` (128 MiB).
pub const PEAK_HEAP_ALLOWANCE_BYTES: u64 = 128 * 1024 * 1024;

/// Decoded terrain bytes per vertex sample (pos f32x3 + normal f32x3 + uv f32x2 + weights f32x4).
pub const TERRAIN_DECODED_BYTES_PER_SAMPLE: u64 = 48;
/// Decoded terrain index bytes per quad (2 triangles * 3 u32).
pub const TERRAIN_DECODED_BYTES_PER_QUAD: u64 = 24;
/// Decoded mesh bytes per vertex (pos f32x3 + normal f32x3 + uv f32x2).
pub const MESH_DECODED_BYTES_PER_VERTEX: u64 = 32;
/// Decoded mesh index bytes per triangle (3 u32).
pub const MESH_DECODED_BYTES_PER_TRIANGLE: u64 = 12;
/// Decoded PCG instance record bytes (mat4 64B + normal mat3 36B + bounds/LOD/proto 28B).
pub const PCG_DECODED_BYTES_PER_INSTANCE: u64 = 128;
/// Decoded HLOD proxy bytes per triangle (indices + face normal/quantized attribute overhead).
pub const HLOD_DECODED_BYTES_PER_TRIANGLE: u64 = 36;
/// Fixed per-proxy HLOD metadata overhead in bytes.
pub const HLOD_DECODED_HEADER_BYTES: u64 = 128;
/// Canonical decoded bytes for a cube primitive (24 verts * 32 + 12 tris * 12).
pub const CUBE_DECODED_BYTES: u64 =
    24 * MESH_DECODED_BYTES_PER_VERTEX + 12 * MESH_DECODED_BYTES_PER_TRIANGLE;
/// Canonical decoded bytes for a plane primitive (4 verts * 32 + 2 tris * 12).
pub const PLANE_DECODED_BYTES: u64 =
    4 * MESH_DECODED_BYTES_PER_VERTEX + 2 * MESH_DECODED_BYTES_PER_TRIANGLE;

/// Binary magic bytes for content-addressed HLOD proxy assets.
pub const HLOD_ASSET_MAGIC: [u8; 8] = *b"FMHLOD01";
/// Binary header length for `FMHLOD01` assets (magic 8 + verts 4 + tris 4 + aabb 48).
pub const HLOD_ASSET_HEADER_LEN: usize = 64;

/// Canonical cell key for signed grid coordinates `(cx, cy)`.
pub fn cell_key(cx: i32, cy: i32) -> String {
    format!("{cx},{cy}")
}

/// Parses a canonical `"cx,cy"` cell key.
pub fn parse_cell_key(key: &str) -> Option<(i32, i32)> {
    let (xs, ys) = key.split_once(',')?;
    if xs.is_empty() || ys.is_empty() {
        return None;
    }
    let cx: i32 = xs.parse().ok()?;
    let cy: i32 = ys.parse().ok()?;
    if cell_key(cx, cy) != key {
        return None;
    }
    Some((cx, cy))
}

/// Maps world XY coordinates `(wx, wy)` onto half-open cell `(floor(wx/cell_m), floor(wy/cell_m))`.
pub fn world_to_cell(wx: f64, wy: f64, cell_m: f64) -> (i32, i32) {
    let cx = libm::floor(wx / cell_m) as i32;
    let cy = libm::floor(wy / cell_m) as i32;
    (cx, cy)
}

/// Returns the world XY center of cell `(cx, cy)`.
pub fn cell_center(cx: i32, cy: i32, cell_m: f64) -> [f64; 2] {
    [((cx as f64) + 0.5) * cell_m, ((cy as f64) + 0.5) * cell_m]
}

/// Returns 2D Euclidean distance from point `(px, py)` to the center of cell `(cx, cy)`.
pub fn cell_distance(px: f64, py: f64, cx: i32, cy: i32, cell_m: f64) -> f64 {
    let [mx, my] = cell_center(cx, cy, cell_m);
    libm::hypot(px - mx, py - my)
}

/// Returns decoded byte count for a mesh with `vertices` vertices and `triangles` triangles.
pub fn decoded_mesh_bytes(vertices: u64, triangles: u64) -> u64 {
    vertices
        .saturating_mul(MESH_DECODED_BYTES_PER_VERTEX)
        .saturating_add(triangles.saturating_mul(MESH_DECODED_BYTES_PER_TRIANGLE))
}

/// Returns decoded byte count for an HLOD proxy with `vertices` and `triangles`.
pub fn decoded_hlod_bytes(vertices: u64, triangles: u64) -> u64 {
    HLOD_DECODED_HEADER_BYTES
        .saturating_add(vertices.saturating_mul(MESH_DECODED_BYTES_PER_VERTEX))
        .saturating_add(triangles.saturating_mul(HLOD_DECODED_BYTES_PER_TRIANGLE))
}

/// Summary of HLOD proxies stored alongside `WorldPartitionDoc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlodSummaryDoc {
    /// Number of HLOD hierarchy levels (`1..=4`).
    pub levels: u32,
    /// Target triangle ratio per level (`0.001..=1.0`).
    pub triangle_ratio: f64,
    /// Number of level-1 HLOD cells generated.
    pub level_1_cell_count: u64,
    /// Total source triangle count across level-1 cells.
    pub level_1_source_triangles: u64,
    /// Total level-1 HLOD triangle count.
    pub level_1_triangles: u64,
    /// Maximum AABB face deviation across all level-1 proxies in meters.
    pub max_aabb_deviation_m: f64,
    /// Total number of proxy mesh assets stored.
    pub hlod_asset_count: u64,
    /// Total decoded bytes across all HLOD proxy meshes.
    pub total_hlod_bytes: u64,
    /// SHA-256 asset hash of the canonical JSON `HlodManifest` in `assets/`.
    pub manifest_asset: String,
}

/// Persisted world partition metadata stored in `Scene::world_partition`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorldPartitionDoc {
    /// Grid cell edge length in meters (`32.0..=4096.0`).
    pub cell_m: f64,
    /// Canonical SHA-256 fingerprint over partitioned scene content.
    pub content_sha256: String,
    /// Number of populated grid cells.
    pub cell_count: u64,
    /// Total terrain heightfield samples assigned across cells.
    pub total_terrain_samples: u64,
    /// Total non-boundary terrain samples assigned across cells.
    pub total_non_boundary_terrain_samples: u64,
    /// Total PCG instances assigned across cells.
    pub total_instances: u64,
    /// Total non-`always_resident` entities assigned across cells.
    pub total_entities: u64,
    /// Total decoded resident bytes across all cells plus `always_resident_bytes`.
    pub total_raw_bytes: u64,
    /// Decoded resident bytes for `always_resident` entities.
    pub always_resident_bytes: u64,
    /// Sorted list of entity IDs whose world XY bbox span exceeds `cell_m`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub always_resident_entities: Vec<String>,
    /// SHA-256 asset hash of the canonical sorted JSON cell index map (`BTreeMap<String, WorldCellRecord>`).
    pub cells_index_asset: String,
    /// Optional HLOD build summary populated by `world.hlod_build`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hlod: Option<HlodSummaryDoc>,
}

/// One cell record stored inside the content-addressed `cells_index_asset` JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorldCellRecord {
    pub cx: i32,
    pub cy: i32,
    pub terrain_samples: u64,
    pub non_boundary_terrain_samples: u64,
    pub terrain_quads: u64,
    pub terrain_bytes: u64,
    pub instance_count: u64,
    pub instance_bytes: u64,
    pub prototype_counts: BTreeMap<String, u64>,
    pub prototype_mesh_bytes: u64,
    pub entity_ids: Vec<String>,
    pub entity_bytes: u64,
    pub source_triangles: u64,
    pub full_bytes: u64,
    /// World AABB `[min_x, max_x, min_y, max_y, min_z, max_z]` of this cell's content.
    pub aabb: [f64; 6],
}

/// One HLOD proxy mesh entry stored in `HlodManifest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlodProxyEntry {
    pub level: u32,
    pub cx: i32,
    pub cy: i32,
    pub asset: String,
    pub vertex_count: u32,
    pub triangle_count: u32,
    pub source_triangles: u64,
    pub decoded_bytes: u64,
    pub source_aabb: [f64; 6],
    pub hlod_aabb: [f64; 6],
    pub max_aabb_deviation_m: f64,
}

/// Content-addressed JSON manifest generated by `world.hlod_build`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlodManifest {
    pub levels: u32,
    pub triangle_ratio: f64,
    pub cell_m: f64,
    /// Keyed by `"<level>:<cx>,<cy>"`.
    pub proxies: BTreeMap<String, HlodProxyEntry>,
}

/// Key for looking up an HLOD proxy entry in `HlodManifest::proxies`.
pub fn hlod_proxy_key(level: u32, cx: i32, cy: i32) -> String {
    format!("{level}:{cx},{cy}")
}

/// Active runtime streaming state attached transiently to `Scene::streaming_state`.
/// Never serialized into `project.json`; consumed by the `Stage::Streaming` evaluator.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamingState {
    pub cell_m: f64,
    pub resident_full_cells: BTreeSet<(i32, i32)>,
    /// Map of `(cx, cy)` -> `(level, aabb [min_x, max_x, min_y, max_y, min_z, max_z])`.
    pub resident_hlod_cells: BTreeMap<(i32, i32), (u32, [f64; 6])>,
    pub always_resident_entities: BTreeSet<String>,
}

fn validate_asset_hash(label: &str, hash: &str) -> Result<()> {
    if hash.parse::<AssetId>().is_err() {
        return fail(format!("{label}: invalid asset hash {hash:?}"));
    }
    Ok(())
}

/// Validates `scene.world_partition` if present.
pub fn validate(scene: &Scene) -> Result<()> {
    let Some(wp) = &scene.world_partition else {
        return Ok(());
    };
    if !wp.cell_m.is_finite() || wp.cell_m < MIN_CELL_SIZE_M || wp.cell_m > MAX_CELL_SIZE_M {
        return fail(format!(
            "world_partition.cell_m {} must be between {MIN_CELL_SIZE_M} and {MAX_CELL_SIZE_M}",
            wp.cell_m
        ));
    }
    validate_asset_hash("world_partition.content_sha256", &wp.content_sha256)?;
    validate_asset_hash("world_partition.cells_index_asset", &wp.cells_index_asset)?;
    if wp.cell_count > MAX_WORLD_CELLS {
        return fail(format!(
            "world_partition.cell_count {} exceeds {MAX_WORLD_CELLS}",
            wp.cell_count
        ));
    }
    for eid in &wp.always_resident_entities {
        if !valid_id(eid) {
            return fail(format!(
                "world_partition.always_resident_entities contains invalid ID {eid:?}"
            ));
        }
    }
    if let Some(hlod) = &wp.hlod {
        if hlod.levels == 0 || hlod.levels > MAX_HLOD_LEVELS {
            return fail(format!(
                "world_partition.hlod.levels {} must be between 1 and {MAX_HLOD_LEVELS}",
                hlod.levels
            ));
        }
        if !hlod.triangle_ratio.is_finite()
            || hlod.triangle_ratio < MIN_HLOD_TRIANGLE_RATIO
            || hlod.triangle_ratio > 1.0
        {
            return fail(format!(
                "world_partition.hlod.triangle_ratio {} must be between {MIN_HLOD_TRIANGLE_RATIO} and 1.0",
                hlod.triangle_ratio
            ));
        }
        if !hlod.max_aabb_deviation_m.is_finite() || hlod.max_aabb_deviation_m < 0.0 {
            return fail("world_partition.hlod.max_aabb_deviation_m must be finite and >= 0");
        }
        validate_asset_hash("world_partition.hlod.manifest_asset", &hlod.manifest_asset)?;
    }
    Ok(())
}
