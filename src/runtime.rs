//! Headless, read-only runtime for validated scene snapshots.
use crate::mesh::{DiagnosticCode, MeshAsset, PolygonTriangle};
use crate::scene::{EntityKind, Geometry, Result, Scene, SceneError};
use crate::transforms::world_matrices;
use glam::DVec3;
use std::{collections::BTreeMap, path::Path, rc::Rc};

pub mod motion;
mod occluders;
pub mod planar;
pub mod strike;
pub mod surface;
pub mod visibility;
pub mod weather;
pub use occluders::Occluders;

fn quads(geometry: &Geometry) -> Vec<[DVec3; 4]> {
    match geometry {
        Geometry::Asset { .. } => Vec::new(),
        Geometry::Plane { size } => {
            let (x, y) = (size[0] / 2.0, size[1] / 2.0);
            vec![[
                DVec3::new(-x, -y, 0.0),
                DVec3::new(x, -y, 0.0),
                DVec3::new(x, y, 0.0),
                DVec3::new(-x, y, 0.0),
            ]]
        }
        Geometry::Cube { size } => {
            let (x, y, z) = (size[0] / 2.0, size[1] / 2.0, size[2] / 2.0);
            vec![
                [
                    DVec3::new(-x, -y, z),
                    DVec3::new(x, -y, z),
                    DVec3::new(x, y, z),
                    DVec3::new(-x, y, z),
                ],
                [
                    DVec3::new(-x, y, -z),
                    DVec3::new(x, y, -z),
                    DVec3::new(x, -y, -z),
                    DVec3::new(-x, -y, -z),
                ],
                [
                    DVec3::new(x, -y, -z),
                    DVec3::new(x, y, -z),
                    DVec3::new(x, y, z),
                    DVec3::new(x, -y, z),
                ],
                [
                    DVec3::new(-x, y, -z),
                    DVec3::new(-x, -y, -z),
                    DVec3::new(-x, -y, z),
                    DVec3::new(-x, y, z),
                ],
                [
                    DVec3::new(x, y, -z),
                    DVec3::new(-x, y, -z),
                    DVec3::new(-x, y, z),
                    DVec3::new(x, y, z),
                ],
                [
                    DVec3::new(-x, -y, -z),
                    DVec3::new(x, -y, -z),
                    DVec3::new(x, -y, z),
                    DVec3::new(-x, -y, z),
                ],
            ]
        }
    }
}

