//! Physical lights, HDRI environment settings, validation, and legacy v1 light migration.
//! See `docs/lighting.md` for radiometric units, formulas, limits, and error codes.
use crate::error::{Code, Error};
use crate::operation::Result;
use crate::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum total physical lights allowed in a scene.
pub const MAX_LIGHTS: usize = 256;

/// Maximum shadow-casting lights allowed in a scene.
pub const MAX_SHADOW_LIGHTS: usize = 16;

/// Exact conversion factor from legacy `EntityKind::Light { intensity }` to watts (`W`).
pub const LEGACY_INTENSITY_TO_WATTS: f64 = 1.0;

fn default_direction() -> [f64; 3] {
    [0.0, 0.0, -1.0]
}

fn default_color() -> [f64; 3] {
    [1.0, 1.0, 1.0]
}

fn default_true() -> bool {
    true
}

fn default_one() -> f64 {
    1.0
}

fn default_shadow_bias() -> f64 {
    0.002
}

fn default_normal_bias() -> f64 {
    0.015
}

fn default_shadow_softness() -> f64 {
    1.5
}

/// Geometry shape of an area light emitter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AreaShape {
    #[default]
    Rect,
    Disk,
}

/// Light type and radiometric parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LightKind {
    /// Parallel rays traveling along `direction` with irradiance in `W/m^2`.
    Directional {
        /// Surface irradiance at normal incidence (`W/m^2`, `>= 0`).
        irradiance: f64,
        /// Travel direction of light rays in world space (non-zero, normalized when shaded).
        #[serde(default = "default_direction")]
        direction: [f64; 3],
    },
    /// Isotropic point emitter with radiant power in watts (`W`).
    Point {
        /// Total radiant power (`W`, `>= 0`).
        power: f64,
        /// Optional smooth cutoff distance in metres (`> 0`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<f64>,
    },
    /// Conical spotlight with radiant power in watts (`W`).
    Spot {
        /// Total radiant power (`W`, `>= 0`).
        power: f64,
        /// Travel direction of the spot cone axis in world space (non-zero).
        #[serde(default = "default_direction")]
        direction: [f64; 3],
        /// Full outer cone angle in degrees (`1..=179`).
        spot_angle_degrees: f64,
        /// Optional full inner cone angle in degrees (`0..=spot_angle_degrees`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inner_angle_degrees: Option<f64>,
        /// Optional smooth cutoff distance in metres (`> 0`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<f64>,
    },
    /// Diffuse one-sided area emitter (`rect` or `disk`) with total radiant power in watts (`W`).
    Area {
        /// Total radiant power (`W`, `>= 0`).
        power: f64,
        /// Normal direction the emitter radiates into (non-zero).
        #[serde(default = "default_direction")]
        direction: [f64; 3],
        /// Emitter shape (`rect` or `disk`).
        #[serde(default)]
        shape: AreaShape,
        /// Width (for `rect`) or diameter (for `disk`) in metres (`> 0`).
        #[serde(default = "default_one")]
        width: f64,
        /// Height (for `rect`) in metres (`> 0`). Ignored for `disk`.
        #[serde(default = "default_one")]
        height: f64,
        /// Optional smooth cutoff distance in metres (`> 0`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<f64>,
    },
}

/// Complete physical light definition stored in `Scene::lights`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LightDef {
    #[serde(flatten)]
    pub kind: LightKind,
    /// Linear RGB tint (each component `>= 0`, finite).
    #[serde(default = "default_color")]
    pub color: [f64; 3],
    /// World-space position in metres (Z up; unused for `directional`).
    #[serde(default)]
    pub position: [f64; 3],
    /// Whether this light casts shadows (limit: 16 shadow-casting lights per scene).
    #[serde(default = "default_true")]
    pub cast_shadows: bool,
    /// Slope-scaled depth bias to suppress shadow acne (`>= 0`).
    #[serde(default = "default_shadow_bias")]
    pub shadow_bias: f64,
    /// Normal-offset bias in metres to suppress shadow acne (`>= 0`).
    #[serde(default = "default_normal_bias")]
    pub normal_bias: f64,
    /// PCF/PCSS filter radius in shadow map texels (`>= 0`).
    #[serde(default = "default_shadow_softness")]
    pub shadow_softness: f64,
    /// Enable variable-penumbra blocker search (PCSS-like soft shadows).
    #[serde(default)]
    pub soft_shadows: bool,
}

