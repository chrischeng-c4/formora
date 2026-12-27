//! Static lightmap irradiance baker (`bake.lightmap`).
//!
//! Reuses the `0.3-06` SAH BVH and physical light evaluation to bake incident
//! direct + indirect irradiance (W/m²) into linear HDR OpenEXR texture assets.
use crate::bake::raster_uv::{UvTri, check_uv_overlaps, dilate_margin_rgba, rasterize_uv_grid};
use crate::bake::{
    MAX_BAKE_BOUNCES, MAX_BAKE_SAMPLES, extract_bake_mesh, normalize_or, validate_bake_size,
    validate_margin,
};
use crate::exr_io::{LinearImage, encode_exr_f32};
use crate::lighting::direct::{orthonormal_basis, range_window, safe_normalize, smoothstep};
use crate::pathtracer::bvh::Bvh;
use crate::pathtracer::rng::PathRng;
use formora_core::error::{Code, Error};
use formora_core::lighting::{AreaShape, LightDef, LightKind};
use formora_core::operation::Result;
use formora_core::scene::{EntityKind, Scene};
use glam::DVec3;
use std::f64::consts::PI;

/// Options for [`bake_lightmaps`].
#[derive(Debug, Clone)]
pub struct BakeLightmapOptions {
    pub ids: Vec<String>,
    pub size: u32,
    pub spp: u32,
    pub seed: u64,
    pub uv_layer: String,
    pub margin: u32,
    pub max_bounces: u32,
}

/// Encoded linear HDR OpenEXR lightmap produced for a single entity.
#[derive(Debug, Clone)]
pub struct BakedLightmapEntry {
    pub entity_id: String,
    pub texture_id: String,
    pub bytes: Vec<u8>,
    pub size: u32,
    pub covered_texels: u64,
}

fn validate_options(opts: &BakeLightmapOptions) -> Result<()> {
    if opts.ids.is_empty() {
        return Err(Error::new(
            Code::BakeInvalidValue,
            "/ids",
            "ids must contain at least one entity ID",
        ));
    }
    validate_bake_size(opts.size, "/size")?;
    validate_margin(opts.margin, "/margin")?;
    if !(1..=MAX_BAKE_SAMPLES).contains(&opts.spp) {
        return Err(Error::new(
            Code::BakeInvalidValue,
            "/spp",
            format!("spp must be in 1..={MAX_BAKE_SAMPLES}, got {}", opts.spp),
        ));
    }
    if opts.max_bounces > MAX_BAKE_BOUNCES {
        return Err(Error::new(
            Code::BakeInvalidValue,
            "/max_bounces",
            format!(
                "max_bounces must be in 0..={MAX_BAKE_BOUNCES}, got {}",
                opts.max_bounces
            ),
        ));
    }
    Ok(())
}

#[inline]
fn ray_offset_eps(pos: DVec3) -> f64 {
    let m = pos.abs().max_element().max(1.0);
    1e-5 * m
}

#[inline]
fn sample_cosine_hemisphere(u1: f64, u2: f64) -> [f64; 3] {
    let r = libm::sqrt(u1.max(0.0));
    let phi = 2.0 * PI * u2;
    [
        r * libm::cos(phi),
        r * libm::sin(phi),
        libm::sqrt((1.0 - u1).max(0.0)),
    ]
}

