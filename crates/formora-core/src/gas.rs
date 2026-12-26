//! Authored gas simulation (smoke and fire) domain schema and validation.
//! See `docs/gas-smoke-fire.md`.
use crate::error::{Code, Error};
use crate::operation::Result;
use crate::scene::{Scene, SceneError, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum number of grid cells along any single axis.
pub const MAX_GAS_AXIS_CELLS: usize = 256;
/// Maximum total cell count across all three axes (`128^3`).
pub const MAX_GAS_TOTAL_CELLS: usize = 128 * 128 * 128;
/// Maximum worker threads accepted by gas baking.
pub const MAX_GAS_THREADS: u32 = 64;
/// Default ambient temperature in kelvin.
pub const AMBIENT_TEMPERATURE_K: f64 = 293.15;
/// Maximum allowed residual divergence after pressure projection (`1/s`).
pub const MAX_PRESSURE_DIVERGENCE: f64 = 0.001;
/// Default target residual divergence for PCG pressure projection (`1/s`).
pub const DEFAULT_PRESSURE_TOLERANCE: f64 = 5e-4;
/// Default maximum Jacobi-PCG iterations per pressure projection solve.
pub const DEFAULT_MAX_PRESSURE_ITERATIONS: u32 = 500;
/// Velocity magnitude above which the solver aborts with `fluid.unstable` (m/s).
pub const MAX_GAS_SPEED: f64 = 1_000_000.0;

fn default_ambient() -> f64 {
    AMBIENT_TEMPERATURE_K
}
fn default_buoyancy_alpha() -> f64 {
    0.25
}
fn default_buoyancy_beta() -> f64 {
    0.035
}
fn default_vorticity() -> f64 {
    0.5
}
fn default_combustion_rate() -> f64 {
    1.5
}
fn default_ignition_temp() -> f64 {
    450.0
}
fn default_burn_temp_gain() -> f64 {
    900.0
}
fn default_burn_smoke_gain() -> f64 {
    1.0
}
fn default_burn_flame_gain() -> f64 {
    2.0
}
fn default_flame_decay() -> f64 {
    2.0
}
fn default_pressure_tolerance() -> f64 {
    DEFAULT_PRESSURE_TOLERANCE
}
fn default_max_pressure_iterations() -> u32 {
    DEFAULT_MAX_PRESSURE_ITERATIONS
}
fn default_zero() -> f64 {
    0.0
}
fn default_zero_vec3() -> [f64; 3] {
    [0.0, 0.0, 0.0]
}
fn is_zero_vec3(v: &[f64; 3]) -> bool {
    *v == [0.0, 0.0, 0.0]
}

/// Boundary condition applied to one face of a gas domain box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GasBoundaryKind {
    Open,
    #[default]
    Closed,
}

/// Per-face boundary conditions for a gas domain box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GasBoundaries {
    #[serde(default)]
    pub min_x: GasBoundaryKind,
    #[serde(default)]
    pub max_x: GasBoundaryKind,
    #[serde(default)]
    pub min_y: GasBoundaryKind,
    #[serde(default)]
    pub max_y: GasBoundaryKind,
    #[serde(default)]
    pub min_z: GasBoundaryKind,
    #[serde(default)]
    pub max_z: GasBoundaryKind,
}

/// Analytic source shape for gas inflows and initial conditions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum GasInflowShape {
    Sphere { radius: f64 },
    Box { half_extents: [f64; 3] },
}

impl GasInflowShape {
    /// Returns true if `world_point - center` lies inside this shape.
    pub fn contains_offset(self, dx: f64, dy: f64, dz: f64) -> bool {
        match self {
            Self::Sphere { radius } => dx * dx + dy * dy + dz * dz <= radius * radius,
            Self::Box { half_extents } => {
                dx.abs() <= half_extents[0]
                    && dy.abs() <= half_extents[1]
                    && dz.abs() <= half_extents[2]
            }
        }
    }
}

