//! CPU view-dependent cluster LOD cut selection, topology checks, and raster comparison.
//! See `docs/lod.md`.
pub mod gpu;
pub mod operations;

use crate::cpu_raster::{
    RasterBuffer, RenderCamera, RenderPass, RenderScene, RenderTriangle, rasterize_cpu,
};
use formora_core::lod::{LodData, LodSphere};
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Result of selecting a cluster cut from a [`LodData`] DAG.
#[derive(Debug, Clone)]
pub struct CutSelection {
    pub cluster_ids: Vec<u32>,
    pub total_triangles: usize,
    pub levels_used: BTreeMap<String, usize>,
    pub projected_span_px: f64,
}

/// Topological verification of a welded cut mesh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutTopology {
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub boundary_edges: usize,
    pub non_manifold_edges: usize,
    pub euler_characteristic: i64,
}

/// In-memory CPU raster comparison between a LOD cut and full-resolution level 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LodRasterComparison {
    pub width: u32,
    pub height: u32,
    pub silhouette_mismatch_pixels: u64,
    pub silhouette_perimeter_pixels: u64,
    pub mean_normal_angle_degrees: f64,
}

/// Maximum axis scale of the upper-left 3x3 of a world transform matrix.
fn max_scale_of(world: DMat4) -> f64 {
    let sx = world.col(0).truncate().length();
    let sy = world.col(1).truncate().length();
    let sz = world.col(2).truncate().length();
    let m = sx.max(sy).max(sz);
    if m.is_finite() && m > 0.0 { m } else { 1.0 }
}

/// Projects a bounding-sphere geometric error (metres) to screen-space pixels.
///
/// Guarantees monotonicity whenever `parent_sphere` encloses `child_sphere` and
/// `parent_error >= child_error`: `projected_error(parent) >= projected_error(child)`.
pub fn projected_error_px(
    error: f64,
    sphere: LodSphere,
    camera: &RenderCamera,
    world: DMat4,
    height: u32,
) -> f64 {
    if error == f64::INFINITY {
        return f64::INFINITY;
    }
    if error <= 0.0 {
        return 0.0;
    }
    let scale = max_scale_of(world);
    let err_w = error * scale;
    let proj_y = camera.projection.col(1).y.abs().max(1e-12);
    if camera.is_ortho {
        // DirectX ortho projection: proj[1][1] = 1 / half_h.
        return err_w * proj_y * (height as f64 * 0.5);
    }
    // Perspective projection: proj[1][1] = 1 / tan(fov_y / 2).
    let center_w = world.transform_point3(DVec3::from_array(sphere.center));
    let radius_w = sphere.radius * scale;
    let dist = (camera.position - center_w).length() - radius_w;
    if !dist.is_finite() || dist <= 1e-6 {
        return f64::INFINITY;
    }
    (err_w / dist) * (height as f64 * 0.5) * proj_y
}

/// Estimates the projected screen-space diameter in pixels of the LOD's bounding sphere.
pub fn projected_span_px(lod: &LodData, camera: &RenderCamera, world: DMat4, height: u32) -> f64 {
    let bmin = DVec3::from_array(lod.bounds[0]);
    let bmax = DVec3::from_array(lod.bounds[1]);
    let center = (bmin + bmax) * 0.5;
    let radius = (bmax - center).length();
    let scale = max_scale_of(world);
    let radius_w = radius * scale;
    let proj_y = camera.projection.col(1).y.abs().max(1e-12);
    if camera.is_ortho {
        return (2.0 * radius_w) * proj_y * (height as f64 * 0.5);
    }
    let center_w = world.transform_point3(center);
    let dist = (camera.position - center_w).length().max(1e-6);
    ((2.0 * radius_w) / dist) * (height as f64 * 0.5) * proj_y
}

