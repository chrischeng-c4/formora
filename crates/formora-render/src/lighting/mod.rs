//! Physical lighting pipeline shared by the CPU rasterizer and GPU extraction:
//! - [`direct`]: directional, point, spot, and area (`rect`/`disk`) radiometric evaluation
//! - [`ibl`]: equirectangular environment, SH diffuse irradiance, prefiltered GGX mips, and 2D CDF
//! - [`shadows`]: directional CSM (4 cascades), spot map, point cubemap, PCF/PCSS
pub mod direct;
pub mod ibl;
pub mod shadows;

use crate::cpu_raster::{RenderCamera, RenderScene};
use formora_core::lighting::{EnvironmentDef, LightDef};
use glam::{DVec3, DVec4};
use std::f64::consts::PI;

/// Build an [`ibl::EnvironmentMap`] from the scene's [`EnvironmentDef`] and optional decoded
/// [`formora_core::image::ImageAsset`] (falls back to solid `color` when no image is attached).
pub fn build_environment_map(
    env: &EnvironmentDef,
    env_image: Option<&formora_core::image::ImageAsset>,
) -> ibl::EnvironmentMap {
    if let Some(asset) = env_image {
        if let Ok((w, h, rgba)) = asset.asset.decode_rgba8() {
            let linear_pixels: Vec<[f64; 3]> = rgba
                .chunks_exact(4)
                .map(|px| {
                    let l =
                        formora_core::image::srgb_u8_to_linear_rgba([px[0], px[1], px[2], px[3]]);
                    [l[0], l[1], l[2]]
                })
                .collect();
            if let Ok(map) = ibl::EnvironmentMap::from_linear_equirect(
                w as usize,
                h as usize,
                linear_pixels,
                env.strength,
                env.rotation_degrees,
            ) {
                return map;
            }
        }
    }
    let color = env.color.unwrap_or([1.0, 1.0, 1.0]);
    ibl::EnvironmentMap::solid(color, env.strength, env.rotation_degrees)
}

/// Shade a surface point using all physical lights and the optional SH environment irradiance.
pub fn shade_surface_linear(
    world_pos: DVec3,
    normal: DVec3,
    albedo: [f64; 3],
    lights: &[(String, LightDef)],
    shadow_maps: &[Option<shadows::PreparedShadow>],
    env_sh: Option<&ibl::Sh9>,
) -> [f32; 3] {
    let mut rgb = [0.0_f64; 3];
    if let Some(sh) = env_sh {
        let irr = sh.evaluate(normal);
        let inv_pi = 1.0 / PI;
        rgb[0] += albedo[0] * irr[0] * inv_pi;
        rgb[1] += albedo[1] * irr[1] * inv_pi;
        rgb[2] += albedo[2] * irr[2] * inv_pi;
    }
    for (i, (_, light)) in lights.iter().enumerate() {
        let shadow = shadow_maps
            .get(i)
            .and_then(|s| s.as_ref())
            .map_or(1.0, |s| s.visibility(light, world_pos, normal));
        let contrib = direct::eval_lambert_radiance(light, world_pos, normal, albedo, shadow);
        rgb[0] += contrib[0];
        rgb[1] += contrib[1];
        rgb[2] += contrib[2];
    }
    [rgb[0] as f32, rgb[1] as f32, rgb[2] as f32]
}

