//! CPU preview geometry, camera and picking. It needs no GPU and no window.
use crate::mesh::{MeshAsset, MeshHandle};
use crate::scene::{Entity, EntityKind, Geometry, Material, Result, Scene, SceneError, Transform};
use crate::scene_store::{SceneStore, ValueStamp};
use crate::transforms::world_matrices_validated;
use formora_core::evaluated::EvaluatedScene;
use formora_mesh::surfaces::{SurfaceTriangle, Surfaces};
use glam::{DMat4, DVec3, DVec4};
use std::collections::BTreeMap;
#[cfg(feature = "preview")]
use std::ops::Range;
use std::sync::Arc;

/// Preview vertices that rebuild only what changed in content. A clone is a separate branch.
#[derive(Clone, Default)]
pub struct GeometryCache {
    assets: BTreeMap<String, CachedAsset>,
    materials: Arc<Materials>,
    meshes: BTreeMap<String, CachedMesh>,
    note_positions: Vec<[u64; 3]>,
    notes: Arc<Vec<Vertex>>,
    combined: Arc<Vec<Vertex>>,
}

#[derive(Clone)]
struct CachedAsset {
    source: MeshHandle,
    /// Set when the data came from a store.
    stamp: Option<ValueStamp>,
}

/// The vertices of one entity and every input that they depend on.
#[derive(Clone)]
struct CachedMesh {
    world: [u64; 16],
    geometry: Geometry,
    material: Option<String>,
    asset: Option<MeshHandle>,
    materials: Arc<Materials>,
    vertices: Arc<Vec<Vertex>>,
}

/// Equality that tells -0.0 from 0.0 in every number that reaches a vertex.
fn same_asset(a: &MeshHandle, b: &MeshHandle) -> bool {
    let same = |a: &MeshAsset, b: &MeshAsset| a == b && vertex_bits(a).eq(vertex_bits(b));
    a.is_same(b) || matches!((a.get(), b.get()), (Ok(a), Ok(b)) if same(a, b))
}

fn vertex_bits(asset: &MeshAsset) -> impl Iterator<Item = u64> + '_ {
    let triangles = asset.triangles.values();
    let polygons = asset.polygons.values();
    asset
        .vertices
        .values()
        .flatten()
        .chain(
            triangles
                .clone()
                .flat_map(|t| t.corner_normals.iter().flatten().flatten()),
        )
        .chain(triangles.flat_map(|t| t.corner_colors.iter().flatten().flatten()))
        .chain(
            polygons
                .clone()
                .flat_map(|p| p.corner_normals.iter().flatten().flatten()),
        )
        .chain(
            polygons
                .clone()
                .flat_map(|p| p.corner_colors.iter().flatten().flatten()),
        )
        .chain(polygons.flat_map(|p| p.normal.iter().flatten()))
        .map(|n| n.to_bits())
}

type Materials = BTreeMap<String, Material>;

/// Entity ID to its vertex range in the stream.
#[cfg(feature = "preview")]
pub(crate) type MeshRanges = BTreeMap<String, Range<u32>>;

fn same_materials(a: &Materials, b: &Materials) -> bool {
    let bits = |m: &Material| {
        let [r, g, b, a] = m.base_color;
        [r, g, b, a, m.roughness, m.metallic].map(f64::to_bits)
    };
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|((id, a), (other, b))| id == other && bits(a) == bits(b))
}

impl GeometryCache {
    /// The same result as [`vertices`].
    pub fn vertices(&mut self, scene: &Scene) -> Result<Arc<Vec<Vertex>>> {
        scene.validate()?;
        self.placed(scene, &world_matrices_validated(scene)?)
    }

    /// [`GeometryCache::vertices`] for entities whose world matrices the caller made. The
    /// meshes are checked as they are read; nothing else is.
    pub(crate) fn placed(
        &mut self,
        scene: &Scene,
        world: &BTreeMap<String, DMat4>,
    ) -> Result<Arc<Vec<Vertex>>> {
        self.update(scene, world, |_, asset, old| {
            let source = match old {
                Some(old) if same_asset(&old.source, asset) => old.source.clone(),
                _ => asset.clone(),
            };
            CachedAsset {
                source,
                stamp: None,
            }
        })
    }

