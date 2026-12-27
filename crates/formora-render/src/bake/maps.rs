//! Bakers for `normal`, `ao`, `curvature`, and `position` maps (`bake.run`).
use crate::bake::raster_uv::{UvTri, check_uv_overlaps, dilate_margin_rgba, rasterize_uv_grid};
use crate::bake::tangent::{TangentTriangle, compute_tangents, interpolate_tangent_frame};
use crate::bake::{
    BakeMapType, BakeMeshData, MAX_BAKE_SAMPLES, extract_bake_mesh, normalize_or,
    validate_bake_size, validate_margin,
};
use crate::exr_io::{LinearImage, encode_exr_f32};
use crate::lighting::direct::orthonormal_basis;
use crate::pathtracer::bvh::Bvh;
use crate::pathtracer::rng::PathRng;
use crate::texture::encode_rgba8_png;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::scene::{EntityKind, Scene};
use formora_core::texture::{TextureColorSpace, TextureFormat};
use glam::DVec3;
use std::f64::consts::PI;

/// Options for [`bake_map`].
#[derive(Debug, Clone)]
pub struct BakeMapOptions {
    pub target: String,
    pub source: Option<String>,
    pub map_type: BakeMapType,
    pub size: u32,
    pub cage: f64,
    pub max_distance: f64,
    pub margin: u32,
    pub uv_layer: String,
    pub samples: u32,
    pub seed: u64,
}

/// Encoded output of [`bake_map`].
#[derive(Debug, Clone)]
pub struct BakeMapResult {
    pub bytes: Vec<u8>,
    pub format: TextureFormat,
    pub color_space: TextureColorSpace,
    pub size: u32,
    pub covered_texels: u64,
    pub missed_texels: u64,
    pub warnings: Vec<String>,
}

fn validate_options(opts: &BakeMapOptions) -> Result<()> {
    validate_bake_size(opts.size, "/size")?;
    validate_margin(opts.margin, "/margin")?;
    if !opts.cage.is_finite() || opts.cage < 0.0 {
        return Err(Error::new(
            Code::BakeInvalidValue,
            "/cage",
            format!("cage must be finite and >= 0, got {}", opts.cage),
        ));
    }
    if !opts.max_distance.is_finite() || opts.max_distance <= 0.0 {
        return Err(Error::new(
            Code::BakeInvalidValue,
            "/max_distance",
            format!(
                "max_distance must be finite and > 0, got {}",
                opts.max_distance
            ),
        ));
    }
    if !(1..=MAX_BAKE_SAMPLES).contains(&opts.samples) {
        return Err(Error::new(
            Code::BakeInvalidValue,
            "/samples",
            format!(
                "samples must be in 1..={MAX_BAKE_SAMPLES}, got {}",
                opts.samples
            ),
        ));
    }
    Ok(())
}

/// Collect world-space triangles from all visible mesh entities (optionally excluding none)
/// for ray-traced ambient occlusion.
fn build_scene_ao_bvh(scene: &Scene) -> (Vec<[DVec3; 3]>, Bvh) {
    let mut tris = Vec::new();
    let Ok(worlds) = formora_core::transforms::world_matrices_validated(scene) else {
        return (tris, Bvh::build(&[]));
    };
    for (id, entity) in &scene.entities {
        if !matches!(entity.content, EntityKind::Mesh { .. }) {
            continue;
        }
        let Some(&world) = worlds.get(id) else {
            continue;
        };
        if let Ok(mesh) = crate::bake::extract_bake_mesh_with_world(scene, id, world, None, "") {
            tris.extend(mesh.positions);
        }
    }
    let bvh = Bvh::build(&tris);
    (tris, bvh)
}

/// Compute discrete mean curvature `H = (k1 + k2) / 2` in `1/m` per unique vertex
/// using Meyer et al. (2003) cotangent Laplacian mean-curvature normal operator.
fn compute_vertex_mean_curvature(mesh: &BakeMeshData) -> Vec<f64> {
    let nv = mesh.unique_positions.len();
    let mut k_sum = vec![DVec3::ZERO; nv];
    let mut area_acc = vec![0.0_f64; nv];

    for &[i0, i1, i2] in &mesh.tri_vertex_indices {
        let p0 = mesh.unique_positions[i0];
        let p1 = mesh.unique_positions[i1];
        let p2 = mesh.unique_positions[i2];

        let cross = (p1 - p0).cross(p2 - p0);
        let double_area = cross.length();
        if double_area < 1e-18 {
            continue;
        }
        let tri_area = 0.5 * double_area;
        let third_area = tri_area / 3.0;
        area_acc[i0] += third_area;
        area_acc[i1] += third_area;
        area_acc[i2] += third_area;

        let cot0 = (p1 - p0).dot(p2 - p0) / double_area;
        let cot1 = (p0 - p1).dot(p2 - p1) / double_area;
        let cot2 = (p0 - p2).dot(p1 - p2) / double_area;

        // Edge (1, 2) opposite vertex 0
        let d12 = p1 - p2;
        k_sum[i1] += d12 * cot0;
        k_sum[i2] -= d12 * cot0;

        // Edge (0, 2) opposite vertex 1
        let d02 = p0 - p2;
        k_sum[i0] += d02 * cot1;
        k_sum[i2] -= d02 * cot1;

        // Edge (0, 1) opposite vertex 2
        let d01 = p0 - p1;
        k_sum[i0] += d01 * cot2;
        k_sum[i1] -= d01 * cot2;
    }

    let mut out = vec![0.0_f64; nv];
    for i in 0..nv {
        let a = area_acc[i];
        if a > 1e-18 {
            // Meyer et al.: K(x_i) = (1 / (2 * A_i)) * k_sum = 2 * H * N_i
            // => H = dot(k_sum, N_i) / (4 * A_i)
            let h = k_sum[i].dot(mesh.unique_normals[i]) / (4.0 * a);
            out[i] = if h.is_finite() { h } else { 0.0 };
        }
    }
    out
}