/// Evaluate direct incident irradiance (W/m²) at `(pos, shading_n)` from physical lights.
fn eval_direct_irradiance(
    pos: DVec3,
    geo_n: DVec3,
    shading_n: DVec3,
    lights: &[LightDef],
    tris: &[[DVec3; 3]],
    bvh: &Bvh,
    rng: &mut PathRng,
) -> [f64; 3] {
    let mut sum = [0.0_f64; 3];
    let eps = ray_offset_eps(pos);
    let origin = pos + geo_n * eps;

    for light in lights {
        let color = light.color;
        let (l_dir, max_dist, irr) = match &light.kind {
            LightKind::Directional {
                irradiance,
                direction,
            } => {
                let Some(travel) = safe_normalize(DVec3::from_array(*direction)) else {
                    continue;
                };
                let l_dir = -travel;
                let ndotl = shading_n.dot(l_dir);
                if ndotl <= 0.0 || geo_n.dot(l_dir) <= 0.0 {
                    continue;
                }
                (
                    l_dir,
                    f64::INFINITY,
                    [
                        color[0] * *irradiance * ndotl,
                        color[1] * *irradiance * ndotl,
                        color[2] * *irradiance * ndotl,
                    ],
                )
            }
            LightKind::Point { power, range } => {
                let to_light = DVec3::from_array(light.position) - pos;
                let d_sq = to_light.length_squared().max(1e-12);
                let d = libm::sqrt(d_sq);
                let l_dir = to_light / d;
                let ndotl = shading_n.dot(l_dir);
                if ndotl <= 0.0 || geo_n.dot(l_dir) <= 0.0 {
                    continue;
                }
                let win = range_window(d, *range);
                if win <= 0.0 {
                    continue;
                }
                let e = (*power / (4.0 * PI)) * win * ndotl / d_sq;
                (
                    l_dir,
                    (d - eps * 2.0).max(0.0),
                    [color[0] * e, color[1] * e, color[2] * e],
                )
            }
            LightKind::Spot {
                power,
                direction,
                spot_angle_degrees,
                inner_angle_degrees,
                range,
            } => {
                let Some(axis) = safe_normalize(DVec3::from_array(*direction)) else {
                    continue;
                };
                let to_light = DVec3::from_array(light.position) - pos;
                let d_sq = to_light.length_squared().max(1e-12);
                let d = libm::sqrt(d_sq);
                let l_dir = to_light / d;
                let ndotl = shading_n.dot(l_dir);
                if ndotl <= 0.0 || geo_n.dot(l_dir) <= 0.0 {
                    continue;
                }
                let cos_theta = (-l_dir).dot(axis);
                let cos_outer = libm::cos((*spot_angle_degrees * 0.5).to_radians());
                let inner_deg = inner_angle_degrees.unwrap_or(*spot_angle_degrees * 0.8);
                let cos_inner = libm::cos((inner_deg * 0.5).to_radians());
                let spot_att = smoothstep(cos_outer, cos_inner.max(cos_outer + 1e-6), cos_theta);
                let win = range_window(d, *range);
                let att = spot_att * win;
                if att <= 0.0 {
                    continue;
                }
                let e = (*power / (4.0 * PI)) * att * ndotl / d_sq;
                (
                    l_dir,
                    (d - eps * 2.0).max(0.0),
                    [color[0] * e, color[1] * e, color[2] * e],
                )
            }
            LightKind::Area {
                power,
                direction,
                shape,
                width,
                height,
                range,
            } => {
                let Some(axis) = safe_normalize(DVec3::from_array(*direction)) else {
                    continue;
                };
                let (u_axis, v_axis) = orthonormal_basis(axis);
                let (u1, u2) = rng.next_2d();
                let center = DVec3::from_array(light.position);
                let (sample_p, area) = match shape {
                    AreaShape::Rect => {
                        let h = *height;
                        let p = center + u_axis * ((u1 - 0.5) * *width) + v_axis * ((u2 - 0.5) * h);
                        (p, (*width * h).max(1e-12))
                    }
                    AreaShape::Disk => {
                        let rad = 0.5 * *width;
                        let r = rad * libm::sqrt(u1.max(0.0));
                        let phi = 2.0 * PI * u2;
                        let p =
                            center + u_axis * (r * libm::cos(phi)) + v_axis * (r * libm::sin(phi));
                        (p, (PI * rad * rad).max(1e-12))
                    }
                };
                let to_light = sample_p - pos;
                let d_sq = to_light.length_squared().max(1e-12);
                let d = libm::sqrt(d_sq);
                let l_dir = to_light / d;
                let ndotl = shading_n.dot(l_dir);
                let cos_emit = (-l_dir).dot(axis);
                if ndotl <= 0.0 || geo_n.dot(l_dir) <= 0.0 || cos_emit <= 0.0 {
                    continue;
                }
                let win = range_window(d, *range);
                if win <= 0.0 {
                    continue;
                }
                // Area radiance L = power / (PI * area); E = L * (cos_emit * area / d^2) * ndotl.
                let e = (*power / PI) * (cos_emit / d_sq) * win * ndotl;
                let _ = area;
                (
                    l_dir,
                    (d - eps * 2.0).max(0.0),
                    [color[0] * e, color[1] * e, color[2] * e],
                )
            }
        };

        if !bvh.occluded(tris, origin, l_dir, 0.0, max_dist) {
            sum[0] += irr[0];
            sum[1] += irr[1];
            sum[2] += irr[2];
        }
    }
    sum
}

/// Bake scene geometry into a unified BVH for lightmap ray tracing, returning triangle
/// positions, geometric normals, and average Lambertian albedo per triangle.
struct LightmapSceneData {
    tris: Vec<[DVec3; 3]>,
    geo_normals: Vec<DVec3>,
    albedos: Vec<[f64; 3]>,
    bvh: Bvh,
    lights: Vec<LightDef>,
    env_radiance: [f64; 3],
}