    /// Uses the stamps of the store in place of a comparison of the mesh data.
    pub fn vertices_store(&mut self, store: &SceneStore) -> Result<Arc<Vec<Vertex>>> {
        let world = world_matrices_validated(store.scene())?;
        self.update(store.scene(), &world, |id, asset, old| {
            let stamp = store.mesh_stamp(id);
            let source = match old {
                Some(old) if old.stamp == stamp => old.source.clone(),
                _ => asset.clone(),
            };
            CachedAsset { source, stamp }
        })
    }

    /// The vertex range of each mesh entity in ID order, then the range of the annotations.
    #[cfg(feature = "preview")]
    pub(crate) fn ranges(&self) -> Result<(MeshRanges, Range<u32>)> {
        let total = u32::try_from(self.combined.len())
            .map_err(|_| SceneError("too many preview vertices".into()))?;
        let mut end = 0;
        let meshes = self
            .meshes
            .iter()
            .map(|(id, mesh)| {
                let start = end;
                // Every chunk is a part of the combined stream, whose length fits.
                end += mesh.vertices.len() as u32;
                (id.clone(), start..end)
            })
            .collect();
        Ok((meshes, end..total))
    }

    /// Rebuilds from a valid scene. The cache changes only when everything succeeds.
    fn update(
        &mut self,
        scene: &Scene,
        world: &BTreeMap<String, DMat4>,
        cached_asset: impl Fn(&str, &MeshHandle, Option<&CachedAsset>) -> CachedAsset,
    ) -> Result<Arc<Vec<Vertex>>> {
        let materials = if same_materials(&self.materials, &scene.materials) {
            Arc::clone(&self.materials)
        } else {
            Arc::new(scene.materials.clone())
        };
        let mut surfaces = Surfaces::new(scene);
        let mut assets = BTreeMap::new();
        let mut meshes = BTreeMap::new();
        for (id, entity) in &scene.entities {
            let EntityKind::Mesh { geometry, material } = &entity.content else {
                continue;
            };
            let asset = match geometry {
                Geometry::Asset { id } => {
                    let cached: &CachedAsset = assets.entry(id.clone()).or_insert_with(|| {
                        cached_asset(id, &scene.mesh_assets[id], self.assets.get(id))
                    });
                    Some(cached.source.clone())
                }
                _ => None,
            };
            let bits = world[id].to_cols_array().map(f64::to_bits);
            let reusable = self.meshes.get(id).filter(|old| {
                old.world == bits
                    && old.geometry == *geometry
                    && old.material == *material
                    && Arc::ptr_eq(&old.materials, &materials)
                    && match (&old.asset, &asset) {
                        (Some(old), Some(new)) => old.is_same(new),
                        // The geometry is the same, so neither has one.
                        _ => true,
                    }
            });
            let vertices = match reusable {
                Some(old) => Arc::clone(&old.vertices),
                None => {
                    let mut vertices = Vec::new();
                    let material = material.as_deref();
                    append_mesh(
                        &mut vertices,
                        scene,
                        &mut surfaces,
                        geometry,
                        material,
                        world[id],
                    )?;
                    Arc::new(vertices)
                }
            };
            meshes.insert(
                id.clone(),
                CachedMesh {
                    world: bits,
                    geometry: geometry.clone(),
                    material: material.clone(),
                    asset,
                    materials: Arc::clone(&materials),
                    vertices,
                },
            );
        }
        let note_positions: Vec<_> = scene
            .annotations
            .iter()
            .map(|note| note.position.map(f64::to_bits))
            .collect();
        let notes = if note_positions == self.note_positions {
            Arc::clone(&self.notes)
        } else {
            let mut vertices = Vec::new();
            append_annotations(&mut vertices, scene, &mut surfaces)?;
            Arc::new(vertices)
        };
        let unchanged = Arc::ptr_eq(&notes, &self.notes)
            && meshes.len() == self.meshes.len()
            && meshes
                .iter()
                .zip(&self.meshes)
                .all(|((id, a), (other, b))| id == other && Arc::ptr_eq(&a.vertices, &b.vertices));
        if !unchanged {
            let chunks = meshes.values().map(|mesh| &mesh.vertices).chain([&notes]);
            let mut combined = Vec::with_capacity(chunks.clone().map(|c| c.len()).sum());
            for chunk in chunks {
                combined.extend_from_slice(chunk);
            }
            self.combined = Arc::new(combined);
        }
        self.assets = assets;
        self.materials = materials;
        self.meshes = meshes;
        self.note_positions = note_positions;
        self.notes = notes;
        Ok(Arc::clone(&self.combined))
    }
}

