//! GPU compute cluster culling (frustum -> two-phase Hi-Z occlusion -> exact `lod.cut` DAG error
//! selection -> deterministic indirect draw) and exact CPU reference fallback.
//! See `docs/lod.md`.
use crate::cpu_raster::{
    RasterBuffer, RenderCamera, RenderLight, RenderPass, RenderScene, RenderTriangle, id_to_rgb,
    rasterize_cpu, rgb_hex,
};
use crate::lod::{projected_error_px, world_aabb};
use crate::scene::{EntityKind, Geometry, Scene, unknown_mesh};
use formora_core::error::{Code, Error};
use formora_core::evaluated::EvaluatedScene;
use formora_core::lod::{LodData, check_not_stale};
use formora_core::operation::Result;
use formora_mesh::surfaces::Surfaces;
use glam::{DMat4, DVec3, DVec4};
use std::collections::BTreeMap;

/// Maximum clusters allowed to be visible simultaneously.
/// Exceeding this fails with [`Code::LodClusterLimit`] without rendering an incomplete image.
pub const MAX_VISIBLE_CLUSTERS: usize = 1_000_000;

/// Conservative Hi-Z depth bias (matches `cluster_cull.wgsl`).
pub const HIZ_DEPTH_BIAS: f32 = 1e-5;

/// Cluster flag indicating `parent_error == +infinity` (root cluster).
pub const CLUSTER_FLAG_PARENT_INF: u32 = 1;

/// Compute culling shader (frustum -> LOD cut -> two-phase Hi-Z -> indirect draw args).
pub const CLUSTER_CULL_SHADER: &str = include_str!("cluster_cull.wgsl");

/// Conservative max-depth Hi-Z mip pyramid compute shader.
pub const HIZ_DOWNSAMPLE_SHADER: &str = include_str!("hiz_downsample.wgsl");

/// Indirect cluster draw vertex/fragment shader.
pub const CLUSTER_DRAW_SHADER: &str = include_str!("cluster_draw.wgsl");

/// Statistics reported by `render.image` when `cluster_lod` is `true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClusterLodStats {
    pub clusters_total: u64,
    pub clusters_drawn: u64,
    pub triangles_drawn: u64,
}

/// One visible cluster-LOD mesh instance extracted from the scene.
#[derive(Debug, Clone)]
pub struct ClusterLodInstance {
    pub entity_id: String,
    pub mesh_id: String,
    pub lod: LodData,
    pub world: DMat4,
    pub color: [f32; 4],
    pub object_rgb: [u8; 3],
}

/// Prepared scene separating static occluder geometry from cluster-LOD instances.
#[derive(Debug)]
pub struct ClusterLodScene {
    pub static_scene: RenderScene,
    pub instances: Vec<ClusterLodInstance>,
    pub bounds: [DVec3; 2],
    pub object_ids: BTreeMap<String, String>,
}

/// Enforces the simultaneous visible cluster limit (`1,000,000`).
pub fn check_visible_cluster_limit(count: usize) -> Result<()> {
    if count > MAX_VISIBLE_CLUSTERS {
        return Err(Error::new(
            Code::LodClusterLimit,
            "",
            format!("visible cluster count {count} exceeds the limit of {MAX_VISIBLE_CLUSTERS}"),
        )
        .hint("increase pixel_error, reduce scene density, or split the view"));
    }
    Ok(())
}

/// Validates `pixel_error` (must be finite and `>= 0.0`).
pub fn check_pixel_error(pixel_error: f64) -> Result<()> {
    if !pixel_error.is_finite() || pixel_error < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/pixel_error",
            format!("pixel_error must be finite and >= 0, got {pixel_error}"),
        ));
    }
    Ok(())
}

/// Extracts 6 normalized Gribb-Hartmann frustum planes from a column-vector `view_projection`
/// matrix using DirectX/wgpu clip depth `z in [0, 1]`.
///
/// Order: left, right, bottom, top, near, far. Each plane `[a, b, c, d]` keeps points where
/// `a*x + b*y + c*z + d >= 0`.
pub fn extract_frustum_planes(vp: DMat4) -> [[f64; 4]; 6] {
    let r0 = vp.row(0);
    let r1 = vp.row(1);
    let r2 = vp.row(2);
    let r3 = vp.row(3);
    let raw = [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2];
    let mut out = [[0.0_f64; 4]; 6];
    for (i, p) in raw.iter().enumerate() {
        let len = libm::sqrt(p.x * p.x + p.y * p.y + p.z * p.z);
        if len > 1e-12 && len.is_finite() {
            out[i] = [p.x / len, p.y / len, p.z / len, p.w / len];
        } else {
            out[i] = [p.x, p.y, p.z, p.w];
        }
    }
    out
}

/// Returns `true` if a world-space sphere intersects or lies inside all 6 frustum planes.
pub fn sphere_in_frustum(planes: &[[f64; 4]; 6], center: DVec3, radius: f64) -> bool {
    let r = radius.max(0.0);
    for p in planes {
        let dist = p[0] * center.x + p[1] * center.y + p[2] * center.z + p[3];
        if dist < -r {
            return false;
        }
    }
    true
}

/// Maximum axis scale of the upper-left 3x3 of `world`.
fn max_scale_of(world: DMat4) -> f64 {
    let sx = world.col(0).truncate().length();
    let sy = world.col(1).truncate().length();
    let sz = world.col(2).truncate().length();
    let m = sx.max(sy).max(sz);
    if m.is_finite() && m > 0.0 { m } else { 1.0 }
}

/// Conservative max-depth Hi-Z pyramid (DirectX/wgpu depth `z in [0, 1]`, top-left origin).
#[derive(Debug, Clone)]
pub struct HiZPyramid {
    pub width: u32,
    pub height: u32,
    pub mips: Vec<(u32, u32, Vec<f32>)>,
}

impl HiZPyramid {
    /// Builds a conservative max-depth mip pyramid from a full-resolution NDC depth buffer.
    /// Odd dimensions sample an extra border texel (up to 3x3) so no farthest occluder is lost.
    pub fn from_depth(width: u32, height: u32, depth: &[f32]) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let Some(expected) = (w as usize).checked_mul(h as usize) else {
            return Self {
                width: w,
                height: h,
                mips: Vec::new(),
            };
        };
        if depth.len() != expected {
            return Self {
                width: w,
                height: h,
                mips: Vec::new(),
            };
        }
        let mut mips = vec![(w, h, depth.to_vec())];
        let mut cw = w;
        let mut ch = h;
        while cw > 1 || ch > 1 {
            let nw = (cw / 2).max(1);
            let nh = (ch / 2).max(1);
            let Some((_, _, prev)) = mips.last() else {
                break;
            };
            let mut next = vec![0.0_f32; (nw as usize) * (nh as usize)];
            let odd_x = (cw & 1) != 0;
            let odd_y = (ch & 1) != 0;
            for y in 0..nh {
                let extra_y = odd_y && y + 1 == nh;
                let span_y = if extra_y { 3 } else { 2 };
                let by = (y * 2) as usize;
                for x in 0..nw {
                    let extra_x = odd_x && x + 1 == nw;
                    let span_x = if extra_x { 3 } else { 2 };
                    let bx = (x * 2) as usize;
                    let mut m = 0.0_f32;
                    for dy in 0..span_y {
                        let py = (by + dy).min(ch as usize - 1);
                        let row = py * (cw as usize);
                        for dx in 0..span_x {
                            let px = (bx + dx).min(cw as usize - 1);
                            m = m.max(prev[row + px]);
                        }
                    }
                    next[(y as usize) * (nw as usize) + (x as usize)] = m;
                }
            }
            mips.push((nw, nh, next));
            cw = nw;
            ch = nh;
        }
        Self {
            width: w,
            height: h,
            mips,
        }
    }

    /// Returns `true` if a world-space bounding sphere is conservatively occluded by this pyramid.
    pub fn is_sphere_occluded(&self, vp: DMat4, center: DVec3, radius: f64, bias: f32) -> bool {
        if self.mips.is_empty() {
            return false;
        }
        let r = radius.max(0.0);
        let lo = center - DVec3::splat(r);
        let hi = center + DVec3::splat(r);

        let mut u_min = 1.0_f64;
        let mut u_max = 0.0_f64;
        let mut v_min = 1.0_f64;
        let mut v_max = 0.0_f64;
        let mut z_min = 1.0_f64;

        for xi in 0..2 {
            for yi in 0..2 {
                for zi in 0..2 {
                    let p = DVec3::new(
                        if xi == 0 { lo.x } else { hi.x },
                        if yi == 0 { lo.y } else { hi.y },
                        if zi == 0 { lo.z } else { hi.z },
                    );
                    let clip = vp * DVec4::new(p.x, p.y, p.z, 1.0);
                    if !clip.w.is_finite() || clip.w <= 1e-6 {
                        return false;
                    }
                    let inv_w = 1.0 / clip.w;
                    let ndc_x = clip.x * inv_w;
                    let ndc_y = clip.y * inv_w;
                    let ndc_z = clip.z * inv_w;
                    let u = (0.5 + 0.5 * ndc_x).clamp(0.0, 1.0);
                    let v = (0.5 - 0.5 * ndc_y).clamp(0.0, 1.0);
                    let z = ndc_z.clamp(0.0, 1.0);
                    u_min = u_min.min(u);
                    u_max = u_max.max(u);
                    v_min = v_min.min(v);
                    v_max = v_max.max(v);
                    z_min = z_min.min(z);
                }
            }
        }

        let span_px = ((u_max - u_min) * self.width as f64)
            .max((v_max - v_min) * self.height as f64)
            .max(1.0);
        let raw_mip = libm::ceil(libm::log2(span_px)).max(0.0) as usize;
        let mip = raw_mip.min(self.mips.len() - 1);
        let (mw, mh, data) = &self.mips[mip];
        // Map UVs to mip-0 pixel indices first, then shift right by `mip`, so odd-width/height
        // border texels folded into the last reduced texel are never skipped.
        let px0 = ((u_min * self.width as f64) as usize).min(self.width as usize - 1);
        let px1 = ((u_max * self.width as f64) as usize).min(self.width as usize - 1);
        let py0 = ((v_min * self.height as f64) as usize).min(self.height as usize - 1);
        let py1 = ((v_max * self.height as f64) as usize).min(self.height as usize - 1);
        let x0 = (px0 >> mip).min(*mw as usize - 1);
        let x1 = (px1 >> mip).min(*mw as usize - 1);
        let y0 = (py0 >> mip).min(*mh as usize - 1);
        let y1 = (py1 >> mip).min(*mh as usize - 1);

        let mut max_depth = 0.0_f32;
        for py in y0..=y1 {
            let row = py * (*mw as usize);
            for px in x0..=x1 {
                max_depth = max_depth.max(data[row + px]);
            }
        }
        (z_min as f32) > max_depth + bias
    }
}

