//! Deterministic CPU software rasterizer and shared headless render data structures.
//!
//! Reads only [`EvaluatedScene`] and uses `libm` for transcendental and rounding operations
//! so identical inputs produce bit-identical PNG output across runs on the same platform.
use crate::scene::{EntityKind, Geometry};
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::EvaluatedScene;
use formora_core::operation::Result;
use formora_mesh::surfaces::Surfaces;
use glam::{DMat4, DVec3, DVec4};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Maximum visible triangles rendered by `render.image` and `render.contact_sheet`.
pub const MAX_RENDER_TRIANGLES: usize = 2_000_000;

/// Minimum and maximum image side in pixels.
pub const MIN_IMAGE_SIDE: u32 = 16;
pub const MAX_IMAGE_SIDE: u32 = 8192;

/// Maximum views in a contact sheet.
pub const MAX_CONTACT_SHEET_VIEWS: usize = 16;

/// Render pass (`color`, `unlit`, `depth`, `normal`, `albedo`, `object_id`, `position`, `direct`, `indirect`, `emission`, `wireframe`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RenderPass {
    #[default]
    Color,
    Unlit,
    Depth,
    Normal,
    Albedo,
    ObjectId,
    Position,
    Direct,
    Indirect,
    Emission,
    Wireframe,
}

impl RenderPass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Color => "color",
            Self::Unlit => "unlit",
            Self::Depth => "depth",
            Self::Normal => "normal",
            Self::Albedo => "albedo",
            Self::ObjectId => "object_id",
            Self::Position => "position",
            Self::Direct => "direct",
            Self::Indirect => "indirect",
            Self::Emission => "emission",
            Self::Wireframe => "wireframe",
        }
    }
}

/// Rendering engine selection (`auto`, `cpu`, `gpu`, `path`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RenderEngine {
    #[default]
    Auto,
    Cpu,
    Gpu,
    Path,
}

/// Parsed view specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewSpec {
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
    Iso,
    Camera(String),
}

impl ViewSpec {
    /// Parse a view string (`front`, `back`, `left`, `right`, `top`, `bottom`, `iso`, `camera:<id>`).
    pub fn parse(text: &str, path: &str) -> Result<Self> {
        match text {
            "front" => Ok(Self::Front),
            "back" => Ok(Self::Back),
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "top" => Ok(Self::Top),
            "bottom" => Ok(Self::Bottom),
            "iso" => Ok(Self::Iso),
            _ => {
                if let Some(id) = text.strip_prefix("camera:") {
                    if id.is_empty() {
                        return Err(Error::new(
                            Code::InputInvalid,
                            path,
                            "camera view requires an entity ID after \"camera:\"",
                        )
                        .hint("use camera:<id>, for example camera:main_cam"));
                    }
                    Ok(Self::Camera(id.to_owned()))
                } else {
                    Err(Error::new(
                        Code::InputInvalid,
                        path,
                        format!("unknown view {}", quoted(text)),
                    )
                    .hint("use front, back, left, right, top, bottom, iso, or camera:<id>"))
                }
            }
        }
    }

    /// Canonical name reported in operation results.
    pub fn canonical_name(&self) -> String {
        match self {
            Self::Front => "front".into(),
            Self::Back => "back".into(),
            Self::Left => "left".into(),
            Self::Right => "right".into(),
            Self::Top => "top".into(),
            Self::Bottom => "bottom".into(),
            Self::Iso => "iso".into(),
            Self::Camera(id) => format!("camera:{id}"),
        }
    }
}

/// Deterministic, collision-free non-zero RGB color for a 1-based element index.
pub fn id_to_rgb(index: u32) -> [u8; 3] {
    // 0x9E3779 is odd, so multiplication mod 2^24 is a bijection on 0..2^24
    // and maps every index in 1..2^24 to a distinct non-zero 24-bit RGB.
    let code = index.wrapping_mul(0x9E_3779) & 0x00FF_FFFF;
    let code = if code == 0 { 1 } else { code };
    [
        ((code >> 16) & 0xFF) as u8,
        ((code >> 8) & 0xFF) as u8,
        (code & 0xFF) as u8,
    ]
}

/// Format an RGB triple as `#rrggbb`.
pub fn rgb_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

/// One triangle prepared from an [`EvaluatedScene`].
#[derive(Clone, Copy, Debug)]
pub struct RenderTriangle {
    pub positions: [DVec3; 3],
    pub prev_positions: [DVec3; 3],
    pub normals: [DVec3; 3],
    pub colors: [[f32; 4]; 3],
    pub object_rgb: [u8; 3],
    pub lightmap_uvs: Option<[[f64; 2]; 3]>,
    pub lightmap_index: Option<usize>,
}

/// A visible point light extracted from an [`EvaluatedScene`].
#[derive(Clone, Copy, Debug)]
pub struct RenderLight {
    pub position: DVec3,
    pub color: [f32; 3],
    pub intensity: f32,
}

/// Per-triangle physical surface properties used by real-time GI, SSR, and linear HDR shading.
#[derive(Clone, Copy, Debug)]
pub struct TriangleSurface {
    pub albedo: [f64; 3],
    pub emission: [f64; 3],
    pub roughness: f64,
    pub metallic: f64,
    pub pure_lambert: bool,
}

impl Default for TriangleSurface {
    fn default() -> Self {
        Self {
            albedo: [0.65, 0.68, 0.72],
            emission: [0.0, 0.0, 0.0],
            roughness: 0.8,
            metallic: 0.0,
            pure_lambert: false,
        }
    }
}

/// A particle drawn as a camera-facing point quad or billboard disc.
#[derive(Clone, Copy, Debug)]
pub struct RenderParticle {
    pub position: DVec3,
    pub radius: f64,
    pub color: [f32; 4],
    pub object_rgb: [u8; 3],
    pub is_disc: bool,
}

/// A voxel volume extracted from an [`EvaluatedScene`] for CPU raymarching.
#[derive(Clone, Debug)]
pub struct RenderVolume {
    pub origin: DVec3,
    pub voxel_size: f64,
    pub dims: [u32; 3],
    pub density: Option<Vec<f32>>,
    pub temperature: Option<Vec<f32>>,
    pub flame: Option<Vec<f32>>,
}

/// Everything extracted from an [`EvaluatedScene`] for headless rendering.
#[derive(Debug)]
pub struct RenderScene {
    pub triangles: Vec<RenderTriangle>,
    pub triangle_surfaces: Vec<TriangleSurface>,
    pub lights: Vec<RenderLight>,
    pub physical_lights: Vec<(String, formora_core::lighting::LightDef)>,
    pub environment: Option<formora_core::lighting::EnvironmentDef>,
    pub environment_image: Option<formora_core::image::ImageAsset>,
    pub render_settings: Option<formora_core::scene::RenderSettings>,
    pub particles: Vec<RenderParticle>,
    pub volumes: Vec<RenderVolume>,
    pub bounds: [DVec3; 2],
    pub object_ids: BTreeMap<String, String>,
    /// Decoded linear HDR OpenEXR lightmaps indexed by `RenderTriangle::lightmap_index`.
    pub lightmaps: Vec<crate::exr_io::LinearImage>,
}