/// [`world_transforms`] of a store, without reading the mesh data.
pub fn world_transforms_store(store: &SceneStore) -> Result<BTreeMap<String, DMat4>> {
    world_matrices_validated(store.scene())
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub color: [f32; 4],
    pub surface: [f32; 2],
}

pub struct Camera {
    pub view_projection: DMat4,
    pub position: DVec3,
}

#[derive(Debug)]
pub struct Hit {
    pub entity: String,
    pub position: DVec3,
    pub distance: f64,
}

pub fn world_transforms(scene: &Scene) -> Result<BTreeMap<String, DMat4>> {
    crate::transforms::world_matrices(scene)
}

/// A triangle takes 144 bytes in the vertex stream, so this is 576 MB. Entities that share
/// a mesh repeat it in the stream, so the size of the scene file does not bound it.
pub(crate) const MAX_DRAWN_TRIANGLES: usize = 4_000_000;

/// The number of triangles that `scene` will draw, counted before any vertex is made.
pub(crate) fn drawn_triangles(scene: &Scene) -> Result<usize> {
    let mut surfaces = Surfaces::new(scene);
    // Each annotation is a cube.
    let mut triangles = scene.annotations.len().saturating_mul(12);
    for entity in scene.entities.values() {
        if let EntityKind::Mesh { geometry, .. } = &entity.content {
            triangles = triangles.saturating_add(surfaces.triangles(geometry)?.len());
        }
    }
    Ok(triangles)
}

/// The elements of an evaluated scene that an image shows, as entities without parents, with
/// their world matrices, so that one code draws both kinds of scene. It is no valid scene:
/// the ID of a copy has a `/`.
pub(crate) fn drawn(evaluated: &EvaluatedScene) -> (Scene, BTreeMap<String, DMat4>) {
    let meshes = evaluated.meshes.iter();
    let mut scene = Scene {
        materials: evaluated.materials.clone(),
        mesh_assets: meshes
            .map(|(id, mesh)| (id.clone(), mesh.mesh.clone()))
            .collect(),
        active_camera: evaluated.active_camera.clone(),
        annotations: evaluated.annotations.clone(),
        ..Scene::default()
    };
    let mut world = BTreeMap::new();
    for (id, element) in &evaluated.elements {
        // A hidden camera still looks.
        if !element.visible && evaluated.active_camera.as_ref() != Some(id) {
            continue;
        }
        let entity = Entity {
            name: String::new(),
            parent: None,
            transform: Transform::default(),
            content: element.content.clone(),
        };
        scene.entities.insert(id.clone(), entity);
        world.insert(id.clone(), element.world_matrix());
    }
    (scene, world)
}

pub fn camera(scene: &Scene, width: u32, height: u32) -> Result<Camera> {
    if width == 0 || height == 0 {
        return Err(SceneError("preview size must be nonzero".into()));
    }
    camera_in(scene, &world_transforms(scene)?, width, height)
}