/// UV layers of one face, picked apart only when a caller needs them.
#[derive(Clone, Copy)]
enum CornerUvs<'a> {
    None,
    Triangle(&'a BTreeMap<String, [[f64; 2]; 3]>),
    Polygon(&'a BTreeMap<String, Vec<[f64; 2]>>, [usize; 3]),
}

impl CornerUvs<'_> {
    fn layers(&self) -> BTreeMap<String, [[f64; 2]; 3]> {
        match self {
            Self::None => BTreeMap::new(),
            Self::Triangle(layers) => (*layers).clone(),
            Self::Polygon(layers, corners) => layers
                .iter()
                .map(|(name, uvs)| (name.clone(), corners.map(|corner| uvs[corner])))
                .collect(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SurfaceTriangle<'a> {
    pub(crate) points: [DVec3; 3],
    /// A zero normal stands for the normal of the triangle itself.
    pub(crate) normals: Option<[[f64; 3]; 3]>,
    pub(crate) colors: Option<[[f64; 4]; 3]>,
    pub(crate) material: Option<&'a str>,
    uvs: CornerUvs<'a>,
}

fn asset_triangles<'a>(id: &str, asset: &'a MeshAsset) -> Result<Vec<SurfaceTriangle<'a>>> {
    let point = |id: &String| DVec3::from_array(asset.vertices[id]);
    let material =
        |slot: Option<usize>| slot.and_then(|slot| asset.material_slots[slot].as_deref());
    let mut result: Vec<_> = asset
        .triangles
        .values()
        .map(|triangle| SurfaceTriangle {
            points: triangle.vertices.each_ref().map(point),
            normals: triangle.corner_normals,
            colors: triangle.corner_colors,
            uvs: CornerUvs::Triangle(&triangle.uv_layers),
            material: material(triangle.material_slot),
        })
        .collect();
    let tessellation = asset.tessellate_valid();
    // A face without area shows nothing, but a face that crosses itself would leave a hole.
    if let Some(problem) = tessellation
        .diagnostics
        .iter()
        .find(|problem| problem.code == DiagnosticCode::SelfIntersectingPolygon)
    {
        return Err(SceneError(format!(
            "mesh asset {id}: polygon {} crosses itself and has no surface",
            problem.polygon
        )));
    }
    for PolygonTriangle { polygon, corners } in &tessellation.triangles {
        let polygon = &asset.polygons[polygon];
        let face_normal = polygon.normal.unwrap_or_default();
        let normals = corners.map(|corner| {
            polygon
                .corner_normals
                .as_ref()
                .map(|normals| normals[corner])
                .filter(|normal| *normal != [0.; 3])
                .unwrap_or(face_normal)
        });
        result.push(SurfaceTriangle {
            points: corners.map(|corner| point(&polygon.vertices[corner])),
            normals: Some(normals),
            colors: polygon
                .corner_colors
                .as_ref()
                .map(|colors| corners.map(|corner| colors[corner])),
            uvs: CornerUvs::Polygon(&polygon.uv_layers, *corners),
            material: material(polygon.material_slot),
        });
    }
    Ok(result)
}

/// Surfaces of the geometry in a valid scene. Each mesh asset is triangulated once,
/// however many entities use it.
pub(crate) struct Surfaces<'a> {
    scene: &'a Scene,
    assets: BTreeMap<&'a str, Rc<[SurfaceTriangle<'a>]>>,
}

impl<'a> Surfaces<'a> {
    pub(crate) fn new(scene: &'a Scene) -> Self {
        Self {
            scene,
            assets: BTreeMap::new(),
        }
    }

    /// Triangles in entity coordinates.
    pub(crate) fn triangles(&mut self, geometry: &Geometry) -> Result<Rc<[SurfaceTriangle<'a>]>> {
        let Geometry::Asset { id } = geometry else {
            return Ok(primitive_triangles(geometry).into());
        };
        let (id, asset) = self
            .scene
            .mesh_assets
            .get_key_value(id)
            .expect("validated asset");
        if let Some(found) = self.assets.get(id.as_str()) {
            return Ok(found.clone());
        }
        let found: Rc<[_]> = asset_triangles(id, asset)?.into();
        self.assets.insert(id, found.clone());
        Ok(found)
    }
}

fn primitive_triangles<'a>(geometry: &Geometry) -> Vec<SurfaceTriangle<'a>> {
    quads(geometry)
        .into_iter()
        .flat_map(|quad| {
            [[0, 1, 2], [0, 2, 3]].map(|indices| SurfaceTriangle {
                points: indices.map(|i| quad[i]),
                normals: None,
                colors: None,
                uvs: CornerUvs::None,
                material: None,
            })
        })
        .collect()
}

/// Material binding resolved against the scene, including the preview default.
#[derive(Debug, Clone)]
pub struct PreparedMaterial {
    pub id: Option<String>,
    pub base_color: [f64; 4],
    pub roughness: f64,
    pub metallic: f64,
}

#[derive(Debug, Clone)]
pub struct PreparedTriangle {
    pub positions: [[f64; 3]; 3],
    pub normals: [[f64; 3]; 3],
    /// First UV layer in lexical order, when present.
    pub uvs: Option<[[f64; 2]; 3]>,
    pub uv_layers: BTreeMap<String, [[f64; 2]; 3]>,
    /// Linear RGBA of each corner. When present, it replaces the material base color.
    pub colors: Option<[[f64; 4]; 3]>,
    pub material: PreparedMaterial,
}

#[derive(Debug, Clone)]
pub struct PreparedMesh {
    /// Column-major world transform, including all parents.
    pub transform: [[f64; 4]; 4],
    pub triangles: Vec<PreparedTriangle>,
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub entity: String,
    pub position: [f64; 3],
    pub distance: f64,
}