fn build_lightmap_scene(scene: &Scene) -> LightmapSceneData {
    let mut tris = Vec::new();
    let mut geo_normals = Vec::new();
    let mut albedos = Vec::new();
    let worlds = formora_core::transforms::world_matrices_validated(scene).unwrap_or_default();

    for (id, entity) in &scene.entities {
        let material_id = match &entity.content {
            EntityKind::Mesh { material, .. } => material.as_deref(),
            _ => continue,
        };
        let Some(&world) = worlds.get(id) else {
            continue;
        };
        let albedo = material_id
            .and_then(|m| scene.materials.get(m))
            .map(|m| [m.base_color[0], m.base_color[1], m.base_color[2]])
            .unwrap_or([0.5, 0.5, 0.5]);
        if let Ok(mesh) = crate::bake::extract_bake_mesh_with_world(scene, id, world, None, "") {
            for (p, gn) in mesh.positions.into_iter().zip(mesh.geo_normals.into_iter()) {
                tris.push(p);
                geo_normals.push(gn);
                albedos.push(albedo);
            }
        }
    }

    let bvh = Bvh::build(&tris);
    let lights: Vec<LightDef> = scene.lights.values().cloned().collect();
    let env_radiance = scene
        .environment
        .as_ref()
        .map(|env| {
            let c = env.color.unwrap_or([0.0, 0.0, 0.0]);
            let s = env.strength.max(0.0);
            [c[0] * s, c[1] * s, c[2] * s]
        })
        .unwrap_or([0.0, 0.0, 0.0]);

    LightmapSceneData {
        tris,
        geo_normals,
        albedos,
        bvh,
        lights,
        env_radiance,
    }
}

/// Trace incoming radiance along a ray for indirect GI bounces.
fn trace_indirect_radiance(
    data: &LightmapSceneData,
    mut origin: DVec3,
    mut dir: DVec3,
    max_bounces: u32,
    rng: &mut PathRng,
) -> [f64; 3] {
    let mut radiance = [0.0_f64; 3];
    let mut throughput = [1.0_f64; 3];

    for bounce in 0..max_bounces {
        let Some(hit) = data
            .bvh
            .intersect(&data.tris, origin, dir, 0.0, f64::INFINITY)
        else {
            for c in 0..3 {
                radiance[c] += throughput[c] * data.env_radiance[c];
            }
            break;
        };

        let pos = origin + dir * hit.t;
        let mut n = data.geo_normals[hit.tri_index];
        if n.dot(dir) > 0.0 {
            n = -n;
        }
        let albedo = data.albedos[hit.tri_index];

        let dir_irr = eval_direct_irradiance(pos, n, n, &data.lights, &data.tris, &data.bvh, rng);
        for c in 0..3 {
            radiance[c] += throughput[c] * (albedo[c] / PI) * dir_irr[c];
        }

        if bounce + 1 >= max_bounces {
            break;
        }

        for c in 0..3 {
            throughput[c] *= albedo[c];
        }
        if throughput[0] <= 1e-6 && throughput[1] <= 1e-6 && throughput[2] <= 1e-6 {
            break;
        }

        let (t_b, b_b) = orthonormal_basis(n);
        let (u1, u2) = rng.next_2d();
        let l = sample_cosine_hemisphere(u1, u2);
        let Some(next_dir) = safe_normalize(t_b * l[0] + b_b * l[1] + n * l[2]) else {
            break;
        };
        origin = pos + n * ray_offset_eps(pos);
        dir = next_dir;
    }
    radiance
}