/// Build a [`RenderScene`] strictly from an [`EvaluatedScene`].
///
/// Checks empty scene and triangle limits before allocating vertex memory.
pub fn prepare_scene(evaluated: &EvaluatedScene) -> Result<RenderScene> {
    // Build a temporary Scene view of only evaluated meshes/materials so `Surfaces`
    // can tessellate primitives and mesh assets without reading authored entities.
    let mesh_scene = crate::scene::Scene {
        materials: evaluated.materials.clone(),
        mesh_assets: evaluated
            .meshes
            .iter()
            .map(|(id, m)| (id.clone(), m.mesh.clone()))
            .collect(),
        ..crate::scene::Scene::default()
    };

    // Validate referenced mesh assets and count triangles BEFORE allocating vertex buffers.
    for element in evaluated.elements.values() {
        if !element.visible {
            continue;
        }
        if let EntityKind::Mesh {
            geometry: Geometry::Asset { id },
            ..
        } = &element.content
        {
            mesh_scene.mesh(id)?;
        }
    }

    let mut surfaces = Surfaces::new(&mesh_scene);
    let mut total_triangles: usize = evaluated.annotations.len().saturating_mul(12);
    for element in evaluated.elements.values() {
        if !element.visible {
            continue;
        }
        if let EntityKind::Mesh { geometry, .. } = &element.content {
            let count = surfaces
                .triangles(geometry)
                .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?
                .len();
            total_triangles = total_triangles.saturating_add(count);
        }
    }

    let mut volumes = Vec::new();
    for vol in evaluated.volumes.values() {
        if let Some(data) = &vol.data {
            if data.density.is_some() || data.flame.is_some() || data.temperature.is_some() {
                volumes.push(RenderVolume {
                    origin: DVec3::from_array(data.origin),
                    voxel_size: data.voxel_size,
                    dims: data.dims,
                    density: data.density.clone(),
                    temperature: data.temperature.clone(),
                    flame: data.flame.clone(),
                });
            }
        }
    }

    let has_particles = evaluated
        .particles
        .values()
        .any(|p| !p.positions.is_empty());
    if total_triangles == 0 && !has_particles && volumes.is_empty() {
        return Err(Error::new(
            Code::RenderEmptyScene,
            "",
            "the scene has no visible geometry to render",
        )
        .hint("add at least one visible mesh, cube, or plane before rendering"));
    }

    if total_triangles > MAX_RENDER_TRIANGLES {
        return Err(Error::new(
            Code::LimitExceeded,
            "",
            format!(
                "the scene has {total_triangles} triangles and the limit is {MAX_RENDER_TRIANGLES}"
            ),
        )
        .hint("reduce the meshes or the number of copies"));
    }

    let mut triangles = Vec::with_capacity(total_triangles);
    let mut triangle_surfaces = Vec::with_capacity(total_triangles);
    let mut particles = Vec::new();
    let mut lights = Vec::new();
    let mut object_ids = BTreeMap::new();
    let mut next_id: u32 = 1;
    let mut bounds: Option<(DVec3, DVec3)> = None;
    let mut decoded_lightmaps: Vec<crate::exr_io::LinearImage> = Vec::new();
    let mut lightmap_indices: BTreeMap<String, usize> = BTreeMap::new();
    for (tex_id, tex_asset) in &evaluated.textures {
        if let Some(blob) = tex_asset.tiles.get(&formora_core::texture::UDIM_BASE) {
            if let Ok(bytes) = blob.bytes() {
                if let Ok(img) = crate::exr_io::decode_exr(
                    &bytes,
                    std::path::Path::new(tex_id),
                    "lightmaps",
                    64 * 1024 * 1024,
                ) {
                    lightmap_indices.insert(tex_id.clone(), decoded_lightmaps.len());
                    decoded_lightmaps.push(img);
                }
            }
        }
    }

    let mut include_point = |p: DVec3| {
        let (min_b, max_b) = bounds.unwrap_or((p, p));
        bounds = Some((min_b.min(p), max_b.max(p)));
    };

    // Iterate `evaluated.elements` in deterministic BTreeMap key order.
    for (id, element) in &evaluated.elements {
        if !element.visible {
            continue;
        }
        let world = element.world_matrix();
        match &element.content {
            EntityKind::Mesh { geometry, material } => {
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
                let entity_lm = evaluated
                    .lightmaps
                    .get(&element.entity)
                    .or_else(|| evaluated.lightmaps.get(id))
                    .and_then(|binding| {
                        let lm_idx = *lightmap_indices.get(&binding.texture)?;
                        let lm_uvs: Vec<[[f64; 2]; 3]> = match geometry {
                            Geometry::Asset { id: mesh_id } => evaluated
                                .meshes
                                .get(mesh_id)
                                .and_then(|m| {
                                    let (poly, _) = m.mesh.topology().ok()?;
                                    let mut out = Vec::new();
                                    for face in poly.faces() {
                                        let corners: Vec<_> = poly.face_corners(face).collect();
                                        if corners.len() < 3 {
                                            continue;
                                        }
                                        let uv_of = |c| match poly.value(&binding.uv_layer, c) {
                                            Ok(formora_core::mesh::topology::Value::Vec2(uv)) => uv,
                                            _ => [0.0, 0.0],
                                        };
                                        let u0 = uv_of(corners[0]);
                                        for i in 1..(corners.len() - 1) {
                                            out.push([
                                                u0,
                                                uv_of(corners[i]),
                                                uv_of(corners[i + 1]),
                                            ]);
                                        }
                                    }
                                    Some(out)
                                })
                                .unwrap_or_default(),
                            _ => Vec::new(),
                        };
                        Some((lm_idx, lm_uvs))
                    });
                for (ti, tri) in tris.iter().enumerate() {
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
                    let mut surf = TriangleSurface::default();
                    let default_color = match binding {
                        Some(m_id) if evaluated.material_graphs.contains_key(m_id) => {
                            match crate::material_graph::evaluate_material(
                                &evaluated.materials,
                                &evaluated.material_graphs,
                                m_id,
                                &crate::material_graph::EvalContext::default(),
                            ) {
                                Ok(ev) => {
                                    surf = TriangleSurface {
                                        albedo: [
                                            ev.base_color[0].clamp(0.0, 1.0),
                                            ev.base_color[1].clamp(0.0, 1.0),
                                            ev.base_color[2].clamp(0.0, 1.0),
                                        ],
                                        emission: [
                                            ev.emission[0].max(0.0),
                                            ev.emission[1].max(0.0),
                                            ev.emission[2].max(0.0),
                                        ],
                                        roughness: ev.roughness.clamp(0.0, 1.0),
                                        metallic: ev.metallic.clamp(0.0, 1.0),
                                        pure_lambert: ev.metallic <= 1e-9
                                            && ev.ior <= 1.0 + 1e-9
                                            && ev.coat <= 1e-9
                                            && ev.sheen <= 1e-9,
                                    };
                                    [
                                        ev.base_color[0].clamp(0.0, 1.0) as f32,
                                        ev.base_color[1].clamp(0.0, 1.0) as f32,
                                        ev.base_color[2].clamp(0.0, 1.0) as f32,
                                        ev.opacity.clamp(0.0, 1.0) as f32,
                                    ]
                                }
                                Err(_) => match evaluated.materials.get(m_id) {
                                    Some(m) => {
                                        surf = TriangleSurface {
                                            albedo: [
                                                m.base_color[0].clamp(0.0, 1.0),
                                                m.base_color[1].clamp(0.0, 1.0),
                                                m.base_color[2].clamp(0.0, 1.0),
                                            ],
                                            emission: [0.0; 3],
                                            roughness: m.roughness.clamp(0.0, 1.0),
                                            metallic: m.metallic.clamp(0.0, 1.0),
                                            pure_lambert: m.metallic <= 1e-9,
                                        };
                                        m.base_color.map(|v| v as f32)
                                    }
                                    None => [0.65, 0.68, 0.72, 1.0],
                                },
                            }
                        }
                        Some(m_id) => match evaluated.materials.get(m_id) {
                            Some(m) => {
                                surf = TriangleSurface {
                                    albedo: [
                                        m.base_color[0].clamp(0.0, 1.0),
                                        m.base_color[1].clamp(0.0, 1.0),
                                        m.base_color[2].clamp(0.0, 1.0),
                                    ],
                                    emission: [0.0; 3],
                                    roughness: m.roughness.clamp(0.0, 1.0),
                                    metallic: m.metallic.clamp(0.0, 1.0),
                                    pure_lambert: m.metallic <= 1e-9,
                                };
                                m.base_color.map(|v| v as f32)
                            }
                            None => [0.65, 0.68, 0.72, 1.0],
                        },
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
                    let (lightmap_index, lightmap_uvs) = match &entity_lm {
                        Some((idx, uvs)) if ti < uvs.len() => (Some(*idx), Some(uvs[ti])),
                        _ => (None, None),
                    };
                    let prev_world = element
                        .previous_world
                        .as_ref()
                        .map(|rows| DMat4::from_cols_array_2d(rows).transpose());
                    let prev_pts = match prev_world {
                        Some(pm) => tri.points.map(|p| pm.transform_point3(p)),
                        None => pts,
                    };
                    triangles.push(RenderTriangle {
                        positions: pts,
                        prev_positions: prev_pts,
                        normals,
                        colors,
                        object_rgb: rgb,
                        lightmap_uvs,
                        lightmap_index,
                    });
                    triangle_surfaces.push(surf);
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

    // Annotations as small red cubes (do not pollute object_ids unless needed).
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
            triangles.push(RenderTriangle {
                positions: pts,
                prev_positions: pts,
                normals: [flat; 3],
                colors: [[1.0, 0.05, 0.05, 1.0]; 3],
                object_rgb: [0, 0, 0],
                lightmap_uvs: None,
                lightmap_index: None,
            });
            triangle_surfaces.push(TriangleSurface {
                albedo: [1.0, 0.05, 0.05],
                ..TriangleSurface::default()
            });
        }
    }

    // Particles from EvaluatedScene (point, camera-facing billboard disc, or mesh instances).
    for (id, cloud) in &evaluated.particles {
        if cloud.positions.is_empty() {
            continue;
        }
        let rgb = id_to_rgb(next_id);
        next_id = next_id.saturating_add(1);
        let mode = cloud
            .render_mode
            .unwrap_or(formora_core::particles::ParticleRenderMode::Billboard);
        let mesh_tris = if mode == formora_core::particles::ParticleRenderMode::Mesh {
            cloud.mesh_asset.as_deref().and_then(|mid| {
                surfaces
                    .triangles(&Geometry::Asset { id: mid.to_owned() })
                    .ok()
            })
        } else {
            None
        };
        for (idx, pos) in cloud.positions.iter().enumerate() {
            let p = DVec3::from_array(*pos);
            if !p.is_finite() {
                continue;
            }
            let r = cloud
                .radii
                .as_ref()
                .and_then(|rs| rs.get(idx).copied())
                .unwrap_or(formora_core::particles::DEFAULT_PARTICLE_SIZE)
                .max(0.005);
            let color = cloud
                .colors
                .as_ref()
                .and_then(|cs| cs.get(idx).copied())
                .unwrap_or([0.9, 0.85, 0.75, 1.0]);
            include_point(p - DVec3::splat(r));
            include_point(p + DVec3::splat(r));
            if let Some(tris) = &mesh_tris {
                let xform = DMat4::from_scale_rotation_translation(
                    DVec3::splat(r),
                    glam::DQuat::IDENTITY,
                    p,
                );
                for tri in tris.iter() {
                    if triangles.len() >= MAX_RENDER_TRIANGLES {
                        break;
                    }
                    let pts = tri.points.map(|pt| xform.transform_point3(pt));
                    let cross = (pts[1] - pts[0]).cross(pts[2] - pts[0]);
                    let Some(flat) = (cross.length_squared() > 0.0).then(|| cross.normalize())
                    else {
                        continue;
                    };
                    triangles.push(RenderTriangle {
                        positions: pts,
                        prev_positions: pts,
                        normals: [flat; 3],
                        colors: [color; 3],
                        lightmap_uvs: None,
                        lightmap_index: None,
                        object_rgb: rgb,
                    });
                }
            } else {
                particles.push(RenderParticle {
                    position: p,
                    radius: r,
                    color,
                    object_rgb: rgb,
                    is_disc: mode == formora_core::particles::ParticleRenderMode::Billboard,
                });
            }
        }
        object_ids.insert(rgb_hex(rgb), id.clone());
    }

    for vol in &volumes {
        let extent = DVec3::new(
            vol.dims[0] as f64 * vol.voxel_size,
            vol.dims[1] as f64 * vol.voxel_size,
            vol.dims[2] as f64 * vol.voxel_size,
        );
        include_point(vol.origin);
        include_point(vol.origin + extent);
    }

    let Some((min_b, max_b)) = bounds else {
        return Err(Error::new(
            Code::RenderEmptyScene,
            "",
            "the scene has no visible geometry to render",
        )
        .hint("add at least one visible mesh, cube, or plane before rendering"));
    };

    let physical_lights: Vec<(String, formora_core::lighting::LightDef)> = evaluated
        .lights
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let environment = evaluated.environment.clone();
    let environment_image = evaluated.environment_image.clone();

    Ok(RenderScene {
        triangles,
        triangle_surfaces,
        lights,
        physical_lights,
        environment,
        environment_image,
        render_settings: evaluated.render_settings.clone(),
        particles,
        volumes,
        bounds: [min_b, max_b],
        object_ids,
        lightmaps: decoded_lightmaps,
    })
}

/// Camera parameters for rendering one view.
#[derive(Clone, Copy, Debug)]
pub struct RenderCamera {
    pub view: DMat4,
    /// Rotation-only (zero-translation) view matrix used with camera-relative vertex positions.
    pub view_rel: DMat4,
    pub projection: DMat4,
    pub view_projection: DMat4,
    pub position: DVec3,
    pub near: f64,
    pub far: f64,
    pub is_ortho: bool,
}

impl RenderCamera {
    /// Returns an equivalent camera positioned at `DVec3::ZERO` for camera-relative `f64 -> f32` rendering.
    pub fn relative(&self) -> Self {
        Self {
            view: self.view_rel,
            view_rel: self.view_rel,
            projection: self.projection,
            view_projection: self.projection * self.view_rel,
            position: DVec3::ZERO,
            near: self.near,
            far: self.far,
            is_ortho: self.is_ortho,
        }
    }
}

/// Right-handed DirectX [0, 1] orthographic projection matrix.
pub(crate) fn ortho_rh_dx(half_w: f64, half_h: f64, near: f64, far: f64) -> DMat4 {
    let inv_depth = 1.0 / (far - near);
    DMat4::from_cols(
        DVec4::new(1.0 / half_w, 0.0, 0.0, 0.0),
        DVec4::new(0.0, 1.0 / half_h, 0.0, 0.0),
        DVec4::new(0.0, 0.0, -inv_depth, 0.0),
        DVec4::new(0.0, 0.0, -near * inv_depth, 1.0),
    )
}

/// Build a [`RenderCamera`] for a named auto-framed view or `camera:<id>`.
pub fn build_camera(
    evaluated: &EvaluatedScene,
    bounds: [DVec3; 2],
    view_spec: &ViewSpec,
    width: u32,
    height: u32,
    path: &str,
) -> Result<RenderCamera> {
    let aspect = width as f64 / height as f64;
    if let ViewSpec::Camera(id) = view_spec {
        let Some(element) = evaluated.elements.get(id) else {
            return Err(Error::new(
                Code::CameraNotFound,
                path,
                format!("camera entity {} does not exist", quoted(id)),
            ));
        };
        let EntityKind::Camera {
            vertical_fov_degrees,
            near,
            far,
        } = element.content
        else {
            return Err(Error::new(
                Code::InputInvalid,
                path,
                format!("entity {} is not a camera", quoted(id)),
            ));
        };
        let world = element.world_matrix();
        let view = world.inverse();
        let mut world_rel = world;
        world_rel.w_axis = DVec4::W;
        let view_rel = world_rel.inverse();
        let position = world.transform_point3(DVec3::ZERO);
        let fov = vertical_fov_degrees.to_radians();
        let projection = glam::dcamera::rh::proj::directx::perspective(fov, aspect, near, far);
        let view_projection = projection * view;
        if !view_projection.is_finite() || !view_projection.as_mat4().is_finite() {
            return Err(Error::new(
                Code::SceneInvalid,
                path,
                "camera transform exceeds render range",
            ));
        }
        return Ok(RenderCamera {
            view,
            view_rel,
            projection,
            view_projection,
            position,
            near,
            far,
            is_ortho: false,
        });
    }

    // Named orthographic views (right-handed, Z up).
    let (forward, world_up) = match view_spec {
        ViewSpec::Front => (DVec3::new(0.0, 1.0, 0.0), DVec3::Z),
        ViewSpec::Back => (DVec3::new(0.0, -1.0, 0.0), DVec3::Z),
        ViewSpec::Right => (DVec3::new(-1.0, 0.0, 0.0), DVec3::Z),
        ViewSpec::Left => (DVec3::new(1.0, 0.0, 0.0), DVec3::Z),
        ViewSpec::Top => (DVec3::new(0.0, 0.0, -1.0), DVec3::Y),
        ViewSpec::Bottom => (DVec3::new(0.0, 0.0, 1.0), -DVec3::Y),
        ViewSpec::Iso => {
            let f = DVec3::new(-1.0, 1.0, -1.0);
            let len = libm::sqrt(f.length_squared());
            (f / len, DVec3::Z)
        }
        ViewSpec::Camera(_) => unreachable!(),
    };

    let right_raw = forward.cross(world_up);
    let right = right_raw / libm::sqrt(right_raw.length_squared());
    let up = right.cross(forward);

    let center = (bounds[0] + bounds[1]) * 0.5;
    let mut half_w = 0.0_f64;
    let mut half_h = 0.0_f64;
    let mut min_w = f64::INFINITY;
    let mut max_w = f64::NEG_INFINITY;

    for xi in 0..2 {
        for yi in 0..2 {
            for zi in 0..2 {
                let corner = DVec3::new(bounds[xi].x, bounds[yi].y, bounds[zi].z);
                let rel = corner - center;
                half_w = half_w.max(rel.dot(right).abs());
                half_h = half_h.max(rel.dot(up).abs());
                let w = rel.dot(forward);
                min_w = min_w.min(w);
                max_w = max_w.max(w);
            }
        }
    }

    // 10% margin around projected bounding box, aspect-matched.
    let padded_w = half_w.max(1e-4) * 1.1;
    let padded_h = half_h.max(1e-4) * 1.1;
    let ortho_half_w = padded_w.max(padded_h * aspect);
    let ortho_half_h = padded_h.max(padded_w / aspect);

    let half_depth = ((max_w - min_w) * 0.5).max(0.5);
    let depth_pad = half_depth.max(ortho_half_w).max(ortho_half_h) * 0.1 + 0.1;
    let eye_dist = half_depth + depth_pad + 1.0;
    let position = center - forward * eye_dist;
    let near = (eye_dist + min_w - depth_pad).max(0.01);
    let far = (eye_dist + max_w + depth_pad).max(near + 0.01);

    let view = glam::dcamera::rh::view::look_at_mat4(position, center, up);
    let view_rel = glam::dcamera::rh::view::look_at_mat4(DVec3::ZERO, forward, up);
    let projection = ortho_rh_dx(ortho_half_w, ortho_half_h, near, far);
    let view_projection = projection * view;
    if !view_projection.is_finite() || !view_projection.as_mat4().is_finite() {
        return Err(Error::new(
            Code::SceneInvalid,
            path,
            "scene bounds exceed render range",
        ));
    }

    Ok(RenderCamera {
        view,
        view_rel,
        projection,
        view_projection,
        position,
        near,
        far,
        is_ortho: true,
    })
}

/// Output pixel buffer (either 8-bit RGBA or 16-bit grayscale for depth).
#[derive(Clone)]
pub enum RasterBuffer {
    Rgba8 {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    Gray16 {
        width: u32,
        height: u32,
        data: Vec<u16>,
    },
}

impl RasterBuffer {
    /// Allocate a blank canvas with the background color of `pass`.
    pub fn blank(width: u32, height: u32, pass: RenderPass) -> Self {
        let count = (width as usize) * (height as usize);
        match pass {
            RenderPass::Depth => Self::Gray16 {
                width,
                height,
                data: vec![u16::MAX; count],
            },
            RenderPass::Color | RenderPass::Unlit => {
                let mut data = vec![0u8; count * 4];
                for px in data.chunks_exact_mut(4) {
                    px.copy_from_slice(&[30, 34, 42, 255]);
                }
                Self::Rgba8 {
                    width,
                    height,
                    data,
                }
            }
            RenderPass::Wireframe => {
                let mut data = vec![0u8; count * 4];
                for px in data.chunks_exact_mut(4) {
                    px.copy_from_slice(&[18, 20, 26, 255]);
                }
                Self::Rgba8 {
                    width,
                    height,
                    data,
                }
            }
            RenderPass::Normal
            | RenderPass::ObjectId
            | RenderPass::Albedo
            | RenderPass::Position
            | RenderPass::Direct
            | RenderPass::Indirect
            | RenderPass::Emission => {
                let mut data = vec![0u8; count * 4];
                for px in data.chunks_exact_mut(4) {
                    px.copy_from_slice(&[0, 0, 0, 255]);
                }
                Self::Rgba8 {
                    width,
                    height,
                    data,
                }
            }
        }
    }

    /// Copy `self` into `dst` at `(dst_x, dst_y)`.
    pub fn blit_into(&self, dst: &mut Self, dst_x: u32, dst_y: u32) {
        match (self, dst) {
            (
                Self::Rgba8 {
                    width: sw,
                    height: sh,
                    data: sdata,
                },
                Self::Rgba8 {
                    width: dw,
                    data: ddata,
                    ..
                },
            ) => {
                let row_bytes = (*sw as usize) * 4;
                for y in 0..*sh {
                    let s_off = (y as usize) * row_bytes;
                    let d_off = (((dst_y + y) as usize) * (*dw as usize) + (dst_x as usize)) * 4;
                    ddata[d_off..d_off + row_bytes]
                        .copy_from_slice(&sdata[s_off..s_off + row_bytes]);
                }
            }
            (
                Self::Gray16 {
                    width: sw,
                    height: sh,
                    data: sdata,
                },
                Self::Gray16 {
                    width: dw,
                    data: ddata,
                    ..
                },
            ) => {
                let row_len = *sw as usize;
                for y in 0..*sh {
                    let s_off = (y as usize) * row_len;
                    let d_off = ((dst_y + y) as usize) * (*dw as usize) + (dst_x as usize);
                    ddata[d_off..d_off + row_len].copy_from_slice(&sdata[s_off..s_off + row_len]);
                }
            }
            _ => unreachable!("contact sheet cells share one pass format"),
        }
    }

    /// Encode this buffer as PNG bytes in memory.
    pub fn encode_png(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.encode_png_to(&mut out)?;
        Ok(out)
    }

    /// Encode this buffer to a PNG file on disk.
    pub fn write_png(&self, path: &Path) -> Result<()> {
        let file = std::fs::File::create(path).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("cannot write {}: {e}", path.display()),
            )
        })?;
        self.encode_png_to(std::io::BufWriter::new(file))
    }

    fn encode_png_to<W: std::io::Write>(&self, out: W) -> Result<()> {
        match self {
            Self::Rgba8 {
                width,
                height,
                data,
            } => {
                let mut encoder = png::Encoder::new(out, *width, *height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder
                    .write_header()
                    .map_err(|e| Error::new(Code::RenderFailed, "/output", e.to_string()))?;
                writer
                    .write_image_data(data)
                    .map_err(|e| Error::new(Code::RenderFailed, "/output", e.to_string()))?;
                writer
                    .finish()
                    .map_err(|e| Error::new(Code::RenderFailed, "/output", e.to_string()))?;
            }
            Self::Gray16 {
                width,
                height,
                data,
            } => {
                let mut bytes = Vec::with_capacity(data.len() * 2);
                for &v in data {
                    bytes.extend_from_slice(&v.to_be_bytes());
                }
                let mut encoder = png::Encoder::new(out, *width, *height);
                encoder.set_color(png::ColorType::Grayscale);
                encoder.set_depth(png::BitDepth::Sixteen);
                let mut writer = encoder
                    .write_header()
                    .map_err(|e| Error::new(Code::RenderFailed, "/output", e.to_string()))?;
                writer
                    .write_image_data(&bytes)
                    .map_err(|e| Error::new(Code::RenderFailed, "/output", e.to_string()))?;
                writer
                    .finish()
                    .map_err(|e| Error::new(Code::RenderFailed, "/output", e.to_string()))?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ClipVert {
    clip: DVec4,
    world_pos: DVec3,
    world_normal: DVec3,
    color: [f32; 4],
    z_cam: f64,
    lm_uv: [f64; 2],
}

impl ClipVert {
    fn lerp(a: Self, b: Self, t: f64) -> Self {
        let tf = t as f32;
        Self {
            clip: a.clip.lerp(b.clip, t),
            world_pos: a.world_pos.lerp(b.world_pos, t),
            world_normal: a.world_normal.lerp(b.world_normal, t),
            color: [
                a.color[0] + (b.color[0] - a.color[0]) * tf,
                a.color[1] + (b.color[1] - a.color[1]) * tf,
                a.color[2] + (b.color[2] - a.color[2]) * tf,
                a.color[3] + (b.color[3] - a.color[3]) * tf,
            ],
            z_cam: a.z_cam + (b.z_cam - a.z_cam) * t,
            lm_uv: [
                a.lm_uv[0] + (b.lm_uv[0] - a.lm_uv[0]) * t,
                a.lm_uv[1] + (b.lm_uv[1] - a.lm_uv[1]) * t,
            ],
        }
    }
}

/// Clip a triangle against `clip.z >= 0.0` (the DirectX near plane) so perspective divide is safe.
fn clip_near(verts: [ClipVert; 3]) -> ([ClipVert; 4], usize) {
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
                out[count] = ClipVert::lerp(a, b, t);
                count += 1;
            }
        }
    }
    (out, count)
}

fn linear_to_srgb_u8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * libm::powf(c, 1.0 / 2.4) - 0.055
    };
    libm::roundf(s.clamp(0.0, 1.0) * 255.0) as u8
}

#[inline]
fn edge_fn(ax: f64, ay: f64, bx: f64, by: f64, px: f64, py: f64) -> f64 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

#[inline]
fn is_top_left(ax: f64, ay: f64, bx: f64, by: f64) -> bool {
    let dy = by - ay;
    dy < 0.0 || (dy == 0.0 && bx > ax)
}

/// Rasterize `scene` from `camera` on the CPU into an unclamped linear HDR frame
/// containing linear color, linear camera-space depth (metres), and screen-space velocity (px/frame).
///
/// `jitter_px` offsets the pixel sample position `(x + 0.5 + jx, y + 0.5 + jy)` for stateless
/// Halton `(2, 3)` TAA accumulation.
pub fn rasterize_hdr_cpu(
    scene: &RenderScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    jitter_px: (f64, f64),
) -> crate::postfx::HdrFrame {
    let count = (width as usize) * (height as usize);
    let bg = [0.012_98_f32, 0.015_99_f32, 0.023_15_f32, 1.0_f32];
    let mut color = vec![bg; count];
    let mut depth = vec![f32::INFINITY; count];
    let mut velocity = vec![[0.0_f32, 0.0_f32]; count];
    let mut depth_buf = vec![1.0_f32; count];

    let w_f = width as f64;
    let h_f = height as f64;

    let raw_dir = DVec3::new(0.4, -0.6, 0.7);
    let fixed_light = raw_dir / libm::sqrt(raw_dir.length_squared());

    let use_physical_lighting = !scene.physical_lights.is_empty() || scene.environment.is_some();
    let physical_shadows = if use_physical_lighting {
        crate::lighting::shadows::build_shadow_maps(
            &scene.physical_lights,
            &scene.triangles,
            scene.bounds,
        )
    } else {
        Vec::new()
    };
    let physical_env_sh = if use_physical_lighting {
        scene.environment.as_ref().map(|env| {
            crate::lighting::build_environment_map(env, scene.environment_image.as_ref())
                .build_sh_irradiance()
        })
    } else {
        None
    };

    let project_to_px = |p: DVec3| -> Option<(f64, f64)> {
        let clip = camera.view_projection * DVec4::new(p.x, p.y, p.z, 1.0);
        if clip.w <= 1e-7 || !clip.is_finite() {
            return None;
        }
        let inv_w = 1.0 / clip.w;
        Some((
            (clip.x * inv_w * 0.5 + 0.5) * w_f,
            (0.5 - clip.y * inv_w * 0.5) * h_f,
        ))
    };

    for tri in &scene.triangles {
        let has_motion =
            (0..3).any(|i| (tri.positions[i] - tri.prev_positions[i]).length_squared() > 1e-18);
        let cv = [0, 1, 2].map(|i| {
            let pos = tri.positions[i];
            let p4 = DVec4::new(pos.x, pos.y, pos.z, 1.0);
            let clip = camera.view_projection * p4;
            let view_pos = camera.view * p4;
            ClipVert {
                clip,
                world_pos: pos,
                world_normal: tri.normals[i],
                color: tri.colors[i],
                z_cam: -view_pos.z,
                lm_uv: tri.lightmap_uvs.map(|uvs| uvs[i]).unwrap_or([0.0, 0.0]),
            }
        });

        let (clipped, tri_count) = clip_near(cv);
        if tri_count < 3 {
            continue;
        }
        let sub_tris: &[(usize, usize, usize)] = if tri_count == 3 {
            &[(0, 1, 2)]
        } else {
            &[(0, 1, 2), (0, 2, 3)]
        };

        let tri_vel = if has_motion {
            let mut sum = [0.0_f64; 2];
            let mut valid = 0_u32;
            for i in 0..3 {
                if let (Some(curr_px), Some(prev_px)) = (
                    project_to_px(tri.positions[i]),
                    project_to_px(tri.prev_positions[i]),
                ) {
                    sum[0] += curr_px.0 - prev_px.0;
                    sum[1] += curr_px.1 - prev_px.1;
                    valid += 1;
                }
            }
            if valid > 0 {
                let inv = 1.0 / f64::from(valid);
                [(sum[0] * inv) as f32, (sum[1] * inv) as f32]
            } else {
                [0.0_f32, 0.0_f32]
            }
        } else {
            [0.0_f32, 0.0_f32]
        };

        for &(i0, i1, i2) in sub_tris {
            let v0 = clipped[i0];
            let v1 = clipped[i1];
            let v2 = clipped[i2];

            if v0.clip.w <= 1e-7 || v1.clip.w <= 1e-7 || v2.clip.w <= 1e-7 {
                continue;
            }
            let inv_w0 = 1.0 / v0.clip.w;
            let inv_w1 = 1.0 / v1.clip.w;
            let inv_w2 = 1.0 / v2.clip.w;

            let sx0 = (v0.clip.x * inv_w0 * 0.5 + 0.5) * w_f;
            let sy0 = (0.5 - v0.clip.y * inv_w0 * 0.5) * h_f;
            let sz0 = v0.clip.z * inv_w0;

            let sx1 = (v1.clip.x * inv_w1 * 0.5 + 0.5) * w_f;
            let sy1 = (0.5 - v1.clip.y * inv_w1 * 0.5) * h_f;
            let sz1 = v1.clip.z * inv_w1;

            let sx2 = (v2.clip.x * inv_w2 * 0.5 + 0.5) * w_f;
            let sy2 = (0.5 - v2.clip.y * inv_w2 * 0.5) * h_f;
            let sz2 = v2.clip.z * inv_w2;

            let raw_area = edge_fn(sx0, sy0, sx1, sy1, sx2, sy2);
            if raw_area.abs() < 1e-12 || !raw_area.is_finite() {
                continue;
            }
            let front_facing = raw_area > 0.0;
            let (ax, ay, az, aw, va, bx, by, bz, bw, vb, cx, cy, cz, cw, vc, area) = if front_facing
            {
                (
                    sx0, sy0, sz0, inv_w0, v0, sx1, sy1, sz1, inv_w1, v1, sx2, sy2, sz2, inv_w2,
                    v2, raw_area,
                )
            } else {
                (
                    sx0, sy0, sz0, inv_w0, v0, sx2, sy2, sz2, inv_w2, v2, sx1, sy1, sz1, inv_w1,
                    v1, -raw_area,
                )
            };

            let min_x = libm::floor(ax.min(bx).min(cx) - jitter_px.0.abs() - 1.0).max(0.0) as i64;
            let max_x =
                libm::ceil(ax.max(bx).max(cx) + jitter_px.0.abs() + 1.0).min(w_f - 1.0) as i64;
            let min_y = libm::floor(ay.min(by).min(cy) - jitter_px.1.abs() - 1.0).max(0.0) as i64;
            let max_y =
                libm::ceil(ay.max(by).max(cy) + jitter_px.1.abs() + 1.0).min(h_f - 1.0) as i64;
            if min_x > max_x || min_y > max_y {
                continue;
            }

            let inv_area = 1.0 / area;
            let tl_bc = is_top_left(bx, by, cx, cy);
            let tl_ca = is_top_left(cx, cy, ax, ay);
            let tl_ab = is_top_left(ax, ay, bx, by);

            for py_i in min_y..=max_y {
                let py = py_i as f64 + 0.5 + jitter_px.1;
                let row_off = (py_i as usize) * (width as usize);
                for px_i in min_x..=max_x {
                    let px = px_i as f64 + 0.5 + jitter_px.0;
                    let e0 = edge_fn(bx, by, cx, cy, px, py);
                    if e0 < 0.0 || (e0 == 0.0 && !tl_bc) {
                        continue;
                    }
                    let e1 = edge_fn(cx, cy, ax, ay, px, py);
                    if e1 < 0.0 || (e1 == 0.0 && !tl_ca) {
                        continue;
                    }
                    let e2 = edge_fn(ax, ay, bx, by, px, py);
                    if e2 < 0.0 || (e2 == 0.0 && !tl_ab) {
                        continue;
                    }

                    let b0 = e0 * inv_area;
                    let b1 = e1 * inv_area;
                    let b2 = e2 * inv_area;

                    let z_ndc = (b0 * az + b1 * bz + b2 * cz) as f32;
                    if !(0.0..=1.0).contains(&z_ndc) {
                        continue;
                    }
                    let idx = row_off + (px_i as usize);
                    if z_ndc >= depth_buf[idx] {
                        continue;
                    }
                    depth_buf[idx] = z_ndc;

                    let (p0, p1, p2) = if camera.is_ortho {
                        (b0, b1, b2)
                    } else {
                        let q0 = b0 * aw;
                        let q1 = b1 * bw;
                        let q2 = b2 * cw;
                        let inv = 1.0 / (q0 + q1 + q2);
                        (q0 * inv, q1 * inv, q2 * inv)
                    };
                    let z_cam = (p0 * va.z_cam + p1 * vb.z_cam + p2 * vc.z_cam) as f32;
                    depth[idx] = z_cam;
                    velocity[idx] = tri_vel;

                    let p0f = p0 as f32;
                    let p1f = p1 as f32;
                    let p2f = p2 as f32;
                    let base = [
                        va.color[0] * p0f + vb.color[0] * p1f + vc.color[0] * p2f,
                        va.color[1] * p0f + vb.color[1] * p1f + vc.color[1] * p2f,
                        va.color[2] * p0f + vb.color[2] * p1f + vc.color[2] * p2f,
                    ];

                    let mut n = va.world_normal * p0 + vb.world_normal * p1 + vc.world_normal * p2;
                    let len = libm::sqrt(n.length_squared());
                    if len > 1e-12 {
                        n /= len;
                    }
                    if !front_facing {
                        n = -n;
                    }
                    let rgb = if use_physical_lighting {
                        let world_pos = va.world_pos * p0 + vb.world_pos * p1 + vc.world_pos * p2;
                        let albedo = [
                            base[0].clamp(0.0, 1.0) as f64,
                            base[1].clamp(0.0, 1.0) as f64,
                            base[2].clamp(0.0, 1.0) as f64,
                        ];
                        crate::lighting::shade_surface_linear(
                            world_pos,
                            n,
                            albedo,
                            &scene.physical_lights,
                            &physical_shadows,
                            physical_env_sh.as_ref(),
                        )
                    } else if scene.lights.is_empty() {
                        let ndl = n.dot(fixed_light).max(0.0) as f32;
                        let shade = 0.25 + 0.75 * ndl;
                        [base[0] * shade, base[1] * shade, base[2] * shade]
                    } else {
                        let world_pos = va.world_pos * p0 + vb.world_pos * p1 + vc.world_pos * p2;
                        let mut acc = [base[0] * 0.18, base[1] * 0.18, base[2] * 0.18];
                        for light in &scene.lights {
                            let to_l = light.position - world_pos;
                            let dist_sq = to_l.length_squared();
                            let dist = libm::sqrt(dist_sq).max(1e-6);
                            let l_dir = to_l / dist;
                            let ndl = n.dot(l_dir).max(0.0) as f32;
                            let atten = light.intensity / (1.0 + 0.02 * (dist_sq as f32));
                            for c in 0..3 {
                                acc[c] += base[c] * ndl * light.color[c] * atten;
                            }
                        }
                        acc
                    };

                    color[idx] = [rgb[0], rgb[1], rgb[2], 1.0];
                }
            }
        }
    }

    crate::postfx::HdrFrame {
        width,
        height,
        color,
        depth,
        velocity,
    }
}

fn expand_particles_for_camera(
    particles: &[RenderParticle],
    camera: &RenderCamera,
) -> Vec<RenderTriangle> {
    if particles.is_empty() {
        return Vec::new();
    }
    let v = camera.view;
    let right_raw = DVec3::new(v.x_axis.x, v.y_axis.x, v.z_axis.x);
    let up_raw = DVec3::new(v.x_axis.y, v.y_axis.y, v.z_axis.y);
    let back_raw = DVec3::new(v.x_axis.z, v.y_axis.z, v.z_axis.z);
    let right = right_raw / libm::sqrt(right_raw.length_squared()).max(1e-12);
    let up = up_raw / libm::sqrt(up_raw.length_squared()).max(1e-12);
    let normal = back_raw / libm::sqrt(back_raw.length_squared()).max(1e-12);

    const DISC_SIDES: usize = 8;
    let mut out = Vec::with_capacity(particles.len() * 4);
    for p in particles {
        if out.len() >= MAX_RENDER_TRIANGLES {
            break;
        }
        let r = p.radius;
        if p.is_disc {
            for s in 0..DISC_SIDES {
                let a0 = (s as f64) * std::f64::consts::TAU / (DISC_SIDES as f64);
                let a1 = ((s + 1) as f64) * std::f64::consts::TAU / (DISC_SIDES as f64);
                let p1 = p.position + (right * libm::cos(a0) + up * libm::sin(a0)) * r;
                let p2 = p.position + (right * libm::cos(a1) + up * libm::sin(a1)) * r;
                out.push(RenderTriangle {
                    positions: [p.position, p1, p2],
                    prev_positions: [p.position, p1, p2],
                    normals: [normal; 3],
                    colors: [p.color; 3],
                    lightmap_uvs: None,
                    lightmap_index: None,
                    object_rgb: p.object_rgb,
                });
            }
        } else {
            let bl = p.position - right * r - up * r;
            let br = p.position + right * r - up * r;
            let tr = p.position + right * r + up * r;
            let tl = p.position - right * r + up * r;
            out.push(RenderTriangle {
                positions: [bl, br, tr],
                prev_positions: [bl, br, tr],
                normals: [normal; 3],
                colors: [p.color; 3],
                lightmap_uvs: None,
                lightmap_index: None,
                object_rgb: p.object_rgb,
            });
            out.push(RenderTriangle {
                positions: [bl, tr, tl],
                prev_positions: [bl, tr, tl],
                normals: [normal; 3],
                colors: [p.color; 3],
                lightmap_uvs: None,
                lightmap_index: None,
                object_rgb: p.object_rgb,
            });
        }
    }
    out
}

/// Rasterize `scene` from `camera` on the CPU for any [`RenderPass`].
pub fn rasterize_cpu(
    scene: &RenderScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    pass: RenderPass,
) -> RasterBuffer {
    let mut buffer = RasterBuffer::blank(width, height, pass);
    let mut depth_buf = vec![1.0_f32; (width as usize) * (height as usize)];

    let w_f = width as f64;
    let h_f = height as f64;
    let inv_depth_range = 1.0 / (camera.far - camera.near);

    // Fixed directional light for `color` pass when no scene lights are present.
    let raw_dir = DVec3::new(0.4, -0.6, 0.7);
    let fixed_light = raw_dir / libm::sqrt(raw_dir.length_squared());

    let rel_cam = camera.relative();
    let use_physical_lighting = pass == RenderPass::Color
        && (!scene.physical_lights.is_empty() || scene.environment.is_some());
    let physical_shadows = if use_physical_lighting {
        crate::lighting::shadows::build_shadow_maps(
            &scene.physical_lights,
            &scene.triangles,
            scene.bounds,
        )
    } else {
        Vec::new()
    };
    let physical_env_sh = if use_physical_lighting {
        scene.environment.as_ref().map(|env| {
            crate::lighting::build_environment_map(env, scene.environment_image.as_ref())
                .build_sh_irradiance()
        })
    } else {
        None
    };
    // Expand camera-facing billboard discs and point quads alongside static triangles.
    let expanded_particles = expand_particles_for_camera(&scene.particles, camera);
    for tri in scene.triangles.iter().chain(expanded_particles.iter()) {
        let cv = [0, 1, 2].map(|i| {
            let pos = tri.positions[i] - camera.position;
            let p4 = DVec4::new(pos.x, pos.y, pos.z, 1.0);
            let clip = rel_cam.view_projection * p4;
            let view_pos = rel_cam.view * p4;
            ClipVert {
                clip,
                world_pos: pos,
                world_normal: tri.normals[i],
                color: tri.colors[i],
                z_cam: -view_pos.z,
                lm_uv: tri.lightmap_uvs.map_or([0.0, 0.0], |uvs| uvs[i]),
            }
        });

        let (clipped, count) = clip_near(cv);
        if count < 3 {
            continue;
        }
        let sub_tris: &[(usize, usize, usize)] = if count == 3 {
            &[(0, 1, 2)]
        } else {
            &[(0, 1, 2), (0, 2, 3)]
        };

        for &(i0, i1, i2) in sub_tris {
            let v0 = clipped[i0];
            let v1 = clipped[i1];
            let v2 = clipped[i2];

            if v0.clip.w <= 1e-7 || v1.clip.w <= 1e-7 || v2.clip.w <= 1e-7 {
                continue;
            }
            let inv_w0 = 1.0 / v0.clip.w;
            let inv_w1 = 1.0 / v1.clip.w;
            let inv_w2 = 1.0 / v2.clip.w;

            let ndc0 = v0.clip.truncate() * inv_w0;
            let ndc1 = v1.clip.truncate() * inv_w1;
            let ndc2 = v2.clip.truncate() * inv_w2;

            let sx0 = (ndc0.x * 0.5 + 0.5) * w_f;
            let sy0 = (0.5 - ndc0.y * 0.5) * h_f;
            let sx1 = (ndc1.x * 0.5 + 0.5) * w_f;
            let sy1 = (0.5 - ndc1.y * 0.5) * h_f;
            let sx2 = (ndc2.x * 0.5 + 0.5) * w_f;
            let sy2 = (0.5 - ndc2.y * 0.5) * h_f;

            let mut area = edge_fn(sx0, sy0, sx1, sy1, sx2, sy2);
            if area.abs() < 1e-9 {
                continue;
            }

            // Normalize winding to positive area so double-sided geometry rasterizes cleanly.
            let ((ax, ay, az, aw, va), (bx, by, bz, bw, vb), (cx, cy, cz, cw, vc), front_facing) =
                if area > 0.0 {
                    (
                        (sx0, sy0, ndc0.z, inv_w0, v0),
                        (sx1, sy1, ndc1.z, inv_w1, v1),
                        (sx2, sy2, ndc2.z, inv_w2, v2),
                        true,
                    )
                } else {
                    area = -area;
                    (
                        (sx0, sy0, ndc0.z, inv_w0, v0),
                        (sx2, sy2, ndc2.z, inv_w2, v2),
                        (sx1, sy1, ndc1.z, inv_w1, v1),
                        false,
                    )
                };

            let min_x = libm::floor(ax.min(bx).min(cx)).max(0.0) as i64;
            let max_x = libm::ceil(ax.max(bx).max(cx)).min(w_f - 1.0) as i64;
            let min_y = libm::floor(ay.min(by).min(cy)).max(0.0) as i64;
            let max_y = libm::ceil(ay.max(by).max(cy)).min(h_f - 1.0) as i64;
            if min_x > max_x || min_y > max_y {
                continue;
            }

            let inv_area = 1.0 / area;
            let tl_bc = is_top_left(bx, by, cx, cy);
            let tl_ca = is_top_left(cx, cy, ax, ay);
            let tl_ab = is_top_left(ax, ay, bx, by);

            // Edge lengths in pixels for wireframe pass.
            let edge_bc_len = if pass == RenderPass::Wireframe {
                libm::sqrt((cx - bx) * (cx - bx) + (cy - by) * (cy - by)).max(1e-6)
            } else {
                1.0
            };
            let edge_ca_len = if pass == RenderPass::Wireframe {
                libm::sqrt((ax - cx) * (ax - cx) + (ay - cy) * (ay - cy)).max(1e-6)
            } else {
                1.0
            };
            let edge_ab_len = if pass == RenderPass::Wireframe {
                libm::sqrt((bx - ax) * (bx - ax) + (by - ay) * (by - ay)).max(1e-6)
            } else {
                1.0
            };

            for py_i in min_y..=max_y {
                let py = py_i as f64 + 0.5;
                let row_off = (py_i as usize) * (width as usize);
                for px_i in min_x..=max_x {
                    let px = px_i as f64 + 0.5;
                    let e0 = edge_fn(bx, by, cx, cy, px, py);
                    if e0 < 0.0 || (e0 == 0.0 && !tl_bc) {
                        continue;
                    }
                    let e1 = edge_fn(cx, cy, ax, ay, px, py);
                    if e1 < 0.0 || (e1 == 0.0 && !tl_ca) {
                        continue;
                    }
                    let e2 = edge_fn(ax, ay, bx, by, px, py);
                    if e2 < 0.0 || (e2 == 0.0 && !tl_ab) {
                        continue;
                    }

                    let b0 = e0 * inv_area;
                    let b1 = e1 * inv_area;
                    let b2 = e2 * inv_area;

                    let z_ndc = (b0 * az + b1 * bz + b2 * cz) as f32;
                    if !(0.0..=1.0).contains(&z_ndc) {
                        continue;
                    }
                    let idx = row_off + (px_i as usize);
                    if z_ndc >= depth_buf[idx] {
                        continue;
                    }
                    depth_buf[idx] = z_ndc;

                    match pass {
                        RenderPass::ObjectId => {
                            if let RasterBuffer::Rgba8 { data, .. } = &mut buffer {
                                let off = idx * 4;
                                data[off] = tri.object_rgb[0];
                                data[off + 1] = tri.object_rgb[1];
                                data[off + 2] = tri.object_rgb[2];
                                data[off + 3] = 255;
                            }
                        }
                        RenderPass::Depth => {
                            let z_cam = if camera.is_ortho {
                                b0 * va.z_cam + b1 * vb.z_cam + b2 * vc.z_cam
                            } else {
                                let p0 = b0 * aw;
                                let p1 = b1 * bw;
                                let p2 = b2 * cw;
                                (p0 * va.z_cam + p1 * vb.z_cam + p2 * vc.z_cam) / (p0 + p1 + p2)
                            };
                            let t = ((z_cam - camera.near) * inv_depth_range).clamp(0.0, 1.0);
                            let val = libm::round(t * 65535.0) as u16;
                            if let RasterBuffer::Gray16 { data, .. } = &mut buffer {
                                data[idx] = val;
                            }
                        }
                        RenderPass::Normal => {
                            let (p0, p1, p2) = if camera.is_ortho {
                                (b0, b1, b2)
                            } else {
                                let q0 = b0 * aw;
                                let q1 = b1 * bw;
                                let q2 = b2 * cw;
                                let inv = 1.0 / (q0 + q1 + q2);
                                (q0 * inv, q1 * inv, q2 * inv)
                            };
                            let mut n =
                                va.world_normal * p0 + vb.world_normal * p1 + vc.world_normal * p2;
                            let len = libm::sqrt(n.length_squared());
                            if len > 1e-12 {
                                n /= len;
                            }
                            if !front_facing {
                                n = -n;
                            }
                            if let RasterBuffer::Rgba8 { data, .. } = &mut buffer {
                                let off = idx * 4;
                                data[off] =
                                    libm::round(((n.x * 0.5 + 0.5).clamp(0.0, 1.0)) * 255.0) as u8;
                                data[off + 1] =
                                    libm::round(((n.y * 0.5 + 0.5).clamp(0.0, 1.0)) * 255.0) as u8;
                                data[off + 2] =
                                    libm::round(((n.z * 0.5 + 0.5).clamp(0.0, 1.0)) * 255.0) as u8;
                                data[off + 3] = 255;
                            }
                        }
                        RenderPass::Color | RenderPass::Unlit => {
                            let (p0, p1, p2) = if camera.is_ortho {
                                (b0, b1, b2)
                            } else {
                                let q0 = b0 * aw;
                                let q1 = b1 * bw;
                                let q2 = b2 * cw;
                                let inv = 1.0 / (q0 + q1 + q2);
                                (q0 * inv, q1 * inv, q2 * inv)
                            };
                            let p0f = p0 as f32;
                            let p1f = p1 as f32;
                            let p2f = p2 as f32;
                            let base = [
                                va.color[0] * p0f + vb.color[0] * p1f + vc.color[0] * p2f,
                                va.color[1] * p0f + vb.color[1] * p1f + vc.color[1] * p2f,
                                va.color[2] * p0f + vb.color[2] * p1f + vc.color[2] * p2f,
                            ];

                            let rgb = if pass == RenderPass::Unlit {
                                // Unlit: linear base color encoded to sRGB once with no lighting or tone mapping.
                                base
                            } else {
                                let mut n = va.world_normal * p0
                                    + vb.world_normal * p1
                                    + vc.world_normal * p2;
                                let len = libm::sqrt(n.length_squared());
                                if len > 1e-12 {
                                    n /= len;
                                }
                                if !front_facing {
                                    n = -n;
                                }
                                if let Some(lm_img) =
                                    tri.lightmap_index.and_then(|i| scene.lightmaps.get(i))
                                {
                                    // Sample baked linear HDR irradiance in place of dynamic GI/lighting.
                                    let u =
                                        (va.lm_uv[0] * p0 + vb.lm_uv[0] * p1 + vc.lm_uv[0] * p2)
                                            .clamp(0.0, 1.0);
                                    let v =
                                        (va.lm_uv[1] * p0 + vb.lm_uv[1] * p1 + vc.lm_uv[1] * p2)
                                            .clamp(0.0, 1.0);
                                    let px = (u * (lm_img.width.saturating_sub(1) as f64))
                                        .min(lm_img.width.saturating_sub(1) as f64);
                                    let py = ((1.0 - v) * (lm_img.height.saturating_sub(1) as f64))
                                        .min(lm_img.height.saturating_sub(1) as f64);
                                    let x0 = libm::floor(px) as usize;
                                    let y0 = libm::floor(py) as usize;
                                    let x1 = (x0 + 1).min(lm_img.width.saturating_sub(1) as usize);
                                    let y1 = (y0 + 1).min(lm_img.height.saturating_sub(1) as usize);
                                    let fx = (px - x0 as f64) as f32;
                                    let fy = (py - y0 as f64) as f32;
                                    let w = lm_img.width as usize;
                                    let sample_px = |x: usize, y: usize| -> [f32; 3] {
                                        let i = (y * w + x) * 4;
                                        [lm_img.data[i], lm_img.data[i + 1], lm_img.data[i + 2]]
                                    };
                                    let c00 = sample_px(x0, y0);
                                    let c10 = sample_px(x1, y0);
                                    let c01 = sample_px(x0, y1);
                                    let c11 = sample_px(x1, y1);
                                    let mut irr = [0.0_f32; 3];
                                    for c in 0..3 {
                                        let top = c00[c] + (c10[c] - c00[c]) * fx;
                                        let bot = c01[c] + (c11[c] - c01[c]) * fx;
                                        irr[c] = (top + (bot - top) * fy).max(0.0);
                                    }
                                    let inv_pi = std::f32::consts::FRAC_1_PI;
                                    [
                                        base[0] * irr[0] * inv_pi,
                                        base[1] * irr[1] * inv_pi,
                                        base[2] * irr[2] * inv_pi,
                                    ]
                                } else if use_physical_lighting {
                                    let world_pos =
                                        va.world_pos * p0 + vb.world_pos * p1 + vc.world_pos * p2;
                                    let albedo = [
                                        base[0].clamp(0.0, 1.0) as f64,
                                        base[1].clamp(0.0, 1.0) as f64,
                                        base[2].clamp(0.0, 1.0) as f64,
                                    ];
                                    crate::lighting::shade_surface_linear(
                                        world_pos,
                                        n,
                                        albedo,
                                        &scene.physical_lights,
                                        &physical_shadows,
                                        physical_env_sh.as_ref(),
                                    )
                                } else if scene.lights.is_empty() {
                                    let ndl = n.dot(fixed_light).max(0.0) as f32;
                                    let shade = 0.25 + 0.75 * ndl;
                                    [base[0] * shade, base[1] * shade, base[2] * shade]
                                } else {
                                    let world_pos =
                                        va.world_pos * p0 + vb.world_pos * p1 + vc.world_pos * p2;
                                    let mut acc = [base[0] * 0.18, base[1] * 0.18, base[2] * 0.18];
                                    for light in &scene.lights {
                                        let to_l = (light.position - camera.position) - world_pos;
                                        let dist_sq = to_l.length_squared();
                                        let dist = libm::sqrt(dist_sq).max(1e-6);
                                        let l_dir = to_l / dist;
                                        let ndl = n.dot(l_dir).max(0.0) as f32;
                                        let atten =
                                            light.intensity / (1.0 + 0.02 * (dist_sq as f32));
                                        for c in 0..3 {
                                            acc[c] += base[c] * ndl * light.color[c] * atten;
                                        }
                                    }
                                    acc
                                }
                            };

                            if let RasterBuffer::Rgba8 { data, .. } = &mut buffer {
                                let off = idx * 4;
                                data[off] = linear_to_srgb_u8(rgb[0]);
                                data[off + 1] = linear_to_srgb_u8(rgb[1]);
                                data[off + 2] = linear_to_srgb_u8(rgb[2]);
                                data[off + 3] = 255;
                            }
                        }
                        RenderPass::Wireframe => {
                            let d_bc = e0 / edge_bc_len;
                            let d_ca = e1 / edge_ca_len;
                            let d_ab = e2 / edge_ab_len;
                            let min_d = d_bc.min(d_ca).min(d_ab);
                            if let RasterBuffer::Rgba8 { data, .. } = &mut buffer {
                                let off = idx * 4;
                                if min_d <= 0.9 {
                                    data[off] = 235;
                                    data[off + 1] = 240;
                                    data[off + 2] = 248;
                                    data[off + 3] = 255;
                                } else {
                                    data[off] = 28;
                                    data[off + 1] = 32;
                                    data[off + 2] = 40;
                                    data[off + 3] = 255;
                                }
                            }
                        }
                        RenderPass::Albedo
                        | RenderPass::Position
                        | RenderPass::Direct
                        | RenderPass::Indirect
                        | RenderPass::Emission => {}
                    }
                }
            }
        }
    }

    if !scene.volumes.is_empty() && matches!(pass, RenderPass::Color | RenderPass::Unlit) {
        composite_volumes(&mut buffer, &depth_buf, scene, camera, width, height);
    }

    buffer
}

fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = (v as f32) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        libm::pow(((s as f64) + 0.055) / 1.055, 2.4) as f32
    }
}