/// Scene environment lighting configuration (solid linear color or equirectangular texture).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentDef {
    /// Image asset ID in `Scene::images` for HDRI equirectangular lighting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture: Option<String>,
    /// Solid linear RGB radiance when no `texture` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[f64; 3]>,
    /// Azimuthal rotation around `+Z` in degrees.
    #[serde(default)]
    pub rotation_degrees: f64,
    /// Linear radiance multiplier (`>= 0`).
    #[serde(default = "default_one")]
    pub strength: f64,
}

fn invalid_value(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::LightInvalidValue, path, message)
}

fn check_non_negative_finite(val: f64, path: &str, name: &str) -> Result<()> {
    if !val.is_finite() || val < 0.0 {
        return Err(invalid_value(
            path,
            format!("{name} must be finite and >= 0, got {val}"),
        ));
    }
    Ok(())
}

fn check_positive_finite(val: f64, path: &str, name: &str) -> Result<()> {
    if !val.is_finite() || val <= 0.0 {
        return Err(invalid_value(
            path,
            format!("{name} must be finite and > 0, got {val}"),
        ));
    }
    Ok(())
}

fn check_direction(dir: [f64; 3], path: &str) -> Result<()> {
    if !dir.iter().all(|v| v.is_finite()) {
        return Err(invalid_value(path, "direction components must be finite"));
    }
    let len_sq = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
    if len_sq <= 1e-12 {
        return Err(invalid_value(path, "direction must be non-zero"));
    }
    Ok(())
}

/// Validate a single [`LightDef`].
pub fn validate_light(light: &LightDef) -> Result<()> {
    for (i, &c) in light.color.iter().enumerate() {
        check_non_negative_finite(c, &format!("/color/{i}"), "color")?;
    }
    if !light.position.iter().all(|v| v.is_finite()) {
        return Err(invalid_value(
            "/position",
            "position components must be finite",
        ));
    }
    check_non_negative_finite(light.shadow_bias, "/shadow_bias", "shadow_bias")?;
    check_non_negative_finite(light.normal_bias, "/normal_bias", "normal_bias")?;
    check_non_negative_finite(light.shadow_softness, "/shadow_softness", "shadow_softness")?;

    match &light.kind {
        LightKind::Directional {
            irradiance,
            direction,
        } => {
            check_non_negative_finite(*irradiance, "/irradiance", "irradiance")?;
            check_direction(*direction, "/direction")?;
        }
        LightKind::Point { power, range } => {
            check_non_negative_finite(*power, "/power", "power")?;
            if let Some(r) = range {
                check_positive_finite(*r, "/range", "range")?;
            }
        }
        LightKind::Spot {
            power,
            direction,
            spot_angle_degrees,
            inner_angle_degrees,
            range,
        } => {
            check_non_negative_finite(*power, "/power", "power")?;
            check_direction(*direction, "/direction")?;
            if !spot_angle_degrees.is_finite() || !(1.0..=179.0).contains(spot_angle_degrees) {
                return Err(invalid_value(
                    "/spot_angle_degrees",
                    format!("spot_angle_degrees must be in 1..=179, got {spot_angle_degrees}"),
                ));
            }
            if let Some(inner) = inner_angle_degrees {
                if !inner.is_finite() || *inner < 0.0 || *inner > *spot_angle_degrees {
                    return Err(invalid_value(
                        "/inner_angle_degrees",
                        format!(
                            "inner_angle_degrees must be in 0..={spot_angle_degrees}, got {inner}"
                        ),
                    ));
                }
            }
            if let Some(r) = range {
                check_positive_finite(*r, "/range", "range")?;
            }
        }
        LightKind::Area {
            power,
            direction,
            width,
            height,
            range,
            ..
        } => {
            check_non_negative_finite(*power, "/power", "power")?;
            check_direction(*direction, "/direction")?;
            check_positive_finite(*width, "/width", "width")?;
            check_positive_finite(*height, "/height", "height")?;
            if let Some(r) = range {
                check_positive_finite(*r, "/range", "range")?;
            }
        }
    }
    Ok(())
}

