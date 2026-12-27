//! Layer 1 of the unified rendering core: pure CPU scene extraction and batch planning.
//!
//! Has no GPU dependency and can be compiled and unit-tested under default features.
use crate::cpu_raster::{RenderCamera, RenderScene, ortho_rh_dx};
use formora_core::error::{Code, Error};
use formora_core::evaluated::EvaluatedScene;
use formora_core::operation::Result;
use glam::DVec3;
use std::collections::BTreeMap;
use std::ops::Range;

/// Packed unified vertex uploaded to the GPU (80 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "render", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub struct ExtractedVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub color: [f32; 4],
    pub object_rgb: [f32; 3],
    pub bary: [f32; 3],
    pub uv: [f32; 2],
    pub surface: [f32; 2],
}

/// GPU-ready point light data.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "render", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub struct ExtractedLight {
    pub position: [f32; 4],
    pub color: [f32; 4],
}

/// Pure CPU render packet extracted from an [`EvaluatedScene`] or [`RenderScene`].
#[derive(Debug, Clone)]
pub struct ExtractedScene {
    pub vertices: Vec<ExtractedVertex>,
    pub lights: Vec<ExtractedLight>,
    pub bounds: [DVec3; 2],
    pub object_ids: BTreeMap<String, String>,
    pub triangle_count: usize,
    /// Bound static lightmap textures keyed by entity ID (read in place of dynamic GI).
    pub lightmaps: BTreeMap<String, formora_core::scene::LightmapBinding>,
}

impl ExtractedScene {
    /// Extract directly from an [`EvaluatedScene`].
    pub fn from_evaluated(evaluated: &EvaluatedScene) -> Result<Self> {
        let scene = crate::cpu_raster::prepare_scene(evaluated)?;
        let mut out = Self::from_render_scene(&scene);
        out.lightmaps = evaluated.lightmaps.clone();
        Ok(out)
    }

    /// Returns the bound lightmap for `entity_id`, if static lighting has been baked for it.
    pub fn lightmap_for(&self, entity_id: &str) -> Option<&formora_core::scene::LightmapBinding> {
        self.lightmaps.get(entity_id)
    }

    /// Returns `true` when `entity_id` has a baked lightmap replacing dynamic GI.
    pub fn has_lightmap(&self, entity_id: &str) -> bool {
        self.lightmaps.contains_key(entity_id)
    }

    /// Convert a prepared [`RenderScene`] into a GPU-ready [`ExtractedScene`].
    pub fn from_render_scene(scene: &RenderScene) -> Self {
        Self::from_render_scene_relative(scene, DVec3::ZERO)
    }

    /// Convert a prepared [`RenderScene`] into a camera-relative [`ExtractedScene`] by subtracting
    /// `origin` (typically `camera.position`) in `f64` before casting vertices and lights to `f32`.
    pub fn from_render_scene_relative(scene: &RenderScene, origin: DVec3) -> Self {
        let barys = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let mut vertices = Vec::with_capacity(scene.triangles.len() * 3);
        for tri in &scene.triangles {
            let obj = [
                tri.object_rgb[0] as f32 / 255.0,
                tri.object_rgb[1] as f32 / 255.0,
                tri.object_rgb[2] as f32 / 255.0,
            ];
            for (i, &bary) in barys.iter().enumerate() {
                vertices.push(ExtractedVertex {
                    position: (tri.positions[i] - origin).as_vec3().to_array(),
                    normal: tri.normals[i].as_vec3().to_array(),
                    color: tri.colors[i],
                    object_rgb: obj,
                    bary,
                    uv: [0.0, 0.0],
                    surface: [0.5, 0.0],
                });
            }
        }
        let lights = scene
            .lights
            .iter()
            .map(|l| {
                let p = (l.position - origin).as_vec3();
                ExtractedLight {
                    position: [p.x, p.y, p.z, 1.0],
                    color: [l.color[0], l.color[1], l.color[2], l.intensity],
                }
            })
            .collect();
        Self {
            triangle_count: scene.triangles.len(),
            vertices,
            lights,
            bounds: scene.bounds,
            object_ids: scene.object_ids.clone(),
            lightmaps: BTreeMap::new(),
        }
    }
}

/// Split a triangle-aligned vertex stream into buffer ranges that each fit within `max_buffer_bytes`.
pub fn split_vertex_ranges(
    vertex_count: usize,
    max_buffer_bytes: u64,
    stride_bytes: usize,
) -> Result<Vec<Range<u32>>> {
    let tri_bytes = (stride_bytes as u64).saturating_mul(3);
    if tri_bytes == 0 || max_buffer_bytes < tri_bytes {
        return Err(Error::new(
            Code::RenderFailed,
            "",
            format!(
                "vertex buffer limit ({max_buffer_bytes} bytes) cannot hold one triangle ({tri_bytes} bytes)"
            ),
        ));
    }
    if vertex_count % 3 != 0 {
        return Err(Error::new(
            Code::RenderFailed,
            "",
            "vertex stream must hold whole triangles",
        ));
    }
    let count = u32::try_from(vertex_count).map_err(|_| {
        Error::new(
            Code::LimitExceeded,
            "",
            "vertex count exceeds u32 GPU index range",
        )
    })?;
    let capacity = (max_buffer_bytes / tri_bytes)
        .saturating_mul(3)
        .min(u64::from(u32::MAX)) as u32;
    let mut ranges = Vec::new();
    let mut start = 0u32;
    while start < count {
        let end = count.min(start.saturating_add(capacity));
        ranges.push(start..end);
        start = end;
    }
    Ok(ranges)
}

