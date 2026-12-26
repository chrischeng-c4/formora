//! Hard-surface mesh modeling operations: `mesh.extrude`, `mesh.inset`, `mesh.bevel`,
//! `mesh.loop_cut`, `mesh.subdivide`, `mesh.knife`, `mesh.bridge`, and `mesh.fill`.
//! See `docs/mesh-modeling.md`.
pub mod bevel;
pub mod bridge;
pub mod extrude;
pub mod fill;
pub mod inset;
pub mod knife;
pub mod loop_cut;
pub mod subdivide;

use crate::queries::vertex_fan;
use crate::selection::{InlineSelector, SelectorInput, resolve_selector};
use crate::uv::math::{
    ZERO_LEN_EPS, add3, cross3, dot3, face_normal_unit, norm3, normalize3, sub3,
};
use formora_core::error::{Code, Error};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{
    Corner, Domain, Edge, Face, Mesh, MeshError, Value as Attr, Vertex,
};
use formora_core::operation::{EditContext, Operation, RegistrationError, Registry, Result};
use formora_core::scene::{Scene, SelectionDomain, unknown_mesh};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use std::collections::{BTreeMap, BTreeSet};

/// Tolerance for geometric plane/coplanarity checks in metres.
pub const GEOM_EPS: f64 = 1e-12;

/// Registers all eight hard-surface modeling operations in `registry`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || {
        (
            "mesh.primitive_cube",
            json!({"mesh": "seat", "size": [1, 1, 1]}),
        )
    };
    let plane = || {
        (
            "mesh.primitive_plane",
            json!({"mesh": "seat", "size": [1, 1]}),
        )
    };
    let two_caps = || {
        (
            "mesh.create",
            json!({
                "mesh": "tube",
                "positions": [[0,0,0],[1,0,0],[1,1,0],[0,1,0],[0,0,1],[1,0,1],[1,1,1],[0,1,1]],
                "faces": [[0,3,2,1],[4,5,6,7]]
            }),
        )
    };
    let open_box = || {
        (
            "mesh.create",
            json!({
                "mesh": "box",
                "positions": [[0,0,0],[1,0,0],[1,1,0],[0,1,0],[0,0,1],[1,0,1],[1,1,1],[0,1,1]],
                "faces": [[0,3,2,1],[0,1,5,4],[1,2,6,5],[2,3,7,6],[3,0,4,7]]
            }),
        )
    };

    for operation in [
        Operation::edit(
            "mesh.extrude",
            "Extrude selected faces, edges, or vertices along a normal or direction",
            extrude::extrude_op,
        )
        .example_after(
            [cube()],
            json!({
                "mesh": "seat",
                "select": {"domain": "face", "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1}}},
                "distance": 0.5,
                "mode": "region"
            }),
        ),
        Operation::edit(
            "mesh.inset",
            "Inset selected faces inward with uniform thickness and optional depth",
            inset::inset_op,
        )
        .example_after(
            [plane()],
            json!({"mesh": "seat", "select": "all", "thickness": 0.1}),
        ),
        Operation::edit(
            "mesh.bevel",
            "Bevel selected edges or vertices with configurable width, segments, profile, and clamping",
            bevel::bevel_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "select": {"all": []}, "width": 0.1, "segments": 1}),
        ),
        Operation::edit(
            "mesh.loop_cut",
            "Insert parallel edge loops along a quad edge ring with optional slide",
            loop_cut::loop_cut_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "edge": "e0", "cuts": 1, "slide": 0.0}),
        ),
        Operation::edit(
            "mesh.subdivide",
            "Subdivide selected faces planarly without altering shape or volume",
            subdivide::subdivide_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "select": "all", "cuts": 1}),
        ),
        Operation::edit(
            "mesh.knife",
            "Cut mesh faces with a plane or a 3D polyline projected along an explicit direction",
            knife::knife_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "plane": {"point": [0, 0, 0], "normal": [1, 0, 0]}}),
        ),
        Operation::edit(
            "mesh.bridge",
            "Connect two closed simple edge loops with a strip of quad faces",
            bridge::bridge_op,
        )
        .example_after(
            [two_caps()],
            json!({
                "mesh": "tube",
                "loop_a": {"domain": "edge", "where": {"box": {"min": [-0.1, -0.1, -0.1], "max": [1.1, 1.1, 0.1]}}},
                "loop_b": {"domain": "edge", "where": {"box": {"min": [-0.1, -0.1, 0.9], "max": [1.1, 1.1, 1.1]}}}
            }),
        ),
        Operation::edit(
            "mesh.fill",
            "Fill a closed simple edge loop with an n-gon or triangulated cap",
            fill::fill_op,
        )
        .example_after(
            [open_box()],
            json!({
                "mesh": "box",
                "select": {"domain": "edge", "where": {"boundary": true}},
                "mode": "ngon"
            }),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- shared input/output types ----

/// Flexible element selector accepting `"all"`, a saved selection name, an explicit ID list,
/// an inline `{ domain, where }` selector, or a bare condition object interpreted on the
/// operation's default domain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ElementSelector {
    /// `"all"` shorthand or name of a saved selection on the mesh.
    Name(String),
    /// Explicit list of element IDs (for example `["e0", "e1"]`).
    Ids(Vec<String>),
    /// Inline `{ "domain": "vertex"|"edge"|"face", "where": <condition> }` selector.
    Inline(InlineSelector),
    /// Bare selection condition object evaluated on the operation's default domain.
    Condition(JsonValue),
}