#[derive(Debug)]
struct Collider {
    entity: String,
    min: DVec3,
    max: DVec3,
    triangles: Vec<(DVec3, DVec3, DVec3)>,
}

/// An immutable prepared snapshot. Rebuild after authored scene edits.
#[derive(Debug)]
pub struct PreparedScene {
    transforms: BTreeMap<String, [[f64; 4]; 4]>,
    meshes: BTreeMap<String, PreparedMesh>,
    colliders: Vec<Collider>,
}

impl PreparedScene {
    /// Read the scene without starting an editing session or taking an edit lock.
    pub fn load(path: &Path) -> Result<Self> {
        Self::new(&Scene::load(path)?)
    }

    pub fn new(scene: &Scene) -> Result<Self> {
        let world = world_matrices(scene)?;
        let transforms = world
            .iter()
            .map(|(id, m)| (id.clone(), m.to_cols_array_2d()))
            .collect();
        let mut meshes = BTreeMap::new();
        let mut colliders = Vec::new();
        let mut surfaces = Surfaces::new(scene);
        for (id, entity) in &scene.entities {
            let EntityKind::Mesh { geometry, material } = &entity.content else {
                continue;
            };
            let matrix = world[id];
            let normal_matrix = matrix.inverse().transpose();
            let mut prepared = Vec::new();
            let mut collider = Collider {
                entity: id.clone(),
                min: DVec3::splat(f64::INFINITY),
                max: DVec3::splat(f64::NEG_INFINITY),
                triangles: Vec::new(),
            };
            for triangle in surfaces.triangles(geometry)?.iter() {
                let points = triangle.points.map(|p| matrix.transform_point3(p));
                let [a, b, c] = points;
                let edge1 = b - a;
                let edge2 = c - a;
                let cross = edge1.cross(edge2);
                if points.iter().any(|p| !p.is_finite()) || !cross.is_finite() {
                    return Err(SceneError(format!("geometry exceeds runtime range: {id}")));
                }
                if cross == DVec3::ZERO {
                    continue;
                }
                let flat = normalize(cross)
                    .ok_or_else(|| SceneError(format!("geometry exceeds runtime range: {id}")))?;
                let normals = std::array::from_fn(|index| {
                    triangle
                        .normals
                        .and_then(|n| {
                            normalize(normal_matrix.transform_vector3(DVec3::from_array(n[index])))
                        })
                        .unwrap_or(flat)
                        .to_array()
                });
                let binding = material.as_deref().or(triangle.material);
                let surface = binding.map(|id| &scene.materials[id]);
                let uv_layers = triangle.uvs.layers();
                prepared.push(PreparedTriangle {
                    positions: points.map(|p| p.to_array()),
                    normals,
                    uvs: uv_layers.values().next().copied(),
                    uv_layers,
                    colors: triangle.colors,
                    material: PreparedMaterial {
                        id: binding.map(str::to_owned),
                        base_color: surface.map_or([0.65, 0.68, 0.72, 1.0], |m| m.base_color),
                        roughness: surface.map_or(0.6, |m| m.roughness),
                        metallic: surface.map_or(0.0, |m| m.metallic),
                    },
                });
                for point in points {
                    collider.min = collider.min.min(point);
                    collider.max = collider.max.max(point);
                }
                collider.triangles.push((a, edge1, edge2));
            }
            if !collider.triangles.is_empty() {
                colliders.push(collider);
            }
            meshes.insert(
                id.clone(),
                PreparedMesh {
                    transform: matrix.to_cols_array_2d(),
                    triangles: prepared,
                },
            );
        }
        Ok(Self {
            transforms,
            meshes,
            colliders,
        })
    }

    pub fn transforms(&self) -> &BTreeMap<String, [[f64; 4]; 4]> {
        &self.transforms
    }
    pub fn meshes(&self) -> &BTreeMap<String, PreparedMesh> {
        &self.meshes
    }