/// Validate [`EnvironmentDef`].
pub fn validate_environment(env: &EnvironmentDef) -> Result<()> {
    if !env.rotation_degrees.is_finite() {
        return Err(invalid_value(
            "/rotation_degrees",
            "rotation_degrees must be finite",
        ));
    }
    check_non_negative_finite(env.strength, "/strength", "strength")?;
    if let Some(color) = env.color {
        for (i, &c) in color.iter().enumerate() {
            check_non_negative_finite(c, &format!("/color/{i}"), "color")?;
        }
    }
    Ok(())
}

/// Validate the light map and enforce [`MAX_LIGHTS`] and [`MAX_SHADOW_LIGHTS`].
pub fn validate_lights(lights: &BTreeMap<String, LightDef>) -> Result<()> {
    if lights.len() > MAX_LIGHTS {
        return Err(Error::new(
            Code::LightLimitExceeded,
            "/id",
            format!(
                "scene has {} lights and the limit is {MAX_LIGHTS}",
                lights.len()
            ),
        )
        .hint("remove an existing light before adding another"));
    }
    let mut shadow_count = 0usize;
    for (id, light) in lights {
        if !crate::scene::valid_id(id) {
            return Err(invalid_value(
                "/id",
                format!("invalid light ID {id:?}: must be 1 to 128 of A-Z a-z 0-9 _ -"),
            ));
        }
        validate_light(light)?;
        if light.cast_shadows {
            shadow_count += 1;
        }
    }
    if shadow_count > MAX_SHADOW_LIGHTS {
        return Err(Error::new(
            Code::LightLimitExceeded,
            "/cast_shadows",
            format!(
                "scene has {shadow_count} shadow-casting lights and the limit is {MAX_SHADOW_LIGHTS}"
            ),
        )
        .hint("set cast_shadows to false on some lights"));
    }
    Ok(())
}

/// Validate all lighting and environment data on a [`Scene`].
pub fn validate_scene(scene: &Scene) -> Result<()> {
    validate_lights(&scene.lights)?;
    if let Some(env) = &scene.environment {
        validate_environment(env)?;
        if let Some(tex) = &env.texture {
            if !scene.images.contains_key(tex) {
                return Err(invalid_value(
                    "/environment/texture",
                    format!("environment texture {tex:?} does not exist in scene images"),
                ));
            }
        }
    }
    Ok(())
}

/// Migrate a legacy `EntityKind::Light { color, intensity }` into a physical `point` light.
///
/// Uses [`LEGACY_INTENSITY_TO_WATTS`] (`1.0 W` per legacy intensity unit).
pub fn migrate_legacy_light(color: [f64; 3], intensity: f64, position: [f64; 3]) -> LightDef {
    LightDef {
        kind: LightKind::Point {
            power: intensity * LEGACY_INTENSITY_TO_WATTS,
            range: None,
        },
        color,
        position,
        cast_shadows: true,
        shadow_bias: default_shadow_bias(),
        normal_bias: default_normal_bias(),
        shadow_softness: default_shadow_softness(),
        soft_shadows: false,
    }
}

/// Populate `scene.lights` from any legacy `EntityKind::Light` entities that do not already have
/// an entry with the same ID.
pub fn migrate_legacy_lights_in_scene(scene: &mut Scene) {
    let world = crate::transforms::world_matrices_validated(scene).ok();
    let to_add: Vec<(String, LightDef)> = scene
        .entities
        .iter()
        .filter_map(|(id, entity)| {
            if scene.lights.contains_key(id) {
                return None;
            }
            if let crate::scene::EntityKind::Light { color, intensity } = entity.content {
                let pos = world
                    .as_ref()
                    .and_then(|m| m.get(id))
                    .map(|mat| mat.transform_point3(glam::DVec3::ZERO).to_array())
                    .unwrap_or(entity.transform.translation);
                Some((id.clone(), migrate_legacy_light(color, intensity, pos)))
            } else {
                None
            }
        })
        .collect();
    for (id, def) in to_add {
        if scene.lights.len() < MAX_LIGHTS {
            scene.lights.insert(id, def);
        }
    }
}