/// Gas source emitter or one-time initial condition region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GasInflow {
    pub shape: GasInflowShape,
    /// Center position in world metres (right-handed, Z up).
    pub position: [f64; 3],
    /// Smoke density scalar (>= 0).
    #[serde(default = "default_zero")]
    pub density: f64,
    /// Temperature in kelvin (>= 0).
    #[serde(default = "default_ambient")]
    pub temperature: f64,
    /// Fuel scalar (>= 0).
    #[serde(default = "default_zero")]
    pub fuel: f64,
    /// Optional imposed velocity in m/s.
    #[serde(default = "default_zero_vec3", skip_serializing_if = "is_zero_vec3")]
    pub velocity: [f64; 3],
}

/// Per-frame solver diagnostics persisted alongside baked gas cache manifests.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GasFrameStats {
    /// Maximum velocity magnitude across all staggered faces (m/s).
    pub max_speed: f64,
    /// Maximum absolute velocity divergence across all fluid cells after projection (`1/s`).
    pub max_divergence: f64,
}

/// Authored Eulerian smoke/fire domain stored in `Scene::gas_domains`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GasDomain {
    /// Axis-aligned bounding box `[[min_x, min_y, min_z], [max_x, max_y, max_z]]` in metres.
    pub bounds: [[f64; 3]; 2],
    /// Cubic cell size in metres (`> 0`).
    pub voxel_size: f64,
    /// Per-face boundary flags (`open` or `closed`, default all `closed`).
    #[serde(default)]
    pub boundaries: GasBoundaries,
    /// Continuous inflow sources applied every frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inflows: Vec<GasInflow>,
    /// One-time initial regions seeded before frame 1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial: Vec<GasInflow>,
    /// Ambient temperature in kelvin (default `293.15`).
    #[serde(default = "default_ambient")]
    pub ambient_temperature: f64,
    /// Exponential density decay rate per second (default `0.0`).
    #[serde(default = "default_zero")]
    pub dissipation: f64,
    /// Exponential cooling rate toward `ambient_temperature` per second (default `0.0`).
    #[serde(default = "default_zero")]
    pub temperature_cooling: f64,
    /// Downward smoke weight coefficient in m/s² per unit density (default `0.25`).
    #[serde(default = "default_buoyancy_alpha")]
    pub buoyancy_alpha: f64,
    /// Upward thermal lift coefficient in m/s² per kelvin above ambient (default `0.035`, ≈ `g / T_ambient`).
    #[serde(default = "default_buoyancy_beta")]
    pub buoyancy_beta: f64,
    /// Vorticity confinement strength (default `0.5`).
    #[serde(default = "default_vorticity")]
    pub vorticity: f64,
    /// Fuel burn rate per second above `ignition_temperature` (default `1.5`).
    #[serde(default = "default_combustion_rate")]
    pub combustion_rate: f64,
    /// Ignition temperature threshold in kelvin (default `450.0`).
    #[serde(default = "default_ignition_temp")]
    pub ignition_temperature: f64,
    /// Temperature increase in kelvin per unit fuel burned (default `900.0`).
    #[serde(default = "default_burn_temp_gain")]
    pub burn_temperature_gain: f64,
    /// Smoke density generated per unit fuel burned (default `1.0`).
    #[serde(default = "default_burn_smoke_gain")]
    pub burn_smoke_gain: f64,
    /// Flame intensity generated per unit fuel burned (default `2.0`).
    #[serde(default = "default_burn_flame_gain")]
    pub burn_flame_gain: f64,
    /// Exponential flame decay rate per second (default `2.0`).
    #[serde(default = "default_flame_decay")]
    pub flame_decay: f64,
    /// Target maximum residual divergence in `1/s` (default `0.0005`, must be `< 0.001`).
    #[serde(default = "default_pressure_tolerance")]
    pub pressure_tolerance: f64,
    /// Maximum Jacobi-PCG iterations per projection step (default `500`).
    #[serde(default = "default_max_pressure_iterations")]
    pub max_pressure_iterations: u32,
}

