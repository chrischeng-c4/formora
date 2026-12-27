//! `mesh.bridge`: connect two closed simple edge loops with a strip of quad faces.
use super::{
    CreatedTracker, ElementSelector, ModelingResult, centroid3, copy_face_attrs,
    extract_closed_loop, find_mesh, mesh_err, polygon_newell_raw, resolve_element_selector,
    save_mesh,
};
use crate::uv::math::{dot3, norm3, sub3};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Edge, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BridgeInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// First closed simple edge loop selector (default domain: `edge`).
    pub loop_a: ElementSelector,
    /// Second closed simple edge loop selector (default domain: `edge`).
    pub loop_b: ElementSelector,
    /// Optional rotational shift applied when pairing vertices (default `0`).
    #[serde(default)]
    pub twist: i64,
}

pub fn bridge_op(cx: &mut EditContext, input: BridgeInput) -> Result<ModelingResult> {
    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let res_a = resolve_element_selector(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.loop_a,
        SelectionDomain::Edge,
        &[SelectionDomain::Edge],
        "/loop_a",
    )?;
    let res_b = resolve_element_selector(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.loop_b,
        SelectionDomain::Edge,
        &[SelectionDomain::Edge],
        "/loop_b",
    )?;

    let edges_a: Vec<Edge> = res_a
        .ids
        .iter()
        .map(|id| mesh.edge(id).map_err(|e| mesh_err("/loop_a", e)))
        .collect::<Result<_>>()?;
    let edges_b: Vec<Edge> = res_b
        .ids
        .iter()
        .map(|id| mesh.edge(id).map_err(|e| mesh_err("/loop_b", e)))
        .collect::<Result<_>>()?;

    let (mut verts_a, ordered_ea) = extract_closed_loop(&mesh, &edges_a, "/loop_a")?;
    let (mut verts_b, ordered_eb) = extract_closed_loop(&mesh, &edges_b, "/loop_b")?;

    let set_va: BTreeSet<Vertex> = verts_a.iter().copied().collect();
    if verts_b.iter().any(|v| set_va.contains(v)) {
        return Err(Error::new(
            Code::MeshInvalidEdit,
            "/loop_b",
            "bridge loops must not share any vertex or edge",
        ));
    }

    if verts_a.len() != verts_b.len() {
        return Err(Error::new(
            Code::MeshLoopMismatch,
            "/loop_b",
            format!(
                "cannot bridge loops with different edge counts ({} vs {})",
                verts_a.len(),
                verts_b.len()
            ),
        ));
    }

    let n = verts_a.len();
    let pts_a: Vec<[f64; 3]> = verts_a.iter().map(|v| mesh.position(*v)).collect();
    let pts_b: Vec<[f64; 3]> = verts_b.iter().map(|v| mesh.position(*v)).collect();
    let na = polygon_newell_raw(&pts_a);
    let nb = polygon_newell_raw(&pts_b);

    // Check if loop_a and loop_b have boundary faces dictating winding direction.
    let a_has_boundary = ordered_ea.iter().any(|e| mesh.edge_corners(*e).len() == 1);
    let b_has_boundary = ordered_eb.iter().any(|e| mesh.edge_corners(*e).len() == 1);

    // For a consistent bridge tube between two aligned loops:
    // Each quad is `[verts_a[i], verts_a[i+1], verts_b[i+1], verts_b[i]]`.
    // In that quad:
    //   - edge along `loop_a` goes `verts_a[i] -> verts_a[i+1]` (same as `verts_a` order, so `extract_closed_loop`
    //     already oriented `verts_a` opposite to `loop_a`'s existing boundary face!).
    //   - edge along `loop_b` goes `verts_b[i+1] -> verts_b[i]` (OPPOSITE to `verts_b` order!).
    // Therefore, for consistent manifold winding when both loops are boundary loops,
    // `verts_b` should run in the OPPOSITE direction to `loop_b`'s `extract_closed_loop` output!
    // When neither has boundary faces, we align `na` and `nb` to point the same way (so no twist!).
    let rev_b = (a_has_boundary && b_has_boundary) || dot3(na, nb) < 0.0;
    if rev_b {
        verts_b.reverse();
    }

    // Choose cyclic shift of `verts_b` minimizing total squared distance to `verts_a`.
    let pts_b_aligned: Vec<[f64; 3]> = verts_b.iter().map(|v| mesh.position(*v)).collect();
    let mut best_shift = 0usize;
    let mut best_dist = f64::INFINITY;
    for shift in 0..n {
        let mut sum = 0.0;
        for i in 0..n {
            let d = sub3(pts_a[i], pts_b_aligned[(i + shift) % n]);
            sum += dot3(d, d);
        }
        if sum < best_dist - 1e-12 {
            best_dist = sum;
            best_shift = shift;
        }
    }
    let twist_mod = input.twist.rem_euclid(n as i64) as usize;
    let final_shift = (best_shift + twist_mod) % n;
    verts_b.rotate_left(final_shift);

    // If neither loop had boundary faces, verify outward normal of the tube points away from axis.
    if !a_has_boundary && !b_has_boundary {
        let c_axis = centroid3(&[centroid3(&pts_a), centroid3(&pts_b_aligned)]);
        let pa0 = mesh.position(verts_a[0]);
        let pa1 = mesh.position(verts_a[1]);
        let pb0 = mesh.position(verts_b[0]);
        let pb1 = mesh.position(verts_b[1]);
        let quad_n = polygon_newell_raw(&[pa0, pa1, pb1, pb0]);
        let radial = sub3(centroid3(&[pa0, pa1, pb1, pb0]), c_axis);
        if norm3(quad_n) > 1e-15 && dot3(quad_n, radial) < 0.0 {
            verts_a.reverse();
            verts_b.reverse();
        }
    }

    let tracker = CreatedTracker::start(&mesh);
    let src_face = ordered_ea
        .iter()
        .find_map(|e| mesh.edge_faces(*e).into_iter().next())
        .or_else(|| {
            ordered_eb
                .iter()
                .find_map(|e| mesh.edge_faces(*e).into_iter().next())
        });

    for i in 0..n {
        let j = (i + 1) % n;
        let nf = mesh
            .add_face(&[verts_a[i], verts_a[j], verts_b[j], verts_b[i]])
            .map_err(|e| mesh_err("/loop_a", e))?;
        if let Some(sf) = src_face {
            let _ = copy_face_attrs(&mut mesh, nf, sf);
        }
    }

    Ok(save_mesh(cx, &input.mesh, mesh, rest, &tracker))
}