/// Build an explicit orthographic [`RenderCamera`] looking from `eye` toward `target`.
pub fn build_ortho_camera(
    eye: DVec3,
    target: DVec3,
    up: DVec3,
    view_width: f64,
    view_height: f64,
    near: f64,
    far: f64,
) -> RenderCamera {
    let view = glam::dcamera::rh::view::look_at_mat4(eye, target, up);
    let view_rel = glam::dcamera::rh::view::look_at_mat4(DVec3::ZERO, target - eye, up);
    let projection = ortho_rh_dx(view_width * 0.5, view_height * 0.5, near, far);
    RenderCamera {
        view,
        view_rel,
        projection,
        view_projection: projection * view,
        position: eye,
        near,
        far,
        is_ortho: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Entity, EntityKind, Geometry, Scene, Transform};
    use formora_core::operation::Registry;

    fn cube_scene() -> Scene {
        let mut s = Scene::default();
        s.entities.insert(
            "cube".into(),
            Entity {
                name: "cube".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube {
                        size: [1.0, 1.0, 1.0],
                    },
                    material: None,
                },
            },
        );
        s
    }

    #[test]
    fn cpu_extraction_works_without_gpu() {
        let evaluated = Registry::new().evaluate(&cube_scene()).unwrap();
        let extracted = ExtractedScene::from_evaluated(&evaluated).unwrap();
        assert_eq!(extracted.triangle_count, 12);
        assert_eq!(extracted.vertices.len(), 36);
        assert_eq!(extracted.object_ids.len(), 1);
        assert_eq!(std::mem::size_of::<ExtractedVertex>(), 80);
    }

    #[test]
    fn relative_extraction_preserves_sub_millimeter_precision_at_1e7() {
        let mut s = Scene::default();
        let offset = 10_000_000.0_f64;
        s.entities.insert(
            "far_cube".into(),
            Entity {
                name: "far_cube".into(),
                parent: None,
                transform: Transform {
                    translation: [offset + 0.001, 0.0, 0.0],
                    ..Transform::default()
                },
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube {
                        size: [1.0, 1.0, 1.0],
                    },
                    material: None,
                },
            },
        );
        let evaluated = Registry::new().evaluate(&s).unwrap();
        let render_scene = crate::cpu_raster::prepare_scene(&evaluated).unwrap();
        let cam_pos = DVec3::new(offset, -5.0, 0.0);
        let rel = ExtractedScene::from_render_scene_relative(&render_scene, cam_pos);
        for v in &rel.vertices {
            let x = f64::from(v.position[0]);
            let d_lo = (x - (-0.499)).abs();
            let d_hi = (x - 0.501).abs();
            assert!(
                d_lo.min(d_hi) <= 1e-4,
                "expected cube x near -0.499 or 0.501, got {x}"
            );
        }
    }

    #[test]
    fn split_vertex_ranges_splits_on_triangle_boundaries_and_rejects_bad_inputs() {
        // 36 vertices, stride 80 -> 1 triangle = 240 bytes. Limit 500 -> 2 tris (6 verts) per batch.
        let ranges = split_vertex_ranges(36, 500, 80).unwrap();
        assert_eq!(ranges.len(), 6);
        assert_eq!(ranges[0], 0..6);
        assert_eq!(ranges[5], 30..36);

        assert!(split_vertex_ranges(0, 500, 80).unwrap().is_empty());
        assert!(split_vertex_ranges(3, 100, 80).is_err());
        assert!(split_vertex_ranges(4, 500, 80).is_err());
        assert!(split_vertex_ranges(3, 500, 0).is_err());
    }

    #[test]
    fn build_ortho_camera_matches_ac3_and_ac4_cpu_geometry() {
        let evaluated = Registry::new().evaluate(&cube_scene()).unwrap();
        let scene = crate::cpu_raster::prepare_scene(&evaluated).unwrap();
        let cam_dist = 5.0_f64;
        let cam = build_ortho_camera(
            DVec3::new(0.0, -cam_dist, 0.0),
            DVec3::ZERO,
            DVec3::Z,
            2.0,
            2.0,
            0.1,
            10.0,
        );
        // AC3: 1x1x1 cube, ortho view width 2m, 256x256 -> 16384 +- 256 pixels.
        let id_buf = crate::cpu_raster::rasterize_cpu(
            &scene,
            &cam,
            256,
            256,
            crate::cpu_raster::RenderPass::ObjectId,
        );
        if let crate::cpu_raster::RasterBuffer::Rgba8 { data, .. } = id_buf {
            let count = data
                .chunks_exact(4)
                .filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0)
                .count();
            assert!(
                (count as isize - 16_384).abs() <= 256,
                "expected 16384 +- 256, got {count}"
            );
        } else {
            panic!("expected Rgba8");
        }

        // AC4: depth center pixel == camera_distance - 0.5 (4.5m) within 1e-3 m.
        let depth_buf = crate::cpu_raster::rasterize_cpu(
            &scene,
            &cam,
            256,
            256,
            crate::cpu_raster::RenderPass::Depth,
        );
        if let crate::cpu_raster::RasterBuffer::Gray16 {
            width,
            height,
            data,
        } = depth_buf
        {
            let px = data[((height / 2) * width + (width / 2)) as usize];
            let decoded = cam.near + (px as f64 / 65535.0) * (cam.far - cam.near);
            assert!(
                (decoded - (cam_dist - 0.5)).abs() <= 1e-3,
                "decoded={decoded}, expected={}",
                cam_dist - 0.5
            );
        } else {
            panic!("expected Gray16");
        }
    }
}