/// [`camera`] from the world matrices of a valid scene, for a nonzero size.
pub(crate) fn camera_in(
    scene: &Scene,
    world: &BTreeMap<String, DMat4>,
    width: u32,
    height: u32,
) -> Result<Camera> {
    let (view, fov, near, far, position) = if let Some(id) = &scene.active_camera {
        let Some(&EntityKind::Camera {
            vertical_fov_degrees,
            near,
            far,
        }) = scene.entities.get(id).map(|entity| &entity.content)
        else {
            return Err(SceneError(format!(
                "the active camera {id} is not a camera"
            )));
        };
        let matrix = world[id];
        (
            matrix.inverse(),
            vertical_fov_degrees.to_radians(),
            near,
            far,
            matrix.transform_point3(DVec3::ZERO),
        )
    } else {
        let position = DVec3::new(8.0, -10.0, 7.0);
        (
            glam::dcamera::rh::view::look_at_mat4(position, DVec3::new(0.0, 0.0, 1.0), DVec3::Z),
            60_f64.to_radians(),
            0.1,
            1000.0,
            position,
        )
    };
    let view_projection =
        glam::dcamera::rh::proj::directx::perspective(fov, width as f64 / height as f64, near, far)
            * view;
    if !view_projection.is_finite() || !view_projection.as_mat4().is_finite() {
        return Err(SceneError("camera exceeds preview range".into()));
    }
    Ok(Camera {
        view_projection,
        position,
    })
}

fn append_triangle(
    vertices: &mut Vec<Vertex>,
    triangle: &SurfaceTriangle<'_>,
    matrix: DMat4,
    color: [f32; 4],
    surface: [f32; 2],
) -> Result<()> {
    let points = triangle.points.map(|p| matrix.transform_point3(p));
    let cross = (points[1] - points[0]).cross(points[2] - points[0]);
    let normal_matrix = matrix.inverse().transpose();
    let supplied = triangle.normals.map(|normals| {
        normals.map(|normal| {
            let normal = normal_matrix
                .transform_vector3(DVec3::from_array(normal))
                .normalize();
            normal.is_finite().then_some(normal)
        })
    });
    let flat = (cross.length_squared() != 0.0).then(|| cross.normalize());
    // A rounded flat cross does not prove that an authored face has no area, so three
    // usable corner normals keep it. Without them it has nothing to show.
    let authored =
        supplied.is_some_and(|normals| normals.iter().all(|n| n.is_some_and(|n| n != DVec3::ZERO)));
    if flat.is_none() && !authored {
        return Ok(());
    }
    for (index, point) in points.into_iter().enumerate() {
        let normal = supplied
            .and_then(|normals| normals[index])
            .or(flat)
            .expect("a flat normal or all corner normals")
            .as_vec3();
        let p = point.as_vec3();
        if !p.is_finite() || !normal.is_finite() {
            return Err(SceneError("geometry exceeds preview range".into()));
        }
        vertices.push(Vertex {
            position: p.to_array(),
            normal: normal.to_array(),
            color: triangle
                .colors
                .map_or(color, |colors| colors[index].map(|v| v as f32)),
            surface,
        });
    }
    Ok(())
}

/// The vertices of one mesh entity.
fn append_mesh(
    vertices: &mut Vec<Vertex>,
    scene: &Scene,
    surfaces: &mut Surfaces<'_>,
    geometry: &Geometry,
    material: Option<&str>,
    matrix: DMat4,
) -> Result<()> {
    for triangle in surfaces.triangles(geometry)?.iter() {
        // An entity material is an explicit override of all asset slots.
        let binding = material.or(triangle.material);
        let (color, surface) = match binding.and_then(|id| scene.materials.get(id)) {
            Some(m) => (
                m.base_color.map(|v| v as f32),
                [m.roughness as f32, m.metallic as f32],
            ),
            None => ([0.65, 0.68, 0.72, 1.0], [0.6, 0.0]),
        };
        append_triangle(vertices, triangle, matrix, color, surface)?;
    }
    Ok(())
}

