//! The operations on mesh assets. See `docs/operations.md`.
use crate::check::{FindingKind, validate as validate_mesh};
use crate::{DiagnosticCode, Tessellate};
use formora_core::error::{Code, Error, quoted};
use formora_core::json::pointer;
use formora_core::mesh::topology::{
    AttributeType, Domain, Element, Mesh, MeshError, Value as Attr,
};
use formora_core::mesh::{MeshAsset, MeshHandle};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{Command, check_new_id, unknown_mesh};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use std::collections::BTreeMap;

/// Calls [`Registry::add`] for each operation of this crate.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let triangle = json!({"mesh": "tri", "asset": {
        "vertices": {"a": [0, 0, 0], "b": [1, 0, 0], "c": [0, 1, 0]},
        "triangles": {"t": {
            "vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": null, "material_slot": null
        }},
        "material_slots": []
    }});
    let topo_tri = json!({
        "mesh": "tri",
        "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
        "faces": [[0, 1, 2]]
    });
    for operation in [
        Operation::edit(
            "mesh.create",
            "Create or replace a mesh from vertex positions and face index lists",
            create,
        )
        .example(topo_tri.clone()),
        Operation::query(
            "mesh.query",
            "Query paginated elements, adjacency, attributes and counts of a mesh",
            query,
        )
        .example_after(
            [("mesh.create", topo_tri.clone())],
            json!({"mesh": "tri", "domain": "face", "limit": 100}),
        ),
        Operation::edit(
            "mesh.attribute_set",
            "Create a named attribute layer or update values on a mesh",
            attribute_set,
        )
        .example_after(
            [("mesh.create", topo_tri.clone())],
            json!({
                "mesh": "tri",
                "name": "smooth",
                "domain": "face",
                "type": "bool",
                "values": {"f0": true}
            }),
        ),
        Operation::edit(
            "mesh.attribute_remove",
            "Remove a named attribute layer from a mesh",
            attribute_remove,
        )
        .example_after(
            [
                ("mesh.create", topo_tri.clone()),
                (
                    "mesh.attribute_set",
                    json!({
                        "mesh": "tri",
                        "name": "smooth",
                        "domain": "face",
                        "type": "bool",
                        "values": {"f0": true}
                    }),
                ),
            ],
            json!({"mesh": "tri", "name": "smooth"}),
        ),
        Operation::query(
            "mesh.validate",
            "Report non-manifold edges, winding, zero-area, duplicate and loose elements",
            validate,
        )
        .example_after([("mesh.create", topo_tri)], json!({"mesh": "tri"})),
        Operation::edit(
            "mesh.set_asset",
            "Create or replace a mesh asset with its vertices, faces and attributes",
            set_asset,
        )
        .example(triangle.clone()),
        Operation::edit(
            "mesh.set_vertices",
            "Move vertices of a mesh asset by their IDs",
            set_vertices,
        )
        .example_after(
            [("mesh.set_asset", triangle.clone())],
            json!({"mesh": "tri", "positions": {"c": [0, 2, 0]}}),
        ),
        Operation::edit(
            "mesh.delete_asset",
            "Delete a mesh asset that no entity uses",
            delete_asset,
        )
        .example_after([("mesh.set_asset", triangle)], json!({"mesh": "tri"})),
    ] {
        registry.add(operation)?;
    }
    crate::feedback::register(registry)?;
    crate::selection::register(registry)?;
    crate::primitives::register(registry)?;
    crate::transform::register(registry)?;
    crate::modeling::register(registry)?;
    crate::uv::register(registry)?;
    crate::boolean::register(registry)?;
    crate::modifier::register(registry)?;
    crate::paint::register(registry)?;
    crate::cleanup::register(registry)?;
    crate::procedural::register(registry)?;
    crate::generative::register(registry)?;
    crate::sculpt::register(registry)?;
    Ok(())
}

// ---- shared topology helpers ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum DomainArg {
    Vertex,
    Edge,
    Face,
    Corner,
}

impl From<DomainArg> for Domain {
    fn from(domain: DomainArg) -> Self {
        match domain {
            DomainArg::Vertex => Self::Vertex,
            DomainArg::Edge => Self::Edge,
            DomainArg::Face => Self::Face,
            DomainArg::Corner => Self::Corner,
        }
    }
}