/// Selects all clusters satisfying:
/// `projected_error(self) <= pixel_error < projected_error(parent)`.
///
/// Because sibling clusters share the exact same parent group sphere/error and parent spheres
/// enclose child spheres, the selected cut forms a complete watertight partition of the DAG.
pub fn select_cut(
    lod: &LodData,
    camera: &RenderCamera,
    world: DMat4,
    height: u32,
    pixel_error: f64,
) -> CutSelection {
    let mut cluster_ids = Vec::new();
    let mut total_triangles = 0usize;
    let mut levels_used: BTreeMap<String, usize> = BTreeMap::new();

    for (idx, c) in lod.clusters.iter().enumerate() {
        let self_px = projected_error_px(c.self_error, c.self_sphere, camera, world, height);
        let parent_px = projected_error_px(c.parent_error, c.parent_sphere, camera, world, height);
        if self_px <= pixel_error && parent_px > pixel_error {
            cluster_ids.push(idx as u32);
            total_triangles += c.tri_count as usize;
            *levels_used.entry(c.level.to_string()).or_insert(0) += 1;
        }
    }

    let span = projected_span_px(lod, camera, world, height);
    CutSelection {
        cluster_ids,
        total_triangles,
        levels_used,
        projected_span_px: span,
    }
}

/// Checks welded manifold topology (boundary edges, non-manifold edges, Euler characteristic)
/// of the triangles in `cluster_ids`.
pub fn check_cut_topology(lod: &LodData, cluster_ids: &[u32]) -> CutTopology {
    // Weld vertices by exact normalized position bits so shared boundary vertices match exactly.
    let mut pos_keys: Vec<([u64; 3], u32)> = Vec::new();
    for &cid in cluster_ids {
        let c = &lod.clusters[cid as usize];
        let start = c.tri_offset as usize;
        let end = start + c.tri_count as usize;
        for t in &lod.triangles[start..end] {
            for &vid in &t.v {
                let p = lod.vertices[vid as usize].position;
                let key = [
                    (if p[0] == 0.0 { 0.0 } else { p[0] }).to_bits(),
                    (if p[1] == 0.0 { 0.0 } else { p[1] }).to_bits(),
                    (if p[2] == 0.0 { 0.0 } else { p[2] }).to_bits(),
                ];
                pos_keys.push((key, vid));
            }
        }
    }
    pos_keys.sort_unstable();
    pos_keys.dedup_by_key(|entry| entry.0);
    let vertex_count = pos_keys.len();

    // Build remap from global vertex ID -> welded index.
    let mut vid_remap: Vec<(u32, u32)> = Vec::new();
    for &cid in cluster_ids {
        let c = &lod.clusters[cid as usize];
        let start = c.tri_offset as usize;
        let end = start + c.tri_count as usize;
        for t in &lod.triangles[start..end] {
            for &vid in &t.v {
                vid_remap.push((vid, 0));
            }
        }
    }
    vid_remap.sort_unstable_by_key(|&(vid, _)| vid);
    vid_remap.dedup_by_key(|entry| entry.0);
    for entry in &mut vid_remap {
        let p = lod.vertices[entry.0 as usize].position;
        let key = [
            (if p[0] == 0.0 { 0.0 } else { p[0] }).to_bits(),
            (if p[1] == 0.0 { 0.0 } else { p[1] }).to_bits(),
            (if p[2] == 0.0 { 0.0 } else { p[2] }).to_bits(),
        ];
        entry.1 = pos_keys
            .binary_search_by_key(&key, |&(k, _)| k)
            .expect("welded position exists") as u32;
    }

    let welded = |vid: u32| -> u32 {
        let idx = vid_remap
            .binary_search_by_key(&vid, |&(v, _)| v)
            .expect("vertex in remap");
        vid_remap[idx].1
    };

    let mut edges: Vec<(u32, u32)> = Vec::new();
    let mut faces = 0usize;
    for &cid in cluster_ids {
        let c = &lod.clusters[cid as usize];
        let start = c.tri_offset as usize;
        let end = start + c.tri_count as usize;
        for t in &lod.triangles[start..end] {
            let v0 = welded(t.v[0]);
            let v1 = welded(t.v[1]);
            let v2 = welded(t.v[2]);
            edges.push((v0.min(v1), v0.max(v1)));
            edges.push((v1.min(v2), v1.max(v2)));
            edges.push((v2.min(v0), v2.max(v0)));
            faces += 1;
        }
    }
    edges.sort_unstable();

    let mut unique_edges = 0usize;
    let mut boundary_edges = 0usize;
    let mut non_manifold_edges = 0usize;
    let mut i = 0usize;
    while i < edges.len() {
        let e = edges[i];
        let mut j = i + 1;
        while j < edges.len() && edges[j] == e {
            j += 1;
        }
        let count = j - i;
        unique_edges += 1;
        if count == 1 {
            boundary_edges += 1;
        } else if count > 2 {
            non_manifold_edges += 1;
        }
        i = j;
    }

    let euler_characteristic = vertex_count as i64 - unique_edges as i64 + faces as i64;
    CutTopology {
        vertices: vertex_count,
        edges: unique_edges,
        faces,
        boundary_edges,
        non_manifold_edges,
        euler_characteristic,
    }
}

