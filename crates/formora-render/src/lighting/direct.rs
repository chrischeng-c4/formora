//! Clean-room physical direct lighting evaluation for directional, point, spot, and area lights.
//!
//! All trigonometric, square-root, and power calls use `libm` for cross-platform determinism.
use formora_core::lighting::{AreaShape, LightDef, LightKind};
use glam::DVec3;
use std::f64::consts::PI;

/// Normalize a 3D vector using `libm::sqrt`, returning `None` if degenerate.
#[inline]
pub fn safe_normalize(v: DVec3) -> Option<DVec3> {
    let len_sq = v.length_squared();
    if !len_sq.is_finite() || len_sq <= 1e-18 {
        return None;
    }
    let len = libm::sqrt(len_sq);
    Some(v / len)
}

/// Build an orthonormal tangent basis `(t, b)` around unit normal `n`.
pub fn orthonormal_basis(n: DVec3) -> (DVec3, DVec3) {
    let up = if n.z.abs() < 0.999 {
        DVec3::Z
    } else {
        DVec3::X
    };
    let t = safe_normalize(up.cross(n)).unwrap_or(DVec3::X);
    let b = n.cross(t);
    (t, b)
}

/// Smooth inverse-square range windowing: `clamp(1 - (d / range)^4, 0, 1)^2` for `d < range`.
#[inline]
pub fn range_window(distance: f64, range: Option<f64>) -> f64 {
    let Some(r) = range else {
        return 1.0;
    };
    if r <= 0.0 || distance >= r {
        return 0.0;
    }
    let ratio = distance / r;
    let r2 = ratio * ratio;
    let r4 = r2 * r2;
    let w = (1.0 - r4).clamp(0.0, 1.0);
    w * w
}

/// Smoothstep helper on `[edge0, edge1]`.
#[inline]
pub fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let denom = edge1 - edge0;
    if denom.abs() < 1e-12 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / denom).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Evaluate the unshadowed incident irradiance (`W/m^2`, linear RGB) delivered by `light` at
/// surface point `pos` with unit outward normal `normal`.
///
/// Multiply by `(albedo / PI) * shadow` for Lambertian reflected linear radiance.
pub fn eval_irradiance(light: &LightDef, pos: DVec3, normal: DVec3) -> [f64; 3] {
    let color = light.color;
    match &light.kind {
        LightKind::Directional {
            irradiance,
            direction,
        } => {
            let Some(travel) = safe_normalize(DVec3::from_array(*direction)) else {
                return [0.0; 3];
            };
            let to_light = -travel;
            let ndotl = normal.dot(to_light).max(0.0);
            let e = *irradiance * ndotl;
            [color[0] * e, color[1] * e, color[2] * e]
        }
        LightKind::Point { power, range } => {
            let to_light_vec = DVec3::from_array(light.position) - pos;
            let d_sq = to_light_vec.length_squared().max(1e-12);
            let d = libm::sqrt(d_sq);
            let to_light = to_light_vec / d;
            let ndotl = normal.dot(to_light).max(0.0);
            if ndotl <= 0.0 {
                return [0.0; 3];
            }
            let window = range_window(d, *range);
            let intensity = *power / (4.0 * PI);
            let e = intensity * ndotl * window / d_sq;
            [color[0] * e, color[1] * e, color[2] * e]
        }
        LightKind::Spot {
            power,
            direction,
            spot_angle_degrees,
            inner_angle_degrees,
            range,
        } => {
            let Some(axis) = safe_normalize(DVec3::from_array(*direction)) else {
                return [0.0; 3];
            };
            let to_light_vec = DVec3::from_array(light.position) - pos;
            let d_sq = to_light_vec.length_squared().max(1e-12);
            let d = libm::sqrt(d_sq);
            let to_light = to_light_vec / d;
            let ndotl = normal.dot(to_light).max(0.0);
            if ndotl <= 0.0 {
                return [0.0; 3];
            }
            let outer_half = (spot_angle_degrees * 0.5).to_radians();
            let inner_half = (inner_angle_degrees.unwrap_or(spot_angle_degrees * 0.8) * 0.5)
                .to_radians()
                .min(outer_half);
            let cos_outer = libm::cos(outer_half);
            let cos_inner = libm::cos(inner_half);
            let cos_angle = (-to_light).dot(axis);
            let cone = smoothstep(cos_outer, cos_inner, cos_angle);
            if cone <= 0.0 {
                return [0.0; 3];
            }
            let window = range_window(d, *range);
            let intensity = *power / (4.0 * PI);
            let e = intensity * ndotl * cone * window / d_sq;
            [color[0] * e, color[1] * e, color[2] * e]
        }
        LightKind::Area {
            power,
            direction,
            shape,
            width,
            height,
            range,
        } => {
            let Some(light_n) = safe_normalize(DVec3::from_array(*direction)) else {
                return [0.0; 3];
            };
            let center = DVec3::from_array(light.position);
            let (tangent, bitangent) = orthonormal_basis(light_n);
            let area = match shape {
                AreaShape::Rect => (*width * *height).max(1e-12),
                AreaShape::Disk => {
                    let r = *width * 0.5;
                    (PI * r * r).max(1e-12)
                }
            };
            // Emitted radiance of a diffuse one-sided emitter with total power P: L_e = P / (PI * A).
            let radiance = *power / (PI * area);
            const GRID: usize = 4;
            let sample_count = (GRID * GRID) as f64;
            let d_area = area / sample_count;
            let mut sum = 0.0_f64;
            for iy in 0..GRID {
                let v = (iy as f64 + 0.5) / GRID as f64;
                for ix in 0..GRID {
                    let u = (ix as f64 + 0.5) / GRID as f64;
                    let sample_pos = match shape {
                        AreaShape::Rect => {
                            let ox = (u - 0.5) * *width;
                            let oy = (v - 0.5) * *height;
                            center + tangent * ox + bitangent * oy
                        }
                        AreaShape::Disk => {
                            let radius = *width * 0.5 * libm::sqrt(u);
                            let phi = 2.0 * PI * v;
                            center
                                + tangent * (radius * libm::cos(phi))
                                + bitangent * (radius * libm::sin(phi))
                        }
                    };
                    let to_sample = sample_pos - pos;
                    let d_sq = to_sample.length_squared().max(1e-12);
                    let d = libm::sqrt(d_sq);
                    let l_dir = to_sample / d;
                    let ndotl = normal.dot(l_dir).max(0.0);
                    let light_cos = light_n.dot(-l_dir).max(0.0);
                    if ndotl > 0.0 && light_cos > 0.0 {
                        let window = range_window(d, *range);
                        sum += radiance * ndotl * light_cos * window * d_area / d_sq;
                    }
                }
            }
            [color[0] * sum, color[1] * sum, color[2] * sum]
        }
    }
}

/// Evaluate Lambertian reflected linear radiance `(albedo / PI) * irradiance * shadow`.
#[inline]
pub fn eval_lambert_radiance(
    light: &LightDef,
    pos: DVec3,
    normal: DVec3,
    albedo: [f64; 3],
    shadow: f64,
) -> [f64; 3] {
    if shadow <= 0.0 {
        return [0.0; 3];
    }
    let irr = eval_irradiance(light, pos, normal);
    let inv_pi = shadow / PI;
    [
        albedo[0] * irr[0] * inv_pi,
        albedo[1] * irr[1] * inv_pi,
        albedo[2] * irr[2] * inv_pi,
    ]
}