fn sample_volume_grid(field: &[f32], dims: [u32; 3], gx: f64, gy: f64, gz: f64) -> f64 {
    let sx = dims[0] as usize;
    let sy = dims[1] as usize;
    let sz = dims[2] as usize;
    if sx == 0 || sy == 0 || sz == 0 || field.len() != sx * sy * sz {
        return 0.0;
    }
    let fx = gx - 0.5;
    let fy = gy - 0.5;
    let fz = gz - 0.5;
    if fx < -0.5
        || fy < -0.5
        || fz < -0.5
        || fx > sx as f64 - 0.5
        || fy > sy as f64 - 0.5
        || fz > sz as f64 - 0.5
    {
        return 0.0;
    }
    let fx = fx.clamp(0.0, (sx - 1) as f64);
    let fy = fy.clamp(0.0, (sy - 1) as f64);
    let fz = fz.clamp(0.0, (sz - 1) as f64);
    let i0 = (libm::floor(fx) as usize).min(sx - 1);
    let j0 = (libm::floor(fy) as usize).min(sy - 1);
    let k0 = (libm::floor(fz) as usize).min(sz - 1);
    let i1 = (i0 + 1).min(sx - 1);
    let j1 = (j0 + 1).min(sy - 1);
    let k1 = (k0 + 1).min(sz - 1);
    let tx = (fx - i0 as f64).clamp(0.0, 1.0);
    let ty = (fy - j0 as f64).clamp(0.0, 1.0);
    let tz = (fz - k0 as f64).clamp(0.0, 1.0);

    let at = |i: usize, j: usize, k: usize| f64::from(field[i + sx * (j + sy * k)]);
    let c00 = at(i0, j0, k0) + (at(i1, j0, k0) - at(i0, j0, k0)) * tx;
    let c10 = at(i0, j1, k0) + (at(i1, j1, k0) - at(i0, j1, k0)) * tx;
    let c01 = at(i0, j0, k1) + (at(i1, j0, k1) - at(i0, j0, k1)) * tx;
    let c11 = at(i0, j1, k1) + (at(i1, j1, k1) - at(i0, j1, k1)) * tx;
    let c0 = c00 + (c10 - c00) * ty;
    let c1 = c01 + (c11 - c01) * ty;
    c0 + (c1 - c0) * tz
}

