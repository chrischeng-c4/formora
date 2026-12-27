//! Authored APIC/FLIP liquid simulation domain schema and validation.
//! See `docs/liquids.md`.
use crate::error::{Code, Error};
use crate::gas::{GasBoundaries, MAX_GAS_SPEED, MAX_PRESSURE_DIVERGENCE, compute_grid_dims};
use crate::operation::Result;
use crate::scene::{Scene, SceneError, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default particles per cell axis when seeding initial liquid volumes (`2^3 = 8` particles/cell).
pub const DEFAULT_PARTICLES_PER_AXIS: u32 = 2;
/// Maximum particles per cell axis permitted.
pub const MAX_PARTICLES_PER_AXIS: u32 = 3;
/// Default target maximum residual divergence for liquid pressure projection (`1/s`).
pub const DEFAULT_LIQUID_PRESSURE_TOLERANCE: f64 = 5e-4;
/// Default maximum Jacobi-PCG iterations per liquid pressure projection solve.
pub const DEFAULT_LIQUID_MAX_PRESSURE_ITERATIONS: u32 = 1000;
/// Velocity magnitude above which the liquid solver aborts with `fluid.unstable` (m/s).
pub const MAX_LIQUID_SPEED: f64 = MAX_GAS_SPEED;

fn default_particles_per_axis() -> u32 {
    DEFAULT_PARTICLES_PER_AXIS
}
fn default_flip_ratio() -> f64 {
    0.0
}
fn default_pressure_tolerance() -> f64 {
    DEFAULT_LIQUID_PRESSURE_TOLERANCE
}
fn default_max_pressure_iterations() -> u32 {
    DEFAULT_LIQUID_MAX_PRESSURE_ITERATIONS
}

/// Sphere region for initial liquid placement.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiquidSphere {
    /// Center position in world metres (right-handed, Z up).
    pub center: [f64; 3],
    /// Radius in metres (`> 0`).
    pub radius: f64,
}

/// Analytic shape defining an initial volume of liquid seeded before frame 1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LiquidInitialShape {
    /// Axis-aligned box `[[min_x, min_y, min_z], [max_x, max_y, max_z]]` in metres.
    Box([[f64; 3]; 2]),
    /// Sphere centered at `center` with positive `radius` in metres.
    Sphere(LiquidSphere),
}

impl LiquidInitialShape {
    /// Returns true if world-space point `p` lies inside this initial liquid shape.
    pub fn contains_point(self, p: [f64; 3]) -> bool {
        match self {
            Self::Box([min, max]) => {
                p[0] >= min[0]
                    && p[0] <= max[0]
                    && p[1] >= min[1]
                    && p[1] <= max[1]
                    && p[2] >= min[2]
                    && p[2] <= max[2]
            }
            Self::Sphere(s) => {
                let dx = p[0] - s.center[0];
                let dy = p[1] - s.center[1];
                let dz = p[2] - s.center[2];
                dx * dx + dy * dy + dz * dz <= s.radius * s.radius
            }
        }
    }
}

/// Per-frame solver diagnostics persisted alongside baked liquid cache manifests.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiquidFrameStats {
    /// Enclosed signed volume of the reconstructed surface mesh in `m³`.
    pub volume: f64,
    /// Maximum velocity magnitude across active particles / fluid faces (m/s).
    pub max_speed: f64,
    /// Maximum absolute velocity divergence across all fluid cells after projection (`1/s`).
    pub max_divergence: f64,
    /// True if every edge of the reconstructed surface mesh is a closed manifold (2 opposite half-edges).
    pub closed: bool,
    /// Number of active liquid particles at this frame.
    pub particle_count: u64,
    /// Number of vertices in the reconstructed surface mesh.
    pub vertex_count: u64,
    /// Number of triangles in the reconstructed surface mesh.
    pub triangle_count: u64,
    /// Axis-aligned bounding box of active liquid particles in world metres, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[[f64; 3]; 2]>,
}