/// Newly created element IDs grouped by domain in creation order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CreatedIds {
    pub vertices: Vec<String>,
    pub edges: Vec<String>,
    pub faces: Vec<String>,
}

/// Common result returned by every hard-surface modeling operation.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ModelingResult {
    /// Mesh asset ID.
    pub mesh: String,
    /// SHA-256 hex digest of the updated binary mesh asset.
    pub asset: String,
    /// Number of vertices after the edit.
    pub vertices: usize,
    /// Number of edges after the edit.
    pub edges: usize,
    /// Number of faces after the edit.
    pub faces: usize,
    /// Number of corners after the edit.
    pub corners: usize,
    /// Euler characteristic: `vertices - edges + faces`.
    pub euler_characteristic: i64,
    /// Newly created element IDs in creation order.
    pub created: CreatedIds,
}

/// Tracks element slots before an edit so newly created elements are reported in creation order.
/// Safe because `Mesh` does not reuse removed slots until encoded and decoded.
pub struct CreatedTracker {
    old_vertices: usize,
    old_edges: usize,
    old_faces: usize,
}

impl CreatedTracker {
    pub fn start(mesh: &Mesh) -> Self {
        Self {
            old_vertices: mesh.places(Domain::Vertex),
            old_edges: mesh.places(Domain::Edge),
            old_faces: mesh.places(Domain::Face),
        }
    }

    pub fn finish(&self, mesh: &Mesh) -> CreatedIds {
        let vertices = mesh
            .vertices()
            .filter(|v| v.index() >= self.old_vertices)
            .map(|v| mesh.id(v))
            .collect();
        let edges = mesh
            .edges()
            .filter(|e| e.index() >= self.old_edges)
            .map(|e| mesh.id(e))
            .collect();
        let faces = mesh
            .faces()
            .filter(|f| f.index() >= self.old_faces)
            .map(|f| mesh.id(f))
            .collect();
        CreatedIds {
            vertices,
            edges,
            faces,
        }
    }
}

/// Resolved selection with domain and live element IDs in creation order.
pub struct ResolvedElements {
    pub domain: SelectionDomain,
    pub ids: Vec<String>,
}

pub fn find_mesh<'a>(scene: &'a Scene, id: &str) -> Result<&'a MeshHandle> {
    scene
        .mesh_assets
        .get(id)
        .ok_or_else(|| unknown_mesh("/mesh", id))
}