/// A small red cube at each annotation.
fn append_annotations(
    vertices: &mut Vec<Vertex>,
    scene: &Scene,
    surfaces: &mut Surfaces<'_>,
) -> Result<()> {
    for note in &scene.annotations {
        for triangle in surfaces
            .triangles(&Geometry::Cube { size: [0.06; 3] })?
            .iter()
        {
            append_triangle(
                vertices,
                triangle,
                DMat4::from_translation(DVec3::from_array(note.position)),
                [1.0, 0.05, 0.05, 1.0],
                [1.0, 0.0],
            )?;
        }
    }
    Ok(())
}

pub fn vertices(scene: &Scene) -> Result<Vec<Vertex>> {
    vertices_placed(scene, &world_transforms(scene)?)
}

/// [`vertices`] for entities whose world matrices the caller made.
pub(crate) fn vertices_placed(
    scene: &Scene,
    world: &BTreeMap<String, DMat4>,
) -> Result<Vec<Vertex>> {
    let mut result = Vec::new();
    let mut surfaces = Surfaces::new(scene);
    for (id, entity) in &scene.entities {
        if let EntityKind::Mesh { geometry, material } = &entity.content {
            let material = material.as_deref();
            append_mesh(
                &mut result,
                scene,
                &mut surfaces,
                geometry,
                material,
                world[id],
            )?;
        }
    }
    append_annotations(&mut result, scene, &mut surfaces)?;
    Ok(result)
}

pub fn ray(scene: &Scene, width: u32, height: u32, x: f64, y: f64) -> Result<(DVec3, DVec3)> {
    if !x.is_finite() || !y.is_finite() {
        return Err(SceneError("invalid pointer coordinates".into()));
    }
    let camera = camera(scene, width, height)?;
    let inverse = camera.view_projection.inverse();
    let xy = [2.0 * x / width as f64 - 1.0, 1.0 - 2.0 * y / height as f64];
    let near = inverse * DVec4::new(xy[0], xy[1], 0.0, 1.0);
    let far = inverse * DVec4::new(xy[0], xy[1], 1.0, 1.0);
    let direction = (far.truncate() / far.w - near.truncate() / near.w).normalize();
    if !direction.is_finite() {
        return Err(SceneError("cannot create picking ray".into()));
    }
    Ok((camera.position, direction))
}

pub fn pick(scene: &Scene, origin: DVec3, direction: DVec3) -> Result<Option<Hit>> {
    if !origin.is_finite()
        || !direction.is_finite()
        || (direction.length_squared() - 1.0).abs() > 1e-6
    {
        return Err(SceneError(
            "picking ray must be finite and normalized".into(),
        ));
    }
    let world = world_transforms(scene)?;
    let mut closest: Option<Hit> = None;
    let mut surfaces = Surfaces::new(scene);
    for (id, entity) in &scene.entities {
        let EntityKind::Mesh { geometry, .. } = &entity.content else {
            continue;
        };
        for triangle in surfaces.triangles(geometry)?.iter() {
            let [a, b, c] = triangle.points.map(|p| world[id].transform_point3(p));
            let edge1 = b - a;
            let edge2 = c - a;
            let p = direction.cross(edge2);
            let determinant = edge1.dot(p);
            if determinant.abs() < 1e-12 {
                continue;
            }
            let inverse = 1.0 / determinant;
            let offset = origin - a;
            let u = offset.dot(p) * inverse;
            if !(0.0..=1.0).contains(&u) {
                continue;
            }
            let cross = offset.cross(edge1);
            let v = direction.dot(cross) * inverse;
            if v < 0.0 || u + v > 1.0 {
                continue;
            }
            let distance = edge2.dot(cross) * inverse;
            if distance >= 0.0 && closest.as_ref().is_none_or(|hit| distance < hit.distance) {
                closest = Some(Hit {
                    entity: id.clone(),
                    position: origin + direction * distance,
                    distance,
                });
            }
        }
    }
    Ok(closest)
}

pub fn door_for_entity(scene: &Scene, id: &str) -> Option<String> {
    let mut current = Some(id);
    while let Some(entity) = current {
        if let Some((id, _)) = scene.doors.iter().find(|(_, door)| door.entity == entity) {
            return Some(id.clone());
        }
        current = scene.entities.get(entity)?.parent.as_deref();
    }
    None
}
