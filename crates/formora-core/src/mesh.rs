//! Shared mesh assets: polygons, triangles and loose edges with data for each corner.
//! Component IDs are independent of position and ordering.
use crate::scene::{Result, SceneError, fail, unique_map, unique_set};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub mod editing;
mod handle;
pub mod topology;
mod validate;

pub use handle::MeshHandle;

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

#[derive(Serialize)]
struct SortedTriangle<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    corner_colors: Option<&'a [[f64; 4]; 3]>,
    corner_normals: Option<&'a [[f64; 3]; 3]>,
    material_slot: Option<usize>,
    uv_layers: &'a BTreeMap<String, [[f64; 2]; 3]>,
    vertices: &'a [String; 3],
}

#[derive(Serialize)]
struct SortedPolygon<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    corner_colors: Option<&'a [[f64; 4]]>,
    corner_normals: Option<&'a [[f64; 3]]>,
    material_slot: Option<usize>,
    normal: Option<&'a [f64; 3]>,
    smooth: bool,
    uv_layers: &'a BTreeMap<String, Vec<[f64; 2]>>,
    vertices: &'a [String],
}

struct SortedTriangles<'a>(&'a BTreeMap<String, Triangle>);

impl Serialize for SortedTriangles<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(id, triangle)| {
            (
                id,
                SortedTriangle {
                    corner_colors: triangle.corner_colors.as_ref(),
                    corner_normals: triangle.corner_normals.as_ref(),
                    material_slot: triangle.material_slot,
                    uv_layers: &triangle.uv_layers,
                    vertices: &triangle.vertices,
                },
            )
        }))
    }
}

struct SortedPolygons<'a>(&'a BTreeMap<String, Polygon>);

impl Serialize for SortedPolygons<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(id, polygon)| {
            (
                id,
                SortedPolygon {
                    corner_colors: polygon.corner_colors.as_deref(),
                    corner_normals: polygon.corner_normals.as_deref(),
                    material_slot: polygon.material_slot,
                    normal: polygon.normal.as_ref(),
                    smooth: polygon.smooth,
                    uv_layers: &polygon.uv_layers,
                    vertices: &polygon.vertices,
                },
            )
        }))
    }
}

// Fields are in ASCII alphabetical order to match `serde_json::Value::sort_all_objects`.
#[derive(Serialize)]
struct SortedMeshAsset<'a> {
    #[serde(skip_serializing_if = "is_zero")]
    active_material_index: usize,
    #[serde(skip_serializing_if = "is_empty_slice")]
    diagnostics: &'a [String],
    #[serde(skip_serializing_if = "is_empty_set")]
    edge_seams: &'a BTreeSet<String>,
    #[serde(skip_serializing_if = "is_empty_edges")]
    edges: &'a BTreeMap<String, [String; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    editing: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    integer_attributes: Option<Value>,
    material_slots: &'a [Option<String>],
    #[serde(skip_serializing_if = "is_empty_polygons")]
    polygons: SortedPolygons<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recipe: Option<Value>,
    #[serde(skip_serializing_if = "is_empty_set")]
    smooth_triangles: &'a BTreeSet<String>,
    triangles: SortedTriangles<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uv_layout: Option<Value>,
    #[serde(skip_serializing_if = "is_empty_slice")]
    vertex_groups: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    vertex_weights: Option<&'a Named<Named<f64>>>,
    vertices: &'a BTreeMap<String, [f64; 3]>,
}

fn sorted_value<T: Serialize>(value: &T) -> Value {
    let mut json = serde_json::to_value(value).expect("a mesh is JSON");
    json.sort_all_objects();
    json
}

fn is_empty_slice(value: &&[String]) -> bool {
    value.is_empty()
}

fn is_empty_set(value: &&BTreeSet<String>) -> bool {
    value.is_empty()
}

fn is_empty_edges(value: &&BTreeMap<String, [String; 2]>) -> bool {
    value.is_empty()
}

