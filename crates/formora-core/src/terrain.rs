//! Tiled terrain heightfield data types, limits, and scene validation.
//! See `docs/terrain.md`.
use crate::error::{Code, Error};
use crate::operation;
use crate::project::AssetId;
use crate::scene::{Result, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum total samples per terrain side (inclusive of both endpoints).
pub const MAX_TOTAL_SAMPLES: u64 = 16_385;
/// Permitted per-tile sample counts per side.
pub const ALLOWED_TILE_SAMPLES: [u32; 3] = [65, 129, 257];
/// Default sample spacing in meters.
pub const DEFAULT_SPACING_M: f64 = 2.0;
/// Default tile sample count per side.
pub const DEFAULT_TILE_SAMPLES: u32 = 129;
/// Maximum thermal erosion iterations per call.
pub const MAX_THERMAL_ITERATIONS: u32 = 10_000;
/// Maximum hydraulic erosion droplets per call.
pub const MAX_HYDRAULIC_DROPLETS: u64 = 5_000_000;
/// Name of the initial height and material layer.
pub const BASE_LAYER: &str = "base";

/// One ordered additive height layer on a terrain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeightLayer {
    /// Layer identifier (e.g. `"base"`, `"edits"`, `"erosion"`).
    pub name: String,
    /// Per-tile content-addressed `f32` little-endian height asset SHA-256 hashes keyed by `"tx,ty"`.
    /// Omitted tiles are implicitly zero everywhere.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tiles: BTreeMap<String, String>,
}

/// One material weight layer on a terrain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaterialLayer {
    /// Per-tile content-addressed `f32` little-endian weight asset SHA-256 hashes keyed by `"tx,ty"`.
    /// Omitted tiles are implicitly zero everywhere.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tiles: BTreeMap<String, String>,
}

/// Tiled heightfield terrain stored in `Scene::terrains`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerrainData {
    /// World `(x, y)` center in meters (right-handed Z-up).
    pub center: [f64; 2],
    /// Actual terrain side length in meters (`tiles_per_side * (tile_samples - 1) * spacing_m`).
    pub size_m: f64,
    /// Horizontal sample spacing in meters (`> 0`).
    pub spacing_m: f64,
    /// Samples per tile side (`65`, `129`, or `257`). Adjacent tiles share boundary samples.
    pub tile_samples: u32,
    /// Number of tiles along each horizontal axis (`>= 1`).
    pub tiles_per_side: u32,
    /// Total samples along each horizontal axis (`tiles_per_side * (tile_samples - 1) + 1 <= 16_385`).
    pub total_samples: u32,
    /// Minimum composite height in meters.
    pub min_height_m: f64,
    /// Maximum composite height in meters.
    pub max_height_m: f64,
    /// Ordered additive height layers (first layer is always `"base"`).
    pub height_layers: Vec<HeightLayer>,
    /// Composite summed height tiles keyed by `"tx,ty"`.
    pub composite_tiles: BTreeMap<String, String>,
    /// Material weight layers keyed by layer name (always contains `"base"`).
    pub material_layers: BTreeMap<String, MaterialLayer>,
}

impl TerrainData {
    /// Minimum world `(x, y)` corner in meters.
    pub fn origin(&self) -> [f64; 2] {
        let half = self.size_m * 0.5;
        [self.center[0] - half, self.center[1] - half]
    }

    /// World-space `[min_x, max_x, min_y, max_y]` bounds in meters.
    pub fn bounds(&self) -> [f64; 4] {
        let half = self.size_m * 0.5;
        [
            self.center[0] - half,
            self.center[0] + half,
            self.center[1] - half,
            self.center[1] + half,
        ]
    }

    /// Quads per tile side (`tile_samples - 1`).
    pub fn tile_quads(&self) -> u32 {
        self.tile_samples - 1
    }

    /// Number of `f32` samples in one tile (`tile_samples * tile_samples`).
    pub fn samples_per_tile(&self) -> usize {
        (self.tile_samples as usize) * (self.tile_samples as usize)
    }

    /// Byte length of one tile asset (`tile_samples * tile_samples * 4`).
    pub fn tile_byte_len(&self) -> usize {
        self.samples_per_tile() * 4
    }
}

/// Canonical tile key for tile indices `(tx, ty)`.
pub fn tile_key(tx: u32, ty: u32) -> String {
    format!("{tx},{ty}")
}

/// Parses a canonical `"tx,ty"` tile key.
pub fn parse_tile_key(key: &str) -> Option<(u32, u32)> {
    let (xs, ys) = key.split_once(',')?;
    if xs.is_empty() || ys.is_empty() {
        return None;
    }
    let tx: u32 = xs.parse().ok()?;
    let ty: u32 = ys.parse().ok()?;
    if tile_key(tx, ty) != key {
        return None;
    }
    Some((tx, ty))
}

/// Validates a terrain ID using the standard scene identifier rules.
pub fn check_id(path: &str, id: &str) -> operation::Result<()> {
    if !valid_id(id) {
        return Err(Error::new(
            Code::TerrainInvalidParameter,
            path,
            format!("invalid terrain or layer ID: {id:?}"),
        )
        .hint("use 1 to 128 characters from A-Z, a-z, 0-9, _ or -"));
    }
    Ok(())
}