/// Clips a polygon against the near plane `clip.z >= 0` and `clip.w >= 1e-6`.
fn clip_near(poly: &[DVec4]) -> Vec<DVec4> {
    let Some(&last) = poly.last() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(poly.len() + 1);
    let inside = |v: DVec4| v.z >= 0.0 && v.w >= 1e-6;
    let mut prev = last;
    let mut prev_in = inside(prev);
    for &curr in poly {
        let curr_in = inside(curr);
        if curr_in != prev_in {
            // Intersect with z = 0 (or w = 1e-6 if closer).
            let dz = prev.z - curr.z;
            let dw = prev.w - curr.w;
            let t_z = if dz.abs() > 1e-12 {
                (prev.z / dz).clamp(0.0, 1.0)
            } else {
                0.5
            };
            let t_w = if dw.abs() > 1e-12 {
                ((prev.w - 1e-6) / dw).clamp(0.0, 1.0)
            } else {
                0.5
            };
            let t = if prev.z < 0.0 || curr.z < 0.0 {
                t_z
            } else {
                t_w
            };
            let hit = prev + (curr - prev) * t;
            out.push(hit);
        }
        if curr_in {
            out.push(curr);
        }
        prev = curr;
        prev_in = curr_in;
    }
    out
}

/// Rasterizes triangles into an `f32` NDC depth buffer (`z in [0, 1]`, top-left origin).
pub fn rasterize_depth_cpu(
    triangles: &[RenderTriangle],
    camera: &RenderCamera,
    width: u32,
    height: u32,
    depth: &mut [f32],
) {
    let w = width as usize;
    let h = height as usize;
    if w.checked_mul(h) != Some(depth.len()) {
        return;
    }
    let vp = camera.view_projection;
    let fw = width as f64;
    let fh = height as f64;

    for tri in triangles {
        let clip_verts = [
            vp * DVec4::new(
                tri.positions[0].x,
                tri.positions[0].y,
                tri.positions[0].z,
                1.0,
            ),
            vp * DVec4::new(
                tri.positions[1].x,
                tri.positions[1].y,
                tri.positions[1].z,
                1.0,
            ),
            vp * DVec4::new(
                tri.positions[2].x,
                tri.positions[2].y,
                tri.positions[2].z,
                1.0,
            ),
        ];
        let needs_clip = clip_verts.iter().any(|v| v.z < 0.0 || v.w < 1e-6);
        let clipped;
        let poly: &[DVec4] = if needs_clip {
            clipped = clip_near(&clip_verts);
            if clipped.len() < 3 {
                continue;
            }
            &clipped
        } else {
            &clip_verts
        };

        for k in 1..(poly.len() - 1) {
            let c0 = poly[0];
            let c1 = poly[k];
            let c2 = poly[k + 1];
            let p0 = [
                (0.5 + 0.5 * (c0.x / c0.w)) * fw,
                (0.5 - 0.5 * (c0.y / c0.w)) * fh,
                c0.z / c0.w,
            ];
            let p1 = [
                (0.5 + 0.5 * (c1.x / c1.w)) * fw,
                (0.5 - 0.5 * (c1.y / c1.w)) * fh,
                c1.z / c1.w,
            ];
            let p2 = [
                (0.5 + 0.5 * (c2.x / c2.w)) * fw,
                (0.5 - 0.5 * (c2.y / c2.w)) * fh,
                c2.z / c2.w,
            ];
            let area = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p2[0] - p0[0]) * (p1[1] - p0[1]);
            if !area.is_finite() || area.abs() <= 1e-12 {
                continue;
            }
            let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
            let max_x = p0[0].max(p1[0]).max(p2[0]).ceil().min(fw - 1.0) as usize;
            let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
            let max_y = p0[1].max(p1[1]).max(p2[1]).ceil().min(fh - 1.0) as usize;
            if min_x > max_x || min_y > max_y {
                continue;
            }
            let sign = if area > 0.0 { 1.0 } else { -1.0 };
            let inv_area = 1.0 / (area * sign);

            for y in min_y..=max_y {
                let py = y as f64 + 0.5;
                let row = y * w;
                for x in min_x..=max_x {
                    let px = x as f64 + 0.5;
                    let w0 =
                        ((p2[0] - p1[0]) * (py - p1[1]) - (p2[1] - p1[1]) * (px - p1[0])) * sign;
                    let w1 =
                        ((p0[0] - p2[0]) * (py - p2[1]) - (p0[1] - p2[1]) * (px - p2[0])) * sign;
                    let w2 =
                        ((p1[0] - p0[0]) * (py - p0[1]) - (p1[1] - p0[1]) * (px - p0[0])) * sign;
                    if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                        let b0 = w0 * inv_area;
                        let b1 = w1 * inv_area;
                        let b2 = w2 * inv_area;
                        let z = (b0 * p0[2] + b1 * p1[2] + b2 * p2[2]) as f32;
                        if (0.0..=1.0).contains(&z) && z < depth[row + x] {
                            depth[row + x] = z;
                        }
                    }
                }
            }
        }
    }
}

/// Converts selected clusters of a single [`ClusterLodInstance`] into [`RenderTriangle`]s.
fn append_instance_triangles(
    inst: &ClusterLodInstance,
    cluster_ids: &[u32],
    out: &mut Vec<RenderTriangle>,
) {
    let normal_matrix = inst.world.inverse().transpose();
    for &cid in cluster_ids {
        let c = &inst.lod.clusters[cid as usize];
        let start = c.tri_offset as usize;
        let end = start + c.tri_count as usize;
        for t in &inst.lod.triangles[start..end] {
            let pts = t.v.map(|vid| {
                inst.world
                    .transform_point3(DVec3::from_array(inst.lod.vertices[vid as usize].position))
            });
            let normals = t.v.map(|vid| {
                let n = inst.lod.vertices[vid as usize].normal;
                let vn = normal_matrix.transform_vector3(DVec3::new(
                    n[0] as f64,
                    n[1] as f64,
                    n[2] as f64,
                ));
                let len = libm::sqrt(vn.length_squared());
                if len > 1e-12 && len.is_finite() {
                    vn / len
                } else {
                    DVec3::Z
                }
            });
            out.push(RenderTriangle {
                positions: pts,
                prev_positions: pts,
                normals,
                colors: [inst.color; 3],
                object_rgb: inst.object_rgb,
                lightmap_uvs: None,
                lightmap_index: None,
            });
        }
    }
}

