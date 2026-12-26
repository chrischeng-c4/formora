//! Persistent poly and Bezier curve definitions stored in [`crate::scene::Scene::curves`].
use crate::scene::{Result, Scene, SceneError, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum number of control points permitted in one curve.
pub const MAX_CURVE_POINTS: usize = 100_000;

/// Default adaptive chord-error tolerance in metres.
pub const DEFAULT_CURVE_TOLERANCE: f64 = 0.001;

/// Interpolation kind of a [`Curve`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CurveKind {
    Poly,
    #[default]
    Bezier,
}

/// One control point along a poly or Bezier curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CurvePoint {
    /// Control point position in metres (right-handed, Z up).
    pub position: [f64; 3],
    /// Incoming Bezier handle position in metres (absolute). Defaults to `position`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle_left: Option<[f64; 3]>,
    /// Outgoing Bezier handle position in metres (absolute). Defaults to `position`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle_right: Option<[f64; 3]>,
    /// Cross-section scale multiplier along the curve. Defaults to `1.0`.
    #[serde(default = "default_radius")]
    pub radius: f64,
    /// Roll angle around the curve tangent in radians. Defaults to `0.0`.
    #[serde(default)]
    pub tilt: f64,
}

fn default_radius() -> f64 {
    1.0
}

fn default_tolerance() -> f64 {
    DEFAULT_CURVE_TOLERANCE
}

/// A persistent spline stored in `project.json` under `curves`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Curve {
    /// Spline interpolation kind (`poly` or `bezier`).
    #[serde(default)]
    pub kind: CurveKind,
    /// Ordered control points (`2..=100_000`).
    pub points: Vec<CurvePoint>,
    /// Whether the last control point connects back to the first.
    #[serde(default)]
    pub closed: bool,
    /// Adaptive chord-error tolerance in metres. Defaults to `0.001`.
    #[serde(default = "default_tolerance")]
    pub tolerance: f64,
}

fn finite(values: &[f64]) -> bool {
    values.iter().all(|v| v.is_finite())
}

/// Validate a single curve entry.
pub fn validate_curve(id: &str, curve: &Curve) -> Result<()> {
    check_new_id("/curve", id).map_err(|e| SceneError(e.message))?;
    if curve.points.len() < 2 {
        return Err(SceneError(format!(
            "curve \"{id}\" must have at least 2 control points"
        )));
    }
    if curve.points.len() > MAX_CURVE_POINTS {
        return Err(SceneError(format!(
            "curve \"{id}\" exceeds {MAX_CURVE_POINTS} control points"
        )));
    }
    if !curve.tolerance.is_finite() || curve.tolerance <= 0.0 {
        return Err(SceneError(format!(
            "curve \"{id}\" tolerance must be finite and > 0"
        )));
    }
    for (i, pt) in curve.points.iter().enumerate() {
        if !finite(&pt.position) {
            return Err(SceneError(format!(
                "curve \"{id}\" points[{i}].position must be finite"
            )));
        }
        if let Some(hl) = pt.handle_left {
            if !finite(&hl) {
                return Err(SceneError(format!(
                    "curve \"{id}\" points[{i}].handle_left must be finite"
                )));
            }
        }
        if let Some(hr) = pt.handle_right {
            if !finite(&hr) {
                return Err(SceneError(format!(
                    "curve \"{id}\" points[{i}].handle_right must be finite"
                )));
            }
        }
        if !pt.radius.is_finite() || pt.radius < 0.0 {
            return Err(SceneError(format!(
                "curve \"{id}\" points[{i}].radius must be finite and >= 0"
            )));
        }
        if !pt.tilt.is_finite() {
            return Err(SceneError(format!(
                "curve \"{id}\" points[{i}].tilt must be finite"
            )));
        }
    }
    Ok(())
}

/// Validate all curves in a scene.
pub fn validate(scene: &Scene) -> Result<()> {
    for (id, curve) in &scene.curves {
        validate_curve(id, curve)?;
    }
    Ok(())
}
