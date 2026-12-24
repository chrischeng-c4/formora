//! Shared mesh assets: polygons, triangles and loose edges with data for each corner.
//! Component IDs are independent of position and ordering.
use crate::scene::{Result, unique_map, unique_set};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub mod editing;
mod tessellation;
mod validate;

/// A map with unique keys that can be the value of another map.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Named<T>(pub BTreeMap<String, T>);

impl<T> Default for Named<T> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Named<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        unique_map(deserializer).map(Self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Triangle {
    pub vertices: [String; 3],
    /// One value for each corner, in the same order as vertices.
    #[serde(deserialize_with = "unique_map")]
    pub uv_layers: BTreeMap<String, [[f64; 2]; 3]>,
    pub corner_normals: Option<[[f64; 3]; 3]>,
    /// Linear RGBA with straight alpha. It replaces the base color of the material.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corner_colors: Option<[[f64; 4]; 3]>,
    pub material_slot: Option<usize>,
}

/// Triangulation time grows faster than the corner count, and scenes are untrusted input.
pub const MAX_POLYGON_CORNERS: usize = 1024;

/// A face with three corners or more. Every list has one value for each corner,
/// in the same order as vertices.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Polygon {
    /// Counterclockwise when seen from the front.
    pub vertices: Vec<String>,
    #[serde(deserialize_with = "unique_map")]
    pub uv_layers: BTreeMap<String, Vec<[f64; 2]>>,
    /// Unit vectors. A zero vector uses the polygon normal.
    pub corner_normals: Option<Vec<[f64; 3]>>,
    /// Linear RGBA with straight alpha. It replaces the base color of the material.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corner_colors: Option<Vec<[f64; 4]>>,
    /// Authored face normal. Without it, the shape gives the normal.
    pub normal: Option<[f64; 3]>,
    pub smooth: bool,
    pub material_slot: Option<usize>,
}

/// The UV layers that every face has, in display order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UvLayout {
    pub layers: Vec<String>,
    pub active: Option<String>,
}

/// How a generated mesh was made. Formora keeps the parameters as they are.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrimitiveRecipe {
    #[serde(deserialize_with = "crate::json::unique_value")]
    pub primitive: Value,
    pub max_components: usize,
    /// The mesh changed after it was generated, so building it again loses changes.
    pub edited: bool,
    #[serde(
        default,
        deserialize_with = "crate::json::optional_unique_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub creation_frame: Option<Value>,
}

/// Attribute name, then element ID, then value. Each attribute covers every element.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct IntegerAttributes {
    pub vertices: Named<Named<i32>>,
    pub edges: Named<Named<i32>>,
    pub polygons: Named<Named<i32>>,
    pub triangles: Named<Named<i32>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MeshAsset {
    #[serde(deserialize_with = "unique_map")]
    pub vertices: BTreeMap<String, [f64; 3]>,
    #[serde(deserialize_with = "unique_map")]
    pub triangles: BTreeMap<String, Triangle>,
    /// Every side of a polygon needs an edge. Other edges are loose.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub edges: BTreeMap<String, [String; 2]>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub polygons: BTreeMap<String, Polygon>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_layout: Option<UvLayout>,
    pub material_slots: Vec<Option<String>>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub active_material_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<PrimitiveRecipe>,
    /// Codes that the generator of the mesh reported.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editing: Option<editing::Editing>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vertex_groups: Vec<String>,
    /// Vertex ID, then vertex group, then weight from 0 to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertex_weights: Option<Named<Named<f64>>>,
    #[serde(
        default,
        deserialize_with = "unique_set",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub edge_seams: BTreeSet<String>,
    #[serde(
        default,
        deserialize_with = "unique_set",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub smooth_triangles: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integer_attributes: Option<IntegerAttributes>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128
}

/// One triangle of a polygon. Corners are positions in the vertex list of the polygon,
/// so UVs, normals and colors of the corners stay available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolygonTriangle {
    pub polygon: String,
    pub corners: [usize; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCode {
    /// All corners are on one line or in one point. There are no triangles.
    DegeneratePolygon,
    /// The outline crosses or overlaps itself. There are no triangles.
    SelfIntersectingPolygon,
    /// The triangles are complete, but do not use some repeated points or spikes.
    CollapsedPolygonCorners,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TessellationDiagnostic {
    pub polygon: String,
    pub code: DiagnosticCode,
    /// The corners that no triangle uses.
    pub corners: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Tessellation {
    pub triangles: Vec<PolygonTriangle>,
    pub diagnostics: Vec<TessellationDiagnostic>,
}

impl MeshAsset {
    /// Triangles for all polygons, in ID order. Stored triangles are not included.
    /// A polygon that has no triangulation gets a diagnostic and does not stop the others.
    pub fn tessellate(&self) -> Result<Tessellation> {
        self.validate()?;
        Ok(self.tessellate_valid())
    }

    pub(crate) fn tessellate_valid(&self) -> Tessellation {
        let mut output = Tessellation::default();
        for (id, polygon) in &self.polygons {
            let points: Vec<_> = polygon.vertices.iter().map(|v| self.vertices[v]).collect();
            let (triangles, problem) = tessellation::triangulate(&points);
            output
                .triangles
                .extend(triangles.into_iter().map(|corners| PolygonTriangle {
                    polygon: id.clone(),
                    corners,
                }));
            output
                .diagnostics
                .extend(problem.map(|problem| TessellationDiagnostic {
                    polygon: id.clone(),
                    code: problem.code,
                    corners: problem.corners,
                }));
        }
        output
    }
}
