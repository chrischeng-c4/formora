//! `mesh.loop_cut`: insert parallel edge loops across a quad edge ring.
use super::{
    CreatedTracker, ModelingResult, check_edge_manifold, face_corner_at, find_mesh, mesh_err,
    save_mesh,
};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Edge, Face, Mesh};
use formora_core::operation::{EditContext, Result};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeSet;

fn default_cuts() -> u32 {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopCutInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Starting edge ID defining the quad edge ring.
    pub edge: String,
    /// Number of parallel cuts to insert, from 1 to 1000.
    #[serde(default = "default_cuts")]
    #[schemars(range(min = 1, max = 1000))]
    pub cuts: u32,
    /// Slide factor in `[-1.0, 1.0]` shifting cuts along the ring edges (default `0.0`).
    #[serde(default)]
    pub slide: f64,
}

#[derive(Clone, Copy)]
struct RingEdge {
    edge: Edge,
    /// True when the cut parameter `t` is measured from `edge_vertices[0]` toward `[1]`.
    forward: bool,
}

/// Walks across opposite edges of 4-corner quad faces in one direction.
/// Returns `(steps, hit_start, flipped_orientation)` where each step is `(quad_face, next_edge, next_forward)`.
fn walk_direction(
    mesh: &Mesh,
    start_edge: Edge,
    start_face: Face,
    start_forward: bool,
) -> (Vec<(Face, Edge, bool)>, bool, bool) {
    let mut steps = Vec::new();
    let mut seen_faces = BTreeSet::new();
    let mut cur_edge = start_edge;
    let mut cur_face = start_face;
    let mut cur_forward = start_forward;

    loop {
        if !seen_faces.insert(cur_face) {
            return (steps, false, false);
        }
        let corners: Vec<_> = mesh.face_corners(cur_face).collect();
        if corners.len() != 4 {
            return (steps, false, false);
        }
        let Some(pos) = corners
            .iter()
            .position(|c| mesh.corner_edge(*c) == cur_edge)
        else {
            return (steps, false, false);
        };
        let opp_corner = corners[(pos + 2) % 4];
        let opp_edge = mesh.corner_edge(opp_corner);

        // Determine orientation of opposite edge so `t=0` stays on the same side of the strip.
        // In a quad `[c0(v0->v1), c1(v1->v2), c2(v2->v3), c3(v3->v0)]`:
        // `c0` runs `v0 -> v1` while `c2` runs `v2 -> v3` (opposite side order: `v3` matches `v0`!).
        let c_start_v = mesh.corner_vertex(corners[pos]);
        let [ce0, ce1] = mesh.edge_vertices(cur_edge);
        let cur_corner_matches_edge = c_start_v == ce0;
        let cur_zero_is_corner_start = cur_corner_matches_edge == cur_forward;

        let opp_start_v = mesh.corner_vertex(opp_corner);
        let opp_next_v = mesh.corner_vertex(corners[(pos + 3) % 4]);
        let opp_zero_v = if cur_zero_is_corner_start {
            opp_next_v
        } else {
            opp_start_v
        };
        let [oe0, _] = mesh.edge_vertices(opp_edge);
        let opp_forward = oe0 == opp_zero_v;
        debug_assert!(oe0 == opp_zero_v || mesh.edge_vertices(opp_edge)[1] == opp_zero_v);
        let _ = ce1;

        if opp_edge == start_edge {
            let flipped = opp_forward != start_forward;
            steps.push((cur_face, opp_edge, opp_forward));
            return (steps, true, flipped);
        }

        steps.push((cur_face, opp_edge, opp_forward));

        let opp_corners = mesh.edge_corners(opp_edge);
        if opp_corners.len() != 2 {
            // Boundary or non-manifold edge stops the walk.
            return (steps, false, false);
        }
        let f0 = mesh.corner_face(opp_corners[0]);
        let f1 = mesh.corner_face(opp_corners[1]);
        if f0 == f1 || mesh.corner_vertex(opp_corners[0]) == mesh.corner_vertex(opp_corners[1]) {
            return (steps, false, false);
        }
        let next_face = if f0 == cur_face { f1 } else { f0 };
        cur_edge = opp_edge;
        cur_face = next_face;
        cur_forward = opp_forward;
    }
}

