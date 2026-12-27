//! Water body and road scene document types, constants, and validation.
//! See `docs/water-road-building.md`.
use crate::error::{Code, Error};
use crate::operation;
use crate::scene::{Result, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Standard gravitational acceleration (m/s^2) for deep-water dispersion.
pub const GRAVITY_MPS2: f64 = 9.80665;
/// Maximum number of Gerstner wave components per water body.
pub const MAX_WAVES: usize = 32;
/// Default road deck width in meters.
pub const DEFAULT_ROAD_WIDTH_M: f64 = 8.0;
/// Default road side-slope falloff width in meters.
pub const DEFAULT_ROAD_FALLOFF_M: f64 = 4.0;
/// Default river surface width in meters.
pub const DEFAULT_RIVER_WIDTH_M: f64 = 10.0;
/// Minimum permitted building floor count.
pub const MIN_BUILDING_FLOORS: u32 = 1;
/// Maximum permitted building floor count.
pub const MAX_BUILDING_FLOORS: u32 = 200;
/// Maximum road ID length so `"road-<id>"` fits within the 128-character `valid_id` limit.
pub const MAX_ROAD_ID_LEN: usize = 123;
/// Maximum number of spline samples generated for one road or river.
pub const MAX_SPLINE_SAMPLES: usize = 20_000;

/// Canonical additive terrain height layer name for road `id`.
pub fn road_layer_name(id: &str) -> String {
    format!("road-{id}")
}

/// Canonical PCG exclusion shape ID for road `id`.
pub fn road_exclusion_id(id: &str) -> String {
    format!("road-{id}")
}

/// Water body category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaterKind {
    Ocean,
    Lake,
    River,
}

/// One Gerstner wave component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaveDoc {
    /// Wavelength in meters (`> 0`).
    pub length_m: f64,
    /// Wave amplitude in meters (`>= 0`).
    pub amplitude_m: f64,
    /// Propagation direction in degrees (`0` = `+X`, `90` = `+Y`). Defaults to `0.0`.
    #[serde(default)]
    pub direction_degrees: f64,
    /// Optional explicit Gerstner steepness `Q >= 0`. When omitted, assigned safely within `sum Q*k*A <= 1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steepness: Option<f64>,
    /// Optional phase offset in radians. Defaults to `0.0`.
    #[serde(default)]
    pub phase_radians: f64,
}

/// Water body definition stored in `Scene::waters`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaterBodyDoc {
    /// Kind of water body (`ocean`, `lake`, or `river`).
    pub kind: WaterKind,
    /// Base elevation in meters for `ocean` and `lake`.
    #[serde(default)]
    pub level_m: f64,
    /// Optional XY surface bounds `[min_x, min_y, max_x, max_y]` in meters for `ocean` and `lake`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[f64; 4]>,
    /// Downstream control points `[x, y, z]` for `river` water bodies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<[f64; 3]>,
    /// Surface ribbon width in meters for `river` water bodies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_m: Option<f64>,
    /// Gerstner wave spectrum (at most 32 waves).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waves: Vec<WaveDoc>,
}

/// Road definition stored in `Scene::roads`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoadDoc {
    /// Terrain ID leveled by this road.
    pub terrain: String,
    /// Dedicated additive terrain height layer name (`"road-<id>"`).
    pub height_layer: String,
    /// Dedicated PCG exclusion shape ID (`"road-<id>"`).
    pub exclusion_shape: String,
    /// Resolved 3D control points `[x, y, z]` in meters.
    pub control_points: Vec<[f64; 3]>,
    /// Full road deck width in meters.
    pub width_m: f64,
    /// Side-slope blend width in meters beyond the road deck.
    pub falloff_m: f64,
    /// Sampled spline centerline length in meters.
    pub centerline_length_m: f64,
    /// XY projected area of the generated ribbon mesh in square meters.
    pub projected_area_m2: f64,
}

/// Validates a water ID using standard scene identifier rules.
pub fn check_water_id(path: &str, id: &str) -> operation::Result<()> {
    if !valid_id(id) {
        return Err(Error::new(
            Code::WaterInvalidParameter,
            path,
            format!("invalid water ID: {id:?}"),
        )
        .hint("use 1 to 128 characters from A-Z, a-z, 0-9, _ or -"));
    }
    Ok(())
}

