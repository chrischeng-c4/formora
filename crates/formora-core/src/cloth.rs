//! Authored cloth simulation data stored in [`Scene::cloth`]. See `docs/cloth.md`.
use crate::scene::{
    EntityKind, Geometry, Scene, SceneError, fail, valid_id, valid_vertex_group_id,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum number of vertices allowed in a single cloth mesh.
pub const MAX_CLOTH_VERTICES: usize = 100_000;
/// Default shell thickness in metres.
pub const DEFAULT_CLOTH_THICKNESS: f64 = 0.005;
/// Default XPBD substeps per frame.
pub const DEFAULT_CLOTH_SUBSTEPS: u32 = 10;
/// Maximum XPBD substeps per frame.
pub const MAX_CLOTH_SUBSTEPS: u32 = 64;
/// Default solver thread count.
pub const DEFAULT_CLOTH_THREADS: u32 = 1;
/// Maximum solver thread count.
pub const MAX_CLOTH_THREADS: u32 = 64;
/// Minimum allowed shell thickness in metres.
pub const MIN_CLOTH_THICKNESS: f64 = 1e-5;
/// Maximum allowed shell thickness in metres.
pub const MAX_CLOTH_THICKNESS: f64 = 1.0;
/// Maximum allowed target volume multiplier for pressure.
pub const MAX_CLOTH_PRESSURE: f64 = 10.0;
/// Minimum allowed area density in kg/m².
pub const MIN_CLOTH_DENSITY: f64 = 1e-6;
/// Maximum allowed area density in kg/m².
pub const MAX_CLOTH_DENSITY: f64 = 1e6;
/// Maximum allowed compliance value in m/N.
pub const MAX_CLOTH_COMPLIANCE: f64 = 1e6;

/// Physical material preset values for cloth simulation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClothPresetParams {
    pub area_density: f64,
    pub stretch_compliance: f64,
    pub shear_compliance: f64,
    pub bending_compliance: f64,
    pub damping: f64,
}

/// Built-in cloth material presets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClothPreset {
    #[default]
    Cotton,
    Silk,
    Leather,
    Rubber,
}

impl ClothPreset {
    /// Returns the canonical material parameters for this preset.
    pub const fn params(self) -> ClothPresetParams {
        match self {
            Self::Cotton => ClothPresetParams {
                area_density: 0.20,
                stretch_compliance: 1e-5,
                shear_compliance: 2e-5,
                bending_compliance: 5e-3,
                damping: 0.02,
            },
            Self::Silk => ClothPresetParams {
                area_density: 0.08,
                stretch_compliance: 2e-5,
                shear_compliance: 5e-5,
                bending_compliance: 2e-2,
                damping: 0.01,
            },
            Self::Leather => ClothPresetParams {
                area_density: 0.80,
                stretch_compliance: 5e-6,
                shear_compliance: 1e-5,
                bending_compliance: 5e-4,
                damping: 0.04,
            },
            Self::Rubber => ClothPresetParams {
                area_density: 0.90,
                stretch_compliance: 2e-3,
                shear_compliance: 4e-3,
                bending_compliance: 1e-3,
                damping: 0.03,
            },
        }
    }
}

/// Pin constraint specification referencing a canonical mesh vertex group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClothPins {
    /// Vertex group name whose members with weight > 0 are pinned.
    pub vertex_group: String,
}

/// Per-entity cloth simulation configuration stored in `Scene::cloth`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClothConfig {
    /// Base material preset.
    #[serde(default)]
    pub preset: ClothPreset,
    /// Surface area density in kg/m² (`1e-6..=1e6`).
    pub area_density: f64,
    /// Edge stretch XPBD compliance in m/N (`0.0..=1e6`).
    pub stretch_compliance: f64,
    /// Opposite-diagonal shear XPBD compliance in m/N (`0.0..=1e6`).
    pub shear_compliance: f64,
    /// Dihedral bending XPBD compliance in m/N (`0.0..=1e6`).
    pub bending_compliance: f64,
    /// Linear velocity damping per substep (`0.0..=1.0`).
    pub damping: f64,
    /// Optional vertex group whose weighted vertices stay pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pins: Option<ClothPins>,
    /// Enable spatial-hashed non-adjacent self-collision.
    #[serde(default)]
    pub self_collision: bool,
    /// Shell thickness in metres (default `0.005`).
    pub thickness: f64,
    /// Optional closed-mesh target volume multiplier for internal pressure (`0.0..=10.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure: Option<f64>,
    /// Optional XPBD compliance for volume pressure constraint in m/N (`0.0..=1e6`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_compliance: Option<f64>,
    /// Number of XPBD substeps per frame (`1..=64`, default `10`).
    pub substeps: u32,
}