pub fn loop_cut_op(cx: &mut EditContext, input: LoopCutInput) -> Result<ModelingResult> {
    if !(1..=1000).contains(&input.cuts) {
        return Err(Error::new(
            Code::InputInvalid,
            "/cuts",
            "cuts must be between 1 and 1000",
        ));
    }
    if !input.slide.is_finite() || !(-1.0..=1.0).contains(&input.slide) {
        return Err(Error::new(
            Code::MeshInvalidParameter,
            "/slide",
            "slide must be finite and in [-1.0, 1.0]",
        ));
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let start_edge = mesh.edge(&input.edge).map_err(|e| mesh_err("/edge", e))?;
    check_edge_manifold(&mesh, start_edge, "/edge")?;

    let start_corners = mesh.edge_corners(start_edge);
    if start_corners.is_empty() {
        return Err(Error::new(
            Code::MeshInvalidEdit,
            "/edge",
            format!("edge {} has no incident faces", mesh.id(start_edge)),
        ));
    }

    let tracker = CreatedTracker::start(&mesh);

    // Collect ordered ring edges and quad faces to split.
    let mut ring_edges: Vec<RingEdge> = Vec::new();
    let mut strip_quads: Vec<(Face, usize, usize)> = Vec::new(); // (face, edge_idx_a, edge_idx_b)

    let first_face = mesh.corner_face(start_corners[0]);
    let (fwd_steps, closed, flipped) = walk_direction(&mesh, start_edge, first_face, true);
    if closed && flipped {
        return Err(Error::new(
            Code::MeshNonManifold,
            "/edge",
            "edge ring closes with inverted orientation (non-orientable strip)",
        ));
    }

    ring_edges.push(RingEdge {
        edge: start_edge,
        forward: true,
    });
    if closed {
        for (i, (f, e, ef)) in fwd_steps.into_iter().enumerate() {
            if e == start_edge {
                strip_quads.push((f, i, 0));
            } else {
                ring_edges.push(RingEdge {
                    edge: e,
                    forward: ef,
                });
                strip_quads.push((f, i, i + 1));
            }
        }
    } else {
        // Check backward side if start edge has a second face.
        let bwd_steps = if start_corners.len() == 2 {
            let second_face = mesh.corner_face(start_corners[1]);
            let (steps, _, bwd_flip) = walk_direction(&mesh, start_edge, second_face, true);
            if bwd_flip {
                return Err(Error::new(
                    Code::MeshNonManifold,
                    "/edge",
                    "edge ring closes with inverted orientation (non-orientable strip)",
                ));
            }
            steps
        } else {
            Vec::new()
        };

        // Prepend backward edges in reverse order so strip stays sequential.
        let mut prefix_edges = Vec::new();
        for &(_, e, ef) in bwd_steps.iter().rev() {
            prefix_edges.push(RingEdge {
                edge: e,
                forward: ef,
            });
        }
        let start_idx = prefix_edges.len();
        prefix_edges.extend(ring_edges);
        ring_edges = prefix_edges;

        for (bi, &(f, _, _)) in bwd_steps.iter().enumerate() {
            let idx_a = start_idx - bi;
            let idx_b = start_idx - bi - 1;
            strip_quads.push((f, idx_a, idx_b));
        }
        for (fi, (f, e, ef)) in fwd_steps.into_iter().enumerate() {
            let idx_a = start_idx + fi;
            ring_edges.push(RingEdge {
                edge: e,
                forward: ef,
            });
            strip_quads.push((f, idx_a, idx_a + 1));
        }
    }

    // Check upfront element limits before mutating.
    let cuts = input.cuts as usize;
    let ring_len = ring_edges.len();
    let quad_len = strip_quads.len();
    let est_verts = ring_len.saturating_mul(cuts);
    let est_edges = ring_len.saturating_add(quad_len).saturating_mul(cuts);
    let est_faces = quad_len.saturating_mul(cuts);
    let est_corners = quad_len.saturating_mul(cuts).saturating_mul(4);
    if mesh
        .count(formora_core::mesh::topology::Domain::Vertex)
        .saturating_add(est_verts)
        > formora_core::mesh::topology::MAX_VERTICES
        || mesh
            .count(formora_core::mesh::topology::Domain::Edge)
            .saturating_add(est_edges)
            > formora_core::mesh::topology::MAX_EDGES
        || mesh
            .count(formora_core::mesh::topology::Domain::Face)
            .saturating_add(est_faces)
            > formora_core::mesh::topology::MAX_FACES
        || mesh
            .count(formora_core::mesh::topology::Domain::Corner)
            .saturating_add(est_corners)
            > formora_core::mesh::topology::MAX_CORNERS
    {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/cuts",
            "loop cut would exceed mesh element limits",
        ));
    }

    // Compute exact cut parameters in (0, 1) strictly ascending.
    let base_gap = 1.0 / ((cuts + 1) as f64);
    let mut ts = Vec::with_capacity(cuts);
    for i in 1..=cuts {
        let base = (i as f64) * base_gap;
        let shifted = base + input.slide * (base_gap * 0.999_999);
        ts.push(shifted.clamp(1e-9, 1.0 - 1e-9));
    }

    if strip_quads.is_empty() {
        return Err(Error::new(
            Code::MeshInvalidEdit,
            "/edge",
            format!(
                "edge {} is not adjacent to any quad face",
                mesh.id(start_edge)
            ),
        ));
    }

    // Split one loop cut at a time across the ring so every face stays a 4-corner quad
    // even for `cuts = 1000` (never approaching MAX_FACE_CORNERS).
    let mut cur_edges: Vec<Edge> = ring_edges.iter().map(|re| re.edge).collect();
    let mut cur_quads: Vec<Face> = strip_quads.iter().map(|q| q.0).collect();
    let mut t_prev = 0.0;

    for &t_target in &ts {
        let local_at = ((t_target - t_prev) / (1.0 - t_prev)).clamp(1e-12, 1.0 - 1e-12);
        let mut cut_verts = Vec::with_capacity(ring_len);
        for (r, re) in ring_edges.iter().enumerate() {
            let e = cur_edges[r];
            if re.forward {
                // `split_edge` keeps [0, local_at] in `e` and returns tail [local_at, 1.0].
                let (v, tail) = mesh
                    .split_edge(e, local_at)
                    .map_err(|err| mesh_err("/edge", err))?;
                cut_verts.push(v);
                cur_edges[r] = tail;
            } else {
                // Measure from edge_vertices[1] toward [0]: keep [0, 1 - local_at] in `e`.
                let (v, _) = mesh
                    .split_edge(e, 1.0 - local_at)
                    .map_err(|err| mesh_err("/edge", err))?;
                cut_verts.push(v);
            }
        }

        for (q, &(_, idx_a, idx_b)) in strip_quads.iter().enumerate() {
            let face = cur_quads[q];
            let va = cut_verts[idx_a];
            let vb = cut_verts[idx_b];
            let ca = face_corner_at(&mesh, face, va).ok_or_else(|| {
                Error::new(
                    Code::MeshInvalidEdit,
                    "/edge",
                    "failed to locate cut corner A inside quad",
                )
            })?;
            let cb = face_corner_at(&mesh, face, vb).ok_or_else(|| {
                Error::new(
                    Code::MeshInvalidEdit,
                    "/edge",
                    "failed to locate cut corner B inside quad",
                )
            })?;
            let (_, new_face) = mesh.split_face(ca, cb).map_err(|e| mesh_err("/edge", e))?;
            // Advance `cur_quads[q]` to whichever half contains the remaining sub-edge `cur_edges[idx_a]`.
            let rem_edge = cur_edges[idx_a];
            let rem_faces = mesh.edge_faces(rem_edge);
            if rem_faces.contains(&new_face) {
                cur_quads[q] = new_face;
            }
        }

        t_prev = t_target;
    }

    Ok(save_mesh(cx, &input.mesh, mesh, rest, &tracker))
}