fn is_empty_polygons(value: &SortedPolygons<'_>) -> bool {
    value.0.is_empty()
}

const FORMESH_MAGIC: &[u8; 8] = b"FORMESH\0";
const FORASST_MAGIC: &[u8; 8] = b"FORASST\0";
const FORASST_VERSION: u32 = 1;
const FORASST_HEADER: usize = 8 + 4 + 8;

/// Canonical sorted compact JSON bytes of [`topology::AssetRest`].
fn rest_to_bytes(rest: &topology::AssetRest) -> Vec<u8> {
    let mut value = serde_json::to_value(rest).expect("asset metadata is JSON");
    value.sort_all_objects();
    value.to_string().into_bytes()
}

/// Canonical sorted compact JSON bytes of a legacy [`MeshAsset`].
fn legacy_to_bytes(mesh: &MeshAsset) -> Vec<u8> {
    // Stream mesh geometry directly in sorted field order instead of building a Value tree.
    let sorted = SortedMeshAsset {
        active_material_index: mesh.active_material_index,
        diagnostics: &mesh.diagnostics,
        edge_seams: &mesh.edge_seams,
        edges: &mesh.edges,
        editing: mesh.editing.as_ref().map(sorted_value),
        integer_attributes: mesh.integer_attributes.as_ref().map(sorted_value),
        material_slots: &mesh.material_slots,
        polygons: SortedPolygons(&mesh.polygons),
        recipe: mesh.recipe.as_ref().map(sorted_value),
        smooth_triangles: &mesh.smooth_triangles,
        triangles: SortedTriangles(&mesh.triangles),
        uv_layout: mesh.uv_layout.as_ref().map(sorted_value),
        vertex_groups: &mesh.vertex_groups,
        vertex_weights: mesh.vertex_weights.as_ref(),
        vertices: &mesh.vertices,
    };
    serde_json::to_vec(&sorted).expect("a mesh is JSON")
}

