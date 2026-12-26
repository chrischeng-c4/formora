//! Registered liquid simulation operation: `liquid.domain_set`.
//! See `docs/liquids.md`.
use formora_core::error::{Code, Error};
use formora_core::gas::GasBoundaries;
use formora_core::liquid::{
    DEFAULT_LIQUID_MAX_PRESSURE_ITERATIONS, DEFAULT_LIQUID_PRESSURE_TOLERANCE,
    DEFAULT_PARTICLES_PER_AXIS, LiquidDomain, LiquidInitialShape,
};
use formora_core::operation::{EditContext, Operation, RegistrationError, Registry, Result};
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Registers `liquid.domain_set`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let domain_ex = json!({
        "id": "tank",
        "bounds": [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
        "voxel_size": 0.25,
        "initial": [{"box": [[0.0, 0.0, 0.0], [0.5, 1.0, 0.75]]}]
    });
    registry.add(
        Operation::edit(
            "liquid.domain_set",
            "Create, update, or remove a liquid (APIC/FLIP) simulation domain",
            domain_set,
        )
        .example(domain_ex),
    )?;
    Ok(())
}

fn default_particles_per_axis() -> u32 {
    DEFAULT_PARTICLES_PER_AXIS
}
fn default_pressure_tolerance() -> f64 {
    DEFAULT_LIQUID_PRESSURE_TOLERANCE
}
fn default_max_pressure_iterations() -> u32 {
    DEFAULT_LIQUID_MAX_PRESSURE_ITERATIONS
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LiquidDomainSet {
    /// Domain identifier.
    id: String,
    /// Remove this domain instead of creating or updating it.
    #[serde(default)]
    remove: bool,
    /// Axis-aligned bounding box `[[min_x, min_y, min_z], [max_x, max_y, max_z]]` in metres.
    #[serde(default)]
    bounds: Option<[[f64; 3]; 2]>,
    /// Cubic cell edge length in metres (`> 0`).
    #[serde(default)]
    voxel_size: Option<f64>,
    /// Per-face boundary flags (`open` or `closed`, default all `closed`).
    #[serde(default)]
    boundaries: GasBoundaries,
    /// Initial liquid regions (`{"box": [[...],[...]]}` or `{"sphere": {"center": [...], "radius": r}}`).
    #[serde(default)]
    initial: Vec<LiquidInitialShape>,
    /// Particles seeded per cell axis (`1..=3`, default `2`).
    #[serde(default = "default_particles_per_axis")]
    particles_per_axis: u32,
    /// Optional FLIP blend ratio in `[0.0, 1.0]` (default `0.0` = pure APIC).
    #[serde(default)]
    flip_ratio: f64,
    /// Target maximum residual divergence in `1/s` (default `0.0005`, must be `< 0.001`).
    #[serde(default = "default_pressure_tolerance")]
    pressure_tolerance: f64,
    /// Maximum Jacobi-PCG iterations per projection step (default `1000`).
    #[serde(default = "default_max_pressure_iterations")]
    max_pressure_iterations: u32,
}

#[derive(Serialize, JsonSchema)]
struct LiquidDomainSetOutput {
    id: String,
    removed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    dims: Option<[u32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cell_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voxel_size: Option<f64>,
}

fn domain_set(cx: &mut EditContext, input: LiquidDomainSet) -> Result<LiquidDomainSetOutput> {
    check_new_id("/id", &input.id).map_err(|_| {
        Error::new(
            Code::InputInvalid,
            "/id",
            format!("invalid liquid domain id \"{}\"", input.id),
        )
    })?;
    if input.remove {
        cx.scene_mut().liquid_domains.remove(&input.id);
        return Ok(LiquidDomainSetOutput {
            id: input.id,
            removed: true,
            dims: None,
            cell_count: None,
            voxel_size: None,
        });
    }
    let bounds = input.bounds.ok_or_else(|| {
        Error::new(
            Code::FluidInvalidBounds,
            "/bounds",
            "bounds is required when creating or updating a liquid domain",
        )
    })?;
    let voxel_size = input.voxel_size.ok_or_else(|| {
        Error::new(
            Code::InputInvalid,
            "/voxel_size",
            "voxel_size is required when creating or updating a liquid domain",
        )
    })?;
    let domain = LiquidDomain {
        bounds,
        voxel_size,
        boundaries: input.boundaries,
        initial: input.initial,
        particles_per_axis: input.particles_per_axis,
        flip_ratio: input.flip_ratio,
        pressure_tolerance: input.pressure_tolerance,
        max_pressure_iterations: input.max_pressure_iterations,
    };
    let dims = domain.validate_checked("")?;
    let cell_count = u64::from(dims[0]) * u64::from(dims[1]) * u64::from(dims[2]);
    cx.scene_mut()
        .liquid_domains
        .insert(input.id.clone(), domain);
    Ok(LiquidDomainSetOutput {
        id: input.id,
        removed: false,
        dims: Some(dims),
        cell_count: Some(cell_count),
        voxel_size: Some(voxel_size),
    })
}
