//! `mesh.delete`: delete selected vertices, edges, faces, or only faces.
use super::{MeshCounts, load_topology, mesh_err, resolve_ids, store_topology};
use crate::selection::SelectorInput;
use formora_core::mesh::topology::{Edge, Face, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Deletion mode controlling which dependent elements are also removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeleteMode {
    Verts,
    Edges,
    Faces,
    OnlyFaces,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Selector identifying elements to delete.
    pub select: SelectorInput,
    /// Delete mode: `verts`, `edges`, `faces`, or `only_faces`.
    pub mode: DeleteMode,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct DeleteResult {
    pub mesh: String,
    pub asset: String,
    pub removed_vertices: usize,
    pub removed_edges: usize,
    pub removed_faces: usize,
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub corners: usize,
    pub euler_characteristic: i64,
}

pub(crate) fn delete_op(cx: &mut EditContext, input: DeleteInput) -> Result<DeleteResult> {
    let (mut mesh, rest) = load_topology(cx.scene(), &input.mesh)?;
    let expected = match input.mode {
        DeleteMode::Verts => SelectionDomain::Vertex,
        DeleteMode::Edges => SelectionDomain::Edge,
        DeleteMode::Faces | DeleteMode::OnlyFaces => SelectionDomain::Face,
    };
    let (_, ids) = resolve_ids(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.select,
        Some(expected),
        "/select",
    )?;

    let mut removed_vertices = 0usize;
    let mut removed_edges = 0usize;
    let mut removed_faces = 0usize;

    match input.mode {
        DeleteMode::Verts => {
            let verts: BTreeSet<Vertex> = ids
                .into_iter()
                .filter_map(|id| mesh.vertex(&id).ok())
                .collect();
            let mut edges_to_remove = BTreeSet::new();
            let mut faces_to_remove = BTreeSet::new();
            for &v in &verts {
                for e in mesh.vertex_edges(v) {
                    edges_to_remove.insert(e);
                    for f in mesh.edge_faces(e) {
                        faces_to_remove.insert(f);
                    }
                }
            }
            for f in faces_to_remove {
                mesh.remove_face(f).map_err(|e| mesh_err("/mesh", e))?;
                removed_faces += 1;
            }
            for e in edges_to_remove {
                mesh.remove_edge(e).map_err(|e| mesh_err("/mesh", e))?;
                removed_edges += 1;
            }
            for v in verts {
                mesh.remove_vertex(v).map_err(|e| mesh_err("/mesh", e))?;
                removed_vertices += 1;
            }
        }
        DeleteMode::Edges => {
            let edges: BTreeSet<Edge> = ids
                .into_iter()
                .filter_map(|id| mesh.edge(&id).ok())
                .collect();
            let mut faces_to_remove = BTreeSet::new();
            let mut maybe_loose_verts = BTreeSet::new();
            for &e in &edges {
                for f in mesh.edge_faces(e) {
                    faces_to_remove.insert(f);
                }
                for v in mesh.edge_vertices(e) {
                    maybe_loose_verts.insert(v);
                }
            }
            for f in faces_to_remove {
                mesh.remove_face(f).map_err(|e| mesh_err("/mesh", e))?;
                removed_faces += 1;
            }
            for e in edges {
                mesh.remove_edge(e).map_err(|e| mesh_err("/mesh", e))?;
                removed_edges += 1;
            }
            for v in maybe_loose_verts {
                if mesh.contains(v) && mesh.vertex_edges(v).is_empty() {
                    mesh.remove_vertex(v).map_err(|e| mesh_err("/mesh", e))?;
                    removed_vertices += 1;
                }
            }
        }
        DeleteMode::Faces => {
            let faces: Vec<Face> = ids
                .into_iter()
                .filter_map(|id| mesh.face(&id).ok())
                .collect();
            let mut maybe_unused_edges = BTreeSet::new();
            let mut maybe_loose_verts = BTreeSet::new();
            for &f in &faces {
                for c in mesh.face_corners(f) {
                    maybe_unused_edges.insert(mesh.corner_edge(c));
                    maybe_loose_verts.insert(mesh.corner_vertex(c));
                }
            }
            for f in faces {
                mesh.remove_face(f).map_err(|e| mesh_err("/mesh", e))?;
                removed_faces += 1;
            }
            for e in maybe_unused_edges {
                if mesh.contains(e) && mesh.edge_faces(e).is_empty() {
                    mesh.remove_edge(e).map_err(|e| mesh_err("/mesh", e))?;
                    removed_edges += 1;
                }
            }
            for v in maybe_loose_verts {
                if mesh.contains(v) && mesh.vertex_edges(v).is_empty() {
                    mesh.remove_vertex(v).map_err(|e| mesh_err("/mesh", e))?;
                    removed_vertices += 1;
                }
            }
        }
        DeleteMode::OnlyFaces => {
            let faces: Vec<Face> = ids
                .into_iter()
                .filter_map(|id| mesh.face(&id).ok())
                .collect();
            for f in faces {
                mesh.remove_face(f).map_err(|e| mesh_err("/mesh", e))?;
                removed_faces += 1;
            }
        }
    }

    let counts = MeshCounts::of(&mesh);
    let asset = store_topology(cx, &input.mesh, mesh, rest);
    Ok(DeleteResult {
        mesh: input.mesh,
        asset,
        removed_vertices,
        removed_edges,
        removed_faces,
        vertices: counts.vertices,
        edges: counts.edges,
        faces: counts.faces,
        corners: counts.corners,
        euler_characteristic: counts.euler_characteristic,
    })
}