fn blackbody_emission(temperature_k: f64, flame: f64) -> [f64; 3] {
    // Smooth blackbody-inspired ramp starting around 650 K plus explicit flame intensity.
    let temp_term = ((temperature_k - 650.0) / 1400.0).clamp(0.0, 1.5);
    let strength = (flame * 1.4 + temp_term * 0.9).max(0.0);
    if strength <= 1e-6 {
        return [0.0, 0.0, 0.0];
    }
    let heat = (temp_term.max(flame * 0.65)).clamp(0.0, 1.0);
    let r = strength * (1.2 + 0.6 * heat);
    let g = strength * (0.25 + 0.85 * heat * heat);
    let b = strength * (0.04 + 0.45 * heat * heat * heat);
    [r, g, b]
}

fn ray_aabb(ro: DVec3, rd: DVec3, bmin: DVec3, bmax: DVec3) -> Option<(f64, f64)> {
    let mut tmin = f64::NEG_INFINITY;
    let mut tmax = f64::INFINITY;
    let o = ro.to_array();
    let d = rd.to_array();
    let lo = bmin.to_array();
    let hi = bmax.to_array();
    for a in 0..3 {
        if d[a].abs() < 1e-12 {
            if o[a] < lo[a] || o[a] > hi[a] {
                return None;
            }
        } else {
            let inv = 1.0 / d[a];
            let mut t0 = (lo[a] - o[a]) * inv;
            let mut t1 = (hi[a] - o[a]) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            if t0 > tmin {
                tmin = t0;
            }
            if t1 < tmax {
                tmax = t1;
            }
            if tmax < tmin {
                return None;
            }
        }
    }
    Some((tmin, tmax))
}