    /// Closest double-sided intersection, in metres. Range includes its endpoints.
    /// Direction need not have unit length; maximum distance may be infinity.
    pub fn raycast(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        max_distance: f64,
    ) -> Result<Option<Hit>> {
        let origin = DVec3::from_array(origin);
        let direction = normalize(DVec3::from_array(direction))
            .ok_or_else(|| SceneError("invalid ray direction".into()))?;
        if !origin.is_finite() || max_distance.is_nan() || max_distance < 0.0 {
            return Err(SceneError("invalid ray origin or range".into()));
        }
        Ok(self
            .closest_intersection(origin, direction, max_distance)
            .map(|(entity, distance)| Hit {
                entity: entity.to_owned(),
                position: (origin + direction * distance).to_array(),
                distance,
            }))
    }

    // Use the supplied direction and its own parameter range. A segment uses
    // its endpoint delta and the interval [0, 1], avoiding independent rounding
    // of a unit direction and a distance to its endpoint.
    fn closest_intersection(
        &self,
        origin: DVec3,
        direction: DVec3,
        mut range: f64,
    ) -> Option<(&str, f64)> {
        let mut closest = None;
        for collider in &self.colliders {
            if !intersects_bounds(origin, direction, range, collider.min, collider.max) {
                continue;
            }
            for &(a, edge1, edge2) in &collider.triangles {
                let Some(parameter) = triangle_parameter(origin, direction, a, edge1, edge2) else {
                    continue;
                };
                if (0.0..=range).contains(&parameter)
                    && (closest.is_none() || parameter < range)
                    && (origin + direction * parameter).is_finite()
                {
                    range = parameter;
                    closest = Some((collider.entity.as_str(), parameter));
                }
            }
        }
        closest
    }

    /// Closest intersection on a finite, nonzero segment between two points.
    pub fn segment_hit(&self, start: [f64; 3], end: [f64; 3]) -> Result<Option<Hit>> {
        let start = DVec3::from_array(start);
        let end = DVec3::from_array(end);
        let delta = end - start;
        let scale = delta.abs().max_element();
        let length = (delta / scale).length() * scale;
        if !length.is_finite() || length == 0.0 {
            return Err(SceneError("invalid segment".into()));
        }
        Ok(self
            .closest_intersection(start, delta, 1.0)
            .map(|(entity, parameter)| Hit {
                entity: entity.to_owned(),
                position: if parameter == 1.0 {
                    end
                } else {
                    start + delta * parameter
                }
                .to_array(),
                distance: parameter * length,
            }))
    }
}

/// Double-sided exact triangle test shared by the scene and occlusion trees.
fn triangle_parameter(
    origin: DVec3,
    direction: DVec3,
    a: DVec3,
    edge1: DVec3,
    edge2: DVec3,
) -> Option<f64> {
    let p = direction.cross(edge2);
    let determinant = edge1.dot(p);
    if determinant == 0.0 || !determinant.is_finite() {
        return None;
    }
    let offset = origin - a;
    let u = offset.dot(p) / determinant;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let cross = offset.cross(edge1);
    let v = direction.dot(cross) / determinant;
    if !(0.0..=1.0 - u).contains(&v) {
        return None;
    }
    let parameter = edge2.dot(cross) / determinant;
    parameter.is_finite().then_some(parameter)
}

fn normalize(value: DVec3) -> Option<DVec3> {
    let scale = value.abs().max_element();
    if !value.is_finite() || scale == 0.0 {
        return None;
    }
    Some((value / scale).normalize())
}

fn intersects_bounds(origin: DVec3, direction: DVec3, range: f64, min: DVec3, max: DVec3) -> bool {
    let mut near: f64 = 0.0;
    let mut far = range;
    for axis in 0..3 {
        if direction[axis] == 0.0 {
            if origin[axis] < min[axis] || origin[axis] > max[axis] {
                return false;
            }
        } else {
            let a = (min[axis] - origin[axis]) / direction[axis];
            let b = (max[axis] - origin[axis]) / direction[axis];
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return false;
            }
        }
    }
    true
}
