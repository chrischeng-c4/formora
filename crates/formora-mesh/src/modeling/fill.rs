//! `mesh.fill`: cap a closed simple edge loop with an n-gon or triangulated faces.
use super::{
    CreatedTracker, ElementSelector, ModelingResult, extract_closed_loop, find_mesh, mesh_err,
    resolve_element_selector, save_mesh,
};
use crate::tessellation;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Edge, MAX_FACE_CORNERS};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FillMode {
    /// Insert a single n-gon face (up to 1024 edges).
    #[default]
    Ngon,
    /// Triangulate the closed loop into `n - 2` triangles using ear clipping.
    Triangles,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FillInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Edges forming a single closed simple loop (default domain: `edge`).
    pub select: ElementSelector,
    /// Fill mode: `ngon` (default) or `triangles`.
    #[serde(default)]
    pub mode: FillMode,
}

pub fn fill_op(cx: &mut EditContext, input: FillInput) -> Result<ModelingResult> {
    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let resolved = resolve_element_selector(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.select,
        SelectionDomain::Edge,
        &[SelectionDomain::Edge],
        "/select",
    )?;
    let edges: Vec<Edge> = resolved
        .ids
        .iter()
        .map(|id| mesh.edge(id).map_err(|e| mesh_err("/select", e)))
        .collect::<Result<_>>()?;

    let (verts, _) = extract_closed_loop(&mesh, &edges, "/select")?;
    let tracker = CreatedTracker::start(&mesh);

    match input.mode {
        FillMode::Ngon => {
            if verts.len() > MAX_FACE_CORNERS {
                return Err(Error::new(
                    Code::MeshLimitExceeded,
                    "/select",
                    format!(
                        "loop has {} edges, exceeding n-gon limit of {MAX_FACE_CORNERS}; use mode=\"triangles\"",
                        verts.len()
                    ),
                ));
            }
            mesh.add_face(&verts).map_err(|e| mesh_err("/select", e))?;
        }
        FillMode::Triangles => {
            let pts: Vec<[f64; 3]> = verts.iter().map(|v| mesh.position(*v)).collect();
            let (tris, problem) = tessellation::triangulate(&pts);
            if tris.is_empty() {
                let reason = problem
                    .map(|p| format!("{:?}", p.code))
                    .unwrap_or_else(|| "no triangles".into());
                return Err(Error::new(
                    Code::MeshInvalidEdit,
                    "/select",
                    format!("cannot triangulate loop: {reason}"),
                ));
            }
            for [a, b, c] in tris {
                mesh.add_face(&[verts[a], verts[b], verts[c]])
                    .map_err(|e| mesh_err("/select", e))?;
            }
        }
    }

    Ok(save_mesh(cx, &input.mesh, mesh, rest, &tracker))
}