/// Separates visible scene elements into static occluder geometry and cluster-LOD instances.
///
/// Fails with [`Code::LodStale`] if any visible mesh with a LOD asset changed since `lod.build`.
pub fn prepare_cluster_lod_scene(
    evaluated: &EvaluatedScene,
    scene: &Scene,
) -> Result<ClusterLodScene> {
    let mesh_scene = Scene {
        materials: evaluated.materials.clone(),
        mesh_assets: evaluated
            .meshes
            .iter()
            .map(|(id, m)| (id.clone(), m.mesh.clone()))
            .collect(),
        ..Scene::default()
    };
    let mut surfaces = Surfaces::new(&mesh_scene);

    let mut static_triangles = Vec::new();
    let mut lights = Vec::new();
    let mut instances = Vec::new();
    let mut object_ids = BTreeMap::new();
    let mut next_id: u32 = 1;
    let mut bounds: Option<(DVec3, DVec3)> = None;

    let mut include_point = |p: DVec3| {
        let (lo, hi) = bounds.unwrap_or((p, p));
        bounds = Some((lo.min(p), hi.max(p)));
    };

    for (id, element) in &evaluated.elements {
        if !element.visible {
            continue;
        }
        let world = element.world_matrix();
        match &element.content {
            EntityKind::Mesh { geometry, material } => {
                if let Geometry::Asset { id: mesh_id } = geometry {
                    if let Some(lod_entry) = scene.lod_assets.get(mesh_id) {
                        let mesh_handle = scene
                            .mesh_assets
                            .get(mesh_id)
                            .ok_or_else(|| unknown_mesh("/mesh", mesh_id))?;
                        check_not_stale(mesh_id, &mesh_handle.id(), lod_entry)?;
                        let lod_data = lod_entry.asset.get()?.clone();
                        let rgb = id_to_rgb(next_id);
                        next_id = next_id.saturating_add(1);
                        let color =
                            match material.as_deref().and_then(|m| evaluated.materials.get(m)) {
                                Some(m) => m.base_color.map(|v| v as f32),
                                None => [0.65, 0.68, 0.72, 1.0],
                            };
                        let [bmin, bmax] = world_aabb(lod_data.bounds, world);
                        include_point(bmin);
                        include_point(bmax);
                        object_ids.insert(rgb_hex(rgb), id.clone());
                        instances.push(ClusterLodInstance {
                            entity_id: id.clone(),
                            mesh_id: mesh_id.clone(),
                            lod: lod_data,
                            world,
                            color,
                            object_rgb: rgb,
                        });
                        continue;
                    }
                    mesh_scene.mesh(mesh_id)?;
                }

                let tris = surfaces
                    .triangles(geometry)
                    .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
                if tris.is_empty() {
                    continue;
                }
                let rgb = id_to_rgb(next_id);
                next_id = next_id.saturating_add(1);
                let mut added_any = false;
                let normal_matrix = world.inverse().transpose();
                for tri in tris.iter() {
                    let pts = tri.points.map(|p| world.transform_point3(p));
                    if !pts.iter().all(|p| p.is_finite()) {
                        return Err(Error::new(
                            Code::SceneInvalid,
                            "",
                            format!("geometry exceeds render range: {id}"),
                        ));
                    }
                    let cross = (pts[1] - pts[0]).cross(pts[2] - pts[0]);
                    let flat = (cross.length_squared() > 0.0).then(|| cross.normalize());
                    let supplied = tri.normals.map(|ns| {
                        ns.map(|n| {
                            let vn = normal_matrix.transform_vector3(DVec3::from_array(n));
                            let len = libm::sqrt(vn.length_squared());
                            (len > 0.0 && len.is_finite()).then(|| vn / len)
                        })
                    });
                    let authored = supplied.is_some_and(|ns| ns.iter().all(Option::is_some));
                    if flat.is_none() && !authored {
                        continue;
                    }
                    let binding = material.as_deref().or(tri.material);
                    let default_color = match binding.and_then(|m| evaluated.materials.get(m)) {
                        Some(m) => m.base_color.map(|v| v as f32),
                        None => [0.65, 0.68, 0.72, 1.0],
                    };
                    let normals = [0, 1, 2]
                        .map(|i| supplied.and_then(|ns| ns[i]).or(flat).unwrap_or(DVec3::Z));
                    let colors = match tri.colors {
                        Some(cols) => cols.map(|c| c.map(|v| v as f32)),
                        None => [default_color; 3],
                    };
                    for p in pts {
                        include_point(p);
                    }
                    static_triangles.push(RenderTriangle {
                        positions: pts,
                        prev_positions: pts,
                        normals,
                        colors,
                        object_rgb: rgb,
                        lightmap_uvs: None,
                        lightmap_index: None,
                    });
                    added_any = true;
                }
                if added_any {
                    object_ids.insert(rgb_hex(rgb), id.clone());
                }
            }
            EntityKind::Light { color, intensity } => {
                let pos = world.transform_point3(DVec3::ZERO);
                if pos.is_finite() {
                    lights.push(RenderLight {
                        position: pos,
                        color: [color[0] as f32, color[1] as f32, color[2] as f32],
                        intensity: (*intensity / 100.0) as f32,
                    });
                }
            }
            _ => {}
        }
    }

    for note in &evaluated.annotations {
        let matrix = DMat4::from_translation(DVec3::from_array(note.position));
        let tris = surfaces
            .triangles(&Geometry::Cube { size: [0.06; 3] })
            .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
        for tri in tris.iter() {
            let pts = tri.points.map(|p| matrix.transform_point3(p));
            let cross = (pts[1] - pts[0]).cross(pts[2] - pts[0]);
            let Some(flat) = (cross.length_squared() > 0.0).then(|| cross.normalize()) else {
                continue;
            };
            for p in pts {
                include_point(p);
            }
            static_triangles.push(RenderTriangle {
                positions: pts,
                prev_positions: pts,
                normals: [flat; 3],
                colors: [[1.0, 0.05, 0.05, 1.0]; 3],
                object_rgb: [0, 0, 0],
                lightmap_uvs: None,
                lightmap_index: None,
            });
        }
    }

    if static_triangles.is_empty() && instances.is_empty() {
        return Err(Error::new(
            Code::RenderEmptyScene,
            "",
            "the scene has no visible geometry to render",
        )
        .hint("add at least one visible mesh, cube, or plane before rendering"));
    }

    let bounds = bounds.map_or([DVec3::ZERO, DVec3::ZERO], |(lo, hi)| [lo, hi]);
    let static_scene = RenderScene {
        triangles: static_triangles,
        triangle_surfaces: Vec::new(),
        lights,
        physical_lights: Vec::new(),
        environment: None,
        environment_image: None,
        render_settings: None,
        bounds,
        object_ids: object_ids.clone(),
        lightmaps: Vec::new(),
    };

    Ok(ClusterLodScene {
        static_scene,
        instances,
        bounds,
        object_ids,
    })
}

/// Deterministic CPU reference implementation of the exact GPU pass order:
/// frustum culling -> DAG LOD cut predicate (`lod.cut`) -> two-phase Hi-Z occlusion culling.
pub fn select_cluster_lod_cpu(
    scene: &ClusterLodScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    pixel_error: f64,
    occlusion_culling: bool,
) -> Result<(Vec<Vec<u32>>, ClusterLodStats)> {
    check_pixel_error(pixel_error)?;
    let planes = extract_frustum_planes(camera.view_projection);

    let has_static = !scene.static_scene.triangles.is_empty();
    let mut depth_buf = if occlusion_culling && has_static {
        let mut d = vec![1.0_f32; (width as usize) * (height as usize)];
        rasterize_depth_cpu(&scene.static_scene.triangles, camera, width, height, &mut d);
        Some(d)
    } else {
        None
    };
    let phase1_hiz = depth_buf
        .as_deref()
        .map(|d| HiZPyramid::from_depth(width, height, d));

    let mut selected: Vec<Vec<u32>> = vec![Vec::new(); scene.instances.len()];
    let mut pending: Vec<(usize, u32, DVec3, f64)> = Vec::new();
    let mut clusters_total = 0u64;
    let mut clusters_drawn = 0usize;
    let mut triangles_drawn = 0u64;

    // Phase 1: frustum cull -> exact DAG LOD cut -> Hi-Z test against static occluders.
    for (inst_idx, inst) in scene.instances.iter().enumerate() {
        clusters_total += inst.lod.clusters.len() as u64;
        let scale = max_scale_of(inst.world);
        for (cid, c) in inst.lod.clusters.iter().enumerate() {
            let center_w = inst
                .world
                .transform_point3(DVec3::from_array(c.self_sphere.center));
            let radius_w = c.self_sphere.radius * scale;

            // 1. Frustum cull.
            if !sphere_in_frustum(&planes, center_w, radius_w) {
                continue;
            }
            // 2. Exact `lod.cut` predicate.
            let self_px =
                projected_error_px(c.self_error, c.self_sphere, camera, inst.world, height);
            let parent_px =
                projected_error_px(c.parent_error, c.parent_sphere, camera, inst.world, height);
            if !(self_px <= pixel_error && parent_px > pixel_error) {
                continue;
            }
            // 3. Phase 1 Hi-Z occlusion cull.
            if occlusion_culling {
                if let Some(hiz) = &phase1_hiz {
                    if hiz.is_sphere_occluded(
                        camera.view_projection,
                        center_w,
                        radius_w,
                        HIZ_DEPTH_BIAS,
                    ) {
                        pending.push((inst_idx, cid as u32, center_w, radius_w));
                        continue;
                    }
                }
            }
            clusters_drawn += 1;
            check_visible_cluster_limit(clusters_drawn)?;
            triangles_drawn += c.tri_count as u64;
            selected[inst_idx].push(cid as u32);
        }
    }

    // Phase 2: update Hi-Z with Phase 1 drawn clusters and re-test pending clusters.
    if occlusion_culling && !pending.is_empty() {
        if let Some(d) = depth_buf.as_mut() {
            let mut p1_tris = Vec::new();
            for (inst_idx, cids) in selected.iter().enumerate() {
                if !cids.is_empty() {
                    append_instance_triangles(&scene.instances[inst_idx], cids, &mut p1_tris);
                }
            }
            if !p1_tris.is_empty() {
                rasterize_depth_cpu(&p1_tris, camera, width, height, d);
            }
            let phase2_hiz = HiZPyramid::from_depth(width, height, d);
            for (inst_idx, cid, center_w, radius_w) in pending {
                if !phase2_hiz.is_sphere_occluded(
                    camera.view_projection,
                    center_w,
                    radius_w,
                    HIZ_DEPTH_BIAS,
                ) {
                    clusters_drawn += 1;
                    check_visible_cluster_limit(clusters_drawn)?;
                    triangles_drawn +=
                        scene.instances[inst_idx].lod.clusters[cid as usize].tri_count as u64;
                    selected[inst_idx].push(cid);
                }
            }
        }
    }

    // Keep cluster IDs strictly sorted ascending for deterministic output.
    for ids in &mut selected {
        ids.sort_unstable();
    }

    Ok((
        selected,
        ClusterLodStats {
            clusters_total,
            clusters_drawn: clusters_drawn as u64,
            triangles_drawn,
        },
    ))
}

