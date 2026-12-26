//! `mesh.dissolve`: dissolve vertices, edges, faces, or flat edges by dihedral angle.
use super::{
    ANGLE_EPS_DEGREES, MeshCounts, angle_between_unit_degrees, dihedral_degrees, invalid_param,
    load_topology, mesh_err, resolve_ids, store_topology, vec3_normalize,
};
use crate::selection::SelectorInput;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Edge, Face, Mesh, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DissolveInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Optional selector (`vertex`, `edge`, or `face`). When omitted with `angle_degrees`,
    /// all edges are considered for limited dissolve.
    pub select: Option<SelectorInput>,
    /// Dihedral / turning angle threshold in degrees (`0..=180`) for limited dissolve.
    pub angle_degrees: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct DissolveResult {
    pub mesh: String,
    pub asset: String,
    pub dissolved_edges: usize,
    pub dissolved_vertices: usize,
    pub dissolved_faces: usize,
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub corners: usize,
    pub euler_characteristic: i64,
}

fn dissolve_invalid(message: impl Into<String>) -> Error {
    Error::new(Code::MeshDissolveInvalid, "/select", message)
}

/// Returns `true` if two faces sharing `edge` have opposite winding along it,
/// and their shared edges form a single contiguous run (so joining them creates no hole).
fn check_join_faces_no_hole(mesh: &Mesh, edge: Edge) -> std::result::Result<(Face, Face), Error> {
    let sides = mesh.edge_corners(edge);
    if sides.len() != 2 {
        return Err(dissolve_invalid(format!(
            "edge {} must have exactly 2 incident face sides to dissolve",
            mesh.id(edge)
        )));
    }
    let f0 = mesh.corner_face(sides[0]);
    let f1 = mesh.corner_face(sides[1]);
    if f0 == f1 {
        return Err(dissolve_invalid(format!(
            "edge {} has both sides on the same face {}",
            mesh.id(edge),
            mesh.id(f0)
        )));
    }
    if mesh.corner_vertex(sides[0]) == mesh.corner_vertex(sides[1]) {
        return Err(dissolve_invalid(format!(
            "edge {} has inconsistent winding between faces {} and {}",
            mesh.id(edge),
            mesh.id(f0),
            mesh.id(f1)
        )));
    }

    // Collect all edges shared by f0 and f1.
    let e0: BTreeSet<Edge> = mesh.face_corners(f0).map(|c| mesh.corner_edge(c)).collect();
    let e1: BTreeSet<Edge> = mesh.face_corners(f1).map(|c| mesh.corner_edge(c)).collect();
    let shared: BTreeSet<Edge> = e0.intersection(&e1).copied().collect();
    if shared.len() >= e0.len() || shared.len() >= e1.len() {
        return Err(dissolve_invalid(format!(
            "dissolving edge {} would leave a face with no outer boundary",
            mesh.id(edge)
        )));
    }

    // Walk around f0 and count how many separate contiguous runs of `shared` edges appear.
    // More than 1 run means joining f0 and f1 creates an interior hole!
    let ring: Vec<Edge> = mesh.face_corners(f0).map(|c| mesh.corner_edge(c)).collect();
    let n = ring.len();
    let mut runs = 0usize;
    for i in 0..n {
        let cur = shared.contains(&ring[i]);
        let prev = shared.contains(&ring[(i + n - 1) % n]);
        if cur && !prev {
            runs += 1;
        }
    }
    if runs > 1 {
        return Err(dissolve_invalid(format!(
            "dissolving edge {} between faces {} and {} would create a face with a hole",
            mesh.id(edge),
            mesh.id(f0),
            mesh.id(f1)
        )));
    }

    // Check for vertex-pinch holes: two faces sharing k contiguous edges must share exactly k + 1 vertices.
    let v0: BTreeSet<Vertex> = mesh
        .face_corners(f0)
        .map(|c| mesh.corner_vertex(c))
        .collect();
    let v1: BTreeSet<Vertex> = mesh
        .face_corners(f1)
        .map(|c| mesh.corner_vertex(c))
        .collect();
    let shared_verts: usize = v0.intersection(&v1).count();
    if shared_verts != shared.len() + 1 {
        return Err(dissolve_invalid(format!(
            "dissolving edge {} between faces {} and {} would create a pinched face or hole",
            mesh.id(edge),
            mesh.id(f0),
            mesh.id(f1)
        )));
    }

    // Also check that the merged corner count is valid (3..=1024).
    let remaining = e0.len() + e1.len() - 2 * shared.len();
    if !(3..=1024).contains(&remaining) {
        return Err(dissolve_invalid(format!(
            "dissolving edge {} would produce a face with {remaining} corners",
            mesh.id(edge)
        )));
    }

    Ok((f0, f1))
}