impl GasDomain {
    /// Validates bounds, cell size, grid dimensions, inflows, and solver parameters.
    /// Returns the checked grid dimensions `[nx, ny, nz]` without allocating grid memory.
    pub fn validate_checked(&self, path_prefix: &str) -> Result<[u32; 3]> {
        let dims = compute_grid_dims(self.bounds, self.voxel_size, path_prefix)?;
        let non_neg = |val: f64, field: &str| -> Result<()> {
            if !val.is_finite() || val < 0.0 {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path_prefix}/{field}"),
                    format!("{field} must be finite and >= 0"),
                ));
            }
            Ok(())
        };
        if !self.ambient_temperature.is_finite() || self.ambient_temperature < 0.0 {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path_prefix}/ambient_temperature"),
                "ambient_temperature must be finite and >= 0 K",
            ));
        }
        non_neg(self.dissipation, "dissipation")?;
        non_neg(self.temperature_cooling, "temperature_cooling")?;
        non_neg(self.buoyancy_alpha, "buoyancy_alpha")?;
        non_neg(self.buoyancy_beta, "buoyancy_beta")?;
        non_neg(self.vorticity, "vorticity")?;
        non_neg(self.combustion_rate, "combustion_rate")?;
        non_neg(self.ignition_temperature, "ignition_temperature")?;
        non_neg(self.burn_temperature_gain, "burn_temperature_gain")?;
        non_neg(self.burn_smoke_gain, "burn_smoke_gain")?;
        non_neg(self.burn_flame_gain, "burn_flame_gain")?;
        non_neg(self.flame_decay, "flame_decay")?;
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
        for (idx, inflow) in self.inflows.iter().enumerate() {
            validate_inflow(inflow, &format!("{path_prefix}/inflows/{idx}"))?;
        }
        for (idx, blob) in self.initial.iter().enumerate() {
            validate_inflow(blob, &format!("{path_prefix}/initial/{idx}"))?;
        }
        Ok(dims)
    }
}

fn validate_inflow(inflow: &GasInflow, path: &str) -> Result<()> {
    match inflow.shape {
        GasInflowShape::Sphere { radius } => {
            if !radius.is_finite() || radius <= 0.0 {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/shape/radius"),
                    "sphere radius must be finite and > 0",
                ));
            }
        }
        GasInflowShape::Box { half_extents } => {
            if !half_extents.iter().all(|v| v.is_finite() && *v > 0.0) {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/shape/half_extents"),
                    "box half_extents must be finite and > 0",
                ));
            }
        }
    }
    if !inflow.position.iter().all(|v| v.is_finite()) {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/position"),
            "inflow position must be finite",
        ));
    }
    if !inflow.density.is_finite() || inflow.density < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/density"),
            "inflow density must be finite and >= 0",
        ));
    }
    if !inflow.temperature.is_finite() || inflow.temperature < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/temperature"),
            "inflow temperature must be finite and >= 0 K",
        ));
    }
    if !inflow.fuel.is_finite() || inflow.fuel < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/fuel"),
            "inflow fuel must be finite and >= 0",
        ));
    }
    if !inflow.velocity.iter().all(|v| v.is_finite()) {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/velocity"),
            "inflow velocity must be finite",
        ));
    }
    Ok(())
}