/// Builds a combined [`RenderScene`] from static geometry and selected cluster IDs.
pub fn assemble_selected_scene(scene: &ClusterLodScene, selected: &[Vec<u32>]) -> RenderScene {
    let mut triangles = scene.static_scene.triangles.clone();
    for (inst_idx, cids) in selected.iter().enumerate() {
        if !cids.is_empty() {
            append_instance_triangles(&scene.instances[inst_idx], cids, &mut triangles);
        }
    }
    RenderScene {
        triangles,
        triangle_surfaces: Vec::new(),
        lights: scene.static_scene.lights.clone(),
        physical_lights: scene.static_scene.physical_lights.clone(),
        environment: scene.static_scene.environment.clone(),
        environment_image: scene.static_scene.environment_image.clone(),
        render_settings: None,
        bounds: scene.bounds,
        object_ids: scene.object_ids.clone(),
        lightmaps: scene.static_scene.lightmaps.clone(),
    }
}

/// Executes cluster-LOD culling and rendering on the deterministic CPU rasterizer.
pub fn render_cluster_lod_cpu(
    scene: &ClusterLodScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    pass: RenderPass,
    pixel_error: f64,
    occlusion_culling: bool,
) -> Result<(RasterBuffer, ClusterLodStats)> {
    let (selected, stats) =
        select_cluster_lod_cpu(scene, camera, width, height, pixel_error, occlusion_culling)?;
    let combined = assemble_selected_scene(scene, &selected);
    let buffer = rasterize_cpu(&combined, camera, width, height, pass);
    Ok((buffer, stats))
}

// ============================================================================
// GPU Compute + Two-Phase Hi-Z + Indirect Draw pipeline (feature = "render")
// ============================================================================

/// Returns `true` if `adapter` supports WGSL compute shaders, indirect draw execution, and the
/// minimum storage buffer bindings/limits required by [`GpuClusterPipeline`].
#[cfg(feature = "render")]
pub fn supports_gpu_cluster_culling(adapter: &wgpu::Adapter) -> bool {
    let downlevel = adapter.get_downlevel_capabilities().flags;
    if !downlevel.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
        || !downlevel.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION)
    {
        return false;
    }
    let limits = adapter.limits();
    limits.max_compute_workgroups_per_dimension >= 1
        && limits.max_compute_invocations_per_workgroup >= 64
        && limits.max_storage_buffers_per_shader_stage >= 4
        && limits.max_storage_buffer_binding_size >= 16 * 1024 * 1024
}

#[cfg(feature = "render")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GpuCullUniforms {
    pub view_projection: [[f32; 4]; 4],
    pub frustum: [[f32; 4]; 6],
    pub cam_pos: [f32; 4],
    pub params: [f32; 4],
    pub counts: [u32; 4],
    pub hiz_size: [u32; 4],
}

#[cfg(feature = "render")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GpuClusterDescriptor {
    pub self_sphere: [f32; 4],
    pub parent_sphere: [f32; 4],
    pub errors: [f32; 4],
    pub info: [u32; 4],
}

#[cfg(feature = "render")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GpuDrawIndirectArgs {
    pub vertex_count: u32,
    pub instance_count: u32,
    pub first_vertex: u32,
    pub first_instance: u32,
}

#[cfg(feature = "render")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuCullStats {
    clusters_drawn: u32,
    triangles_drawn: u32,
    overflow: u32,
    reserved: u32,
}

#[cfg(feature = "render")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuHiZParams {
    src_size: [u32; 2],
    dst_size: [u32; 2],
}

#[cfg(feature = "render")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuBlitParams {
    flags: [f32; 4],
}

/// GPU compute culling, two-phase Hi-Z pyramid, and indirect cluster draw pipeline.
#[cfg(feature = "render")]
pub struct GpuClusterPipeline {
    device: wgpu::Device,
    queue: wgpu::Queue,
    cull_pipeline: wgpu::ComputePipeline,
    cull_bgl: wgpu::BindGroupLayout,
    hiz_copy_pipeline: wgpu::ComputePipeline,
    hiz_copy_bgl: wgpu::BindGroupLayout,
    hiz_down_pipeline: wgpu::ComputePipeline,
    hiz_down_bgl0: wgpu::BindGroupLayout,
    hiz_down_bgl1: wgpu::BindGroupLayout,
    hdr_draw_pipeline: wgpu::RenderPipeline,
    raw_draw_pipeline: wgpu::RenderPipeline,
    blit_pipeline: wgpu::RenderPipeline,
    blit_sampler: wgpu::Sampler,
}

#[cfg(feature = "render")]
impl GpuClusterPipeline {
    /// Compiles all compute and render pipelines on the supplied `device` and `queue`.
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        use crate::core::extract::ExtractedVertex;
        use crate::core::gpu::{INTERNAL_HDR_FORMAT, create_render_pipeline};