impl From<Domain> for DomainArg {
    fn from(domain: Domain) -> Self {
        match domain {
            Domain::Vertex => Self::Vertex,
            Domain::Edge => Self::Edge,
            Domain::Face => Self::Face,
            Domain::Corner => Self::Corner,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum AttrTypeArg {
    Bool,
    I64,
    F64,
    Vec2,
    Vec3,
    Vec4,
    String,
}

impl From<AttrTypeArg> for AttributeType {
    fn from(kind: AttrTypeArg) -> Self {
        match kind {
            AttrTypeArg::Bool => Self::Bool,
            AttrTypeArg::I64 => Self::I64,
            AttrTypeArg::F64 => Self::F64,
            AttrTypeArg::Vec2 => Self::Vec2,
            AttrTypeArg::Vec3 => Self::Vec3,
            AttrTypeArg::Vec4 => Self::Vec4,
            AttrTypeArg::String => Self::String,
        }
    }
}

impl From<AttributeType> for AttrTypeArg {
    fn from(kind: AttributeType) -> Self {
        match kind {
            AttributeType::Bool => Self::Bool,
            AttributeType::I64 => Self::I64,
            AttributeType::F64 => Self::F64,
            AttributeType::Vec2 => Self::Vec2,
            AttributeType::Vec3 => Self::Vec3,
            AttributeType::Vec4 => Self::Vec4,
            AttributeType::String => Self::String,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct LayerInfo {
    /// Attribute layer name.
    name: String,
    /// Element domain holding this layer.
    domain: DomainArg,
    /// Value type of this layer.
    #[serde(rename = "type")]
    kind: AttrTypeArg,
}

#[derive(Serialize, JsonSchema)]
struct MeshStats {
    /// Number of vertices.
    vertices: usize,
    /// Number of edges.
    edges: usize,
    /// Number of faces.
    faces: usize,
    /// Number of corners.
    corners: usize,
    /// Euler characteristic: vertices - edges + faces.
    euler_characteristic: i64,
    /// Named attribute layers, sorted by name.
    layers: Vec<LayerInfo>,
}

fn stats_of(mesh: &Mesh) -> MeshStats {
    let vertices = mesh.count(Domain::Vertex);
    let edges = mesh.count(Domain::Edge);
    let faces = mesh.count(Domain::Face);
    let corners = mesh.count(Domain::Corner);
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    let layers = mesh
        .layers()
        .into_iter()
        .map(|layer| LayerInfo {
            name: layer.name,
            domain: layer.domain.into(),
            kind: layer.kind.into(),
        })
        .collect();
    MeshStats {
        vertices,
        edges,
        faces,
        corners,
        euler_characteristic,
        layers,
    }
}

fn mesh_error(path: impl Into<String>, error: MeshError) -> Error {
    Error::new(error.code.as_code(), path, error.message)
}

fn find_mesh<'a>(scene: &'a formora_core::scene::Scene, id: &str) -> Result<&'a MeshHandle> {
    scene
        .mesh_assets
        .get(id)
        .ok_or_else(|| unknown_mesh("/mesh", id))
}

fn attr_to_json(value: Attr) -> JsonValue {
    match value {
        Attr::Bool(v) => json!(v),
        Attr::I64(v) => json!(v),
        Attr::F64(v) => json!(v),
        Attr::Vec2(v) => json!(v),
        Attr::Vec3(v) => json!(v),
        Attr::Vec4(v) => json!(v),
        Attr::String(v) => json!(v),
    }
}

fn parse_number(value: &JsonValue, path: &str, what: &str) -> Result<f64> {
    let Some(number) = value.as_f64() else {
        return Err(Error::new(
            Code::MeshAttributeMismatch,
            path,
            format!("expected {what}"),
        ));
    };
    if !number.is_finite() {
        return Err(Error::new(
            Code::MeshInvalidValue,
            path,
            "a value must be finite",
        ));
    }
    Ok(number)
}

fn parse_vec<const N: usize>(value: &JsonValue, path: &str, kind: &str) -> Result<[f64; N]> {
    let Some(items) = value.as_array().filter(|items| items.len() == N) else {
        return Err(Error::new(
            Code::MeshAttributeMismatch,
            path,
            format!("expected {kind} as an array of {N} finite numbers"),
        ));
    };
    let mut out = [0.0; N];
    for (i, item) in items.iter().enumerate() {
        out[i] = parse_number(item, path, "a finite number")?;
    }
    Ok(out)
}

fn parse_attr(kind: AttributeType, value: &JsonValue, path: &str) -> Result<Attr> {
    match kind {
        AttributeType::Bool => value
            .as_bool()
            .map(Attr::Bool)
            .ok_or_else(|| Error::new(Code::MeshAttributeMismatch, path, "expected a boolean")),
        AttributeType::I64 => value.as_i64().map(Attr::I64).ok_or_else(|| {
            Error::new(
                Code::MeshAttributeMismatch,
                path,
                "expected a 64-bit integer",
            )
        }),
        AttributeType::F64 => parse_number(value, path, "a finite number").map(Attr::F64),
        AttributeType::Vec2 => parse_vec(value, path, "vec2").map(Attr::Vec2),
        AttributeType::Vec3 => parse_vec(value, path, "vec3").map(Attr::Vec3),
        AttributeType::Vec4 => parse_vec(value, path, "vec4").map(Attr::Vec4),
        AttributeType::String => value
            .as_str()
            .map(|text| Attr::String(text.to_owned()))
            .ok_or_else(|| Error::new(Code::MeshAttributeMismatch, path, "expected a string")),
    }
}

fn find_element(mesh: &Mesh, domain: Domain, id: &str) -> std::result::Result<Element, MeshError> {
    match domain {
        Domain::Vertex => mesh.vertex(id).map(Element::from),
        Domain::Edge => mesh.edge(id).map(Element::from),
        Domain::Face => mesh.face(id).map(Element::from),
        Domain::Corner => mesh.corner(id).map(Element::from),
    }
}

// ---- mesh.create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    /// The mesh asset ID. A new ID has 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Vertex positions [x, y, z] in metres, right-handed Z up. Finite numbers; at most 8,000,000 vertices.
    positions: Vec<[f64; 3]>,
    /// Faces as counterclockwise lists of vertex indices. Each face has 3 to 1024 corners; at most 2,000,000 faces.
    faces: Vec<Vec<u32>>,
}

#[derive(Serialize, JsonSchema)]
struct Created {
    /// The mesh asset ID.
    mesh: String,
    /// SHA-256 hex digest of the stored binary mesh asset.
    asset: String,
    /// Number of vertices.
    vertices: usize,
    /// Number of edges.
    edges: usize,
    /// Number of faces.
    faces: usize,
    /// Number of corners.
    corners: usize,
    /// Euler characteristic: vertices - edges + faces.
    euler_characteristic: i64,
}

fn create(cx: &mut EditContext, input: Create) -> Result<Created> {
    check_new_id("/mesh", &input.mesh)?;
    let mesh = Mesh::from_faces(&input.positions, &input.faces).map_err(|error| {
        let path = if error.message.starts_with("positions[") {
            "/positions"
        } else {
            "/faces"
        };
        mesh_error(path, error)
    })?;
    let vertices = mesh.count(Domain::Vertex);
    let edges = mesh.count(Domain::Edge);
    let faces = mesh.count(Domain::Face);
    let corners = mesh.count(Domain::Corner);
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    let handle = MeshHandle::from_topology(mesh, None);
    let asset = handle.id().to_string();
    let mesh_id = input.mesh;
    if let Ok((topo, _)) = handle.topology() {
        cx.scene_mut().prune_mesh_selections(&mesh_id, topo);
    }
    cx.scene_mut().multires.remove(&mesh_id);
    cx.scene_mut().mesh_assets.insert(mesh_id.clone(), handle);
    Ok(Created {
        mesh: mesh_id,
        asset,
        vertices,
        edges,
        faces,
        corners,
        euler_characteristic,
    })
}

// ---- mesh.query ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Query {
    /// The mesh asset ID.
    mesh: String,
    /// Element domain to paginate.
    domain: DomainArg,
    /// First element index in creation order.
    #[serde(default)]
    offset: usize,
    /// Maximum elements to return, from 1 to 1000.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 1000))]
    limit: usize,
}

fn default_limit() -> usize {
    100
}

#[derive(Serialize, JsonSchema)]
struct QueryResult {
    /// The mesh asset ID.
    mesh: String,
    /// Queried element domain.
    domain: DomainArg,
    /// Counts and layers of the whole mesh.
    stats: MeshStats,
    /// Total elements in the queried domain.
    total: usize,
    /// Requested offset.
    offset: usize,
    /// Requested limit.
    limit: usize,
    /// Paginated element records with adjacency and attribute values.
    elements: Vec<JsonValue>,
}

fn element_attributes(mesh: &Mesh, layer_names: &[&str], element: Element) -> JsonValue {
    let mut map = serde_json::Map::new();
    for name in layer_names {
        let value = mesh.value(name, element).expect("layer matches domain");
        map.insert((*name).to_owned(), attr_to_json(value));
    }
    JsonValue::Object(map)
}

fn query(cx: &mut QueryContext, input: Query) -> Result<QueryResult> {
    let handle = find_mesh(cx.scene()?, &input.mesh)?;
    let (mesh, _) = handle.topology()?;
    let domain: Domain = input.domain.into();
    let stats = stats_of(mesh);
    let total = mesh.count(domain);
    let layer_list = mesh.layers();
    let layer_names: Vec<&str> = layer_list
        .iter()
        .filter(|layer| layer.domain == domain)
        .map(|layer| layer.name.as_str())
        .collect();
    let elements = match domain {
        Domain::Vertex => mesh
            .vertices()
            .skip(input.offset)
            .take(input.limit)
            .map(|v| {
                let edges: Vec<_> = mesh
                    .vertex_edges(v)
                    .into_iter()
                    .map(|e| mesh.id(e))
                    .collect();
                let mut obj = json!({
                    "id": mesh.id(v),
                    "position": mesh.position(v),
                    "edges": edges,
                });
                if !layer_names.is_empty() {
                    obj["attributes"] = element_attributes(mesh, &layer_names, v.into());
                }
                obj
            })
            .collect(),
        Domain::Edge => mesh
            .edges()
            .skip(input.offset)
            .take(input.limit)
            .map(|e| {
                let vertices = mesh.edge_vertices(e).map(|v| mesh.id(v));
                let corners: Vec<_> = mesh
                    .edge_corners(e)
                    .into_iter()
                    .map(|c| mesh.id(c))
                    .collect();
                let faces: Vec<_> = mesh.edge_faces(e).into_iter().map(|f| mesh.id(f)).collect();
                let mut obj = json!({
                    "id": mesh.id(e),
                    "vertices": vertices,
                    "corners": corners,
                    "faces": faces,
                });
                if !layer_names.is_empty() {
                    obj["attributes"] = element_attributes(mesh, &layer_names, e.into());
                }
                obj
            })
            .collect(),
        Domain::Face => mesh
            .faces()
            .skip(input.offset)
            .take(input.limit)
            .map(|f| {
                let face_corners: Vec<_> = mesh.face_corners(f).collect();
                let corners: Vec<_> = face_corners.iter().map(|c| mesh.id(*c)).collect();
                let vertices: Vec<_> = face_corners
                    .iter()
                    .map(|c| mesh.id(mesh.corner_vertex(*c)))
                    .collect();
                let mut obj = json!({
                    "id": mesh.id(f),
                    "corners": corners,
                    "vertices": vertices,
                });
                if !layer_names.is_empty() {
                    obj["attributes"] = element_attributes(mesh, &layer_names, f.into());
                }
                obj
            })
            .collect(),
        Domain::Corner => mesh
            .faces()
            .flat_map(|f| mesh.face_corners(f))
            .skip(input.offset)
            .take(input.limit)
            .map(|c| {
                let mut obj = json!({
                    "id": mesh.id(c),
                    "vertex": mesh.id(mesh.corner_vertex(c)),
                    "edge": mesh.id(mesh.corner_edge(c)),
                    "face": mesh.id(mesh.corner_face(c)),
                    "next": mesh.id(mesh.next_corner(c)),
                });
                if !layer_names.is_empty() {
                    obj["attributes"] = element_attributes(mesh, &layer_names, c.into());
                }
                obj
            })
            .collect(),
    };
    Ok(QueryResult {
        mesh: input.mesh,
        domain: input.domain,
        stats,
        total,
        offset: input.offset,
        limit: input.limit,
        elements,
    })
}

// ---- mesh.attribute_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AttributeSet {
    /// The mesh asset ID.
    mesh: String,
    /// Attribute layer name, 1 to 160 bytes, unique across all domains.
    name: String,
    /// Element domain for this layer.
    domain: DomainArg,
    /// Value type for this layer.
    #[serde(rename = "type")]
    kind: AttrTypeArg,
    /// Map from element ID to value matching type.
    values: BTreeMap<String, JsonValue>,
}

#[derive(Serialize, JsonSchema)]
struct AttributeSetResult {
    /// The mesh asset ID.
    mesh: String,
    /// The attribute layer name.
    name: String,
    /// SHA-256 hex digest of the updated binary mesh asset.
    asset: String,
}

fn attribute_set(cx: &mut EditContext, input: AttributeSet) -> Result<AttributeSetResult> {
    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let domain: Domain = input.domain.into();
    let kind: AttributeType = input.kind.into();
    if let Some(existing) = mesh
        .layers()
        .into_iter()
        .find(|layer| layer.name == input.name)
    {
        if existing.domain != domain || existing.kind != kind {
            return Err(Error::new(
                Code::MeshAttributeMismatch,
                "/name",
                format!(
                    "layer {} already exists with domain {:?} and type {:?}",
                    quoted(&input.name),
                    existing.domain,
                    existing.kind
                ),
            ));
        }
    } else {
        mesh.add_layer(&input.name, domain, kind)
            .map_err(|error| mesh_error("/name", error))?;
    }
    for (element_id, raw) in &input.values {
        let path = pointer("/values", element_id);
        let element =
            find_element(&mesh, domain, element_id).map_err(|error| mesh_error(&path, error))?;
        let value = parse_attr(kind, raw, &path)?;
        mesh.set_value(&input.name, element, value)
            .map_err(|error| mesh_error(&path, error))?;
    }
    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(AttributeSetResult {
        mesh: input.mesh,
        name: input.name,
        asset,
    })
}

// ---- mesh.attribute_remove ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AttributeRemove {
    /// The mesh asset ID.
    mesh: String,
    /// Attribute layer name to remove.
    name: String,
}

