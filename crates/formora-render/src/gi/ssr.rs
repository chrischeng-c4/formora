//! Screen-space reflections (SSR) with binary-search refinement and environment/probe fallback (`0.3-05`).
use crate::cpu_raster::RenderCamera;
use crate::gi::probes::IrradianceGrid;
use crate::lighting::direct::safe_normalize;
use crate::lighting::ibl::EnvironmentMap;
use crate::pathtracer::bvh::Bvh;
use formora_core::gi_settings::ReflectionSettings;
use glam::{DVec3, DVec4};
use std::f64::consts::PI;

/// G-buffer view passed into SSR raymarching.
pub struct SsrBuffers<'a> {
    pub width: u32,
    pub height: u32,
    pub color_hdr: &'a [[f32; 3]],
    pub z_cam: &'a [f32],
}

/// Project a world-space point into `(px, py, z_cam)`. Returns `None` if behind the camera or
/// outside the image rectangle.
#[inline]
fn project_world(
    camera: &RenderCamera,
    p: DVec3,
    w_f: f64,
    h_f: f64,
    width: i64,
    height: i64,
) -> Option<(i64, i64, f64)> {
    let p4 = DVec4::new(p.x, p.y, p.z, 1.0);
    let view_pos = camera.view * p4;
    let z_cam = -view_pos.z;
    if z_cam <= camera.near || z_cam >= camera.far {
        return None;
    }
    let clip = camera.view_projection * p4;
    if clip.w <= 1e-7 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    if ndc.x < -1.0 || ndc.x > 1.0 || ndc.y < -1.0 || ndc.y > 1.0 {
        return None;
    }
    let sx = (ndc.x * 0.5 + 0.5) * w_f;
    let sy = (0.5 - ndc.y * 0.5) * h_f;
    let px = libm::floor(sx) as i64;
    let py = libm::floor(sy) as i64;
    if px < 0 || py < 0 || px >= width || py >= height {
        return None;
    }
    Some((px, py, z_cam))
}

/// Trace a reflection ray in screen space against the rendered depth buffer, refining crossings
/// via binary search. Returns `Some(linear_rgb)` on hit.
pub fn trace_ssr(
    buffers: &SsrBuffers<'_>,
    camera: &RenderCamera,
    settings: &ReflectionSettings,
    origin_px: (u32, u32),
    world_pos: DVec3,
    refl_dir: DVec3,
    normal: DVec3,
) -> Option<[f32; 3]> {
    let width = buffers.width as i64;
    let height = buffers.height as i64;
    let w_f = buffers.width as f64;
    let h_f = buffers.height as f64;

    let max_steps = settings.max_steps.max(4);
    let max_dist = settings.max_distance;
    let thickness = settings.thickness;
    let dt = max_dist / (max_steps as f64);
    let start = world_pos + normal * (thickness * 0.1).max(0.01);

    let mut t_prev = 0.0_f64;
    let mut t = dt;

    for _ in 0..max_steps {
        if t > max_dist {
            break;
        }
        let sample = start + refl_dir * t;
        if let Some((px, py, ray_z)) = project_world(camera, sample, w_f, h_f, width, height) {
            if !(px == origin_px.0 as i64 && py == origin_px.1 as i64) {
                let buf_z = f64::from(buffers.z_cam[(py * width + px) as usize]);
                if buf_z.is_finite() {
                    let diff = ray_z - buf_z;
                    if diff >= 0.0 && diff <= thickness.max(dt * 1.5) {
                        // Binary-search refinement between last miss and current crossing.
                        let mut lo = t_prev;
                        let mut hi = t;
                        let mut best_px = (px, py, diff);
                        for _ in 0..6 {
                            let mid = 0.5 * (lo + hi);
                            let mid_p = start + refl_dir * mid;
                            if let Some((mx, my, mz)) =
                                project_world(camera, mid_p, w_f, h_f, width, height)
                            {
                                let mbz = f64::from(buffers.z_cam[(my * width + mx) as usize]);
                                if mbz.is_finite() && mz >= mbz {
                                    hi = mid;
                                    best_px = (mx, my, mz - mbz);
                                } else {
                                    lo = mid;
                                }
                            } else {
                                lo = mid;
                            }
                        }
                        if best_px.2 >= 0.0 && best_px.2 <= thickness {
                            let idx = (best_px.1 * width + best_px.0) as usize;
                            return Some(buffers.color_hdr[idx]);
                        }
                    }
                }
            }
        }
        t_prev = t;
        t += dt;
    }
    None
}

/// Evaluate specular reflection contribution combining SSR, environment fallback, probe fallback,
/// and Schlick Fresnel weighting.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_reflection(
    buffers: &SsrBuffers<'_>,
    camera: &RenderCamera,
    settings: &ReflectionSettings,
    origin_px: (u32, u32),
    world_pos: DVec3,
    normal: DVec3,
    base_color: [f64; 3],
    roughness: f64,
    metallic: f64,
    env_map: Option<&EnvironmentMap>,
    probes: Option<&IrradianceGrid>,
    bvh: &Bvh,
    triangles: &[[DVec3; 3]],
) -> [f32; 3] {
    let max_r = settings.max_roughness.clamp(0.0, 1.0);
    if max_r <= 0.0 || roughness > max_r {
        return [0.0; 3];
    }
    let Some(view_dir) = safe_normalize(camera.position - world_pos) else {
        return [0.0; 3];
    };
    let n_dot_v = normal.dot(view_dir);
    if n_dot_v <= 0.0 {
        return [0.0; 3];
    }
    let refl_dir = safe_normalize(normal * (2.0 * n_dot_v) - view_dir).unwrap_or(normal);

    let hit_rgb = trace_ssr(
        buffers, camera, settings, origin_px, world_pos, refl_dir, normal,
    )
    .unwrap_or_else(|| {
        if let Some(env) = env_map {
            let e = env.sample_direction(refl_dir);
            [e[0] as f32, e[1] as f32, e[2] as f32]
        } else if let Some(grid) = probes {
            let irr = grid.sample_irradiance(world_pos, refl_dir, bvh, triangles);
            let inv_pi = 1.0 / PI;
            [
                (irr[0] * inv_pi) as f32,
                (irr[1] * inv_pi) as f32,
                (irr[2] * inv_pi) as f32,
            ]
        } else {
            [0.0; 3]
        }
    });

    // Schlick Fresnel with dielectric F0 = 0.04 and metallic tinting.
    let one_minus = (1.0 - n_dot_v.clamp(0.0, 1.0)).max(0.0);
    let f_term = libm::pow(one_minus, 5.0);
    let rough_fade = (1.0 - roughness / max_r).clamp(0.0, 1.0);

    let mut out = [0.0_f32; 3];
    for c in 0..3 {
        let f0 = 0.04 * (1.0 - metallic) + base_color[c] * metallic;
        let fresnel = f0 + (1.0 - f0) * f_term;
        out[c] = hit_rgb[c] * ((fresnel * rough_fade) as f32);
    }
    out
}