/// Validates domain bounds and computes grid cell counts in `f64` BEFORE any integer
/// multiplication or allocation. Rejects oversized domains with `fluid.domain_too_large`
/// and a suggested `voxel_size`.
pub fn compute_grid_dims(
    bounds: [[f64; 3]; 2],
    voxel_size: f64,
    path_prefix: &str,
) -> Result<[u32; 3]> {
    let min = bounds[0];
    let max = bounds[1];
    let bounds_path = if path_prefix.is_empty() {
        "/bounds".to_string()
    } else {
        format!("{path_prefix}/bounds")
    };
    let voxel_path = if path_prefix.is_empty() {
        "/voxel_size".to_string()
    } else {
        format!("{path_prefix}/voxel_size")
    };
    for axis in 0..3 {
        if !min[axis].is_finite() || !max[axis].is_finite() {
            return Err(Error::new(
                Code::FluidInvalidBounds,
                bounds_path,
                format!("domain bounds on axis {axis} must be finite"),
            )
            .hint("pass finite [[min_x, min_y, min_z], [max_x, max_y, max_z]] coordinates"));
        }
        if min[axis] >= max[axis] {
            return Err(Error::new(
                Code::FluidInvalidBounds,
                bounds_path,
                format!(
                    "domain bounds min ({}) must be strictly less than max ({}) on axis {axis}",
                    min[axis], max[axis]
                ),
            )
            .hint("ensure min < max on all three axes"));
        }
    }
    if !voxel_size.is_finite() || voxel_size <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            voxel_path,
            "voxel_size must be finite and > 0",
        ));
    }

    let extents = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    let counts_f = [
        libm::ceil(extents[0] / voxel_size),
        libm::ceil(extents[1] / voxel_size),
        libm::ceil(extents[2] / voxel_size),
    ];
    let max_axis_f = MAX_GAS_AXIS_CELLS as f64;
    let max_total_f = MAX_GAS_TOTAL_CELLS as f64;
    let total_f = counts_f[0] * counts_f[1] * counts_f[2];
    let axis_exceeded = counts_f
        .iter()
        .any(|c| !c.is_finite() || *c < 1.0 || *c > max_axis_f);
    if axis_exceeded || !total_f.is_finite() || total_f > max_total_f {
        let max_extent = extents[0].max(extents[1]).max(extents[2]);
        let min_for_axis = max_extent / max_axis_f;
        let volume = extents[0] * extents[1] * extents[2];
        let min_for_total = libm::cbrt(volume / max_total_f);
        let suggested = (min_for_axis.max(min_for_total) * 1.02).max(1e-6);
        let msg = format!(
            "domain grid [{:.0}, {:.0}, {:.0}] ({:.0} cells) exceeds limits ({MAX_GAS_AXIS_CELLS} per axis, {MAX_GAS_TOTAL_CELLS} total); try voxel_size >= {suggested:.6}",
            counts_f[0], counts_f[1], counts_f[2], total_f
        );
        return Err(Error::new(Code::FluidDomainTooLarge, voxel_path, msg)
            .hint(format!("set voxel_size to at least {suggested:.6}")));
    }

    let nx = counts_f[0] as u32;
    let ny = counts_f[1] as u32;
    let nz = counts_f[2] as u32;
    let checked = (nx as usize)
        .checked_mul(ny as usize)
        .and_then(|v| v.checked_mul(nz as usize))
        .ok_or_else(|| {
            Error::new(
                Code::FluidDomainTooLarge,
                voxel_path.clone(),
                "domain cell count overflows usize",
            )
        })?;
    if checked > MAX_GAS_TOTAL_CELLS {
        return Err(Error::new(
            Code::FluidDomainTooLarge,
            voxel_path,
            format!("domain cell count {checked} exceeds limit {MAX_GAS_TOTAL_CELLS}"),
        ));
    }
    Ok([nx, ny, nz])
}

/// Validates all `gas_domains` stored in `scene`.
pub(crate) fn validate(scene: &Scene) -> std::result::Result<(), SceneError> {
    for (id, domain) in &scene.gas_domains {
        if !valid_id(id) {
            return fail(format!("invalid gas domain id: {id}"));
        }
        domain
            .validate_checked("")
            .map_err(|e| SceneError(format!("gas domain {id}: {}", e.message)))?;
    }
    Ok(())
}