fn composite_volumes(
    buffer: &mut RasterBuffer,
    depth_buf: &[f32],
    scene: &RenderScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
) {
    let RasterBuffer::Rgba8 { data, .. } = buffer else {
        return;
    };
    let inv_vp = camera.view_projection.inverse();
    if !inv_vp.is_finite() {
        return;
    }
    let w_f = width as f64;
    let h_f = height as f64;
    let smoke_albedo = [0.78_f64, 0.80_f64, 0.84_f64];
    let density_sigma = 2.5_f64;

    for py_i in 0..(height as usize) {
        let ndc_y = 1.0 - 2.0 * ((py_i as f64 + 0.5) / h_f);
        for px_i in 0..(width as usize) {
            let ndc_x = 2.0 * ((px_i as f64 + 0.5) / w_f) - 1.0;
            let p_near_h = inv_vp * DVec4::new(ndc_x, ndc_y, 0.0, 1.0);
            let p_far_h = inv_vp * DVec4::new(ndc_x, ndc_y, 1.0, 1.0);
            if p_near_h.w.abs() < 1e-12 || p_far_h.w.abs() < 1e-12 {
                continue;
            }
            let p_near = p_near_h.truncate() / p_near_h.w;
            let p_far = p_far_h.truncate() / p_far_h.w;
            let seg = p_far - p_near;
            let seg_len = libm::sqrt(seg.length_squared());
            if seg_len < 1e-12 {
                continue;
            }
            let rd = seg / seg_len;
            let ro = p_near;

            let idx = py_i * (width as usize) + px_i;
            let z_ndc = f64::from(depth_buf[idx]);
            let t_opaque = if z_ndc < 1.0 {
                let p_hit_h = inv_vp * DVec4::new(ndc_x, ndc_y, z_ndc, 1.0);
                if p_hit_h.w.abs() > 1e-12 {
                    let p_hit = p_hit_h.truncate() / p_hit_h.w;
                    libm::sqrt((p_hit - ro).length_squared()).min(seg_len)
                } else {
                    seg_len
                }
            } else {
                seg_len
            };

            let mut accum = [0.0_f64; 3];
            let mut trans = 1.0_f64;
            let mut hit_any = false;

            for vol in &scene.volumes {
                if trans < 0.005 {
                    break;
                }
                let bmin = vol.origin;
                let bmax = vol.origin
                    + DVec3::new(
                        vol.dims[0] as f64 * vol.voxel_size,
                        vol.dims[1] as f64 * vol.voxel_size,
                        vol.dims[2] as f64 * vol.voxel_size,
                    );
                let Some((t0, t1)) = ray_aabb(ro, rd, bmin, bmax) else {
                    continue;
                };
                let t_start = t0.max(0.0);
                let t_end = t1.min(t_opaque);
                if t_end <= t_start {
                    continue;
                }
                hit_any = true;
                let base_step = (vol.voxel_size * 0.5).max(1e-4);
                let span = t_end - t_start;
                let max_steps = 512usize;
                let steps = (libm::ceil(span / base_step) as usize).clamp(1, max_steps);
                let ds = span / (steps as f64);
                let inv_dx = 1.0 / vol.voxel_size;

                for s in 0..steps {
                    if trans < 0.005 {
                        break;
                    }
                    let t = t_start + (s as f64 + 0.5) * ds;
                    let p = ro + rd * t;
                    let gx = (p.x - vol.origin.x) * inv_dx;
                    let gy = (p.y - vol.origin.y) * inv_dx;
                    let gz = (p.z - vol.origin.z) * inv_dx;

                    let dens = vol
                        .density
                        .as_deref()
                        .map_or(0.0, |f| sample_volume_grid(f, vol.dims, gx, gy, gz))
                        .max(0.0);
                    let temp = vol
                        .temperature
                        .as_deref()
                        .map_or(0.0, |f| sample_volume_grid(f, vol.dims, gx, gy, gz));
                    let flame = vol
                        .flame
                        .as_deref()
                        .map_or(0.0, |f| sample_volume_grid(f, vol.dims, gx, gy, gz))
                        .max(0.0);

                    let emit = blackbody_emission(temp, flame);
                    let step_trans = if dens > 1e-6 {
                        libm::exp(-dens * density_sigma * ds)
                    } else {
                        1.0
                    };
                    let alpha = 1.0 - step_trans;
                    for c in 0..3 {
                        accum[c] += trans * (smoke_albedo[c] * alpha + emit[c] * ds);
                    }
                    trans *= step_trans;
                }
            }

            if hit_any && (trans < 0.9999 || accum[0] > 1e-5 || accum[1] > 1e-5 || accum[2] > 1e-5)
            {
                let off = idx * 4;
                let bg = [
                    f64::from(srgb_u8_to_linear(data[off])),
                    f64::from(srgb_u8_to_linear(data[off + 1])),
                    f64::from(srgb_u8_to_linear(data[off + 2])),
                ];
                data[off] = linear_to_srgb_u8((accum[0] + trans * bg[0]) as f32);
                data[off + 1] = linear_to_srgb_u8((accum[1] + trans * bg[1]) as f32);
                data[off + 2] = linear_to_srgb_u8((accum[2] + trans * bg[2]) as f32);
                data[off + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Annotation, Entity, EntityKind, Geometry, Material, Scene, Transform};
    use formora_core::operation::Registry;

    fn sample_scene() -> Scene {
        let mut scene = Scene::default();
        scene.materials.insert(
            "red".into(),
            Material {
                base_color: [0.8, 0.2, 0.1, 1.0],
                roughness: 0.5,
                metallic: 0.0,
            },
        );
        scene.entities.insert(
            "cube".into(),
            Entity {
                name: "cube".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube {
                        size: [1.0, 1.0, 1.0],
                    },
                    material: Some("red".into()),
                },
            },
        );
        scene.entities.insert(
            "cam".into(),
            Entity {
                name: "cam".into(),
                parent: None,
                transform: Transform {
                    translation: [0.0, 0.0, 4.0],
                    ..Transform::default()
                },
                content: EntityKind::Camera {
                    vertical_fov_degrees: 60.0,
                    near: 0.1,
                    far: 50.0,
                },
            },
        );
        scene.entities.insert(
            "lamp".into(),
            Entity {
                name: "lamp".into(),
                parent: None,
                transform: Transform {
                    translation: [2.0, -2.0, 3.0],
                    ..Transform::default()
                },
                content: EntityKind::Light {
                    color: [1.0, 0.9, 0.8],
                    intensity: 200.0,
                },
            },
        );
        scene.annotations.push(Annotation {
            text: "note".into(),
            position: [0.2, 0.2, 0.6],
            entity: Some("cube".into()),
        });
        scene
    }

    #[test]
    fn view_spec_parse_and_canonical_names() {
        for name in [
            "front",
            "back",
            "left",
            "right",
            "top",
            "bottom",
            "iso",
            "camera:main",
        ] {
            let parsed = ViewSpec::parse(name, "/view").unwrap();
            assert_eq!(parsed.canonical_name(), name);
        }
        assert_eq!(
            ViewSpec::parse("camera:", "/view").unwrap_err().code,
            Code::InputInvalid
        );
        assert_eq!(
            ViewSpec::parse("diagonal", "/view").unwrap_err().code,
            Code::InputInvalid
        );
    }

    #[test]
    fn id_to_rgb_is_nonzero_and_distinct() {
        let mut seen = std::collections::BTreeSet::new();
        for idx in 1..=256u32 {
            let rgb = id_to_rgb(idx);
            assert_ne!(rgb, [0, 0, 0]);
            assert!(seen.insert(rgb_hex(rgb)));
        }
        // Index 0 wraps to fallback 1 -> [0, 0, 1].
        assert_eq!(id_to_rgb(0), [0, 0, 1]);
    }

    #[test]
    fn all_named_views_and_perspective_passes_rasterize_cleanly() {
        let scene = sample_scene();
        let evaluated = Registry::new().evaluate(&scene).unwrap();
        let prepared = prepare_scene(&evaluated).unwrap();
        assert_eq!(prepared.object_ids.len(), 1);
        assert_eq!(prepared.lights.len(), 1);

        for name in [
            "front",
            "back",
            "left",
            "right",
            "top",
            "bottom",
            "iso",
            "camera:cam",
        ] {
            let spec = ViewSpec::parse(name, "/view").unwrap();
            let cam = build_camera(&evaluated, prepared.bounds, &spec, 32, 32, "/view").unwrap();
            for pass in [
                RenderPass::Color,
                RenderPass::Depth,
                RenderPass::Normal,
                RenderPass::ObjectId,
                RenderPass::Wireframe,
            ] {
                let buf = rasterize_cpu(&prepared, &cam, 32, 32, pass);
                match buf {
                    RasterBuffer::Rgba8 { data, .. } => assert_eq!(data.len(), 32 * 32 * 4),
                    RasterBuffer::Gray16 { data, .. } => assert_eq!(data.len(), 32 * 32),
                }
            }
        }
    }

    #[test]
    fn clip_near_handles_triangles_crossing_camera_near_plane() {
        let mut scene = Scene::default();
        // Large cube centered at origin while camera sits at z = 0.2 looking along -Z,
        // so side faces cross the near plane z = 0.1.
        scene.entities.insert(
            "big".into(),
            Entity {
                name: "big".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube {
                        size: [2.0, 2.0, 2.0],
                    },
                    material: None,
                },
            },
        );
        scene.entities.insert(
            "cam".into(),
            Entity {
                name: "cam".into(),
                parent: None,
                transform: Transform {
                    translation: [0.0, 0.0, 0.2],
                    ..Transform::default()
                },
                content: EntityKind::Camera {
                    vertical_fov_degrees: 60.0,
                    near: 0.1,
                    far: 10.0,
                },
            },
        );
        let evaluated = Registry::new().evaluate(&scene).unwrap();
        let prepared = prepare_scene(&evaluated).unwrap();
        let cam = build_camera(
            &evaluated,
            prepared.bounds,
            &ViewSpec::Camera("cam".into()),
            32,
            32,
            "/view",
        )
        .unwrap();
        let buf = rasterize_cpu(&prepared, &cam, 32, 32, RenderPass::Color);
        let RasterBuffer::Rgba8 { data, .. } = buf else {
            panic!("expected rgba8");
        };
        assert_eq!(data.len(), 32 * 32 * 4);
    }

    #[test]
    fn gray16_blit_and_srgb_low_branch() {
        assert_eq!(linear_to_srgb_u8(0.0), 0);
        assert_eq!(linear_to_srgb_u8(0.001), 3);
        assert_eq!(linear_to_srgb_u8(1.0), 255);

        let cell = RasterBuffer::Gray16 {
            width: 2,
            height: 2,
            data: vec![10, 20, 30, 40],
        };
        let mut sheet = RasterBuffer::blank(4, 4, RenderPass::Depth);
        cell.blit_into(&mut sheet, 2, 2);
        let RasterBuffer::Gray16 { data, .. } = sheet else {
            panic!("expected gray16");
        };
        assert_eq!(data[2 * 4 + 2], 10);
        assert_eq!(data[2 * 4 + 3], 20);
        assert_eq!(data[3 * 4 + 2], 30);
        assert_eq!(data[3 * 4 + 3], 40);
        assert_eq!(data[0], u16::MAX);
    }

    #[test]
    fn write_png_fails_for_missing_parent_directory() {
        let buf = RasterBuffer::blank(16, 16, RenderPass::Color);
        let err = buf
            .write_png(Path::new("/nonexistent_formora_dir_132/out.png"))
            .unwrap_err();
        assert_eq!(err.code, Code::RenderFailed);
    }

    #[test]
    fn prepare_scene_handles_assets_hidden_elements_empty_and_limits() {
        use crate::mesh::{MeshAsset, Triangle};

        // Empty scene -> RenderEmptyScene.
        let empty = Registry::new().evaluate(&Scene::default()).unwrap();
        assert_eq!(
            prepare_scene(&empty).unwrap_err().code,
            Code::RenderEmptyScene
        );

        // Hidden element is skipped during counting and preparation.
        let mut hidden_eval = Registry::new().evaluate(&sample_scene()).unwrap();
        hidden_eval.elements.get_mut("cube").unwrap().visible = false;
        hidden_eval.annotations.clear();
        assert_eq!(
            prepare_scene(&hidden_eval).unwrap_err().code,
            Code::RenderEmptyScene
        );

        // Asset with supplied corner normals, corner colors, plus one degenerate triangle.
        let mut asset = MeshAsset::default();
        asset.vertices.insert("a".into(), [0.0, 0.0, 0.0]);
        asset.vertices.insert("b".into(), [1.0, 0.0, 0.0]);
        asset.vertices.insert("c".into(), [0.0, 1.0, 0.0]);
        asset.vertices.insert("d".into(), [2.0, 0.0, 0.0]);
        asset.triangles.insert(
            "t_good".into(),
            Triangle {
                vertices: ["a".into(), "b".into(), "c".into()],
                uv_layers: BTreeMap::new(),
                corner_normals: Some([[0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]]),
                corner_colors: Some([
                    [1.0, 0.0, 0.0, 1.0],
                    [0.0, 1.0, 0.0, 1.0],
                    [0.0, 0.0, 1.0, 1.0],
                ]),
                material_slot: None,
            },
        );
        asset.triangles.insert(
            "t_degen".into(),
            Triangle {
                vertices: ["a".into(), "b".into(), "d".into()],
                uv_layers: BTreeMap::new(),
                corner_normals: None,
                corner_colors: None,
                material_slot: None,
            },
        );
        let mut scene = Scene::default();
        scene.mesh_assets.insert("m".into(), asset.into());
        scene.entities.insert(
            "obj".into(),
            Entity {
                name: "obj".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset { id: "m".into() },
                    material: None,
                },
            },
        );
        let eval = Registry::new().evaluate(&scene).unwrap();
        let prepared = prepare_scene(&eval).unwrap();
        assert_eq!(prepared.triangles.len(), 1);
        assert_eq!(prepared.triangles[0].colors[0], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(prepared.object_ids.len(), 1);

        // Only degenerate triangles -> RenderEmptyScene (bounds == None).
        let mut degen_asset = MeshAsset::default();
        degen_asset.vertices.insert("a".into(), [0.0, 0.0, 0.0]);
        degen_asset.vertices.insert("b".into(), [1.0, 0.0, 0.0]);
        degen_asset.vertices.insert("d".into(), [2.0, 0.0, 0.0]);
        degen_asset.triangles.insert(
            "t_degen".into(),
            Triangle {
                vertices: ["a".into(), "b".into(), "d".into()],
                uv_layers: BTreeMap::new(),
                corner_normals: None,
                corner_colors: None,
                material_slot: None,
            },
        );
        let mut degen_scene = Scene::default();
        degen_scene
            .mesh_assets
            .insert("dm".into(), degen_asset.into());
        degen_scene.entities.insert(
            "dobj".into(),
            Entity {
                name: "dobj".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset { id: "dm".into() },
                    material: None,
                },
            },
        );
        let degen_eval = Registry::new().evaluate(&degen_scene).unwrap();
        assert_eq!(
            prepare_scene(&degen_eval).unwrap_err().code,
            Code::RenderEmptyScene
        );

        // Non-finite world matrix -> SceneInvalid.
        let mut bad_eval = eval.clone();
        bad_eval.elements.get_mut("obj").unwrap().world[0][3] = f64::INFINITY;
        assert_eq!(
            prepare_scene(&bad_eval).unwrap_err().code,
            Code::SceneInvalid
        );

        // Exceed MAX_RENDER_TRIANGLES before allocating vertex buffers.
        let mut big_asset = MeshAsset::default();
        big_asset.vertices.insert("a".into(), [0.0, 0.0, 0.0]);
        big_asset.vertices.insert("b".into(), [1.0, 0.0, 0.0]);
        big_asset.vertices.insert("c".into(), [0.0, 1.0, 0.0]);
        let tri = Triangle {
            vertices: ["a".into(), "b".into(), "c".into()],
            uv_layers: BTreeMap::new(),
            corner_normals: None,
            corner_colors: None,
            material_slot: None,
        };
        for i in 0..1001 {
            big_asset.triangles.insert(format!("t{i}"), tri.clone());
        }
        let mut over_eval = eval;
        over_eval.elements.clear();
        over_eval.meshes.insert(
            "big".into(),
            formora_core::evaluated::EvaluatedMesh {
                mesh: big_asset.into(),
                previous_positions: None,
            },
        );
        let base_el = formora_core::evaluated::Element {
            entity: "e".into(),
            name: "e".into(),
            parent: None,
            local: [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [0., 0., 0., 1.],
            ],
            world: [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [0., 0., 0., 1.],
            ],
            previous_world: None,
            visible: true,
            content: EntityKind::Mesh {
                geometry: Geometry::Asset { id: "big".into() },
                material: None,
            },
        };
        for i in 0..2000 {
            over_eval.elements.insert(format!("e{i}"), base_el.clone());
        }
        assert_eq!(
            prepare_scene(&over_eval).unwrap_err().code,
            Code::LimitExceeded
        );
    }

    #[test]
    fn build_camera_error_paths() {
        let mut evaluated = Registry::new().evaluate(&sample_scene()).unwrap();
        let bounds = [DVec3::splat(-1.0), DVec3::splat(1.0)];

        assert_eq!(
            build_camera(
                &evaluated,
                bounds,
                &ViewSpec::Camera("missing".into()),
                32,
                32,
                "/view",
            )
            .unwrap_err()
            .code,
            Code::CameraNotFound
        );
        assert_eq!(
            build_camera(
                &evaluated,
                bounds,
                &ViewSpec::Camera("cube".into()),
                32,
                32,
                "/view",
            )
            .unwrap_err()
            .code,
            Code::InputInvalid
        );
        evaluated.elements.get_mut("cam").unwrap().world[0][3] = f64::INFINITY;
        assert_eq!(
            build_camera(
                &evaluated,
                bounds,
                &ViewSpec::Camera("cam".into()),
                32,
                32,
                "/view",
            )
            .unwrap_err()
            .code,
            Code::SceneInvalid
        );
        assert_eq!(
            build_camera(
                &evaluated,
                [DVec3::splat(f64::INFINITY), DVec3::splat(1.0)],
                &ViewSpec::Front,
                32,
                32,
                "/view",
            )
            .unwrap_err()
            .code,
            Code::SceneInvalid
        );
    }

    #[test]
    fn rasterize_handles_back_face_and_zero_normal_color_and_normal_passes() {
        let tri = RenderTriangle {
            positions: [
                DVec3::new(0.0, 0.0, 0.0),
                DVec3::new(0.0, 0.0, 1.0),
                DVec3::new(1.0, 0.0, 0.0),
            ],
            prev_positions: [
                DVec3::new(0.0, 0.0, 0.0),
                DVec3::new(0.0, 0.0, 1.0),
                DVec3::new(1.0, 0.0, 0.0),
            ],
            // Opposite winding relative to front camera so front_facing == false branch runs.
            normals: [DVec3::new(0.0, 1.0, 0.0); 3],
            colors: [[0.5, 0.5, 0.5, 1.0]; 3],
            object_rgb: [10, 20, 30],
            lightmap_uvs: None,
            lightmap_index: None,
        };
        let scene = RenderScene {
            triangles: vec![tri],
            triangle_surfaces: vec![],
            lights: vec![],
            physical_lights: vec![],
            environment: None,
            environment_image: None,
            render_settings: None,
            particles: vec![],
            volumes: vec![],
            bounds: [DVec3::new(0.0, 0.0, 0.0), DVec3::new(1.0, 0.0, 1.0)],
            object_ids: BTreeMap::new(),
            lightmaps: vec![],
        };
        let evaluated = Registry::new().evaluate(&Scene::default()).unwrap();
        let cam =
            build_camera(&evaluated, scene.bounds, &ViewSpec::Front, 32, 32, "/view").unwrap();
        let nbuf = rasterize_cpu(&scene, &cam, 32, 32, RenderPass::Normal);
        let cbuf = rasterize_cpu(&scene, &cam, 32, 32, RenderPass::Color);
        let RasterBuffer::Rgba8 { data: nd, .. } = nbuf else {
            panic!("expected rgba8");
        };
        let RasterBuffer::Rgba8 { data: cd, .. } = cbuf else {
            panic!("expected rgba8");
        };
        // Normal should be flipped toward the front camera (-Y -> green channel near 0).
        let center_idx = (20 * 32 + 10) * 4;
        assert!(
            nd[center_idx + 1] < 20,
            "expected -Y normal, got {:?}",
            &nd[center_idx..center_idx + 4]
        );
        assert!(cd[center_idx] > 0);
    }
}