/// Checks if a valence-2 vertex can be cleanly dissolved into one of its two neighbors.
fn try_dissolve_collinear_vertex(
    mesh: &mut Mesh,
    v: Vertex,
    angle_degrees: f64,
) -> std::result::Result<bool, Error> {
    if !mesh.contains(v) {
        return Ok(false);
    }
    let edges = mesh.vertex_edges(v);
    if edges.len() != 2 {
        return Ok(false);
    }
    let other_of = |e: Edge| {
        let [a, b] = mesh.edge_vertices(e);
        if a == v { b } else { a }
    };
    let n0 = other_of(edges[0]);
    let n1 = other_of(edges[1]);
    if n0 == n1 {
        return Ok(false);
    }
    let pv = DVec3::from_array(mesh.position(v));
    let p0 = DVec3::from_array(mesh.position(n0));
    let p1 = DVec3::from_array(mesh.position(n1));
    let Some(d0) = vec3_normalize(pv - p0) else {
        return Ok(false);
    };
    let Some(d1) = vec3_normalize(p1 - pv) else {
        return Ok(false);
    };
    let turn_angle = angle_between_unit_degrees(d0, d1);
    if turn_angle > angle_degrees + ANGLE_EPS_DEGREES {
        return Ok(false);
    }
    // Only dissolve if every incident face would still have at least 3 corners and no duplicate neighbor.
    let f0: BTreeSet<Face> = mesh.edge_faces(edges[0]).into_iter().collect();
    let f1: BTreeSet<Face> = mesh.edge_faces(edges[1]).into_iter().collect();
    if f0 != f1 {
        return Ok(false);
    }
    for f in f0 {
        if mesh.face_corners(f).count() <= 3 {
            return Ok(false);
        }
    }
    // Keep n0, remove v via join_vertices.
    mesh.join_vertices(n0, v)
        .map_err(|e| mesh_err("/mesh", e))?;
    Ok(true)
}

