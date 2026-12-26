//! Authored soft-body simulation data stored in [`Scene::softbodies`]. See `docs/softbody.md`.
use crate::scene::{EntityKind, Geometry, Scene, SceneError, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum number of internal tetrahedral lattice vertices allowed in a single soft body.
pub const MAX_SOFTBODY_VERTICES: usize = 100_000;
/// Default normalized edge stiffness (`0.0..=1.0`).
pub const DEFAULT_SOFTBODY_STIFFNESS: f64 = 0.5;
/// Default volume preservation strength (`0.0..=1.0`).
pub const DEFAULT_SOFTBODY_VOLUME_PRESERVATION: f64 = 1.0;
/// Default voxel resolution along the mesh bounding box's longest axis.
pub const DEFAULT_SOFTBODY_RESOLUTION: u32 = 8;
/// Minimum voxel resolution.
pub const MIN_SOFTBODY_RESOLUTION: u32 = 2;
/// Maximum voxel resolution.
pub const MAX_SOFTBODY_RESOLUTION: u32 = 64;
/// Default total soft-body mass in kilograms.
pub const DEFAULT_SOFTBODY_MASS: f64 = 1.0;
/// Minimum allowed mass in kilograms.
pub const MIN_SOFTBODY_MASS: f64 = 1e-6;
/// Maximum allowed mass in kilograms.
pub const MAX_SOFTBODY_MASS: f64 = 1e6;
/// Default linear velocity damping per frame.
pub const DEFAULT_SOFTBODY_DAMPING: f64 = 0.02;
/// Default collision margin offset in metres.
pub const DEFAULT_SOFTBODY_THICKNESS: f64 = 0.0;
/// Maximum allowed collision margin offset in metres.
pub const MAX_SOFTBODY_THICKNESS: f64 = 1.0;
/// Default XPBD substeps per frame.
pub const DEFAULT_SOFTBODY_SUBSTEPS: u32 = 10;
/// Maximum XPBD substeps per frame.
pub const MAX_SOFTBODY_SUBSTEPS: u32 = 64;

/// Per-entity volumetric soft-body configuration stored in `Scene::softbodies`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SoftBodyConfig {
    /// Normalized edge stiffness (`0.0..=1.0`, default `0.5`).
    pub stiffness: f64,
    /// Volume preservation strength (`0.0..=1.0`, default `1.0`).
    pub volume_preservation: f64,
    /// Voxel grid cells along the longest bounding-box axis (`2..=64`, default `8`).
    pub resolution: u32,
    /// Total mass in kilograms (`1e-6..=1e6`, default `1.0`).
    pub mass: f64,
    /// Linear velocity damping per frame (`0.0..=1.0`, default `0.02`).
    pub damping: f64,
    /// Optional collision offset margin in metres (`0.0..=1.0`, default `0.0`).
    pub thickness: f64,
    /// Number of XPBD substeps per frame (`1..=64`, default `10`).
    pub substeps: u32,
}

impl Default for SoftBodyConfig {
    fn default() -> Self {
        Self {
            stiffness: DEFAULT_SOFTBODY_STIFFNESS,
            volume_preservation: DEFAULT_SOFTBODY_VOLUME_PRESERVATION,
            resolution: DEFAULT_SOFTBODY_RESOLUTION,
            mass: DEFAULT_SOFTBODY_MASS,
            damping: DEFAULT_SOFTBODY_DAMPING,
            thickness: DEFAULT_SOFTBODY_THICKNESS,
            substeps: DEFAULT_SOFTBODY_SUBSTEPS,
        }
    }
}

impl SoftBodyConfig {
    /// Validates numeric ranges of all fields.
    pub fn validate_fields(&self, entity_id: &str) -> Result<(), SceneError> {
        if !self.stiffness.is_finite() || !(0.0..=1.0).contains(&self.stiffness) {
            return fail(format!("softbody {entity_id}: stiffness must be in 0..=1"));
        }
        if !self.volume_preservation.is_finite() || !(0.0..=1.0).contains(&self.volume_preservation)
        {
            return fail(format!(
                "softbody {entity_id}: volume_preservation must be in 0..=1"
            ));
        }
        if !(MIN_SOFTBODY_RESOLUTION..=MAX_SOFTBODY_RESOLUTION).contains(&self.resolution) {
            return fail(format!(
                "softbody {entity_id}: resolution must be in {MIN_SOFTBODY_RESOLUTION}..={MAX_SOFTBODY_RESOLUTION}"
            ));
        }
        if !self.mass.is_finite() || !(MIN_SOFTBODY_MASS..=MAX_SOFTBODY_MASS).contains(&self.mass) {
            return fail(format!(
                "softbody {entity_id}: mass must be in {MIN_SOFTBODY_MASS}..={MAX_SOFTBODY_MASS}"
            ));
        }
        if !self.damping.is_finite() || !(0.0..=1.0).contains(&self.damping) {
            return fail(format!("softbody {entity_id}: damping must be in 0..=1"));
        }
        if !self.thickness.is_finite() || !(0.0..=MAX_SOFTBODY_THICKNESS).contains(&self.thickness)
        {
            return fail(format!(
                "softbody {entity_id}: thickness must be in 0..={MAX_SOFTBODY_THICKNESS}"
            ));
        }
        if !(1..=MAX_SOFTBODY_SUBSTEPS).contains(&self.substeps) {
            return fail(format!(
                "softbody {entity_id}: substeps must be in 1..={MAX_SOFTBODY_SUBSTEPS}"
            ));
        }
        Ok(())
    }
}

/// Validates every entry in `scene.softbodies`.
pub(crate) fn validate(scene: &Scene) -> Result<(), SceneError> {
    for (id, config) in &scene.softbodies {
        if !valid_id(id) {
            return fail(format!("invalid softbody entity ID: {id}"));
        }
        let Some(entity) = scene.entities.get(id) else {
            return fail(format!("softbody refers to missing entity: {id}"));
        };
        if !matches!(
            &entity.content,
            EntityKind::Mesh {
                geometry: Geometry::Asset { .. } | Geometry::Cube { .. } | Geometry::Plane { .. },
                ..
            }
        ) {
            return fail(format!("softbody entity {id} must be a mesh entity"));
        }
        config.validate_fields(id)?;
    }
    Ok(())
}