#[inline]
fn sample_cosine_hemisphere(u1: f64, u2: f64) -> [f64; 3] {
    let r = libm::sqrt(u1.max(0.0));
    let phi = 2.0 * PI * u2;
    let x = r * libm::cos(phi);
    let y = r * libm::sin(phi);
    let z = libm::sqrt((1.0 - u1).max(0.0));
    [x, y, z]
}

#[inline]
fn ray_offset_eps(pos: DVec3) -> f64 {
    let m = pos.abs().max_element().max(1.0);
    1e-5 * m
}

/// Execute `bake.run` for `normal`, `ao`, `curvature`, or `position`.
pub fn bake_map(scene: &Scene, opts: &BakeMapOptions) -> Result<BakeMapResult> {
    validate_options(opts)?;

    let target = extract_bake_mesh(scene, &opts.target, Some(&opts.uv_layer), "/target")?;
    let uv_tris: Vec<UvTri<'_>> = target
        .uvs
        .iter()
        .zip(target.face_ids.iter())
        .map(|(uvs, face_id)| UvTri {
            uvs: *uvs,
            face_id: face_id.as_str(),
        })
        .collect();
    check_uv_overlaps(&uv_tris, "/target")?;

    let s = opts.size as usize;
    let grid = rasterize_uv_grid(&uv_tris, opts.size);

    let source_data = if let Some(ref src_id) = opts.source {
        let src = extract_bake_mesh(scene, src_id, None, "/source")?;
        let bvh = Bvh::build(&src.positions);
        Some((src, bvh))
    } else {
        None
    };

    let tangent_frames = if opts.map_type == BakeMapType::Normal {
        let tang_tris: Vec<TangentTriangle> = target
            .positions
            .iter()
            .zip(target.normals.iter())
            .zip(target.uvs.iter())
            .map(|((&positions, &normals), &uvs)| TangentTriangle {
                positions,
                normals,
                uvs,
            })
            .collect();
        compute_tangents(&tang_tris)
    } else {
        Vec::new()
    };

    let vertex_curvature = if opts.map_type == BakeMapType::Curvature {
        compute_vertex_mean_curvature(&target)
    } else {
        Vec::new()
    };

    let ao_accel = if opts.map_type == BakeMapType::Ao {
        Some(build_scene_ao_bvh(scene))
    } else {
        None
    };

    let mut pixels = vec![[0.0_f32; 4]; s * s];
    let mut mask = vec![false; s * s];
    let mut covered_texels = 0u64;
    let mut missed_texels = 0u64;

    for y in 0..s {
        for x in 0..s {
            let idx = y * s + x;
            let Some(sample) = grid[idx] else {
                continue;
            };
            covered_texels += 1;
            let ti = sample.tri_index;
            let [bw, bu, bv] = sample.bary;
            let pos = target.positions[ti][0] * bw
                + target.positions[ti][1] * bu
                + target.positions[ti][2] * bv;
            let geo_n = target.geo_normals[ti];
            let smooth_n = normalize_or(
                target.normals[ti][0] * bw
                    + target.normals[ti][1] * bu
                    + target.normals[ti][2] * bv,
                geo_n,
            );

            match opts.map_type {
                BakeMapType::Normal => {
                    let frame = interpolate_tangent_frame(&tangent_frames[ti], bw, bu, bv);
                    let tn = if let Some((ref src, ref bvh)) = source_data {
                        let offset = if opts.cage > 0.0 {
                            opts.cage
                        } else {
                            opts.max_distance
                        };
                        let origin = pos + smooth_n * offset;
                        let dir = -smooth_n;
                        let t_max = offset + opts.max_distance;
                        if let Some(hit) = bvh.intersect(&src.positions, origin, dir, 0.0, t_max) {
                            let hti = hit.tri_index;
                            let hw = 1.0 - hit.u - hit.v;
                            let hi_n = normalize_or(
                                src.normals[hti][0] * hw
                                    + src.normals[hti][1] * hit.u
                                    + src.normals[hti][2] * hit.v,
                                src.geo_normals[hti],
                            );
                            frame.world_to_tangent(hi_n)
                        } else {
                            missed_texels += 1;
                            DVec3::Z
                        }
                    } else {
                        DVec3::Z
                    };
                    pixels[idx] = [
                        (tn.x * 0.5 + 0.5).clamp(0.0, 1.0) as f32,
                        (tn.y * 0.5 + 0.5).clamp(0.0, 1.0) as f32,
                        (tn.z * 0.5 + 0.5).clamp(0.0, 1.0) as f32,
                        1.0,
                    ];
                    mask[idx] = true;
                }
                BakeMapType::Ao => {
                    let Some((ref tris, ref bvh)) = ao_accel else {
                        continue;
                    };
                    let (t_basis, b_basis) = orthonormal_basis(smooth_n);
                    let eps = ray_offset_eps(pos);
                    let origin = pos + geo_n * eps;
                    let mut unoccluded = 0u32;
                    for s_idx in 0..opts.samples {
                        let mut rng = PathRng::new(opts.seed, x as u32, y as u32, s_idx);
                        let (u1, u2) = rng.next_2d();
                        let l_local = sample_cosine_hemisphere(u1, u2);
                        let dir =
                            t_basis * l_local[0] + b_basis * l_local[1] + smooth_n * l_local[2];
                        if let Some(dir_n) = crate::lighting::direct::safe_normalize(dir) {
                            if !bvh.occluded(tris, origin, dir_n, 0.0, opts.max_distance) {
                                unoccluded += 1;
                            }
                        }
                    }
                    let ao = f64::from(unoccluded) / f64::from(opts.samples);
                    pixels[idx] = [ao as f32, ao as f32, ao as f32, 1.0];
                    mask[idx] = true;
                }
                BakeMapType::Curvature => {
                    let [i0, i1, i2] = target.tri_vertex_indices[ti];
                    let h = vertex_curvature[i0] * bw
                        + vertex_curvature[i1] * bu
                        + vertex_curvature[i2] * bv;
                    pixels[idx] = [h as f32, h as f32, h as f32, 1.0];
                    mask[idx] = true;
                }
                BakeMapType::Position => {
                    let p_out = if let Some((ref src, ref bvh)) = source_data {
                        let offset = if opts.cage > 0.0 {
                            opts.cage
                        } else {
                            opts.max_distance
                        };
                        let origin = pos + smooth_n * offset;
                        let dir = -smooth_n;
                        let t_max = offset + opts.max_distance;
                        if let Some(hit) = bvh.intersect(&src.positions, origin, dir, 0.0, t_max) {
                            origin + dir * hit.t
                        } else {
                            missed_texels += 1;
                            pos
                        }
                    } else {
                        pos
                    };
                    pixels[idx] = [p_out.x as f32, p_out.y as f32, p_out.z as f32, 1.0];
                    mask[idx] = true;
                }
            }
        }
    }

    dilate_margin_rgba(opts.size, &mut pixels, &mut mask, opts.margin);

    let mut warnings = Vec::new();
    if missed_texels > 0 {
        warnings.push(format!(
            "bake missed {missed_texels} of {covered_texels} covered texels (increase --cage or --max-distance)"
        ));
    }

    let (bytes, format, color_space) = match opts.map_type {
        BakeMapType::Normal => {
            let mut rgba8 = Vec::with_capacity(s * s * 4);
            for p in &pixels {
                rgba8.push(libm::round(f64::from(p[0]).clamp(0.0, 1.0) * 255.0) as u8);
                rgba8.push(libm::round(f64::from(p[1]).clamp(0.0, 1.0) * 255.0) as u8);
                rgba8.push(libm::round(f64::from(p[2]).clamp(0.0, 1.0) * 255.0) as u8);
                rgba8.push(libm::round(f64::from(p[3]).clamp(0.0, 1.0) * 255.0) as u8);
            }
            (
                encode_rgba8_png(opts.size, opts.size, &rgba8)?,
                TextureFormat::Png,
                TextureColorSpace::Normal,
            )
        }
        BakeMapType::Ao => {
            let mut rgba8 = Vec::with_capacity(s * s * 4);
            for p in &pixels {
                let v = libm::round(f64::from(p[0]).clamp(0.0, 1.0) * 255.0) as u8;
                rgba8.push(v);
                rgba8.push(v);
                rgba8.push(v);
                rgba8.push(libm::round(f64::from(p[3]).clamp(0.0, 1.0) * 255.0) as u8);
            }
            (
                encode_rgba8_png(opts.size, opts.size, &rgba8)?,
                TextureFormat::Png,
                TextureColorSpace::Linear,
            )
        }
        BakeMapType::Curvature | BakeMapType::Position => {
            let mut flat = Vec::with_capacity(s * s * 4);
            for p in &pixels {
                flat.extend_from_slice(p);
            }
            let img = LinearImage {
                width: opts.size,
                height: opts.size,
                data: flat,
            };
            (
                encode_exr_f32(&img)?,
                TextureFormat::Exr,
                TextureColorSpace::Linear,
            )
        }
    };

    Ok(BakeMapResult {
        bytes,
        format,
        color_space,
        size: opts.size,
        covered_texels,
        missed_texels,
        warnings,
    })
}