#[derive(Serialize, JsonSchema)]
struct AttributeRemoved {
    /// The mesh asset ID.
    mesh: String,
    /// The removed attribute layer name.
    name: String,
    /// SHA-256 hex digest of the updated binary mesh asset.
    asset: String,
}

fn attribute_remove(cx: &mut EditContext, input: AttributeRemove) -> Result<AttributeRemoved> {
    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    mesh.remove_layer(&input.name)
        .map_err(|error| mesh_error("/name", error))?;
    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(AttributeRemoved {
        mesh: input.mesh,
        name: input.name,
        asset,
    })
}

// ---- mesh.validate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Validate {
    /// The mesh asset ID.
    mesh: String,
    /// Maximum findings to return, from 1 to 10000.
    #[serde(default = "default_max_findings")]
    #[schemars(range(min = 1, max = 10000))]
    max_findings: usize,
}

fn default_max_findings() -> usize {
    100
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum FindingKindArg {
    NonManifoldEdge,
    NonManifoldVertex,
    InconsistentWinding,
    ZeroAreaFace,
    DuplicateFaces,
    RepeatedVertex,
    LooseVertex,
}

impl From<FindingKind> for FindingKindArg {
    fn from(kind: FindingKind) -> Self {
        match kind {
            FindingKind::NonManifoldEdge => Self::NonManifoldEdge,
            FindingKind::NonManifoldVertex => Self::NonManifoldVertex,
            FindingKind::InconsistentWinding => Self::InconsistentWinding,
            FindingKind::ZeroAreaFace => Self::ZeroAreaFace,
            FindingKind::DuplicateFaces => Self::DuplicateFaces,
            FindingKind::RepeatedVertex => Self::RepeatedVertex,
            FindingKind::LooseVertex => Self::LooseVertex,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct FindingInfo {
    /// Problem kind.
    kind: FindingKindArg,
    /// Affected vertex IDs (at most 16).
    vertices: Vec<String>,
    /// Affected edge IDs (at most 16).
    edges: Vec<String>,
    /// Affected face IDs (at most 16).
    faces: Vec<String>,
    /// Elements omitted because each list ends at 16.
    omitted: usize,
}

#[derive(Serialize, JsonSchema)]
struct ValidateResult {
    /// The mesh asset ID.
    mesh: String,
    /// True when no validation problems were found.
    passed: bool,
    /// Total number of findings, including those omitted by max_findings.
    total: usize,
    /// Counts and layers of the mesh.
    stats: MeshStats,
    /// Up to max_findings problems in deterministic order.
    findings: Vec<FindingInfo>,
}

fn validate(cx: &mut QueryContext, input: Validate) -> Result<ValidateResult> {
    let (mesh, _) = find_mesh(cx.scene()?, &input.mesh)?.topology()?;
    let stats = stats_of(mesh);
    let report = validate_mesh(mesh, input.max_findings);
    let passed = report.passed();
    let total = report.total;
    let findings = report
        .findings
        .into_iter()
        .map(|finding| FindingInfo {
            kind: finding.kind.into(),
            vertices: finding.vertices,
            edges: finding.edges,
            faces: finding.faces,
            omitted: finding.omitted,
        })
        .collect();
    Ok(ValidateResult {
        mesh: input.mesh,
        passed,
        total,
        stats,
        findings,
    })
}

// ---- legacy mesh asset operations ----

/// What an edit made or changed.
#[derive(Serialize, JsonSchema)]
struct Target {
    /// The ID from the input.
    mesh: String,
}

/// The commands of `scene apply` call the mesh `id`.
fn apply(cx: &mut EditContext, command: &Command) -> Result<()> {
    command.apply(cx.scene_mut()).map_err(|error| match error {
        Error { path, .. } if path == "/id" => Error {
            path: "/mesh".into(),
            ..error
        },
        error => error,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetAsset {
    /// The mesh asset. A new ID has 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// The whole mesh. Positions are in metres, and faces are counterclockwise from the front.
    asset: MeshAsset,
}

fn set_asset(cx: &mut EditContext, input: SetAsset) -> Result<Target> {
    check_new_id("/mesh", &input.mesh)?;
    let mesh = input.mesh;
    let command = Command::SetMeshAsset {
        id: mesh.clone(),
        asset: input.asset,
    };
    apply(cx, &command)?;
    warn_about_polygons(cx, &mesh);
    Ok(Target { mesh })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetVertices {
    /// The mesh asset.
    mesh: String,
    /// The new position x, y, z in metres for each vertex ID. Other vertices stay.
    positions: BTreeMap<String, [f64; 3]>,
}

fn set_vertices(cx: &mut EditContext, input: SetVertices) -> Result<Target> {
    let mesh = input.mesh;
    let command = Command::SetMeshVertices {
        id: mesh.clone(),
        positions: input.positions,
    };
    apply(cx, &command)?;
    warn_about_polygons(cx, &mesh);
    Ok(Target { mesh })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteAsset {
    /// The mesh asset. No entity may use it.
    mesh: String,
}

fn delete_asset(cx: &mut EditContext, input: DeleteAsset) -> Result<Target> {
    let mesh = input.mesh;
    apply(cx, &Command::DeleteMeshAsset { id: mesh.clone() })?;
    Ok(Target { mesh })
}

/// Reports what the caller would otherwise only learn at the next image.
fn warn_about_polygons(cx: &mut EditContext, mesh: &str) {
    // The registry refuses an invalid mesh after the handler, with the reason.
    let Ok(Ok(tessellation)) = cx.scene().mesh(mesh).map(Tessellate::tessellate) else {
        return;
    };
    for diagnostic in tessellation.diagnostics {
        let code = match diagnostic.code {
            DiagnosticCode::DegeneratePolygon => Code::MeshDegeneratePolygon,
            DiagnosticCode::SelfIntersectingPolygon => Code::MeshSelfIntersectingPolygon,
            DiagnosticCode::CollapsedPolygonCorners => Code::MeshCollapsedPolygonCorners,
        };
        cx.warn(Warning {
            code,
            message: format!("polygon {:?}: {}", diagnostic.polygon, code.meaning()),
            path: pointer(
                &format!("/mesh_assets/{mesh}/polygons"),
                &diagnostic.polygon,
            ),
        });
    }
}
