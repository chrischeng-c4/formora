//! Real-time global illumination, screen-space reflections, and volumetric fog pipeline (`0.3-05`).
//!
//! All three modules are individually toggleable via `Scene.render_settings`. When all three are
//! absent or disabled, callers take the exact default code path with zero behavioral or byte change.
pub mod fog;
pub mod probes;
pub mod ssr;

use crate::cpu_raster::{RenderCamera, RenderScene, TriangleSurface};
use crate::exr_io::LinearImage;
use crate::lighting::direct::safe_normalize;
use crate::pathtracer::bvh::Bvh;
use formora_core::operation::Result;
use glam::{DVec3, DVec4};
use std::f64::consts::PI;

#[inline]
fn edge_fn(ax: f64, ay: f64, bx: f64, by: f64, px: f64, py: f64) -> f64 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

#[derive(Clone, Copy)]
struct GiClipVert {
    clip: DVec4,
    world_pos: DVec3,
    world_normal: DVec3,
    color: [f32; 4],
    z_cam: f64,
}

impl GiClipVert {
    fn lerp(a: Self, b: Self, t: f64) -> Self {
        let tf = t as f32;
        Self {
            clip: a.clip + (b.clip - a.clip) * t,
            world_pos: a.world_pos + (b.world_pos - a.world_pos) * t,
            world_normal: a.world_normal + (b.world_normal - a.world_normal) * t,
            color: [
                a.color[0] + (b.color[0] - a.color[0]) * tf,
                a.color[1] + (b.color[1] - a.color[1]) * tf,
                a.color[2] + (b.color[2] - a.color[2]) * tf,
                a.color[3] + (b.color[3] - a.color[3]) * tf,
            ],
            z_cam: a.z_cam + (b.z_cam - a.z_cam) * t,
        }
    }
}

fn clip_near(verts: [GiClipVert; 3]) -> ([GiClipVert; 4], usize) {
    let mut out = [verts[0]; 4];
    let mut count = 0;
    for i in 0..3 {
        let a = verts[i];
        let b = verts[(i + 1) % 3];
        let da = a.clip.z;
        let db = b.clip.z;
        let a_in = da >= 0.0 && a.clip.w > 1e-7;
        let b_in = db >= 0.0 && b.clip.w > 1e-7;
        if a_in {
            out[count] = a;
            count += 1;
        }
        if a_in != b_in {
            let denom = da - db;
            if denom.abs() > 1e-12 {
                let t = (da / denom).clamp(0.0, 1.0);
                out[count] = GiClipVert::lerp(a, b, t);
                count += 1;
            }
        }
    }
    (out, count)
}

/// Extract active GI, SSR, and fog settings, returning `(gi, reflections, fog)`.
pub fn active_effects(
    scene: &RenderScene,
) -> (
    Option<&formora_core::gi_settings::GiSettings>,
    Option<&formora_core::gi_settings::ReflectionSettings>,
    Option<&formora_core::gi_settings::FogSettings>,
) {
    let Some(rs) = scene.render_settings.as_ref() else {
        return (None, None, None);
    };
    (
        rs.gi.as_ref().filter(|g| g.enabled),
        rs.reflections.as_ref().filter(|r| r.enabled),
        rs.fog.as_ref().filter(|f| f.enabled),
    )
}

