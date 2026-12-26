//! Deterministic color/weight blending, falloff curves, gradients, and 3D stroke distance math.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Channel blending mode for vertex color, weight, and texture painting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    #[default]
    Mix,
    Add,
    Multiply,
    Subtract,
}

/// Brush distance falloff curve in 3D object space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Falloff {
    #[default]
    Linear,
    Smooth,
    Constant,
}

/// Weight gradient geometry mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GradientMode {
    #[default]
    Linear,
    Radial,
}

/// Validates a finite scalar in `[0.0, 1.0]`.
pub fn check_unit_scalar(value: f64, path: &str, label: &str) -> Result<f64> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(Error::new(
            Code::PaintInvalidValue,
            path,
            format!("{label} {value} must be finite and in [0.0, 1.0]"),
        ));
    }
    Ok(value)
}

/// Validates a linear RGBA color with every component finite in `[0.0, 1.0]`.
pub fn check_color(color: [f64; 4], path: &str) -> Result<[f64; 4]> {
    for (i, &c) in color.iter().enumerate() {
        check_unit_scalar(c, &format!("{path}/{i}"), "color component")?;
    }
    Ok(color)
}

/// Validates a positive finite brush radius in metres.
pub fn check_radius(radius: f64, path: &str) -> Result<f64> {
    if !radius.is_finite() || radius <= 0.0 {
        return Err(Error::new(
            Code::PaintInvalidValue,
            path,
            format!("radius {radius} must be finite and greater than 0.0"),
        ));
    }
    Ok(radius)
}

/// Validates a non-empty list of finite 3D stroke points.
pub fn check_points(points: &[[f64; 3]], path: &str) -> Result<()> {
    if points.is_empty() {
        return Err(Error::new(
            Code::PaintInvalidValue,
            path,
            "stroke must contain at least one 3D point",
        ));
    }
    for (i, p) in points.iter().enumerate() {
        if !p.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::PaintInvalidValue,
                format!("{path}/{i}"),
                "stroke point coordinates must be finite",
            ));
        }
    }
    Ok(())
}

/// Evaluates falloff factor in `[0.0, 1.0]` for 3D distance `distance` and brush `radius > 0`.
///
/// For `Falloff::Linear`: `clamp(1 - d / r, 0, 1)`, returning `0.5` at `d = r / 2` and `0.0` for `d >= r`.
pub fn falloff_weight(distance: f64, radius: f64, falloff: Falloff) -> f64 {
    if distance >= radius {
        return 0.0;
    }
    let t = (1.0 - distance / radius).clamp(0.0, 1.0);
    match falloff {
        Falloff::Linear => t,
        Falloff::Smooth => t * t * (3.0 - 2.0 * t),
        Falloff::Constant => 1.0,
    }
}

/// Blends one linear channel in `[0.0, 1.0]` using `weight` in `[0.0, 1.0]`.
pub fn blend_channel(dst: f64, src: f64, mode: BlendMode, weight: f64) -> f64 {
    let raw = match mode {
        BlendMode::Mix => dst * (1.0 - weight) + src * weight,
        BlendMode::Add => dst + src * weight,
        BlendMode::Multiply => dst * (1.0 - weight + src * weight),
        BlendMode::Subtract => dst - src * weight,
    };
    raw.clamp(0.0, 1.0)
}

/// Blends linear RGBA `[0.0, 1.0]` using `mode` and effective `weight` in `[0.0, 1.0]`.
pub fn blend_rgba(dst: [f64; 4], src: [f64; 4], mode: BlendMode, weight: f64) -> [f64; 4] {
    [
        blend_channel(dst[0], src[0], mode, weight),
        blend_channel(dst[1], src[1], mode, weight),
        blend_channel(dst[2], src[2], mode, weight),
        blend_channel(dst[3], src[3], mode, weight),
    ]
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    libm::sqrt(dx * dx + dy * dy + dz * dz)
}

fn dist_point_segment(p: [f64; 3], a: [f64; 3], b: [f64; 3]) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let len_sq = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];
    if len_sq <= 1e-30 {
        return dist3(p, a);
    }
    let ap = [p[0] - a[0], p[1] - a[1], p[2] - a[2]];
    let t = ((ap[0] * ab[0] + ap[1] * ab[1] + ap[2] * ab[2]) / len_sq).clamp(0.0, 1.0);
    let closest = [a[0] + t * ab[0], a[1] + t * ab[1], a[2] + t * ab[2]];
    dist3(p, closest)
}

/// Minimum Euclidean distance in metres from 3D point `p` to a non-empty stroke polyline.
pub fn point_to_stroke_distance(p: [f64; 3], points: &[[f64; 3]]) -> f64 {
    if points.len() == 1 {
        return dist3(p, points[0]);
    }
    let mut best = f64::INFINITY;
    for seg in points.windows(2) {
        let d = dist_point_segment(p, seg[0], seg[1]);
        if d < best {
            best = d;
        }
    }
    best
}

/// Evaluates a linear or radial 3D weight gradient at point `p`.
pub fn evaluate_gradient(
    p: [f64; 3],
    from: [f64; 3],
    to: [f64; 3],
    start_weight: f64,
    end_weight: f64,
    mode: GradientMode,
) -> f64 {
    let t = match mode {
        GradientMode::Linear => {
            let axis = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
            let len_sq = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
            let ap = [p[0] - from[0], p[1] - from[1], p[2] - from[2]];
            ((ap[0] * axis[0] + ap[1] * axis[1] + ap[2] * axis[2]) / len_sq).clamp(0.0, 1.0)
        }
        GradientMode::Radial => {
            let r = dist3(from, to);
            (dist3(p, from) / r).clamp(0.0, 1.0)
        }
    };
    (start_weight * (1.0 - t) + end_weight * t).clamp(0.0, 1.0)
}