pub(crate) fn dissolve_op(cx: &mut EditContext, input: DissolveInput) -> Result<DissolveResult> {
    if let Some(angle) = input.angle_degrees {
        if !angle.is_finite() || !(0.0..=180.0).contains(&angle) {
            return Err(invalid_param(
                "/angle_degrees",
                "angle_degrees must be finite and in 0..=180",
            ));
        }
    }

    let (mut mesh, rest) = load_topology(cx.scene(), &input.mesh)?;
    let mut dissolved_edges = 0usize;
    let mut dissolved_vertices = 0usize;
    let mut dissolved_faces = 0usize;

    if let Some(angle) = input.angle_degrees {
        // Limited dissolve: filter edges by dihedral angle.
        let candidates: Vec<Edge> = match &input.select {
            Some(sel) => {
                let (domain, ids) =
                    resolve_ids(cx.scene(), &input.mesh, &mesh, sel, None, "/select")?;
                match domain {
                    SelectionDomain::Edge => ids
                        .into_iter()
                        .filter_map(|id| mesh.edge(&id).ok())
                        .collect(),
                    SelectionDomain::Face => {
                        let face_set: BTreeSet<Face> = ids
                            .into_iter()
                            .filter_map(|id| mesh.face(&id).ok())
                            .collect();
                        mesh.edges()
                            .filter(|&e| {
                                let fs = mesh.edge_faces(e);
                                fs.len() == 2
                                    && face_set.contains(&fs[0])
                                    && face_set.contains(&fs[1])
                            })
                            .collect()
                    }
                    SelectionDomain::Vertex => {
                        let vert_set: BTreeSet<Vertex> = ids
                            .into_iter()
                            .filter_map(|id| mesh.vertex(&id).ok())
                            .collect();
                        mesh.edges()
                            .filter(|&e| {
                                let [a, b] = mesh.edge_vertices(e);
                                vert_set.contains(&a) && vert_set.contains(&b)
                            })
                            .collect()
                    }
                }
            }
            None => mesh.edges().collect(),
        };

        // Pass 1: iteratively dissolve flat manifold edges.
        loop {
            let mut changed = false;
            for &edge in &candidates {
                if !mesh.contains(edge) {
                    continue;
                }
                let sides = mesh.edge_corners(edge);
                if sides.len() != 2 {
                    continue;
                }
                let f0 = mesh.corner_face(sides[0]);
                let f1 = mesh.corner_face(sides[1]);
                if f0 == f1 {
                    continue;
                }
                let Some(dihedral) = dihedral_degrees(&mesh, f0, f1) else {
                    continue;
                };
                if dihedral > angle + ANGLE_EPS_DEGREES {
                    continue;
                }
                if check_join_faces_no_hole(&mesh, edge).is_ok() {
                    mesh.join_faces(edge).map_err(|e| mesh_err("/mesh", e))?;
                    dissolved_edges += 1;
                    dissolved_faces += 1;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        // Pass 2: remove any loose vertices left behind by join_faces.
        let loose: Vec<Vertex> = mesh
            .vertices()
            .filter(|&v| mesh.vertex_edges(v).is_empty())
            .collect();
        for v in loose {
            if mesh.contains(v) && mesh.vertex_edges(v).is_empty() {
                mesh.remove_vertex(v).map_err(|e| mesh_err("/mesh", e))?;
                dissolved_vertices += 1;
            }
        }

        // Pass 3: dissolve valence-2 collinear boundary vertices.
        let all_verts: Vec<Vertex> = mesh.vertices().collect();
        for v in all_verts {
            if try_dissolve_collinear_vertex(&mut mesh, v, angle)? {
                dissolved_vertices += 1;
                dissolved_edges += 1;
            }
        }
    } else {
        // Direct dissolve by domain.
        let sel = input
            .select
            .as_ref()
            .ok_or_else(|| invalid_param("/select", "select or angle_degrees is required"))?;
        let (domain, ids) = resolve_ids(cx.scene(), &input.mesh, &mesh, sel, None, "/select")?;
        match domain {
            SelectionDomain::Edge => {
                let edges: Vec<Edge> = ids
                    .into_iter()
                    .filter_map(|id| mesh.edge(&id).ok())
                    .collect();
                for edge in edges {
                    if !mesh.contains(edge) {
                        continue;
                    }
                    let sides = mesh.edge_corners(edge);
                    if sides.is_empty() {
                        mesh.remove_edge(edge).map_err(|e| mesh_err("/mesh", e))?;
                        dissolved_edges += 1;
                    } else {
                        check_join_faces_no_hole(&mesh, edge)?;
                        mesh.join_faces(edge).map_err(|e| mesh_err("/mesh", e))?;
                        dissolved_edges += 1;
                        dissolved_faces += 1;
                    }
                }
            }
            SelectionDomain::Vertex => {
                let verts: Vec<Vertex> = ids
                    .into_iter()
                    .filter_map(|id| mesh.vertex(&id).ok())
                    .collect();
                for v in verts {
                    if !mesh.contains(v) {
                        continue;
                    }
                    let edges = mesh.vertex_edges(v);
                    if edges.is_empty() {
                        mesh.remove_vertex(v).map_err(|e| mesh_err("/mesh", e))?;
                        dissolved_vertices += 1;
                    } else if edges.len() == 2 {
                        let f0: BTreeSet<Face> = mesh.edge_faces(edges[0]).into_iter().collect();
                        let f1: BTreeSet<Face> = mesh.edge_faces(edges[1]).into_iter().collect();
                        if f0 != f1 {
                            return Err(dissolve_invalid(format!(
                                "vertex {} borders different face sets and cannot be dissolved",
                                mesh.id(v)
                            )));
                        }
                        for &f in &f0 {
                            if mesh.face_corners(f).count() <= 3 {
                                return Err(dissolve_invalid(format!(
                                    "dissolving vertex {} would collapse triangular face {}",
                                    mesh.id(v),
                                    mesh.id(f)
                                )));
                            }
                        }
                        let other = {
                            let [a, b] = mesh.edge_vertices(edges[0]);
                            if a == v { b } else { a }
                        };
                        mesh.join_vertices(other, v)
                            .map_err(|e| mesh_err("/mesh", e))?;
                        dissolved_vertices += 1;
                        dissolved_edges += 1;
                    } else {
                        for edge in edges {
                            if !mesh.contains(edge) {
                                continue;
                            }
                            if mesh.edge_corners(edge).len() == 2 {
                                check_join_faces_no_hole(&mesh, edge)?;
                                mesh.join_faces(edge).map_err(|e| mesh_err("/mesh", e))?;
                                dissolved_edges += 1;
                                dissolved_faces += 1;
                            }
                        }
                        if mesh.contains(v) && mesh.vertex_edges(v).is_empty() {
                            mesh.remove_vertex(v).map_err(|e| mesh_err("/mesh", e))?;
                            dissolved_vertices += 1;
                        }
                    }
                }
            }
            SelectionDomain::Face => {
                let face_set: BTreeSet<Face> = ids
                    .into_iter()
                    .filter_map(|id| mesh.face(&id).ok())
                    .collect();
                let interior_edges: Vec<Edge> = mesh
                    .edges()
                    .filter(|&e| {
                        let fs = mesh.edge_faces(e);
                        fs.len() == 2 && face_set.contains(&fs[0]) && face_set.contains(&fs[1])
                    })
                    .collect();
                for edge in interior_edges {
                    if !mesh.contains(edge) {
                        continue;
                    }
                    check_join_faces_no_hole(&mesh, edge)?;
                    mesh.join_faces(edge).map_err(|e| mesh_err("/mesh", e))?;
                    dissolved_edges += 1;
                    dissolved_faces += 1;
                }
            }
        }
        // Clean up loose vertices created by dissolving edges/faces.
        let loose: Vec<Vertex> = mesh
            .vertices()
            .filter(|&v| mesh.vertex_edges(v).is_empty())
            .collect();
        for v in loose {
            if mesh.contains(v) && mesh.vertex_edges(v).is_empty() {
                mesh.remove_vertex(v).map_err(|e| mesh_err("/mesh", e))?;
                dissolved_vertices += 1;
            }
        }
    }

    let counts = MeshCounts::of(&mesh);
    let asset = store_topology(cx, &input.mesh, mesh, rest);
    Ok(DissolveResult {
        mesh: input.mesh,
        asset,
        dissolved_edges,
        dissolved_vertices,
        dissolved_faces,
        vertices: counts.vertices,
        edges: counts.edges,
        faces: counts.faces,
        corners: counts.corners,
        euler_characteristic: counts.euler_characteristic,
    })
}