/// Render a scene to a linear HDR RGB framebuffer (`width * height`) using the exact physical
/// lighting, IBL SH irradiance, and shadow mapping pipeline.
pub fn render_linear_hdr(
    scene: &RenderScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
) -> Vec<[f32; 3]> {
    let count = (width as usize) * (height as usize);
    let mut out = vec![[0.0_f32; 3]; count];
    let mut depth_buf = vec![1.0_f32; count];

    let shadow_maps =
        shadows::build_shadow_maps(&scene.physical_lights, &scene.triangles, scene.bounds);
    let env_sh = scene.environment.as_ref().map(|env| {
        build_environment_map(env, scene.environment_image.as_ref()).build_sh_irradiance()
    });

    let w_f = width as f64;
    let h_f = height as f64;

    for tri in &scene.triangles {
        let clips = tri
            .positions
            .map(|p| camera.view_projection * DVec4::new(p.x, p.y, p.z, 1.0));
        if clips.iter().any(|c| c.w <= 1e-7) {
            continue;
        }
        let inv_w = clips.map(|c| 1.0 / c.w);
        let ndc = [0, 1, 2].map(|i| clips[i].truncate() * inv_w[i]);
        let sx = ndc.map(|n| (n.x * 0.5 + 0.5) * w_f);
        let sy = ndc.map(|n| (0.5 - n.y * 0.5) * h_f);
        let area = (sx[2] - sx[0]) * (sy[1] - sy[0]) - (sy[2] - sy[0]) * (sx[1] - sx[0]);
        if area.abs() < 1e-9 {
            continue;
        }
        let (i0, i1, i2, inv_area) = if area > 0.0 {
            (0usize, 1usize, 2usize, 1.0 / area)
        } else {
            (0usize, 2usize, 1usize, -1.0 / area)
        };
        let (ax, ay, az, aw) = (sx[i0], sy[i0], ndc[i0].z, inv_w[i0]);
        let (bx, by, bz, bw) = (sx[i1], sy[i1], ndc[i1].z, inv_w[i1]);
        let (cx, cy, cz, cw) = (sx[i2], sy[i2], ndc[i2].z, inv_w[i2]);

        let min_x = libm::floor(ax.min(bx).min(cx)).max(0.0) as i64;
        let max_x = libm::ceil(ax.max(bx).max(cx)).min(w_f - 1.0) as i64;
        let min_y = libm::floor(ay.min(by).min(cy)).max(0.0) as i64;
        let max_y = libm::ceil(ay.max(by).max(cy)).min(h_f - 1.0) as i64;
        if min_x > max_x || min_y > max_y {
            continue;
        }
        let w_u = width as usize;
        for py_i in min_y..=max_y {
            let py = py_i as f64 + 0.5;
            let row = (py_i as usize) * w_u;
            for px_i in min_x..=max_x {
                let px = px_i as f64 + 0.5;
                let e0 = (px - bx) * (cy - by) - (py - by) * (cx - bx);
                let e1 = (px - cx) * (ay - cy) - (py - cy) * (ax - cx);
                let e2 = (px - ax) * (by - ay) - (py - ay) * (bx - ax);
                if e0 < 0.0 || e1 < 0.0 || e2 < 0.0 {
                    continue;
                }
                let b0 = e0 * inv_area;
                let b1 = e1 * inv_area;
                let b2 = e2 * inv_area;
                let z = (b0 * az + b1 * bz + b2 * cz) as f32;
                if !(0.0..=1.0).contains(&z) {
                    continue;
                }
                let idx = row + px_i as usize;
                if z >= depth_buf[idx] {
                    continue;
                }
                depth_buf[idx] = z;

                let (p0, p1, p2) = if camera.is_ortho {
                    (b0, b1, b2)
                } else {
                    let q0 = b0 * aw;
                    let q1 = b1 * bw;
                    let q2 = b2 * cw;
                    let inv = 1.0 / (q0 + q1 + q2);
                    (q0 * inv, q1 * inv, q2 * inv)
                };
                let world_pos =
                    tri.positions[i0] * p0 + tri.positions[i1] * p1 + tri.positions[i2] * p2;
                let raw_n = tri.normals[i0] * p0 + tri.normals[i1] * p1 + tri.normals[i2] * p2;
                let normal = direct::safe_normalize(raw_n).unwrap_or(DVec3::Z);
                let albedo = [
                    (tri.colors[i0][0] as f64 * p0
                        + tri.colors[i1][0] as f64 * p1
                        + tri.colors[i2][0] as f64 * p2)
                        .clamp(0.0, 1.0),
                    (tri.colors[i0][1] as f64 * p0
                        + tri.colors[i1][1] as f64 * p1
                        + tri.colors[i2][1] as f64 * p2)
                        .clamp(0.0, 1.0),
                    (tri.colors[i0][2] as f64 * p0
                        + tri.colors[i1][2] as f64 * p1
                        + tri.colors[i2][2] as f64 * p2)
                        .clamp(0.0, 1.0),
                ];
                out[idx] = shade_surface_linear(
                    world_pos,
                    normal,
                    albedo,
                    &scene.physical_lights,
                    &shadow_maps,
                    env_sh.as_ref(),
                );
            }
        }
    }
    out
}