/// Binary encoding of a topology [`topology::Mesh`] with optional non-default [`topology::AssetRest`].
/// Bare `FORMESH\0` bytes are emitted when `rest` is absent or default.
pub fn encode_topology(mesh: &topology::Mesh, rest: Option<&topology::AssetRest>) -> Vec<u8> {
    let mesh_bytes = mesh.encode();
    let Some(rest) = rest.filter(|rest| **rest != topology::AssetRest::default()) else {
        return mesh_bytes;
    };
    let rest_bytes = rest_to_bytes(rest);
    let mut out = Vec::with_capacity(FORASST_HEADER + mesh_bytes.len() + rest_bytes.len());
    out.extend_from_slice(FORASST_MAGIC);
    out.extend_from_slice(&FORASST_VERSION.to_le_bytes());
    out.extend_from_slice(&(mesh_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&mesh_bytes);
    out.extend_from_slice(&rest_bytes);
    out
}

/// Decodes a `FORMESH\0`, `FORASST\0`, or canonical legacy JSON v1 mesh asset into topology form.
pub fn topology_from_bytes(bytes: &[u8]) -> Result<(topology::Mesh, Option<topology::AssetRest>)> {
    if bytes.starts_with(FORMESH_MAGIC) {
        let mesh = topology::Mesh::decode(bytes).map_err(|error| SceneError(error.to_string()))?;
        return Ok((mesh, None));
    }
    if bytes.starts_with(FORASST_MAGIC) {
        let (header, body) = bytes
            .split_at_checked(FORASST_HEADER)
            .ok_or_else(|| SceneError("the mesh asset header ends too early".into()))?;
        let version = u32::from_le_bytes(header[8..12].try_into().expect("4 bytes"));
        if version != FORASST_VERSION {
            return fail(format!(
                "unsupported mesh asset version {version}, expected {FORASST_VERSION}"
            ));
        }
        let mesh_len = u64::from_le_bytes(header[12..20].try_into().expect("8 bytes"));
        let mesh_len = usize::try_from(mesh_len)
            .map_err(|_| SceneError("the embedded mesh length does not fit".into()))?;
        let (mesh_bytes, rest_bytes) = body
            .split_at_checked(mesh_len)
            .ok_or_else(|| SceneError("the embedded mesh ends too early".into()))?;
        let mesh =
            topology::Mesh::decode(mesh_bytes).map_err(|error| SceneError(error.to_string()))?;
        let rest: topology::AssetRest =
            serde_json::from_slice(rest_bytes).map_err(|error| SceneError(error.to_string()))?;
        if rest == topology::AssetRest::default() {
            return fail("a mesh asset without metadata must use FORMESH encoding");
        }
        if rest_to_bytes(&rest) != rest_bytes {
            return fail("the mesh asset metadata is not in canonical form");
        }
        return Ok((mesh, Some(rest)));
    }
    let mesh = legacy_from_bytes(bytes)?;
    let (topology, rest) =
        topology::Mesh::from_asset(&mesh).map_err(|error| SceneError(error.to_string()))?;
    let rest = (rest != topology::AssetRest::default()).then_some(rest);
    Ok((topology, rest))
}

fn legacy_from_bytes(bytes: &[u8]) -> Result<MeshAsset> {
    let mesh = serde_json::from_slice(bytes).map_err(|error| SceneError(error.to_string()))?;
    if legacy_to_bytes(&mesh) != bytes {
        return fail("the mesh is not in the form in which Formora writes it");
    }
    Ok(mesh)
}

/// The content of a mesh as an asset of a project. The same mesh gives the same bytes.
/// Valid meshes use the binary encoding of [`topology::Mesh`]; invalid meshes fall back to
/// canonical JSON so content-addressing and rule-checking readers still see them.
pub fn to_bytes(mesh: &MeshAsset) -> Vec<u8> {
    match topology::Mesh::from_asset(mesh) {
        Ok((topology, rest)) => encode_topology(&topology, Some(&rest)),
        Err(_) => legacy_to_bytes(mesh),
    }
}

/// Reads binary `FORMESH\0` / `FORASST\0` mesh assets or canonical legacy JSON v1 mesh assets.
pub fn from_bytes(bytes: &[u8]) -> Result<MeshAsset> {
    if bytes.starts_with(FORMESH_MAGIC) || bytes.starts_with(FORASST_MAGIC) {
        let (mesh, rest) = topology_from_bytes(bytes)?;
        let rest = rest.unwrap_or_default();
        return mesh
            .to_asset(&rest)
            .map_err(|error| SceneError(error.to_string()));
    }
    legacy_from_bytes(bytes)
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reference_to_bytes(mesh: &MeshAsset) -> Vec<u8> {
        let mut value = serde_json::to_value(mesh).expect("a mesh is JSON");
        value.sort_all_objects();
        value.to_string().into_bytes()
    }

    fn grid_mesh(side: usize) -> MeshAsset {
        let vertices: BTreeMap<String, [f64; 3]> = (0..=side)
            .flat_map(|x| (0..=side).map(move |y| (format!("v{x}_{y}"), [x as f64, y as f64, 0.0])))
            .collect();
        let triangles: BTreeMap<String, Triangle> = (0..side)
            .flat_map(|x| (0..side).map(move |y| (x, y)))
            .map(|(x, y)| {
                let corners = [(x, y), (x + 1, y), (x, y + 1)].map(|(x, y)| format!("v{x}_{y}"));
                let triangle = Triangle {
                    vertices: corners,
                    uv_layers: BTreeMap::new(),
                    corner_normals: None,
                    corner_colors: None,
                    material_slot: None,
                };
                (format!("t{x}_{y}"), triangle)
            })
            .collect();
        MeshAsset {
            vertices,
            triangles,
            ..MeshAsset::default()
        }
    }

    #[test]
    fn to_bytes_matches_sorted_json_value_for_all_field_combinations() {
        // 1. Default empty mesh
        let empty = MeshAsset::default();
        assert_eq!(legacy_to_bytes(&empty), reference_to_bytes(&empty));
        let empty_bin = to_bytes(&empty);
        assert!(empty_bin.starts_with(FORMESH_MAGIC));
        assert_eq!(from_bytes(&empty_bin).unwrap(), empty);

        // 2. Minimal triangle and polygon (optional fields None / false / empty / zero)
        let mut minimal = MeshAsset::default();
        minimal.vertices.insert("v0".into(), [0.0, 0.0, 0.0]);
        minimal.vertices.insert("v1".into(), [-0.0, 1.0, 1e-12]);
        minimal.vertices.insert("v2".into(), [0.5, 0.5, -2.5]);
        minimal.triangles.insert(
            "t0".into(),
            Triangle {
                vertices: ["v0".into(), "v1".into(), "v2".into()],
                uv_layers: BTreeMap::new(),
                corner_normals: None,
                corner_colors: None,
                material_slot: None,
            },
        );
        minimal.polygons.insert(
            "p0".into(),
            Polygon {
                vertices: vec!["v0".into(), "v1".into(), "v2".into()],
                uv_layers: BTreeMap::new(),
                corner_normals: None,
                corner_colors: None,
                normal: None,
                smooth: false,
                material_slot: None,
            },
        );
        minimal.material_slots.push(None);
        minimal.active_material_index = 0;
        // `p0` has no stored edges, so `to_bytes` falls back to canonical sorted JSON.
        assert_eq!(legacy_to_bytes(&minimal), reference_to_bytes(&minimal));
        let minimal_bin = to_bytes(&minimal);
        assert_eq!(minimal_bin, reference_to_bytes(&minimal));
        assert_eq!(from_bytes(&minimal_bin).unwrap(), minimal);

        // 3. Fully populated mesh exercising every field and skip_serializing_if branch
        let mut full = MeshAsset::default();
        full.vertices.insert("vb".into(), [1.0, -0.0, 3.25]);
        full.vertices.insert("va".into(), [0.0, 0.0, 0.0]);
        full.vertices.insert("vc".into(), [0.0, 1.0, 0.0]);
        full.edges.insert("e1".into(), ["vb".into(), "vc".into()]);
        full.edges.insert("e0".into(), ["va".into(), "vb".into()]);

        let mut tri_uvs = BTreeMap::new();
        tri_uvs.insert("UV1".into(), [[0.1, 0.2], [0.3, 0.4], [0.5, 0.6]]);
        tri_uvs.insert("UV0".into(), [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        full.triangles.insert(
            "t0".into(),
            Triangle {
                vertices: ["va".into(), "vb".into(), "vc".into()],
                uv_layers: tri_uvs,
                corner_normals: Some([[0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]]),
                corner_colors: Some([
                    [1.0, 0.0, 0.0, 1.0],
                    [0.0, 1.0, 0.0, 0.5],
                    [0.0, 0.0, 1.0, 1.0],
                ]),
                material_slot: Some(1),
            },
        );

        let mut poly_uvs = BTreeMap::new();
        poly_uvs.insert("UV1".into(), vec![[0.1, 0.2], [0.3, 0.4], [0.5, 0.6]]);
        poly_uvs.insert("UV0".into(), vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        full.polygons.insert(
            "p0".into(),
            Polygon {
                vertices: vec!["va".into(), "vb".into(), "vc".into()],
                uv_layers: poly_uvs,
                corner_normals: Some(vec![[0.0, 0.0, 1.0]; 3]),
                corner_colors: Some(vec![[0.2, 0.4, 0.6, 1.0]; 3]),
                normal: Some([0.0, 0.0, 1.0]),
                smooth: true,
                material_slot: Some(0),
            },
        );

        full.uv_layout = Some(UvLayout {
            layers: vec!["UV0".into(), "UV1".into()],
            active: Some("UV0".into()),
        });
        full.material_slots = vec![Some("mat_a".into()), None];
        full.active_material_index = 1;
        full.recipe = Some(PrimitiveRecipe {
            primitive: json!({"z": 1, "a": {"y": 2, "b": 3}}),
            max_components: 16,
            edited: true,
            creation_frame: Some(json!({"z": [1, 2], "a": 0})),
        });
        full.diagnostics = vec!["warn.b".into(), "warn.a".into()];
        full.editing = Some(editing::Editing {
            preview: false,
            mode: BTreeSet::from([editing::Domain::Edge, editing::Domain::Face]),
            selected: editing::Elements {
                vertices: BTreeSet::from(["vb".into(), "va".into()]),
                edges: BTreeSet::from(["e0".into()]),
                faces: BTreeSet::from([editing::FaceRef::Triangle("t0".into())]),
            },
            hidden: editing::Elements::default(),
            history: vec![
                editing::Component::Vertex { id: "va".into() },
                editing::Component::Edge { id: "e0".into() },
                editing::Component::Face {
                    face: editing::FaceRef::Polygon("p0".into()),
                },
            ],
            active_face: Some(editing::FaceRef::Polygon("p0".into())),
        });
        full.vertex_groups = vec!["g1".into(), "g0".into()];
        let mut weights_va = BTreeMap::new();
        weights_va.insert("g1".into(), 0.25);
        weights_va.insert("g0".into(), 0.75);
        let mut weights = BTreeMap::new();
        weights.insert("va".into(), Named(weights_va));
        full.vertex_weights = Some(Named(weights));
        full.edge_seams = BTreeSet::from(["e1".into(), "e0".into()]);
        full.smooth_triangles = BTreeSet::from(["t0".into()]);

        let mut attr_v = BTreeMap::new();
        attr_v.insert("va".into(), 1);
        attr_v.insert("vb".into(), 2);
        let mut attr_e = BTreeMap::new();
        attr_e.insert("e0".into(), 3);
        let mut attr_p = BTreeMap::new();
        attr_p.insert("p0".into(), 4);
        let mut attr_t = BTreeMap::new();
        attr_t.insert("t0".into(), 5);
        full.integer_attributes = Some(IntegerAttributes {
            vertices: Named(BTreeMap::from([("id".into(), Named(attr_v))])),
            edges: Named(BTreeMap::from([("id".into(), Named(attr_e))])),
            polygons: Named(BTreeMap::from([("id".into(), Named(attr_p))])),
            triangles: Named(BTreeMap::from([("id".into(), Named(attr_t))])),
        });

        // `full` and `alt` omit edge `vc-va` and some attribute entries, so `to_bytes` falls back
        // to canonical sorted JSON while valid meshes use `FORMESH\0` / `FORASST\0`.
        assert_eq!(legacy_to_bytes(&full), reference_to_bytes(&full));
        let bytes = to_bytes(&full);
        assert_eq!(bytes, reference_to_bytes(&full));
        assert_eq!(from_bytes(&bytes).unwrap(), full);

        // Also cover editing.preview == true (omitted) and recipe.creation_frame == None (omitted)
        let mut alt = full.clone();
        alt.editing.as_mut().unwrap().preview = true;
        alt.recipe.as_mut().unwrap().creation_frame = None;
        alt.uv_layout.as_mut().unwrap().active = None;
        assert_eq!(legacy_to_bytes(&alt), reference_to_bytes(&alt));
        let alt_bytes = to_bytes(&alt);
        assert_eq!(alt_bytes, reference_to_bytes(&alt));
        assert_eq!(from_bytes(&alt_bytes).unwrap(), alt);
    }

    #[test]
    fn to_bytes_matches_reference_on_a_3600_triangle_mesh() {
        let mesh = grid_mesh(60);
        assert_eq!(mesh.triangles.len(), 3600);
        let expected = reference_to_bytes(&mesh);
        assert_eq!(legacy_to_bytes(&mesh), expected);
        let binary = to_bytes(&mesh);
        assert!(binary.starts_with(FORMESH_MAGIC));
        assert_eq!(from_bytes(&binary).unwrap(), mesh);
    }
}