/// Render linear HDR RGBA pixels (`width * height * 4`) using the active real-time GI, SSR, and
/// volumetric fog settings. Also handles the default baseline path cleanly when all three are off.
pub fn render_linear_hdr_image(
    scene: &RenderScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
) -> Result<LinearImage> {
    let (gi_cfg, refl_cfg, fog_cfg) = active_effects(scene);
    let any_effect = gi_cfg.is_some() || refl_cfg.is_some() || fog_cfg.is_some();

    let count = (width as usize) * (height as usize);
    let w_f = width as f64;
    let h_f = height as f64;

    // Build shared BVH and environment only when an active effect requires them.
    let need_bvh = any_effect;
    let tri_positions: Vec<[DVec3; 3]> = if need_bvh {
        scene.triangles.iter().map(|t| t.positions).collect()
    } else {
        Vec::new()
    };
    let tri_normals: Vec<[DVec3; 3]> = if gi_cfg.is_some() {
        scene.triangles.iter().map(|t| t.normals).collect()
    } else {
        Vec::new()
    };
    let surfaces: Vec<TriangleSurface> = if scene.triangle_surfaces.len() == scene.triangles.len() {
        scene.triangle_surfaces.clone()
    } else {
        scene
            .triangles
            .iter()
            .map(|t| TriangleSurface {
                albedo: [
                    t.colors[0][0].clamp(0.0, 1.0) as f64,
                    t.colors[0][1].clamp(0.0, 1.0) as f64,
                    t.colors[0][2].clamp(0.0, 1.0) as f64,
                ],
                ..TriangleSurface::default()
            })
            .collect()
    };
    let bvh = if need_bvh {
        Bvh::build(&tri_positions)
    } else {
        Bvh::build(&[])
    };

    let env_map = scene
        .environment
        .as_ref()
        .map(|env| crate::lighting::build_environment_map(env, scene.environment_image.as_ref()));
    let env_sh = env_map.as_ref().map(|m| m.build_sh_irradiance());

    let use_physical_lighting = !scene.physical_lights.is_empty() || scene.environment.is_some();
    let shadow_maps = if use_physical_lighting && gi_cfg.is_none() {
        crate::lighting::shadows::build_shadow_maps(
            &scene.physical_lights,
            &scene.triangles,
            scene.bounds,
        )
    } else {
        Vec::new()
    };

    let probe_grid = match gi_cfg {
        Some(cfg) => Some(probes::IrradianceGrid::build(
            cfg,
            &tri_positions,
            &tri_normals,
            &surfaces,
            &bvh,
            &scene.physical_lights,
            env_map.as_ref(),
            scene.bounds,
        )?),
        None => None,
    };

    let froxels = fog_cfg.map(|cfg| {
        fog::FroxelVolume::build(
            cfg,
            camera,
            &scene.physical_lights,
            &bvh,
            &tri_positions,
            env_map.as_ref(),
        )
    });

    // Fixed directional light fallback for legacy scenes without lights.
    let fixed_light = safe_normalize(DVec3::new(0.4, -0.6, 0.7)).unwrap_or(DVec3::Z);

    let mut color_hdr = vec![[0.0_f32; 3]; count];
    let mut z_cam_buf = vec![f32::INFINITY; count];
    let mut depth_ndc = vec![1.0_f32; count];
    let mut world_pos_buf = vec![DVec3::ZERO; count];
    let mut world_norm_buf = vec![DVec3::Z; count];
    let mut base_col_buf = vec![[0.0_f64; 3]; count];
    let mut rough_buf = vec![1.0_f64; count];
    let mut metal_buf = vec![0.0_f64; count];
    let mut hit_mask = vec![false; count];

    for (t_idx, tri) in scene.triangles.iter().enumerate() {
        let surf = &surfaces[t_idx];
        let cv = [0, 1, 2].map(|i| {
            let pos = tri.positions[i];
            let p4 = DVec4::new(pos.x, pos.y, pos.z, 1.0);
            let clip = camera.view_projection * p4;
            let view_pos = camera.view * p4;
            GiClipVert {
                clip,
                world_pos: pos,
                world_normal: tri.normals[i],
                color: tri.colors[i],
                z_cam: -view_pos.z,
            }
        });

        let (clipped, clip_count) = clip_near(cv);
        if clip_count < 3 {
            continue;
        }
        let sub_tris: &[(usize, usize, usize)] = if clip_count == 3 {
            &[(0, 1, 2)]
        } else {
            &[(0, 1, 2), (0, 2, 3)]
        };

        for &(ti0, ti1, ti2) in sub_tris {
            let v0 = clipped[ti0];
            let v1 = clipped[ti1];
            let v2 = clipped[ti2];
            if v0.clip.w <= 1e-7 || v1.clip.w <= 1e-7 || v2.clip.w <= 1e-7 {
                continue;
            }
            let inv_w = [1.0 / v0.clip.w, 1.0 / v1.clip.w, 1.0 / v2.clip.w];
            let ndc = [
                v0.clip.truncate() * inv_w[0],
                v1.clip.truncate() * inv_w[1],
                v2.clip.truncate() * inv_w[2],
            ];
            let sx = ndc.map(|n| (n.x * 0.5 + 0.5) * w_f);
            let sy = ndc.map(|n| (0.5 - n.y * 0.5) * h_f);
            let area = edge_fn(sx[0], sy[0], sx[1], sy[1], sx[2], sy[2]);
            if area.abs() < 1e-9 {
                continue;
            }
            let front_facing = area > 0.0;
            let (va, vb, vc, az, bz, cz, aw, bw, cw, ax, ay, bx, by, cx, cy, inv_area) =
                if front_facing {
                    (
                        v0,
                        v1,
                        v2,
                        ndc[0].z,
                        ndc[1].z,
                        ndc[2].z,
                        inv_w[0],
                        inv_w[1],
                        inv_w[2],
                        sx[0],
                        sy[0],
                        sx[1],
                        sy[1],
                        sx[2],
                        sy[2],
                        1.0 / area,
                    )
                } else {
                    (
                        v0,
                        v2,
                        v1,
                        ndc[0].z,
                        ndc[2].z,
                        ndc[1].z,
                        inv_w[0],
                        inv_w[2],
                        inv_w[1],
                        sx[0],
                        sy[0],
                        sx[2],
                        sy[2],
                        sx[1],
                        sy[1],
                        -1.0 / area,
                    )
                };

            let min_x = libm::floor(ax.min(bx).min(cx)).max(0.0) as i64;
            let max_x = libm::ceil(ax.max(bx).max(cx)).min(w_f - 1.0) as i64;
            let min_y = libm::floor(ay.min(by).min(cy)).max(0.0) as i64;
            let max_y = libm::ceil(ay.max(by).max(cy)).min(h_f - 1.0) as i64;

            for y in min_y..=max_y {
                let py = y as f64 + 0.5;
                for x in min_x..=max_x {
                    let px = x as f64 + 0.5;
                    let e0 = edge_fn(bx, by, cx, cy, px, py);
                    let e1 = edge_fn(cx, cy, ax, ay, px, py);
                    let e2 = edge_fn(ax, ay, bx, by, px, py);
                    if e0 < 0.0 || e1 < 0.0 || e2 < 0.0 {
                        continue;
                    }
                    let b0 = e0 * inv_area;
                    let b1 = e1 * inv_area;
                    let b2 = e2 * inv_area;
                    let z = (b0 * az + b1 * bz + b2 * cz) as f32;
                    let idx = (y as usize) * (width as usize) + (x as usize);
                    if !(0.0..=1.0).contains(&z) || z >= depth_ndc[idx] {
                        continue;
                    }
                    depth_ndc[idx] = z;

                    let (p0, p1, p2) = if camera.is_ortho {
                        (b0, b1, b2)
                    } else {
                        let q0 = b0 * aw;
                        let q1 = b1 * bw;
                        let q2 = b2 * cw;
                        let inv = 1.0 / (q0 + q1 + q2);
                        (q0 * inv, q1 * inv, q2 * inv)
                    };

                    let world_pos = va.world_pos * p0 + vb.world_pos * p1 + vc.world_pos * p2;
                    let mut n = va.world_normal * p0 + vb.world_normal * p1 + vc.world_normal * p2;
                    n = safe_normalize(n).unwrap_or(DVec3::Z);
                    if !front_facing && !camera.is_ortho {
                        // Keep inward-facing plane normals oriented toward the camera.
                        let to_cam = camera.position - world_pos;
                        if n.dot(to_cam) < 0.0 {
                            n = -n;
                        }
                    } else if !front_facing {
                        n = -n;
                    }

                    let z_cam = (va.z_cam * p0 + vb.z_cam * p1 + vc.z_cam * p2) as f32;
                    z_cam_buf[idx] = z_cam;
                    world_pos_buf[idx] = world_pos;
                    world_norm_buf[idx] = n;
                    hit_mask[idx] = true;

                    let albedo = [
                        (f64::from(va.color[0]) * p0
                            + f64::from(vb.color[0]) * p1
                            + f64::from(vc.color[0]) * p2)
                            .clamp(0.0, 1.0),
                        (f64::from(va.color[1]) * p0
                            + f64::from(vb.color[1]) * p1
                            + f64::from(vc.color[1]) * p2)
                            .clamp(0.0, 1.0),
                        (f64::from(va.color[2]) * p0
                            + f64::from(vb.color[2]) * p1
                            + f64::from(vc.color[2]) * p2)
                            .clamp(0.0, 1.0),
                    ];
                    base_col_buf[idx] = albedo;
                    rough_buf[idx] = surf.roughness;
                    metal_buf[idx] = surf.metallic;

                    let diffuse_w = (1.0 - surf.metallic).clamp(0.0, 1.0);
                    let mut rgb = [surf.emission[0], surf.emission[1], surf.emission[2]];

                    if use_physical_lighting {
                        if let Some(sh) = &env_sh {
                            let irr = sh.evaluate(n);
                            let inv_pi = diffuse_w / PI;
                            rgb[0] += albedo[0] * irr[0] * inv_pi;
                            rgb[1] += albedo[1] * irr[1] * inv_pi;
                            rgb[2] += albedo[2] * irr[2] * inv_pi;
                        }
                        if diffuse_w > 0.0 {
                            let inv_pi = diffuse_w / PI;
                            if let Some(grid) = &probe_grid {
                                // Use exact BVH occlusion for direct lights when GI is enabled so
                                // direct + probe indirect closely matches the path-traced reference.
                                for (_, light) in &scene.physical_lights {
                                    let e = probes::eval_light_irradiance_bvh(
                                        light,
                                        world_pos,
                                        n,
                                        &bvh,
                                        &tri_positions,
                                    );
                                    rgb[0] += albedo[0] * e[0] * inv_pi;
                                    rgb[1] += albedo[1] * e[1] * inv_pi;
                                    rgb[2] += albedo[2] * e[2] * inv_pi;
                                }
                                let gi_irr =
                                    grid.sample_irradiance(world_pos, n, &bvh, &tri_positions);
                                rgb[0] += albedo[0] * gi_irr[0] * inv_pi;
                                rgb[1] += albedo[1] * gi_irr[1] * inv_pi;
                                rgb[2] += albedo[2] * gi_irr[2] * inv_pi;
                            } else {
                                let d_rgb = crate::lighting::shade_surface_linear(
                                    world_pos,
                                    n,
                                    albedo,
                                    &scene.physical_lights,
                                    &shadow_maps,
                                    None,
                                );
                                rgb[0] += f64::from(d_rgb[0]) * diffuse_w;
                                rgb[1] += f64::from(d_rgb[1]) * diffuse_w;
                                rgb[2] += f64::from(d_rgb[2]) * diffuse_w;
                            }
                        }
                    } else if scene.lights.is_empty() {
                        let ndl = n.dot(fixed_light).max(0.0);
                        let shade = 0.25 + 0.75 * ndl;
                        if surf.emission == [0.0; 3] {
                            rgb[0] += albedo[0] * shade * diffuse_w;
                            rgb[1] += albedo[1] * shade * diffuse_w;
                            rgb[2] += albedo[2] * shade * diffuse_w;
                        }
                    } else {
                        let mut acc = [
                            albedo[0] * 0.18 * diffuse_w,
                            albedo[1] * 0.18 * diffuse_w,
                            albedo[2] * 0.18 * diffuse_w,
                        ];
                        for light in &scene.lights {
                            let to_l = light.position - world_pos;
                            let dist_sq = to_l.length_squared();
                            let dist = libm::sqrt(dist_sq).max(1e-6);
                            let l_dir = to_l / dist;
                            let ndl = n.dot(l_dir).max(0.0);
                            let atten = f64::from(light.intensity) / (1.0 + 0.02 * dist_sq);
                            for c in 0..3 {
                                acc[c] +=
                                    albedo[c] * ndl * f64::from(light.color[c]) * atten * diffuse_w;
                            }
                        }
                        rgb[0] += acc[0];
                        rgb[1] += acc[1];
                        rgb[2] += acc[2];
                    }

                    color_hdr[idx] = [rgb[0] as f32, rgb[1] as f32, rgb[2] as f32];
                }
            }
        }
    }

    // Screen-space reflections pass (with environment + probe fallback).
    let mut final_hdr = color_hdr.clone();
    if let Some(cfg) = refl_cfg {
        let ssr_bufs = ssr::SsrBuffers {
            width,
            height,
            color_hdr: &color_hdr,
            z_cam: &z_cam_buf,
        };
        for y in 0..height {
            for x in 0..width {
                let idx = (y as usize) * (width as usize) + (x as usize);
                if !hit_mask[idx] {
                    continue;
                }
                let refl = ssr::evaluate_reflection(
                    &ssr_bufs,
                    camera,
                    cfg,
                    (x, y),
                    world_pos_buf[idx],
                    world_norm_buf[idx],
                    base_col_buf[idx],
                    rough_buf[idx],
                    metal_buf[idx],
                    env_map.as_ref(),
                    probe_grid.as_ref(),
                    &bvh,
                    &tri_positions,
                );
                final_hdr[idx][0] += refl[0];
                final_hdr[idx][1] += refl[1];
                final_hdr[idx][2] += refl[2];
            }
        }
    }

    // Volumetric / height fog pass.
    if let Some(vol) = &froxels {
        for y in 0..height {
            for x in 0..width {
                let idx = (y as usize) * (width as usize) + (x as usize);
                let dist_m = if hit_mask[idx] {
                    libm::sqrt((world_pos_buf[idx] - camera.position).length_squared())
                } else {
                    camera.far
                };
                final_hdr[idx] = vol.apply(final_hdr[idx], x, y, width, height, dist_m);
            }
        }
    }

    let mut data = Vec::with_capacity(count * 4);
    for px in final_hdr {
        data.push(px[0]);
        data.push(px[1]);
        data.push(px[2]);
        data.push(1.0);
    }

    Ok(LinearImage {
        width,
        height,
        data,
    })
}