/// Bake linear HDR EXR lightmaps for all requested entity IDs.
pub fn bake_lightmaps(
    scene: &Scene,
    opts: &BakeLightmapOptions,
) -> Result<Vec<BakedLightmapEntry>> {
    validate_options(opts)?;

    // Validate all targets first so failures leave the project untouched.
    let mut targets = Vec::with_capacity(opts.ids.len());
    for (idx, id) in opts.ids.iter().enumerate() {
        let field = format!("/ids/{idx}");
        let mesh = extract_bake_mesh(scene, id, Some(&opts.uv_layer), &field)?;
        let uv_tris: Vec<UvTri<'_>> = mesh
            .uvs
            .iter()
            .zip(mesh.face_ids.iter())
            .map(|(uvs, face_id)| UvTri {
                uvs: *uvs,
                face_id: face_id.as_str(),
            })
            .collect();
        check_uv_overlaps(&uv_tris, &field)?;
        targets.push((id.clone(), mesh));
    }

    let scene_data = build_lightmap_scene(scene);
    let s = opts.size as usize;
    let has_env = scene_data.env_radiance[0] > 0.0
        || scene_data.env_radiance[1] > 0.0
        || scene_data.env_radiance[2] > 0.0;
    let trace_indirect = opts.max_bounces > 0 && (has_env || !scene_data.lights.is_empty());

    let mut out = Vec::with_capacity(targets.len());
    for (entity_id, mesh) in targets {
        let uv_tris: Vec<UvTri<'_>> = mesh
            .uvs
            .iter()
            .zip(mesh.face_ids.iter())
            .map(|(uvs, face_id)| UvTri {
                uvs: *uvs,
                face_id: face_id.as_str(),
            })
            .collect();
        let grid = rasterize_uv_grid(&uv_tris, opts.size);

        let mut pixels = vec![[0.0_f32; 4]; s * s];
        let mut mask = vec![false; s * s];
        let mut covered_texels = 0u64;

        for y in 0..s {
            for x in 0..s {
                let idx = y * s + x;
                let Some(sample) = grid[idx] else {
                    continue;
                };
                covered_texels += 1;
                let ti = sample.tri_index;
                let [bw, bu, bv] = sample.bary;
                let pos = mesh.positions[ti][0] * bw
                    + mesh.positions[ti][1] * bu
                    + mesh.positions[ti][2] * bv;
                let geo_n = mesh.geo_normals[ti];
                let smooth_n = normalize_or(
                    mesh.normals[ti][0] * bw + mesh.normals[ti][1] * bu + mesh.normals[ti][2] * bv,
                    geo_n,
                );

                // Deterministic direct irradiance: average over `spp` when area lights are present
                // so finite-area emitters converge with sample count.
                let has_area_light = scene_data
                    .lights
                    .iter()
                    .any(|l| matches!(l.kind, LightKind::Area { .. }));
                let direct_samples = if has_area_light { opts.spp } else { 1 };
                let mut direct_acc = [0.0_f64; 3];
                for s_idx in 0..direct_samples {
                    let mut direct_rng = PathRng::new(opts.seed, x as u32, y as u32, s_idx);
                    let d = eval_direct_irradiance(
                        pos,
                        geo_n,
                        smooth_n,
                        &scene_data.lights,
                        &scene_data.tris,
                        &scene_data.bvh,
                        &mut direct_rng,
                    );
                    direct_acc[0] += d[0];
                    direct_acc[1] += d[1];
                    direct_acc[2] += d[2];
                }
                let inv_direct = 1.0 / f64::from(direct_samples);
                let mut irradiance = [
                    direct_acc[0] * inv_direct,
                    direct_acc[1] * inv_direct,
                    direct_acc[2] * inv_direct,
                ];

                // Indirect GI irradiance via cosine-weighted hemisphere sampling.
                if trace_indirect && !scene_data.tris.is_empty() {
                    let (t_b, b_b) = orthonormal_basis(smooth_n);
                    let origin = pos + geo_n * ray_offset_eps(pos);
                    let mut ind_acc = [0.0_f64; 3];
                    for s_idx in 0..opts.spp {
                        let mut rng = PathRng::new(
                            opts.seed.wrapping_add(0x517c_c1b7_2722_0a95),
                            x as u32,
                            y as u32,
                            s_idx,
                        );
                        let (u1, u2) = rng.next_2d();
                        let l = sample_cosine_hemisphere(u1, u2);
                        if let Some(dir) = safe_normalize(t_b * l[0] + b_b * l[1] + smooth_n * l[2])
                        {
                            let li = trace_indirect_radiance(
                                &scene_data,
                                origin,
                                dir,
                                opts.max_bounces,
                                &mut rng,
                            );
                            // Cosine-weighted PDF = cos(theta) / PI => estimator is PI * Li.
                            ind_acc[0] += li[0] * PI;
                            ind_acc[1] += li[1] * PI;
                            ind_acc[2] += li[2] * PI;
                        }
                    }
                    let inv_spp = 1.0 / f64::from(opts.spp);
                    irradiance[0] += ind_acc[0] * inv_spp;
                    irradiance[1] += ind_acc[1] * inv_spp;
                    irradiance[2] += ind_acc[2] * inv_spp;
                }

                pixels[idx] = [
                    irradiance[0].max(0.0) as f32,
                    irradiance[1].max(0.0) as f32,
                    irradiance[2].max(0.0) as f32,
                    1.0,
                ];
                mask[idx] = true;
            }
        }

        dilate_margin_rgba(opts.size, &mut pixels, &mut mask, opts.margin);

        let mut flat = Vec::with_capacity(s * s * 4);
        for p in &pixels {
            flat.extend_from_slice(p);
        }
        let img = LinearImage {
            width: opts.size,
            height: opts.size,
            data: flat,
        };
        let bytes = encode_exr_f32(&img)?;
        out.push(BakedLightmapEntry {
            texture_id: format!("{entity_id}_lightmap"),
            entity_id,
            bytes,
            size: opts.size,
            covered_texels,
        });
    }

    Ok(out)
}