pub fn save_mesh(
    cx: &mut EditContext,
    mesh_id: &str,
    mesh: Mesh,
    rest: Option<formora_core::mesh::topology::AssetRest>,
    tracker: &CreatedTracker,
) -> ModelingResult {
    let vertices = mesh.count(Domain::Vertex);
    let edges = mesh.count(Domain::Edge);
    let faces = mesh.count(Domain::Face);
    let corners = mesh.count(Domain::Corner);
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    let created = tracker.finish(&mesh);
    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    if let Ok((topo, _)) = handle.topology() {
        cx.scene_mut().prune_mesh_selections(mesh_id, topo);
    }
    cx.scene_mut()
        .mesh_assets
        .insert(mesh_id.to_owned(), handle);
    ModelingResult {
        mesh: mesh_id.to_owned(),
        asset,
        vertices,
        edges,
        faces,
        corners,
        euler_characteristic,
        created,
    }
}

pub fn mesh_err(path: impl Into<String>, error: MeshError) -> Error {
    Error::new(error.code.as_code(), path, error.message)
}

pub fn resolve_element_selector(
    scene: &Scene,
    mesh_id: &str,
    mesh: &Mesh,
    selector: &ElementSelector,
    default_domain: SelectionDomain,
    allowed_domains: &[SelectionDomain],
    path: &str,
) -> Result<ResolvedElements> {
    let (domain, ids) = match selector {
        ElementSelector::Name(name) if name == "all" => {
            if !allowed_domains.contains(&default_domain) {
                return Err(Error::new(
                    Code::MeshInvalidSelector,
                    path,
                    format!("domain {default_domain:?} is not supported by this operation"),
                ));
            }
            let ids = match default_domain {
                SelectionDomain::Vertex => mesh.vertices().map(|v| mesh.id(v)).collect(),
                SelectionDomain::Edge => mesh.edges().map(|e| mesh.id(e)).collect(),
                SelectionDomain::Face => mesh.faces().map(|f| mesh.id(f)).collect(),
            };
            (default_domain, ids)
        }
        ElementSelector::Name(name) => {
            let resolved = resolve_selector(
                scene,
                mesh_id,
                mesh,
                &SelectorInput::Name(name.clone()),
                None,
                path,
            )?;
            if !allowed_domains.contains(&resolved.domain) {
                return Err(Error::new(
                    Code::MeshInvalidSelector,
                    path,
                    format!(
                        "selection domain {:?} is not supported by this operation",
                        resolved.domain
                    ),
                ));
            }
            (resolved.domain, resolved.ids)
        }
        ElementSelector::Ids(raw_ids) => {
            if raw_ids.is_empty() {
                return Err(Error::new(
                    Code::MeshInvalidParameter,
                    path,
                    "selection ID list must not be empty",
                ));
            }
            let domain = infer_domain(mesh, &raw_ids[0], default_domain, allowed_domains, path)?;
            let mut set = BTreeSet::new();
            for (i, id) in raw_ids.iter().enumerate() {
                let exists = match domain {
                    SelectionDomain::Vertex => mesh.vertex(id).map(|v| v.index()),
                    SelectionDomain::Edge => mesh.edge(id).map(|e| e.index()),
                    SelectionDomain::Face => mesh.face(id).map(|f| f.index()),
                };
                match exists {
                    Ok(idx) => {
                        set.insert(idx);
                    }
                    Err(e) => {
                        return Err(mesh_err(format!("{path}/{i}"), e));
                    }
                }
            }
            let ordered = match domain {
                SelectionDomain::Vertex => mesh
                    .vertices()
                    .filter(|v| set.contains(&v.index()))
                    .map(|v| mesh.id(v))
                    .collect(),
                SelectionDomain::Edge => mesh
                    .edges()
                    .filter(|e| set.contains(&e.index()))
                    .map(|e| mesh.id(e))
                    .collect(),
                SelectionDomain::Face => mesh
                    .faces()
                    .filter(|f| set.contains(&f.index()))
                    .map(|f| mesh.id(f))
                    .collect(),
            };
            (domain, ordered)
        }
        ElementSelector::Inline(inline) => {
            if !allowed_domains.contains(&inline.domain) {
                return Err(Error::new(
                    Code::MeshInvalidSelector,
                    path,
                    format!(
                        "selector domain {:?} is not supported by this operation",
                        inline.domain
                    ),
                ));
            }
            let resolved = resolve_selector(
                scene,
                mesh_id,
                mesh,
                &SelectorInput::Inline(inline.clone()),
                Some(inline.domain),
                path,
            )?;
            (resolved.domain, resolved.ids)
        }
        ElementSelector::Condition(cond) => {
            if !cond.is_object() {
                return Err(Error::new(
                    Code::MeshInvalidSelector,
                    path,
                    "selector condition must be a JSON object",
                ));
            }
            if !allowed_domains.contains(&default_domain) {
                return Err(Error::new(
                    Code::MeshInvalidSelector,
                    path,
                    format!("domain {default_domain:?} is not supported by this operation"),
                ));
            }
            let inline = InlineSelector {
                domain: default_domain,
                condition: cond.clone(),
            };
            let resolved = resolve_selector(
                scene,
                mesh_id,
                mesh,
                &SelectorInput::Inline(inline),
                Some(default_domain),
                path,
            )?;
            (resolved.domain, resolved.ids)
        }
    };
    if ids.is_empty() {
        return Err(Error::new(
            Code::MeshInvalidParameter,
            path,
            "selection matched no elements",
        ));
    }
    Ok(ResolvedElements { domain, ids })
}

