//! The triangles of any scene geometry. Drawing and ray casts start from them.
use crate::{DiagnosticCode, PolygonTriangle, tessellate_valid};
use formora_core::mesh::MeshAsset;
use formora_core::scene::{Geometry, Result, Scene, SceneError};
use glam::DVec3;
use std::{collections::BTreeMap, rc::Rc};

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
pub struct SurfaceTriangle<'a> {
    pub points: [DVec3; 3],
    /// A zero normal stands for the normal of the triangle itself.
    pub normals: Option<[[f64; 3]; 3]>,
    pub colors: Option<[[f64; 4]; 3]>,
    pub material: Option<&'a str>,
    uvs: CornerUvs<'a>,
}

impl SurfaceTriangle<'_> {
    pub fn uv_layers(&self) -> BTreeMap<String, [[f64; 2]; 3]> {
        self.uvs.layers()
    }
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
    let tessellation = tessellate_valid(asset);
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
pub struct Surfaces<'a> {
    scene: &'a Scene,
    assets: BTreeMap<&'a str, Rc<[SurfaceTriangle<'a>]>>,
}

impl<'a> Surfaces<'a> {
    pub fn new(scene: &'a Scene) -> Self {
        Self {
            scene,
            assets: BTreeMap::new(),
        }
    }

    /// Triangles in entity coordinates.
    pub fn triangles(&mut self, geometry: &Geometry) -> Result<Rc<[SurfaceTriangle<'a>]>> {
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