impl ClothConfig {
    /// Constructs a cloth configuration initialized from `preset` and default solver settings.
    pub const fn from_preset(preset: ClothPreset) -> Self {
        let p = preset.params();
        Self {
            preset,
            area_density: p.area_density,
            stretch_compliance: p.stretch_compliance,
            shear_compliance: p.shear_compliance,
            bending_compliance: p.bending_compliance,
            damping: p.damping,
            pins: None,
            self_collision: false,
            thickness: DEFAULT_CLOTH_THICKNESS,
            pressure: None,
            pressure_compliance: None,
            substeps: DEFAULT_CLOTH_SUBSTEPS,
        }
    }

    /// Validates numeric ranges and pin vertex-group name format.
    pub fn validate_fields(&self, entity_id: &str) -> Result<(), SceneError> {
        if !self.area_density.is_finite()
            || !(MIN_CLOTH_DENSITY..=MAX_CLOTH_DENSITY).contains(&self.area_density)
        {
            return fail(format!(
                "cloth {entity_id}: area_density must be in {MIN_CLOTH_DENSITY}..={MAX_CLOTH_DENSITY}"
            ));
        }
        for (name, val) in [
            ("stretch_compliance", self.stretch_compliance),
            ("shear_compliance", self.shear_compliance),
            ("bending_compliance", self.bending_compliance),
        ] {
            if !val.is_finite() || !(0.0..=MAX_CLOTH_COMPLIANCE).contains(&val) {
                return fail(format!(
                    "cloth {entity_id}: {name} must be in 0..={MAX_CLOTH_COMPLIANCE}"
                ));
            }
        }
        if !self.damping.is_finite() || !(0.0..=1.0).contains(&self.damping) {
            return fail(format!("cloth {entity_id}: damping must be in 0..=1"));
        }
        if !self.thickness.is_finite()
            || !(MIN_CLOTH_THICKNESS..=MAX_CLOTH_THICKNESS).contains(&self.thickness)
        {
            return fail(format!(
                "cloth {entity_id}: thickness must be in {MIN_CLOTH_THICKNESS}..={MAX_CLOTH_THICKNESS}"
            ));
        }
        if let Some(pressure) = self.pressure {
            if !pressure.is_finite() || !(0.0..=MAX_CLOTH_PRESSURE).contains(&pressure) {
                return fail(format!(
                    "cloth {entity_id}: pressure must be in 0..={MAX_CLOTH_PRESSURE}"
                ));
            }
        }
        if let Some(pc) = self.pressure_compliance {
            if !pc.is_finite() || !(0.0..=MAX_CLOTH_COMPLIANCE).contains(&pc) {
                return fail(format!(
                    "cloth {entity_id}: pressure_compliance must be in 0..={MAX_CLOTH_COMPLIANCE}"
                ));
            }
        }
        if !(1..=MAX_CLOTH_SUBSTEPS).contains(&self.substeps) {
            return fail(format!(
                "cloth {entity_id}: substeps must be in 1..={MAX_CLOTH_SUBSTEPS}"
            ));
        }
        if let Some(pins) = &self.pins {
            if !valid_vertex_group_id(&pins.vertex_group) {
                return fail(format!(
                    "cloth {entity_id}: invalid pin vertex_group {:?}",
                    pins.vertex_group
                ));
            }
        }
        Ok(())
    }
}

impl Default for ClothConfig {
    fn default() -> Self {
        Self::from_preset(ClothPreset::Cotton)
    }
}

/// Validates every entry in `scene.cloth`.
pub(crate) fn validate(scene: &Scene) -> Result<(), SceneError> {
    for (id, config) in &scene.cloth {
        if !valid_id(id) {
            return fail(format!("invalid cloth entity ID: {id}"));
        }
        let Some(entity) = scene.entities.get(id) else {
            return fail(format!("cloth refers to missing entity: {id}"));
        };
        if !matches!(
            &entity.content,
            EntityKind::Mesh {
                geometry: Geometry::Asset { .. },
                ..
            } | EntityKind::Mesh {
                geometry: Geometry::Plane { .. } | Geometry::Cube { .. },
                ..
            }
        ) {
            return fail(format!("cloth entity {id} must be a mesh entity"));
        }
        config.validate_fields(id)?;
    }
    Ok(())
}