/// Validates a tile map's keys and content-addressed asset IDs.
fn validate_tile_map(
    label: &str,
    tiles: &BTreeMap<String, String>,
    tiles_per_side: u32,
) -> Result<()> {
    for (key, hash) in tiles {
        let Some((tx, ty)) = parse_tile_key(key) else {
            return fail(format!("{label}: invalid tile key {key:?}"));
        };
        if tx >= tiles_per_side || ty >= tiles_per_side {
            return fail(format!(
                "{label}: tile key {key:?} out of range for tiles_per_side={tiles_per_side}"
            ));
        }
        if hash.parse::<AssetId>().is_err() {
            return fail(format!(
                "{label}: invalid asset hash {hash:?} at tile {key}"
            ));
        }
    }
    Ok(())
}

/// Validates one terrain entry.
pub fn validate_terrain(id: &str, t: &TerrainData) -> Result<()> {
    if !valid_id(id) {
        return fail(format!("invalid terrain ID: {id}"));
    }
    if !t.center[0].is_finite() || !t.center[1].is_finite() {
        return fail(format!("terrain {id}: center must be finite"));
    }
    if !t.size_m.is_finite() || t.size_m <= 0.0 {
        return fail(format!("terrain {id}: size_m must be finite and positive"));
    }
    if !t.spacing_m.is_finite() || t.spacing_m <= 0.0 {
        return fail(format!(
            "terrain {id}: spacing_m must be finite and positive"
        ));
    }
    if !ALLOWED_TILE_SAMPLES.contains(&t.tile_samples) {
        return fail(format!(
            "terrain {id}: tile_samples must be one of 65, 129, or 257"
        ));
    }
    if t.tiles_per_side == 0 {
        return fail(format!("terrain {id}: tiles_per_side must be at least 1"));
    }
    let tile_quads = u64::from(t.tile_samples - 1);
    let expected_total = u64::from(t.tiles_per_side)
        .checked_mul(tile_quads)
        .and_then(|q| q.checked_add(1))
        .ok_or_else(|| crate::scene::SceneError(format!("terrain {id}: grid size overflow")))?;
    if expected_total > MAX_TOTAL_SAMPLES {
        return fail(format!(
            "terrain {id}: total_samples {expected_total} exceeds {MAX_TOTAL_SAMPLES}"
        ));
    }
    if u64::from(t.total_samples) != expected_total {
        return fail(format!(
            "terrain {id}: total_samples {} does not match expected {expected_total}",
            t.total_samples
        ));
    }
    let expected_size = ((expected_total - 1) as f64) * t.spacing_m;
    let size_tol = 1e-6 * expected_size.max(1.0);
    if (t.size_m - expected_size).abs() > size_tol {
        return fail(format!(
            "terrain {id}: size_m {} does not match expected {expected_size}",
            t.size_m
        ));
    }
    if !t.min_height_m.is_finite() || !t.max_height_m.is_finite() || t.min_height_m > t.max_height_m
    {
        return fail(format!(
            "terrain {id}: invalid height range [{}, {}]",
            t.min_height_m, t.max_height_m
        ));
    }
    if t.height_layers.is_empty() || t.height_layers[0].name != BASE_LAYER {
        return fail(format!(
            "terrain {id}: height_layers must begin with {BASE_LAYER:?}"
        ));
    }
    let mut seen_layers = BTreeSet::new();
    for layer in &t.height_layers {
        if !valid_id(&layer.name) {
            return fail(format!(
                "terrain {id}: invalid height layer name {:?}",
                layer.name
            ));
        }
        if !seen_layers.insert(layer.name.as_str()) {
            return fail(format!(
                "terrain {id}: duplicate height layer {:?}",
                layer.name
            ));
        }
        validate_tile_map(
            &format!("terrain {id} height_layer {}", layer.name),
            &layer.tiles,
            t.tiles_per_side,
        )?;
    }
    let expected_tile_count = (t.tiles_per_side as usize)
        .checked_mul(t.tiles_per_side as usize)
        .ok_or_else(|| crate::scene::SceneError(format!("terrain {id}: tile count overflow")))?;
    if t.composite_tiles.len() != expected_tile_count {
        return fail(format!(
            "terrain {id}: expected {expected_tile_count} composite tiles, found {}",
            t.composite_tiles.len()
        ));
    }
    validate_tile_map(
        &format!("terrain {id} composite_tiles"),
        &t.composite_tiles,
        t.tiles_per_side,
    )?;
    if !t.material_layers.contains_key(BASE_LAYER) {
        return fail(format!(
            "terrain {id}: material_layers must contain {BASE_LAYER:?}"
        ));
    }
    for (name, layer) in &t.material_layers {
        if !valid_id(name) {
            return fail(format!(
                "terrain {id}: invalid material layer name {name:?}"
            ));
        }
        validate_tile_map(
            &format!("terrain {id} material_layer {name}"),
            &layer.tiles,
            t.tiles_per_side,
        )?;
    }
    Ok(())
}

/// Validates all terrains stored in `scene`.
pub fn validate(scene: &Scene) -> Result<()> {
    for (id, terrain) in &scene.terrains {
        validate_terrain(id, terrain)?;
    }
    Ok(())
}