/// Validates a road ID using standard scene identifier rules and reserves space for `"road-"`.
pub fn check_road_id(path: &str, id: &str) -> operation::Result<()> {
    if !valid_id(id) || id.len() > MAX_ROAD_ID_LEN {
        return Err(Error::new(
            Code::RoadInvalidParameter,
            path,
            format!("invalid road ID: {id:?}"),
        )
        .hint("use 1 to 123 characters from A-Z, a-z, 0-9, _ or -"));
    }
    Ok(())
}

/// Validates a building ID using standard scene identifier rules.
pub fn check_building_id(path: &str, id: &str) -> operation::Result<()> {
    if !valid_id(id) {
        return Err(Error::new(
            Code::BuildingInvalidParameter,
            path,
            format!("invalid building ID: {id:?}"),
        )
        .hint("use 1 to 128 characters from A-Z, a-z, 0-9, _ or -"));
    }
    Ok(())
}

/// Validates all water bodies and roads in `scene`.
pub fn validate(scene: &Scene) -> Result<()> {
    for (id, w) in &scene.waters {
        if !valid_id(id) {
            return fail(format!("invalid water ID: {id}"));
        }
        if !w.level_m.is_finite() {
            return fail(format!("water {id}: level_m must be finite"));
        }
        if w.waves.len() > MAX_WAVES {
            return fail(format!("water {id}: wave count exceeds {MAX_WAVES}"));
        }
        for (i, wave) in w.waves.iter().enumerate() {
            if !wave.length_m.is_finite() || wave.length_m <= 0.0 {
                return fail(format!("water {id}: wave {i} length_m must be positive"));
            }
            if !wave.amplitude_m.is_finite() || wave.amplitude_m < 0.0 {
                return fail(format!(
                    "water {id}: wave {i} amplitude_m must be non-negative"
                ));
            }
            if !wave.direction_degrees.is_finite() || !wave.phase_radians.is_finite() {
                return fail(format!(
                    "water {id}: wave {i} direction/phase must be finite"
                ));
            }
            if let Some(q) = wave.steepness {
                if !q.is_finite() || q < 0.0 {
                    return fail(format!(
                        "water {id}: wave {i} steepness must be finite and non-negative"
                    ));
                }
            }
        }
        if let Some(b) = w.bounds {
            if !b.iter().all(|v| v.is_finite()) || b[0] >= b[2] || b[1] >= b[3] {
                return fail(format!("water {id}: invalid bounds"));
            }
        }
        if w.kind == WaterKind::River {
            if w.points.len() < 2 {
                return fail(format!("water {id}: river requires at least 2 points"));
            }
            for p in &w.points {
                if !p.iter().all(|v| v.is_finite()) {
                    return fail(format!("water {id}: river points must be finite"));
                }
            }
            if let Some(width) = w.width_m {
                if !width.is_finite() || width <= 0.0 {
                    return fail(format!("water {id}: width_m must be finite and positive"));
                }
            }
        }
    }
    for (id, r) in &scene.roads {
        if !valid_id(id) || id.len() > MAX_ROAD_ID_LEN {
            return fail(format!("invalid road ID: {id}"));
        }
        if !valid_id(&r.height_layer) || !valid_id(&r.exclusion_shape) {
            return fail(format!("road {id}: invalid derived layer or exclusion ID"));
        }
        if r.control_points.len() < 2 {
            return fail(format!("road {id}: requires at least 2 control points"));
        }
        for p in &r.control_points {
            if !p.iter().all(|v| v.is_finite()) {
                return fail(format!("road {id}: control points must be finite"));
            }
        }
        if !r.width_m.is_finite() || r.width_m <= 0.0 {
            return fail(format!("road {id}: width_m must be finite and positive"));
        }
        if !r.falloff_m.is_finite() || r.falloff_m < 0.0 {
            return fail(format!(
                "road {id}: falloff_m must be finite and non-negative"
            ));
        }
        if !r.centerline_length_m.is_finite()
            || r.centerline_length_m < 0.0
            || !r.projected_area_m2.is_finite()
            || r.projected_area_m2 < 0.0
        {
            return fail(format!("road {id}: invalid length or projected area"));
        }
    }
    Ok(())
}