fn infer_domain(
    mesh: &Mesh,
    id: &str,
    default_domain: SelectionDomain,
    allowed_domains: &[SelectionDomain],
    path: &str,
) -> Result<SelectionDomain> {
    let matches_domain = |d: SelectionDomain| match d {
        SelectionDomain::Vertex => mesh.vertex(id).is_ok(),
        SelectionDomain::Edge => mesh.edge(id).is_ok(),
        SelectionDomain::Face => mesh.face(id).is_ok(),
    };
    if allowed_domains.contains(&default_domain) && matches_domain(default_domain) {
        return Ok(default_domain);
    }
    for &d in allowed_domains {
        if d != default_domain && matches_domain(d) {
            return Ok(d);
        }
    }
    Err(Error::new(
        Code::MeshInvalidReference,
        format!("{path}/0"),
        format!("element {id:?} does not exist in allowed domains"),
    ))
}

// ---- shared vector helpers ----

#[inline]
pub fn scale3(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
pub fn is_finite3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

pub fn avg_unit_normal(normals: &[[f64; 3]]) -> Option<[f64; 3]> {
    let mut sum = [0.0; 3];
    for n in normals {
        sum = add3(sum, *n);
    }
    normalize3(sum)
}

/// Newell normal (unnormalized) of a polygon given its 3D vertex positions.
pub fn polygon_newell_raw(pts: &[[f64; 3]]) -> [f64; 3] {
    let mut n = [0.0; 3];
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

pub fn vertex_avg_normal(mesh: &Mesh, vertex: Vertex) -> Option<[f64; 3]> {
    let mut faces = BTreeSet::new();
    for e in mesh.vertex_edges(vertex) {
        for f in mesh.edge_faces(e) {
            faces.insert(f);
        }
    }
    let mut sum = [0.0; 3];
    for f in faces {
        if let Some(n) = face_normal_unit(mesh, f) {
            sum = add3(sum, n);
        }
    }
    normalize3(sum)
}

pub fn face_normal_or_fallback(mesh: &Mesh, face: Face) -> [f64; 3] {
    face_normal_unit(mesh, face).unwrap_or([0.0, 0.0, 1.0])
}

/// Checks whether an edge is manifold: at most 2 incident face sides, and if 2, opposite directions.
pub fn check_edge_manifold(mesh: &Mesh, edge: Edge, path: &str) -> Result<()> {
    let corners = mesh.edge_corners(edge);
    if corners.len() > 2 {
        return Err(Error::new(
            Code::MeshNonManifold,
            path,
            format!(
                "edge {} is non-manifold ({} incident face sides)",
                mesh.id(edge),
                corners.len()
            ),
        ));
    }
    if corners.len() == 2 {
        let f0 = mesh.corner_face(corners[0]);
        let f1 = mesh.corner_face(corners[1]);
        if f0 == f1 {
            return Err(Error::new(
                Code::MeshNonManifold,
                path,
                format!(
                    "edge {} appears twice in face {}",
                    mesh.id(edge),
                    mesh.id(f0)
                ),
            ));
        }
        if mesh.corner_vertex(corners[0]) == mesh.corner_vertex(corners[1]) {
            return Err(Error::new(
                Code::MeshNonManifold,
                path,
                format!(
                    "edge {} has inconsistent winding between {} and {}",
                    mesh.id(edge),
                    mesh.id(f0),
                    mesh.id(f1)
                ),
            ));
        }
    }
    Ok(())
}

/// Checks whether a vertex has a single manifold fan (or is isolated/wire).
pub fn check_vertex_manifold(mesh: &Mesh, vertex: Vertex, path: &str) -> Result<()> {
    let has_faces = mesh
        .vertex_edges(vertex)
        .into_iter()
        .any(|e| !mesh.edge_corners(e).is_empty());
    if !has_faces {
        return Ok(());
    }
    if vertex_fan(mesh, vertex).is_none() {
        return Err(Error::new(
            Code::MeshNonManifold,
            path,
            format!(
                "vertex {} is non-manifold or has inconsistent winding",
                mesh.id(vertex)
            ),
        ));
    }
    Ok(())
}

/// Finds the corner of `face` at `vertex` (first occurrence).
pub fn face_corner_at(mesh: &Mesh, face: Face, vertex: Vertex) -> Option<Corner> {
    mesh.face_corners(face)
        .find(|c| mesh.corner_vertex(*c) == vertex)
}

/// Copies all attribute layers from `source` to `target` using `Mesh::blend` (weight 1.0).
pub fn copy_vertex_attrs(
    mesh: &mut Mesh,
    target: Vertex,
    source: Vertex,
) -> std::result::Result<(), MeshError> {
    mesh.blend(target, &[(source, 1.0)])
}

pub fn copy_face_attrs(
    mesh: &mut Mesh,
    target: Face,
    source: Face,
) -> std::result::Result<(), MeshError> {
    mesh.blend(target, &[(source, 1.0)])
}

pub fn copy_corner_attrs(
    mesh: &mut Mesh,
    target: Corner,
    source: Corner,
) -> std::result::Result<(), MeshError> {
    mesh.blend(target, &[(source, 1.0)])
}

pub fn copy_edge_attrs(
    mesh: &mut Mesh,
    target: Edge,
    source: Edge,
) -> std::result::Result<(), MeshError> {
    mesh.blend(target, &[(source, 1.0)])
}

/// Computes the uniform straight-skeleton miter offset vector in the face plane for a corner
/// whose incoming edge direction (unit, pointing INTO vertex) is `d_prev` and outgoing edge
/// direction (unit, pointing AWAY from vertex) is `d_next`, with unit face normal `n`.
pub fn miter_offset_in_plane(
    d_prev: [f64; 3],
    d_next: [f64; 3],
    n: [f64; 3],
    thickness: f64,
) -> Option<[f64; 3]> {
    let in_prev = normalize3(cross3(n, d_prev))?;
    let in_next = normalize3(cross3(n, d_next))?;
    let sum = add3(in_prev, in_next);
    if norm3(sum) <= ZERO_LEN_EPS {
        // 180-degree collinear edges: just move perpendicular to the edge.
        return Some(scale3(in_prev, thickness));
    }
    let miter = normalize3(sum)?;
    let denom = dot3(miter, in_prev);
    if denom <= 1e-6 {
        return None;
    }
    Some(scale3(miter, thickness / denom))
}

/// Extracts a single simple closed loop from a set of edges.
/// Returns `(ordered_vertices, ordered_edges)` where `ordered_edges[i]` joins
/// `ordered_vertices[i]` and `ordered_vertices[(i + 1) % n]`.
/// When all edges are boundary edges with consistent incident face winding, the loop is
/// oriented so that a new face using `ordered_vertices` has edges **opposite** to the
/// existing boundary faces (consistent outward winding!).
pub fn extract_closed_loop(
    mesh: &Mesh,
    edges: &[Edge],
    path: &str,
) -> Result<(Vec<Vertex>, Vec<Edge>)> {
    if edges.len() < 3 {
        return Err(Error::new(
            Code::MeshNotALoop,
            path,
            format!(
                "expected at least 3 edges to form a closed loop, got {}",
                edges.len()
            ),
        ));
    }
    let mut adj: BTreeMap<Vertex, Vec<Edge>> = BTreeMap::new();
    let edge_set: BTreeSet<Edge> = edges.iter().copied().collect();
    for &e in &edge_set {
        let [a, b] = mesh.edge_vertices(e);
        adj.entry(a).or_default().push(e);
        adj.entry(b).or_default().push(e);
    }
    for (v, incident) in &adj {
        if incident.len() != 2 {
            return Err(Error::new(
                Code::MeshNotALoop,
                path,
                format!(
                    "vertex {} has degree {} in selected edges; a simple closed loop requires degree 2 at every vertex",
                    mesh.id(*v),
                    incident.len()
                ),
            ));
        }
    }
    // Start deterministically at the first edge in creation order.
    let start_edge = *edge_set.iter().next().expect("non-empty");
    let [mut cur, next] = mesh.edge_vertices(start_edge);
    let mut ordered_verts = Vec::with_capacity(edge_set.len());
    let mut ordered_edges = Vec::with_capacity(edge_set.len());
    ordered_verts.push(cur);
    ordered_edges.push(start_edge);
    let mut prev_edge = start_edge;
    let start_v = cur;
    cur = next;

    while cur != start_v {
        if ordered_verts.len() >= edge_set.len() {
            return Err(Error::new(
                Code::MeshNotALoop,
                path,
                "selected edges do not close into a single loop",
            ));
        }
        ordered_verts.push(cur);
        let inc = &adj[&cur];
        let next_edge = if inc[0] == prev_edge { inc[1] } else { inc[0] };
        let [ea, eb] = mesh.edge_vertices(next_edge);
        let next_v = if ea == cur { eb } else { ea };
        ordered_edges.push(next_edge);
        prev_edge = next_edge;
        cur = next_v;
    }

    if ordered_edges.len() != edge_set.len() {
        return Err(Error::new(
            Code::MeshNotALoop,
            path,
            "selected edges form multiple disconnected loops",
        ));
    }

    // Align loop direction opposite to boundary face edges if boundary faces exist and agree.
    let mut oppose = 0i64;
    let mut same = 0i64;
    let n = ordered_edges.len();
    for i in 0..n {
        let e = ordered_edges[i];
        let a = ordered_verts[i];
        let corners = mesh.edge_corners(e);
        if corners.len() == 1 {
            let c_v = mesh.corner_vertex(corners[0]);
            if c_v == a {
                same += 1;
            } else {
                oppose += 1;
            }
        }
    }
    if same > oppose {
        ordered_verts.reverse();
        ordered_edges.reverse();
        // After reversing verts [v0, v1, v2] -> [v2, v1, v0] and edges [e0(v0-v1), e1(v1-v2), e2(v2-v0)]
        // -> [e2(v2-v0), e1(v1-v2), e0(v0-v1)], rotate edges left by 1 so edge[i] joins vert[i]->vert[i+1].
        if n > 1 {
            ordered_edges.rotate_left(1);
        }
    }
    Ok((ordered_verts, ordered_edges))
}

/// Computes signed area of a 3D polygon projected onto its own Newell normal.
pub fn polygon_signed_area_along(pts: &[[f64; 3]], normal: [f64; 3]) -> f64 {
    0.5 * dot3(polygon_newell_raw(pts), normal)
}

/// Returns the centroid of a slice of 3D points.
pub fn centroid3(pts: &[[f64; 3]]) -> [f64; 3] {
    if pts.is_empty() {
        return [0.0; 3];
    }
    let mut sum = [0.0; 3];
    for p in pts {
        sum = add3(sum, *p);
    }
    scale3(sum, 1.0 / (pts.len() as f64))
}

/// Ensures edge vector from `a` to `b` points along unit direction, returning angle in radians.
pub fn angle_between_unit(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = dot3(a, b).clamp(-1.0, 1.0);
    libm::acos(d)
}

/// Signed distance from `p` to plane `(point, unit_normal)`.
#[inline]
pub fn signed_distance_plane(p: [f64; 3], point: [f64; 3], unit_normal: [f64; 3]) -> f64 {
    dot3(sub3(p, point), unit_normal)
}

/// Snapshot of all attribute layer values for a single element.
pub type AttrSnapshot = Vec<(String, Attr)>;

/// Captures every `Domain::Face` attribute layer value on `face`.
pub fn snapshot_face_layers(mesh: &Mesh, face: Face) -> AttrSnapshot {
    mesh.layers()
        .into_iter()
        .filter(|l| l.domain == Domain::Face)
        .filter_map(|l| mesh.value(&l.name, face).ok().map(|v| (l.name, v)))
        .collect()
}

/// Captures every `Domain::Corner` attribute layer value on `corner`.
pub fn snapshot_corner_layers(mesh: &Mesh, corner: Corner) -> AttrSnapshot {
    mesh.layers()
        .into_iter()
        .filter(|l| l.domain == Domain::Corner)
        .filter_map(|l| mesh.value(&l.name, corner).ok().map(|v| (l.name, v)))
        .collect()
}

/// Applies captured layer values to `face`.
pub fn apply_face_attrs(mesh: &mut Mesh, face: Face, attrs: &AttrSnapshot) {
    for (name, val) in attrs {
        let _ = mesh.set_value(name, face, val.clone());
    }
}

/// Applies captured layer values to `corner`.
pub fn apply_corner_attrs(mesh: &mut Mesh, corner: Corner, attrs: &AttrSnapshot) {
    for (name, val) in attrs {
        let _ = mesh.set_value(name, corner, val.clone());
    }
}

/// Blends corner/element attribute snapshots using `0.2-01` topology rules:
/// weighted mean for float/vec types; first positive-weight source for bool/i64/string.
pub fn blend_attr_snapshots(sources: &[(&AttrSnapshot, f64)]) -> AttrSnapshot {
    let mut weight_sum = 0.0;
    let mut first_pos = None;
    for (idx, &(_, w)) in sources.iter().enumerate() {
        if w > 0.0 && w.is_finite() {
            weight_sum += w;
            if first_pos.is_none() {
                first_pos = Some(idx);
            }
        }
    }
    let Some(first_idx) = first_pos else {
        return Vec::new();
    };
    let template = sources[first_idx].0;
    let mut out = Vec::with_capacity(template.len());
    for (layer_idx, (name, base_val)) in template.iter().enumerate() {
        let blended = match base_val {
            Attr::Bool(_) | Attr::I64(_) | Attr::String(_) => base_val.clone(),
            Attr::F64(_) => {
                let mut acc = 0.0;
                for &(snap, w) in sources {
                    if w > 0.0 && w.is_finite() {
                        if let Some((_, Attr::F64(v))) = snap.get(layer_idx) {
                            acc += v * (w / weight_sum);
                        }
                    }
                }
                Attr::F64(acc)
            }
            Attr::Vec2(_) => {
                let mut acc = [0.0; 2];
                for &(snap, w) in sources {
                    if w > 0.0 && w.is_finite() {
                        let wn = w / weight_sum;
                        if let Some((_, Attr::Vec2(v))) = snap.get(layer_idx) {
                            acc[0] += v[0] * wn;
                            acc[1] += v[1] * wn;
                        }
                    }
                }
                Attr::Vec2(acc)
            }
            Attr::Vec3(_) => {
                let mut acc = [0.0; 3];
                for &(snap, w) in sources {
                    if w > 0.0 && w.is_finite() {
                        let wn = w / weight_sum;
                        if let Some((_, Attr::Vec3(v))) = snap.get(layer_idx) {
                            acc[0] += v[0] * wn;
                            acc[1] += v[1] * wn;
                            acc[2] += v[2] * wn;
                        }
                    }
                }
                Attr::Vec3(acc)
            }
            Attr::Vec4(_) => {
                let mut acc = [0.0; 4];
                for &(snap, w) in sources {
                    if w > 0.0 && w.is_finite() {
                        let wn = w / weight_sum;
                        if let Some((_, Attr::Vec4(v))) = snap.get(layer_idx) {
                            acc[0] += v[0] * wn;
                            acc[1] += v[1] * wn;
                            acc[2] += v[2] * wn;
                            acc[3] += v[3] * wn;
                        }
                    }
                }
                Attr::Vec4(acc)
            }
        };
        out.push((name.clone(), blended));
    }
    out
}