/// Authored APIC/FLIP free-surface liquid domain stored in `Scene::liquid_domains`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiquidDomain {
    /// Axis-aligned bounding box `[[min_x, min_y, min_z], [max_x, max_y, max_z]]` in metres.
    pub bounds: [[f64; 3]; 2],
    /// Cubic cell size in metres (`> 0`).
    pub voxel_size: f64,
    /// Per-face boundary flags (`open` or `closed`, default all `closed`).
    #[serde(default)]
    pub boundaries: GasBoundaries,
    /// Initial liquid regions seeded before frame 1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial: Vec<LiquidInitialShape>,
    /// Number of particles seeded per cell axis (`1..=3`, default `2`).
    #[serde(default = "default_particles_per_axis")]
    pub particles_per_axis: u32,
    /// Optional FLIP blend ratio in `[0.0, 1.0]` (default `0.0` = pure APIC).
    #[serde(default = "default_flip_ratio")]
    pub flip_ratio: f64,
    /// Target maximum residual divergence in `1/s` (default `0.0005`, must be `< 0.001`).
    #[serde(default = "default_pressure_tolerance")]
    pub pressure_tolerance: f64,
    /// Maximum Jacobi-PCG iterations per projection step (default `1000`).
    #[serde(default = "default_max_pressure_iterations")]
    pub max_pressure_iterations: u32,
}

impl LiquidDomain {
    /// Validates bounds, cell size, grid dimensions, initial shapes, and solver parameters.
    /// Returns the checked grid dimensions `[nx, ny, nz]` without allocating grid memory.
    pub fn validate_checked(&self, path_prefix: &str) -> Result<[u32; 3]> {
        let dims = compute_grid_dims(self.bounds, self.voxel_size, path_prefix)?;
        if self.particles_per_axis == 0 || self.particles_per_axis > MAX_PARTICLES_PER_AXIS {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path_prefix}/particles_per_axis"),
                format!("particles_per_axis must be in 1..={MAX_PARTICLES_PER_AXIS}"),
            ));
        }
        if !self.flip_ratio.is_finite() || !(0.0..=1.0).contains(&self.flip_ratio) {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path_prefix}/flip_ratio"),
                "flip_ratio must be finite and in [0.0, 1.0]",
            ));
        }
        if !self.pressure_tolerance.is_finite()
            || self.pressure_tolerance <= 0.0
            || self.pressure_tolerance >= MAX_PRESSURE_DIVERGENCE
        {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path_prefix}/pressure_tolerance"),
                format!("pressure_tolerance must be in (0, {MAX_PRESSURE_DIVERGENCE})"),
            ));
        }
        if self.max_pressure_iterations == 0 || self.max_pressure_iterations > 20_000 {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path_prefix}/max_pressure_iterations"),
                "max_pressure_iterations must be in 1..=20000",
            ));
        }
        for (idx, shape) in self.initial.iter().enumerate() {
            validate_initial_shape(*shape, &format!("{path_prefix}/initial/{idx}"))?;
        }
        Ok(dims)
    }
}

fn validate_initial_shape(shape: LiquidInitialShape, path: &str) -> Result<()> {
    match shape {
        LiquidInitialShape::Box([min, max]) => {
            for axis in 0..3 {
                if !min[axis].is_finite() || !max[axis].is_finite() || min[axis] >= max[axis] {
                    return Err(Error::new(
                        Code::FluidInvalidBounds,
                        format!("{path}/box"),
                        format!(
                            "initial box min must be finite and strictly less than max on axis {axis}"
                        ),
                    ));
                }
            }
        }
        LiquidInitialShape::Sphere(s) => {
            if !s.center.iter().all(|v| v.is_finite()) {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/sphere/center"),
                    "sphere center must be finite",
                ));
            }
            if !s.radius.is_finite() || s.radius <= 0.0 {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/sphere/radius"),
                    "sphere radius must be finite and > 0",
                ));
            }
        }
    }
    Ok(())
}

/// Validates all `liquid_domains` stored in `scene`.
pub(crate) fn validate(scene: &Scene) -> std::result::Result<(), SceneError> {
    for (id, domain) in &scene.liquid_domains {
        if !valid_id(id) {
            return fail(format!("invalid liquid domain id: {id}"));
        }
        domain
            .validate_checked("")
            .map_err(|e| SceneError(format!("liquid domain {id}: {}", e.message)))?;
    }
    Ok(())
}