        // --- Hi-Z compute pipelines ---
        let hiz_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Cluster Hi-Z shader"),
            source: wgpu::ShaderSource::Wgsl(HIZ_DOWNSAMPLE_SHADER.into()),
        });
        let hiz_copy_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Hi-Z copy BGL"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });
        let hiz_copy_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Hi-Z copy layout"),
            bind_group_layouts: &[&hiz_copy_bgl],
            push_constant_ranges: &[],
        });
        let hiz_copy_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Hi-Z copy pipeline"),
            layout: Some(&hiz_copy_layout),
            module: &hiz_shader,
            entry_point: Some("copy_depth_to_hiz"),
            compilation_options: Default::default(),
            cache: None,
        });

        let hiz_down_bgl0 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Hi-Z down BGL0"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });
        let hiz_down_bgl1 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Hi-Z down BGL1"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let hiz_down_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Hi-Z down layout"),
            bind_group_layouts: &[&hiz_down_bgl0, &hiz_down_bgl1],
            push_constant_ranges: &[],
        });
        let hiz_down_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Hi-Z down pipeline"),
            layout: Some(&hiz_down_layout),
            module: &hiz_shader,
            entry_point: Some("downsample_hiz"),
            compilation_options: Default::default(),
            cache: None,
        });

        // --- Cluster cull compute pipeline ---
        let cull_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Cluster cull shader"),
            source: wgpu::ShaderSource::Wgsl(CLUSTER_CULL_SHADER.into()),
        });
        let cull_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Cluster cull BGL"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let cull_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Cluster cull layout"),
            bind_group_layouts: &[&cull_bgl],
            push_constant_ranges: &[],
        });
        let cull_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Cluster cull pipeline"),
            layout: Some(&cull_layout),
            module: &cull_shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });

        // --- Cluster draw pipelines ---
        let draw_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Cluster draw shader"),
            source: wgpu::ShaderSource::Wgsl(CLUSTER_DRAW_SHADER.into()),
        });
        let make_draw = |label: &str, format: wgpu::TextureFormat| {
            create_render_pipeline(
                &device,
                &wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: None,
                    vertex: wgpu::VertexState {
                        module: &draw_shader,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &[wgpu::VertexBufferLayout {
                            array_stride: std::mem::size_of::<ExtractedVertex>() as u64,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &wgpu::vertex_attr_array![
                                0 => Float32x3,
                                1 => Float32x3,
                                2 => Float32x4,
                                3 => Float32x3,
                                4 => Float32x3,
                                5 => Float32x2,
                                6 => Float32x2
                            ],
                        }],
                    },
                    primitive: wgpu::PrimitiveState {
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: wgpu::TextureFormat::Depth32Float,
                        depth_write_enabled: true,
                        depth_compare: wgpu::CompareFunction::LessEqual,
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &draw_shader,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend: None,
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    multiview: None,
                    cache: None,
                },
            )
        };
        let hdr_draw_pipeline = make_draw("Cluster HDR draw", INTERNAL_HDR_FORMAT);
        let raw_draw_pipeline = make_draw("Cluster raw draw", wgpu::TextureFormat::Rgba8Unorm);

        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Cluster HDR blit shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../core/hdr_blit.wgsl").into()),
        });
        let blit_pipeline = create_render_pipeline(
            &device,
            &wgpu::RenderPipelineDescriptor {
                label: Some("Cluster HDR blit pipeline"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &blit_shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &blit_shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            },
        );
        let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Cluster HDR blit sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        Self {
            device,
            queue,
            cull_pipeline,
            cull_bgl,
            hiz_copy_pipeline,
            hiz_copy_bgl,
            hiz_down_pipeline,
            hiz_down_bgl0,
            hiz_down_bgl1,
            hdr_draw_pipeline,
            raw_draw_pipeline,
            blit_pipeline,
            blit_sampler,
        }
    }

    fn build_hiz_pyramid(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        depth_view: &wgpu::TextureView,
        hiz_tex: &wgpu::Texture,
        width: u32,
        height: u32,
        mip_count: u32,
    ) {
        use wgpu::util::DeviceExt;

        let mip0_view = hiz_tex.create_view(&wgpu::TextureViewDescriptor {
            base_mip_level: 0,
            mip_level_count: Some(1),
            ..Default::default()
        });
        let p0 = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Hi-Z copy params"),
                contents: bytemuck::bytes_of(&GpuHiZParams {
                    src_size: [width, height],
                    dst_size: [width, height],
                }),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bg0 = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Hi-Z copy BG"),
            layout: &self.hiz_copy_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: p0.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&mip0_view),
                },
            ],
        });
        {
            let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Hi-Z copy pass"),
                timestamp_writes: None,
            });
            cpass.set_pipeline(&self.hiz_copy_pipeline);
            cpass.set_bind_group(0, &bg0, &[]);
            cpass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }

        let mut prev_w = width;
        let mut prev_h = height;
        let mut prev_view = mip0_view;
        for mip in 1..mip_count {
            let dst_w = (prev_w / 2).max(1);
            let dst_h = (prev_h / 2).max(1);
            let dst_view = hiz_tex.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: mip,
                mip_level_count: Some(1),
                ..Default::default()
            });
            let pm = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Hi-Z down params"),
                    contents: bytemuck::bytes_of(&GpuHiZParams {
                        src_size: [prev_w, prev_h],
                        dst_size: [dst_w, dst_h],
                    }),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let bg_dst = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Hi-Z down BG0"),
                layout: &self.hiz_down_bgl0,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: pm.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&dst_view),
                    },
                ],
            });
            let bg_src = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Hi-Z down BG1"),
                layout: &self.hiz_down_bgl1,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&prev_view),
                }],
            });
            {
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("Hi-Z down pass"),
                    timestamp_writes: None,
                });
                cpass.set_pipeline(&self.hiz_down_pipeline);
                cpass.set_bind_group(0, &bg_dst, &[]);
                cpass.set_bind_group(1, &bg_src, &[]);
                cpass.dispatch_workgroups(dst_w.div_ceil(8), dst_h.div_ceil(8), 1);
            }
            prev_w = dst_w;
            prev_h = dst_h;
            prev_view = dst_view;
        }
    }

    /// Executes the full GPU cluster culling + two-phase Hi-Z + indirect draw render pass graph.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        scene: &ClusterLodScene,
        camera: &RenderCamera,
        width: u32,
        height: u32,
        pass: RenderPass,
        pixel_error: f64,
        occlusion_culling: bool,
    ) -> Result<(RasterBuffer, ClusterLodStats)> {
        use crate::core::extract::{ExtractedLight, ExtractedScene, ExtractedVertex};
        use crate::core::gpu::{INTERNAL_HDR_FORMAT, UnifiedUniforms};
        use wgpu::util::DeviceExt;

        check_pixel_error(pixel_error)?;
        let limit = self.device.limits().max_texture_dimension_2d;
        if width > limit || height > limit {
            return Err(Error::new(
                Code::RenderSizeLimit,
                "",
                format!("render size {width}x{height} exceeds GPU limit {limit}"),
            ));
        }

        // Pack all cluster descriptors and cluster vertices deterministically.
        let mut descriptors = Vec::new();
        let mut cluster_verts: Vec<ExtractedVertex> = Vec::new();
        let barys = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

        for inst in &scene.instances {
            let scale = max_scale_of(inst.world);
            let normal_matrix = inst.world.inverse().transpose();
            let obj_rgb = [
                inst.object_rgb[0] as f32 / 255.0,
                inst.object_rgb[1] as f32 / 255.0,
                inst.object_rgb[2] as f32 / 255.0,
            ];
            for c in &inst.lod.clusters {
                let first_vertex = u32::try_from(cluster_verts.len()).map_err(|_| {
                    Error::new(
                        Code::LimitExceeded,
                        "",
                        "cluster vertex count exceeds u32 range",
                    )
                })?;
                let start = c.tri_offset as usize;
                let end = start + c.tri_count as usize;
                for t in &inst.lod.triangles[start..end] {
                    for (vi, &vid) in t.v.iter().enumerate() {
                        let v = &inst.lod.vertices[vid as usize];
                        let p = inst.world.transform_point3(DVec3::from_array(v.position));
                        let vn = normal_matrix.transform_vector3(DVec3::new(
                            v.normal[0] as f64,
                            v.normal[1] as f64,
                            v.normal[2] as f64,
                        ));
                        let len = libm::sqrt(vn.length_squared());
                        let n = if len > 1e-12 && len.is_finite() {
                            vn / len
                        } else {
                            DVec3::Z
                        };
                        cluster_verts.push(ExtractedVertex {
                            position: p.as_vec3().to_array(),
                            normal: n.as_vec3().to_array(),
                            color: inst.color,
                            object_rgb: obj_rgb,
                            bary: barys[vi],
                            uv: v.uv,
                            surface: [0.5, 0.0],
                        });
                    }
                }
                let self_c = inst
                    .world
                    .transform_point3(DVec3::from_array(c.self_sphere.center));
                let parent_c = inst
                    .world
                    .transform_point3(DVec3::from_array(c.parent_sphere.center));
                let parent_inf = c.parent_error == f64::INFINITY;
                descriptors.push(GpuClusterDescriptor {
                    self_sphere: [
                        self_c.x as f32,
                        self_c.y as f32,
                        self_c.z as f32,
                        (c.self_sphere.radius * scale) as f32,
                    ],
                    parent_sphere: [
                        parent_c.x as f32,
                        parent_c.y as f32,
                        parent_c.z as f32,
                        (c.parent_sphere.radius * scale) as f32,
                    ],
                    errors: [
                        (c.self_error * scale) as f32,
                        if parent_inf {
                            0.0
                        } else {
                            (c.parent_error * scale) as f32
                        },
                        0.0,
                        0.0,
                    ],
                    info: [
                        first_vertex,
                        c.tri_count.saturating_mul(3),
                        if parent_inf {
                            CLUSTER_FLAG_PARENT_INF
                        } else {
                            0
                        },
                        c.tri_count,
                    ],
                });
            }
        }

        let clusters_total = descriptors.len() as u64;
        let static_extracted = ExtractedScene::from_render_scene(&scene.static_scene);
        let has_static = !static_extracted.vertices.is_empty();

        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let depth_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Cluster depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&Default::default());

        let (mode, use_hdr, apply_srgb) = match pass {
            RenderPass::Color => (0.0, true, true),
            RenderPass::Unlit => (1.0, true, true),
            RenderPass::Depth => (2.0, false, false),
            RenderPass::Normal => (3.0, true, false),
            RenderPass::ObjectId => (4.0, false, false),
            RenderPass::Wireframe => (5.0, true, false),
            RenderPass::Albedo
            | RenderPass::Position
            | RenderPass::Direct
            | RenderPass::Indirect
            | RenderPass::Emission => {
                return Err(Error::new(
                    Code::RenderPassUnsupported,
                    "/passes",
                    format!(
                        "GPU cluster pass \"{}\" is not supported directly",
                        pass.as_str()
                    ),
                )
                .hint("use --output *.exr for multi-layer AOV passes"));
            }
        };
        let out_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Cluster output"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out_view = out_tex.create_view(&Default::default());
        let hdr_tex = use_hdr.then(|| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Cluster HDR target"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: INTERNAL_HDR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        });
        let hdr_view = hdr_tex.as_ref().map(|t| t.create_view(&Default::default()));
        let draw_pipe = if use_hdr {
            &self.hdr_draw_pipeline
        } else {
            &self.raw_draw_pipeline
        };

        let mut gpu_lights = static_extracted.lights.clone();
        let light_count = gpu_lights.len() as f32;
        if gpu_lights.is_empty() {
            gpu_lights.push(ExtractedLight {
                position: [0.0; 4],
                color: [0.0; 4],
            });
        }
        let light_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Cluster lights"),
                contents: bytemuck::cast_slice(&gpu_lights),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let eye = camera.position.as_vec3();
        let draw_uniforms = UnifiedUniforms {
            view_projection: camera.view_projection.as_mat4().to_cols_array_2d(),
            view: camera.view.as_mat4().to_cols_array_2d(),
            eye: [eye.x, eye.y, eye.z, 1.0],
            params: [camera.near as f32, camera.far as f32, mode, light_count],
            light_dir: [0.4, -0.6, 0.7, 0.0],
        };
        let draw_uniform_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Cluster draw uniforms"),
                contents: bytemuck::bytes_of(&draw_uniforms),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let draw_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Cluster draw BG"),
            layout: &draw_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: draw_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: light_buf.as_entire_binding(),
                },
            ],
        });

        let clear = match pass {
            RenderPass::Color | RenderPass::Unlit => {
                let srgb_to_lin = |v: f64| {
                    let c = v / 255.0;
                    if c <= 0.04045 {
                        c / 12.92
                    } else {
                        libm::pow((c + 0.055) / 1.055, 2.4)
                    }
                };
                wgpu::Color {
                    r: srgb_to_lin(30.0),
                    g: srgb_to_lin(34.0),
                    b: srgb_to_lin(42.0),
                    a: 1.0,
                }
            }
            RenderPass::Wireframe => wgpu::Color {
                r: 18.0 / 255.0,
                g: 20.0 / 255.0,
                b: 26.0 / 255.0,
                a: 1.0,
            },
            RenderPass::Depth => wgpu::Color {
                r: 1.0,
                g: 1.0,
                b: 0.0,
                a: 1.0,
            },
            RenderPass::Normal
            | RenderPass::ObjectId
            | RenderPass::Albedo
            | RenderPass::Position
            | RenderPass::Direct
            | RenderPass::Indirect
            | RenderPass::Emission => wgpu::Color::BLACK,
        };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Cluster LOD pass graph"),
            });

        // 1. Static occluder pass (initializes color + depth).
        {
            let target_view = hdr_view.as_ref().unwrap_or(&out_view);
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Cluster static pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if has_static {
                let sbuf = self
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Cluster static vertices"),
                        contents: bytemuck::cast_slice(&static_extracted.vertices),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
                rpass.set_pipeline(draw_pipe);
                rpass.set_bind_group(0, &draw_bg, &[]);
                rpass.set_vertex_buffer(0, sbuf.slice(..));
                rpass.draw(0..static_extracted.vertices.len() as u32, 0..1);
            }
        }

        let stats_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Cluster cull stats"),
                contents: bytemuck::bytes_of(&GpuCullStats {
                    clusters_drawn: 0,
                    triangles_drawn: 0,
                    overflow: 0,
                    reserved: 0,
                }),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            });

        if !descriptors.is_empty() && !cluster_verts.is_empty() {
            let max_dim = width.max(height).max(1);
            let mip_count = (u32::BITS - max_dim.leading_zeros()).max(1);
            let hiz_tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Cluster Hi-Z pyramid"),
                size: extent,
                mip_level_count: mip_count,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
                view_formats: &[],
            });
            let hiz_full_view = hiz_tex.create_view(&Default::default());

            if occlusion_culling && has_static {
                self.build_hiz_pyramid(
                    &mut encoder,
                    &depth_view,
                    &hiz_tex,
                    width,
                    height,
                    mip_count,
                );
            }

            let cluster_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Cluster descriptors"),
                    contents: bytemuck::cast_slice(&descriptors),
                    usage: wgpu::BufferUsages::STORAGE,
                });
            let indirect_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Cluster indirect args"),
                size: (descriptors.len() * std::mem::size_of::<GpuDrawIndirectArgs>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
                mapped_at_creation: false,
            });
            let state_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Cluster state"),
                size: (descriptors.len() * std::mem::size_of::<u32>()) as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            let vbuf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Cluster vertices"),
                    contents: bytemuck::cast_slice(&cluster_verts),
                    usage: wgpu::BufferUsages::VERTEX,
                });

            let planes = extract_frustum_planes(camera.view_projection);
            let frustum_f32 = planes.map(|p| [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]);
            let proj_y = camera.projection.col(1).y.abs().max(1e-12) as f32;
            let make_cull_uniforms = |phase: u32, has_occ: u32| GpuCullUniforms {
                view_projection: camera.view_projection.as_mat4().to_cols_array_2d(),
                frustum: frustum_f32,
                cam_pos: [eye.x, eye.y, eye.z, proj_y],
                params: [
                    pixel_error as f32,
                    height as f32,
                    width as f32,
                    if camera.is_ortho { 1.0 } else { 0.0 },
                ],
                counts: [
                    descriptors.len() as u32,
                    phase,
                    if occlusion_culling { 1 } else { 0 },
                    mip_count,
                ],
                hiz_size: [width, height, has_occ, 0],
            };
            let run_cull = |encoder: &mut wgpu::CommandEncoder, phase: u32, has_occ: u32| {
                let ubuf = self
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Cluster cull uniforms"),
                        contents: bytemuck::bytes_of(&make_cull_uniforms(phase, has_occ)),
                        usage: wgpu::BufferUsages::UNIFORM,
                    });
                let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("Cluster cull BG"),
                    layout: &self.cull_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: ubuf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: cluster_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: indirect_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: state_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: stats_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: wgpu::BindingResource::TextureView(&hiz_full_view),
                        },
                    ],
                });
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("Cluster cull pass"),
                    timestamp_writes: None,
                });
                cpass.set_pipeline(&self.cull_pipeline);
                cpass.set_bind_group(0, &bg, &[]);
                cpass.dispatch_workgroups((descriptors.len() as u32).div_ceil(64), 1, 1);
            };
            let draw_indirect_all = |encoder: &mut wgpu::CommandEncoder, label: &str| {
                let target_view = hdr_view.as_ref().unwrap_or(&out_view);
                let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some(label),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                rpass.set_pipeline(draw_pipe);
                rpass.set_bind_group(0, &draw_bg, &[]);
                rpass.set_vertex_buffer(0, vbuf.slice(..));
                let stride = std::mem::size_of::<GpuDrawIndirectArgs>() as u64;
                for i in 0..(descriptors.len() as u64) {
                    rpass.draw_indirect(&indirect_buf, i * stride);
                }
            };

            // Phase 1 cull + indirect draw.
            run_cull(&mut encoder, 0, u32::from(occlusion_culling && has_static));
            draw_indirect_all(&mut encoder, "Cluster Phase 1 draw");

            // Phase 2 Hi-Z rebuild + confirm pass + indirect draw.
            if occlusion_culling && has_static {
                self.build_hiz_pyramid(
                    &mut encoder,
                    &depth_view,
                    &hiz_tex,
                    width,
                    height,
                    mip_count,
                );
                run_cull(&mut encoder, 1, 1);
                draw_indirect_all(&mut encoder, "Cluster Phase 2 draw");
            }
        }

        // Blit HDR -> RGBA8 output when using HDR target.
        if let Some(hdr_v) = &hdr_view {
            let blit_params = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Cluster blit params"),
                    contents: bytemuck::bytes_of(&GpuBlitParams {
                        flags: [if apply_srgb { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                    }),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let blit_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Cluster blit BG"),
                layout: &self.blit_pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(hdr_v),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.blit_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: blit_params.as_entire_binding(),
                    },
                ],
            });
            let mut bpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Cluster HDR blit pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &out_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            bpass.set_pipeline(&self.blit_pipeline);
            bpass.set_bind_group(0, &blit_bg, &[]);
            bpass.draw(0..3, 0..1);
        }

        let stats_readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Cluster stats readback"),
            size: std::mem::size_of::<GpuCullStats>() as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(
            &stats_buf,
            0,
            &stats_readback,
            0,
            std::mem::size_of::<GpuCullStats>() as u64,
        );

        let row_bytes = (width * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Cluster pixel readback"),
            size: u64::from(row_bytes) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            out_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(height),
                },
            },
            extent,
        );
        self.queue.submit([encoder.finish()]);

        let (stx, srx) = std::sync::mpsc::sync_channel(1);
        stats_readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| {
                let _ = stx.send(r);
            });
        let (ptx, prx) = std::sync::mpsc::sync_channel(1);
        readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = ptx.send(r);
        });
        self.device
            .poll(wgpu::PollType::Wait)
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;
        srx.recv()
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;
        prx.recv()
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;

        let raw_stats =
            *bytemuck::from_bytes::<GpuCullStats>(&stats_readback.slice(..).get_mapped_range());
        stats_readback.unmap();
        if raw_stats.overflow != 0 || raw_stats.clusters_drawn as usize > MAX_VISIBLE_CLUSTERS {
            readback.unmap();
            return Err(Error::new(
                Code::LodClusterLimit,
                "",
                format!("visible cluster count exceeded the limit of {MAX_VISIBLE_CLUSTERS}"),
            )
            .hint("increase pixel_error, reduce scene density, or split the view"));
        }

        let mapped = readback.slice(..).get_mapped_range();
        let buffer = match pass {
            RenderPass::Depth => {
                let mut data = Vec::with_capacity((width as usize) * (height as usize));
                for row in mapped.chunks(row_bytes as usize).take(height as usize) {
                    for px in row[..(width as usize) * 4].chunks_exact(4) {
                        data.push(u16::from_be_bytes([px[0], px[1]]));
                    }
                }
                RasterBuffer::Gray16 {
                    width,
                    height,
                    data,
                }
            }
            _ => {
                let mut data = Vec::with_capacity((width as usize) * (height as usize) * 4);
                for row in mapped.chunks(row_bytes as usize).take(height as usize) {
                    data.extend_from_slice(&row[..(width as usize) * 4]);
                }
                RasterBuffer::Rgba8 {
                    width,
                    height,
                    data,
                }
            }
        };
        drop(mapped);
        readback.unmap();

        Ok((
            buffer,
            ClusterLodStats {
                clusters_total,
                clusters_drawn: u64::from(raw_stats.clusters_drawn),
                triangles_drawn: u64::from(raw_stats.triangles_drawn),
            },
        ))
    }
}