/// Transforms all 8 corners of a local AABB by `world` and returns the enclosing world AABB.
pub fn world_aabb(bounds: [[f64; 3]; 2], world: DMat4) -> [DVec3; 2] {
    let mut lo = DVec3::splat(f64::INFINITY);
    let mut hi = DVec3::splat(f64::NEG_INFINITY);
    for xi in 0..2 {
        for yi in 0..2 {
            for zi in 0..2 {
                let p =
                    world.transform_point3(DVec3::new(bounds[xi][0], bounds[yi][1], bounds[zi][2]));
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
    }
    [lo, hi]
}

/// Converts selected LOD clusters into a [`RenderScene`] for `cpu_raster::rasterize_cpu`.
pub fn build_render_scene(
    lod: &LodData,
    cluster_ids: &[u32],
    world: DMat4,
    base_color: [f32; 4],
) -> RenderScene {
    let total_tris: usize = cluster_ids
        .iter()
        .map(|&cid| lod.clusters[cid as usize].tri_count as usize)
        .sum();
    let mut triangles = Vec::with_capacity(total_tris);
    let normal_matrix = world.inverse().transpose();

    for &cid in cluster_ids {
        let c = &lod.clusters[cid as usize];
        let start = c.tri_offset as usize;
        let end = start + c.tri_count as usize;
        for t in &lod.triangles[start..end] {
            let pts = t.v.map(|vid| {
                world.transform_point3(DVec3::from_array(lod.vertices[vid as usize].position))
            });
            let normals = t.v.map(|vid| {
                let n = lod.vertices[vid as usize].normal;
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
            triangles.push(RenderTriangle {
                positions: pts,
                prev_positions: pts,
                normals,
                colors: [base_color; 3],
                object_rgb: [200, 200, 200],
                lightmap_uvs: None,
                lightmap_index: None,
            });
        }
    }

    let bounds = world_aabb(lod.bounds, world);

    RenderScene {
        triangles,
        lights: Vec::new(),
        physical_lights: Vec::new(),
        environment: None,
        environment_image: None,
        triangle_surfaces: Vec::new(),
        render_settings: None,
        lightmaps: Vec::new(),
        particles: Vec::new(),
        volumes: Vec::new(),
        bounds,
        object_ids: BTreeMap::new(),
    }
}

/// Rasterizes both the selected cut and full-resolution level 0 via the CPU rasterizer and
/// measures silhouette mismatch pixels (relative to perimeter) and mean normal angle difference.
pub fn compare_cut_vs_full(
    lod: &LodData,
    cut_ids: &[u32],
    camera: &RenderCamera,
    world: DMat4,
    width: u32,
    height: u32,
) -> LodRasterComparison {
    let full_ids: Vec<u32> = lod
        .clusters
        .iter()
        .enumerate()
        .filter(|(_, c)| c.level == 0)
        .map(|(i, _)| i as u32)
        .collect();

    let color = [0.7, 0.7, 0.7, 1.0];
    let full_scene = build_render_scene(lod, &full_ids, world, color);
    let cut_scene = build_render_scene(lod, cut_ids, world, color);

    let full_buf = rasterize_cpu(&full_scene, camera, width, height, RenderPass::Normal);
    let cut_buf = rasterize_cpu(&cut_scene, camera, width, height, RenderPass::Normal);

    let (RasterBuffer::Rgba8 { data: full_d, .. }, RasterBuffer::Rgba8 { data: cut_d, .. }) =
        (full_buf, cut_buf)
    else {
        unreachable!("normal pass always produces RGBA8");
    };

    let w = width as usize;
    let h = height as usize;
    let is_hit = |data: &[u8], idx: usize| -> bool {
        let off = idx * 4;
        data[off] != 0 || data[off + 1] != 0 || data[off + 2] != 0
    };
    let decode_normal = |data: &[u8], idx: usize| -> [f64; 3] {
        let off = idx * 4;
        let nx = (data[off] as f64 / 255.0) * 2.0 - 1.0;
        let ny = (data[off + 1] as f64 / 255.0) * 2.0 - 1.0;
        let nz = (data[off + 2] as f64 / 255.0) * 2.0 - 1.0;
        let len = libm::sqrt(nx * nx + ny * ny + nz * nz);
        if len > 1e-12 {
            [nx / len, ny / len, nz / len]
        } else {
            [0.0, 0.0, 1.0]
        }
    };

    let mut mismatch = 0u64;
    let mut perimeter = 0u64;
    let mut angle_sum_deg = 0.0_f64;
    let mut overlap = 0u64;
    let rad_to_deg = 180.0 / std::f64::consts::PI;

    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let hf = is_hit(&full_d, idx);
            let hc = is_hit(&cut_d, idx);
            if hf != hc {
                mismatch += 1;
            }
            if hf {
                let on_edge = x == 0
                    || y == 0
                    || x + 1 == w
                    || y + 1 == h
                    || !is_hit(&full_d, idx - 1)
                    || !is_hit(&full_d, idx + 1)
                    || !is_hit(&full_d, idx - w)
                    || !is_hit(&full_d, idx + w);
                if on_edge {
                    perimeter += 1;
                }
            }
            if hf && hc {
                let nf = decode_normal(&full_d, idx);
                let nc = decode_normal(&cut_d, idx);
                let dot = (nf[0] * nc[0] + nf[1] * nc[1] + nf[2] * nc[2]).clamp(-1.0, 1.0);
                angle_sum_deg += libm::acos(dot) * rad_to_deg;
                overlap += 1;
            }
        }
    }

    let mean_deg = if overlap > 0 {
        angle_sum_deg / overlap as f64
    } else {
        0.0
    };

    LodRasterComparison {
        width,
        height,
        silhouette_mismatch_pixels: mismatch,
        silhouette_perimeter_pixels: perimeter,
        mean_normal_angle_degrees: mean_deg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::lod::{LodCluster, LodGroup, LodTriangle, LodVertex, NO_INDEX};
    use formora_core::project::AssetId;

    #[test]
    fn review_rotated_world_aabb_does_not_collapse() {
        let lod = LodData {
            cluster_triangles: 32,
            source_mesh_asset: AssetId::of(b"cube"),
            bounds: [[-1.0, -1.0, -1.0], [1.0, 1.0, 1.0]],
            flags: 0,
            level_count: 1,
            vertices: vec![
                LodVertex {
                    position: [-1.0, -1.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                },
                LodVertex {
                    position: [1.0, -1.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [1.0, 0.0],
                },
                LodVertex {
                    position: [1.0, 1.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [1.0, 1.0],
                },
            ],
            groups: Vec::<LodGroup>::new(),
            clusters: vec![LodCluster {
                level: 0,
                self_group: NO_INDEX,
                parent_group: NO_INDEX,
                self_error: 0.0,
                self_sphere: LodSphere {
                    center: [0.0, 0.0, 0.0],
                    radius: 1.8,
                },
                parent_error: f64::INFINITY,
                parent_sphere: LodSphere {
                    center: [0.0, 0.0, 0.0],
                    radius: 1.8,
                },
                tri_offset: 0,
                tri_count: 1,
            }],
            triangles: vec![LodTriangle {
                v: [0, 1, 2],
                material_slot: NO_INDEX,
            }],
        };

        let world = DMat4::from_rotation_z(std::f64::consts::FRAC_PI_4);
        let scene = build_render_scene(&lod, &[0], world, [1.0, 1.0, 1.0, 1.0]);
        let expected = std::f64::consts::SQRT_2;
        assert!(
            (scene.bounds[1].x - expected).abs() < 1e-9
                && (scene.bounds[0].x + expected).abs() < 1e-9,
            "rotated AABB X bounds collapsed: {:?}",
            scene.bounds
        );
        assert!(
            (scene.bounds[1].y - expected).abs() < 1e-9
                && (scene.bounds[0].y + expected).abs() < 1e-9,
            "rotated AABB Y bounds collapsed: {:?}",
            scene.bounds
        );
    }
}