/// Acquires a primary GPU adapter and runs cluster-LOD rendering.
/// If the adapter lacks compute/indirect culling support, falls back to CPU selection and returns
/// `fallback_warning = true` so the caller emits `render.gpu_culling_unsupported`.
#[cfg(feature = "preview")]
#[allow(clippy::too_many_arguments)]
pub fn render_cluster_lod_gpu(
    scene: &ClusterLodScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    pass: RenderPass,
    pixel_error: f64,
    occlusion_culling: bool,
) -> Result<(RasterBuffer, ClusterLodStats, String, bool)> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    });
    render_cluster_lod_gpu_with_instance(
        instance,
        scene,
        camera,
        width,
        height,
        pass,
        pixel_error,
        occlusion_culling,
    )
}

/// Same as [`render_cluster_lod_gpu`] using a caller-supplied [`wgpu::Instance`].
#[cfg(feature = "preview")]
#[allow(clippy::too_many_arguments)]
pub fn render_cluster_lod_gpu_with_instance(
    instance: wgpu::Instance,
    scene: &ClusterLodScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    pass: RenderPass,
    pixel_error: f64,
    occlusion_culling: bool,
) -> Result<(RasterBuffer, ClusterLodStats, String, bool)> {
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .map_err(|e| Error::new(Code::RenderNoAdapter, "", format!("no GPU adapter: {e}")))?;
    let info = adapter.get_info();
    let adapter_name = format!("{} ({:?}, {:?})", info.name, info.backend, info.device_type);

    let total_clusters: u64 = scene
        .instances
        .iter()
        .map(|i| i.lod.clusters.len() as u64)
        .sum();
    let total_tris: u64 = scene
        .instances
        .iter()
        .flat_map(|i| i.lod.clusters.iter())
        .map(|c| u64::from(c.tri_count))
        .sum();
    let vertex_bytes = total_tris
        .saturating_mul(3)
        .saturating_mul(std::mem::size_of::<crate::core::extract::ExtractedVertex>() as u64);
    let max_buffer = adapter.limits().max_buffer_size;
    let max_binding = u64::from(adapter.limits().max_storage_buffer_binding_size);
    let required_bytes =
        total_clusters.saturating_mul(std::mem::size_of::<GpuClusterDescriptor>() as u64);
    let max_workgroups = u64::from(adapter.limits().max_compute_workgroups_per_dimension);
    let fits_limits = required_bytes <= max_binding
        && vertex_bytes <= max_buffer
        && total_clusters.div_ceil(64) <= max_workgroups;

    if !supports_gpu_cluster_culling(&adapter) || !fits_limits {
        let (selected, stats) =
            select_cluster_lod_cpu(scene, camera, width, height, pixel_error, occlusion_culling)?;
        let combined = assemble_selected_scene(scene, &selected);
        let renderer = crate::core::gpu::UnifiedRenderer::with_instance(instance)?;
        let buffer = renderer.render(&combined, camera, width, height, pass)?;
        return Ok((buffer, stats, adapter_name, true));
    }

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("Formora cluster LOD GPU"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;
    let pipeline = GpuClusterPipeline::new(device, queue);
    let (buffer, stats) = pipeline.render(
        scene,
        camera,
        width,
        height,
        pass,
        pixel_error,
        occlusion_culling,
    )?;
    Ok((buffer, stats, adapter_name, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu_raster::{ViewSpec, build_camera};
    use formora_core::lod::{LodCluster, LodSphere, LodTriangle, LodVertex, NO_INDEX};
    use formora_core::project::AssetId;

    #[test]
    fn cluster_lod_wgsl_shaders_validate_with_naga() {
        for (name, src, expected_eps) in [
            ("cluster_cull.wgsl", CLUSTER_CULL_SHADER, 1),
            ("hiz_downsample.wgsl", HIZ_DOWNSAMPLE_SHADER, 2),
            ("cluster_draw.wgsl", CLUSTER_DRAW_SHADER, 2),
        ] {
            let module = naga::front::wgsl::parse_str(src)
                .unwrap_or_else(|e| panic!("WGSL parse failed in {name}: {e}"));
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|e| panic!("WGSL validate failed in {name}: {e}"));
            assert_eq!(module.entry_points.len(), expected_eps, "{name}");
        }
    }

    #[test]
    fn visible_cluster_limit_rejects_over_one_million() {
        assert!(check_visible_cluster_limit(MAX_VISIBLE_CLUSTERS).is_ok());
        let err = check_visible_cluster_limit(MAX_VISIBLE_CLUSTERS + 1).unwrap_err();
        assert_eq!(err.code, Code::LodClusterLimit);
    }

    #[test]
    fn invalid_pixel_error_is_rejected() {
        assert!(check_pixel_error(0.0).is_ok());
        assert!(check_pixel_error(1.0).is_ok());
        for bad in [-0.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = check_pixel_error(bad).unwrap_err();
            assert_eq!(err.code, Code::InputInvalid);
        }
    }

    #[test]
    fn hiz_odd_dimensions_keep_max_depth_conservatively() {
        // 3x3 depth map with farthest pixel (0.9) on the odd right/bottom border (2, 2).
        let depth = vec![
            0.2_f32, 0.2, 0.2, //
            0.2, 0.2, 0.2, //
            0.2, 0.2, 0.9,
        ];
        let hiz = HiZPyramid::from_depth(3, 3, &depth);
        assert_eq!(hiz.mips.len(), 2); // 3x3 -> 1x1
        assert_eq!(hiz.mips[1].0, 1);
        assert_eq!(hiz.mips[1].1, 1);
        assert!((hiz.mips[1].2[0] - 0.9).abs() < 1e-6);
    }

    #[test]
    fn frustum_and_hiz_cull_behind_camera_and_occluded_sphere() {
        let eval = formora_core::operation::Registry::new()
            .evaluate(&Scene::default())
            .unwrap();
        let bounds = [DVec3::new(-1.0, -1.0, -1.0), DVec3::new(1.0, 1.0, 1.0)];
        let cam = build_camera(&eval, bounds, &ViewSpec::Front, 64, 64, "/view").unwrap();
        let planes = extract_frustum_planes(cam.view_projection);
        assert!(sphere_in_frustum(&planes, DVec3::ZERO, 1.0));
        // Far behind the camera (on -Y side looking +Y).
        assert!(!sphere_in_frustum(
            &planes,
            DVec3::new(0.0, -50.0, 0.0),
            0.5
        ));

        // Flat wall covering full screen at z = 0.2 in NDC.
        let hiz = HiZPyramid::from_depth(8, 8, &vec![0.2_f32; 64]);
        let behind_wall = DVec3::new(0.0, 0.5, 0.0);
        assert!(hiz.is_sphere_occluded(cam.view_projection, behind_wall, 0.1, HIZ_DEPTH_BIAS));
    }

    #[test]
    fn cpu_selection_matches_select_cut_when_in_frustum() {
        let lod = LodData {
            cluster_triangles: 32,
            source_mesh_asset: AssetId::of(b"tri"),
            bounds: [[-1.0, -1.0, -1.0], [1.0, 1.0, 1.0]],
            flags: 0,
            level_count: 1,
            vertices: vec![
                LodVertex {
                    position: [-0.5, 0.0, -0.5],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.0, 0.0],
                },
                LodVertex {
                    position: [0.5, 0.0, -0.5],
                    normal: [0.0, -1.0, 0.0],
                    uv: [1.0, 0.0],
                },
                LodVertex {
                    position: [0.0, 0.0, 0.5],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.5, 1.0],
                },
            ],
            groups: Vec::new(),
            clusters: vec![LodCluster {
                level: 0,
                self_group: NO_INDEX,
                parent_group: NO_INDEX,
                self_error: 0.0,
                self_sphere: LodSphere {
                    center: [0.0, 0.0, 0.0],
                    radius: 0.8,
                },
                parent_error: f64::INFINITY,
                parent_sphere: LodSphere {
                    center: [0.0, 0.0, 0.0],
                    radius: 0.8,
                },
                tri_offset: 0,
                tri_count: 1,
            }],
            triangles: vec![LodTriangle {
                v: [0, 1, 2],
                material_slot: NO_INDEX,
            }],
        };
        let scene = ClusterLodScene {
            static_scene: RenderScene {
                triangles: Vec::new(),
                triangle_surfaces: Vec::new(),
                lights: Vec::new(),
                physical_lights: Vec::new(),
                environment: None,
                environment_image: None,
                render_settings: None,
                bounds: [DVec3::splat(-1.0), DVec3::splat(1.0)],
                object_ids: BTreeMap::new(),
                lightmaps: Vec::new(),
            },
            instances: vec![ClusterLodInstance {
                entity_id: "e".into(),
                mesh_id: "m".into(),
                lod,
                world: DMat4::IDENTITY,
                color: [0.7, 0.7, 0.7, 1.0],
                object_rgb: [10, 20, 30],
            }],
            bounds: [DVec3::splat(-1.0), DVec3::splat(1.0)],
            object_ids: BTreeMap::new(),
        };
        let eval = formora_core::operation::Registry::new()
            .evaluate(&Scene::default())
            .unwrap();
        let cam = build_camera(&eval, scene.bounds, &ViewSpec::Front, 64, 64, "/view").unwrap();
        let (sel, stats) = select_cluster_lod_cpu(&scene, &cam, 64, 64, 1.0, false).unwrap();
        assert_eq!(sel, vec![vec![0u32]]);
        assert_eq!(
            stats,
            ClusterLodStats {
                clusters_total: 1,
                clusters_drawn: 1,
                triangles_drawn: 1,
            }
        );
    }

    #[test]
    fn twenty_cameras_exact_id_set_and_f32_wgsl_predicate_parity() {
        let mut s = Scene::default();
        // Build a level-4 icosphere mesh directly and generate its FORLOD DAG.
        let ico_reg = {
            let mut r = formora_core::operation::Registry::new();
            formora_mesh::operations::register(&mut r).unwrap();
            r
        };
        let out = ico_reg
            .call(
                "mesh.primitive_ico_sphere",
                serde_json::json!({ "mesh": "ico", "radius": 1.0, "level": 4 }),
                Some(formora_core::operation::Project::of(&s)),
                formora_core::call::Options::default(),
            )
            .unwrap();
        s = out.scene.unwrap();
        let mesh_handle = s.mesh_assets.get("ico").unwrap().clone();
        let lod = formora_mesh::lod::build_lod_from_handle(&mesh_handle, 64, 1).unwrap();
        let eval = formora_core::operation::Registry::new()
            .evaluate(&s)
            .unwrap();
        let scene = ClusterLodScene {
            static_scene: RenderScene {
                triangles: Vec::new(),
                triangle_surfaces: Vec::new(),
                lights: Vec::new(),
                physical_lights: Vec::new(),
                environment: None,
                environment_image: None,
                render_settings: None,
                bounds: [DVec3::splat(-1.0), DVec3::splat(1.0)],
                object_ids: BTreeMap::new(),
                lightmaps: Vec::new(),
            },
            instances: vec![ClusterLodInstance {
                entity_id: "ico".into(),
                mesh_id: "ico".into(),
                lod: lod.clone(),
                world: DMat4::IDENTITY,
                color: [0.7, 0.7, 0.7, 1.0],
                object_rgb: [10, 20, 30],
            }],
            bounds: [DVec3::splat(-1.0), DVec3::splat(1.0)],
            object_ids: BTreeMap::new(),
        };

        // Mirror `cluster_cull.wgsl` projected_error_px in f32.
        let wgsl_proj_err = |err_w: f32,
                             center: [f32; 3],
                             radius: f32,
                             is_inf: bool,
                             cam: &RenderCamera,
                             h: u32|
         -> f32 {
            if is_inf {
                return 1e38;
            }
            if err_w <= 0.0 {
                return 0.0;
            }
            let proj_y = cam.projection.col(1).y.abs().max(1e-12) as f32;
            let half_h_proj_y = (h as f32 * 0.5) * proj_y;
            if cam.is_ortho {
                return err_w * half_h_proj_y;
            }
            let c = cam.position.as_vec3();
            let dx = c.x - center[0];
            let dy = c.y - center[1];
            let dz = c.z - center[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt() - radius;
            if dist <= 1e-6 {
                1e38
            } else {
                (err_w / dist) * half_h_proj_y
            }
        };

        let distances = [4.5_f64, 6.0, 10.0, 18.0, 35.0];
        let azimuths = [0.0_f64, 72.0, 144.0, 216.0];
        let pixel_error = 1.5_f64;
        let mut cam_count = 0usize;
        for (di, &dist) in distances.iter().enumerate() {
            for (ai, &az_deg) in azimuths.iter().enumerate() {
                let az = az_deg.to_radians();
                let elev = ((di as f64) * 10.0 - 15.0).to_radians();
                let eye = DVec3::new(
                    dist * elev.cos() * az.sin(),
                    -dist * elev.cos() * az.cos(),
                    dist * elev.sin(),
                );
                let fov_deg = 40.0 + (ai as f64) * 5.0;
                let view = glam::dcamera::rh::view::look_at_mat4(eye, DVec3::ZERO, DVec3::Z);
                let proj = glam::dcamera::rh::proj::directx::perspective(
                    fov_deg.to_radians(),
                    1.0,
                    0.1,
                    1000.0,
                );
                let cam = RenderCamera {
                    view,
                    projection: proj,
                    view_projection: proj * view,
                    position: eye,
                    near: 0.1,
                    far: 1000.0,
                    is_ortho: false,
                };
                let _ = &eval;
                let cut = crate::lod::select_cut(&lod, &cam, DMat4::IDENTITY, 128, pixel_error);
                let (sel, _) =
                    select_cluster_lod_cpu(&scene, &cam, 128, 128, pixel_error, false).unwrap();
                assert_eq!(
                    sel[0], cut.cluster_ids,
                    "camera {cam_count} CPU cut ID mismatch"
                );

                let planes = extract_frustum_planes(cam.view_projection);
                let wgsl_ids: Vec<u32> = lod
                    .clusters
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| {
                        let sc = DVec3::from_array(c.self_sphere.center);
                        if !sphere_in_frustum(&planes, sc, c.self_sphere.radius) {
                            return false;
                        }
                        let self_px = wgsl_proj_err(
                            c.self_error as f32,
                            [
                                c.self_sphere.center[0] as f32,
                                c.self_sphere.center[1] as f32,
                                c.self_sphere.center[2] as f32,
                            ],
                            c.self_sphere.radius as f32,
                            false,
                            &cam,
                            128,
                        );
                        let parent_px = wgsl_proj_err(
                            c.parent_error as f32,
                            [
                                c.parent_sphere.center[0] as f32,
                                c.parent_sphere.center[1] as f32,
                                c.parent_sphere.center[2] as f32,
                            ],
                            c.parent_sphere.radius as f32,
                            c.parent_error == f64::INFINITY,
                            &cam,
                            128,
                        );
                        self_px <= pixel_error as f32 && parent_px > pixel_error as f32
                    })
                    .map(|(i, _)| i as u32)
                    .collect();
                assert_eq!(
                    wgsl_ids, cut.cluster_ids,
                    "camera {cam_count} WGSL f32 cut ID mismatch vs lod.cut"
                );
                cam_count += 1;
            }
        }
        assert_eq!(cam_count, 20);
    }

    #[test]
    fn regression_hiz_odd_width_5x5_does_not_falsely_cull_unoccluded_border() {
        // 5x5 depth map: cols 0..2 occluded at 0.2, cols 2..5 open background at 1.0.
        let mut depth = vec![1.0_f32; 25];
        for y in 0..5 {
            depth[y * 5] = 0.2;
            depth[y * 5 + 1] = 0.2;
        }
        let hiz = HiZPyramid::from_depth(5, 5, &depth);
        // Scale z so sphere center z=2.4, r=0.4 gives z_min=0.5 (between 0.2 occluder and 1.0 bg).
        // Sphere x in [-0.9, -0.1] projects to u in [0.05, 0.45], which overlaps mip-0 col 2 (1.0).
        let vp = DMat4::from_scale(DVec3::new(1.0, 1.0, 0.25));
        assert!(
            !hiz.is_sphere_occluded(vp, DVec3::new(-0.5, 0.0, 2.4), 0.4, HIZ_DEPTH_BIAS),
            "odd-width Hi-Z must sample mip-1 border texel covering col 2..5"
        );
    }

    #[test]
    fn regression_indirect_draw_args_use_zero_first_instance() {
        // Without Features::INDIRECT_FIRST_INSTANCE, wgpu-core's indirect validation zeroes out
        // every draw whose first_instance != 0u (caught on Windows WARP D3D12 AC4).
        for line in CLUSTER_CULL_SHADER.lines() {
            if let Some(rest) = line.split("DrawIndirectArgs(").nth(1) {
                if let Some(args) = rest.split(')').next() {
                    let fields: Vec<&str> = args.split(',').map(str::trim).collect();
                    if fields.len() == 4 && !args.contains("vertex_count") {
                        assert_eq!(
                            fields[3], "0u",
                            "DrawIndirectArgs first_instance must be 0u, got line: {line}"
                        );
                    }
                }
            }
        }
    }

    #[cfg(feature = "preview")]
    #[test]
    fn noop_gpu_cluster_pipeline_compiles_and_runs_two_phase_cull() {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions { enable: true },
                ..Default::default()
            },
            ..Default::default()
        });
        let adapter = instance
            .enumerate_adapters(wgpu::Backends::NOOP)
            .into_iter()
            .next()
            .expect("noop adapter");
        assert!(supports_gpu_cluster_culling(&adapter));
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("noop cluster test"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .expect("noop device");
        let pipeline = GpuClusterPipeline::new(device, queue);
        let lod = LodData {
            cluster_triangles: 32,
            source_mesh_asset: AssetId::of(b"noop"),
            bounds: [[-1.0, -1.0, -1.0], [1.0, 1.0, 1.0]],
            flags: 0,
            level_count: 1,
            vertices: vec![
                LodVertex {
                    position: [-0.5, 0.0, -0.5],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.0, 0.0],
                },
                LodVertex {
                    position: [0.5, 0.0, -0.5],
                    normal: [0.0, -1.0, 0.0],
                    uv: [1.0, 0.0],
                },
                LodVertex {
                    position: [0.0, 0.0, 0.5],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.5, 1.0],
                },
            ],
            groups: Vec::new(),
            clusters: vec![LodCluster {
                level: 0,
                self_group: NO_INDEX,
                parent_group: NO_INDEX,
                self_error: 0.0,
                self_sphere: LodSphere {
                    center: [0.0, 0.0, 0.0],
                    radius: 0.8,
                },
                parent_error: f64::INFINITY,
                parent_sphere: LodSphere {
                    center: [0.0, 0.0, 0.0],
                    radius: 0.8,
                },
                tri_offset: 0,
                tri_count: 1,
            }],
            triangles: vec![LodTriangle {
                v: [0, 1, 2],
                material_slot: NO_INDEX,
            }],
        };
        let scene = ClusterLodScene {
            static_scene: RenderScene {
                triangles: vec![RenderTriangle {
                    positions: [
                        DVec3::new(-2.0, -1.0, -2.0),
                        DVec3::new(2.0, -1.0, -2.0),
                        DVec3::new(0.0, -1.0, 2.0),
                    ],
                    prev_positions: [
                        DVec3::new(-2.0, -1.0, -2.0),
                        DVec3::new(2.0, -1.0, -2.0),
                        DVec3::new(0.0, -1.0, 2.0),
                    ],
                    normals: [DVec3::new(0.0, -1.0, 0.0); 3],
                    colors: [[0.5, 0.5, 0.5, 1.0]; 3],
                    object_rgb: [1, 2, 3],
                    lightmap_uvs: None,
                    lightmap_index: None,
                }],
                triangle_surfaces: Vec::new(),
                lights: Vec::new(),
                physical_lights: Vec::new(),
                environment: None,
                environment_image: None,
                render_settings: None,
                bounds: [DVec3::splat(-2.0), DVec3::splat(2.0)],
                object_ids: BTreeMap::new(),
                lightmaps: Vec::new(),
            },
            instances: vec![ClusterLodInstance {
                entity_id: "e".into(),
                mesh_id: "m".into(),
                lod,
                world: DMat4::IDENTITY,
                color: [0.7, 0.7, 0.7, 1.0],
                object_rgb: [10, 20, 30],
            }],
            bounds: [DVec3::splat(-2.0), DVec3::splat(2.0)],
            object_ids: BTreeMap::new(),
        };
        let eval = formora_core::operation::Registry::new()
            .evaluate(&Scene::default())
            .unwrap();
        let cam = build_camera(&eval, scene.bounds, &ViewSpec::Front, 32, 32, "/view").unwrap();
        let (buf, stats) = pipeline
            .render(&scene, &cam, 32, 32, RenderPass::Color, 1.0, true)
            .expect("noop cluster pipeline render");
        assert!(matches!(
            buf,
            RasterBuffer::Rgba8 {
                width: 32,
                height: 32,
                ..
            }
        ));
        assert_eq!(stats.clusters_total, 1);
    }
}
