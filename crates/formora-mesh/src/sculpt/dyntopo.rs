//! Manifold-preserving dynamic topology (`dyntopo`) edge refinement inside the brush radius.
use super::brushes::{add, cross, distance, dot, normalize, read_masks, scale, sub};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Edge, Face, Mesh, Vertex};
use std::collections::BTreeSet;

/// Upper edge-length multiplier relative to `detail_size` (`0.03` m for `detail_size = 0.02` m).
const MAX_EDGE_FACTOR: f64 = 1.5;
/// Lower edge-length multiplier relative to `detail_size` (`0.008` m for `detail_size = 0.02` m).
const MIN_EDGE_FACTOR: f64 = 0.4;
/// Maximum alternating split/flip/collapse passes per dab.
const MAX_PASSES: usize = 8;
/// Soft face limit matching `formora_core::mesh::topology`.
const MAX_FACES: usize = 2_000_000;
/// Soft element limit matching `formora_core::mesh::topology`.
const MAX_ELEMENTS: usize = 8_000_000;

fn limit_err(msg: &str) -> Error {
    Error::new(Code::SculptLimitExceeded, "/strokes", msg)
}

fn edge_length(mesh: &Mesh, e: Edge) -> f64 {
    let [a, b] = mesh.edge_vertices(e);
    distance(mesh.position(a), mesh.position(b))
}

fn edge_midpoint(mesh: &Mesh, e: Edge) -> [f64; 3] {
    let [a, b] = mesh.edge_vertices(e);
    scale(add(mesh.position(a), mesh.position(b)), 0.5)
}

/// Ensures every face touching the brush sphere (by vertex or edge midpoint) has 3 corners.
fn triangulate_brush_region(mesh: &mut Mesh, center: [f64; 3], radius: f64) -> Result<bool, Error> {
    let faces_to_split: Vec<Face> = mesh
        .faces()
        .filter(|&f| {
            let corners: Vec<_> = mesh.face_corners(f).collect();
            if corners.len() <= 3 {
                return false;
            }
            corners.iter().any(|&c| {
                distance(mesh.position(mesh.corner_vertex(c)), center) < radius
                    || distance(edge_midpoint(mesh, mesh.corner_edge(c)), center) < radius
            })
        })
        .collect();
    let mut changed = false;
    for f in faces_to_split {
        if !mesh.contains(f) {
            continue;
        }
        let mut current = f;
        loop {
            let corners: Vec<_> = mesh.face_corners(current).collect();
            if corners.len() <= 3 {
                break;
            }
            if mesh.count(Domain::Face) >= MAX_FACES {
                return Err(limit_err("dyntopo triangulation exceeded face limit"));
            }
            let c0 = corners[0];
            let c2 = corners[2];
            let (_new_edge, new_face) = mesh
                .split_face(c0, c2)
                .map_err(|e| Error::new(e.code.as_code(), "/strokes", e.message))?;
            changed = true;
            current = new_face;
        }
    }
    Ok(changed)
}

/// Splits a single edge at `0.5` and fan-splits each incident face back into triangles.
fn split_edge_manifold(mesh: &mut Mesh, e: Edge) -> Result<bool, Error> {
    if !mesh.contains(e) {
        return Ok(false);
    }
    let inc_faces: Vec<Face> = mesh.edge_faces(e);
    let extra_faces = inc_faces.len();
    if mesh.count(Domain::Face).saturating_add(extra_faces) > MAX_FACES
        || mesh.count(Domain::Vertex).saturating_add(1) > MAX_ELEMENTS
        || mesh.count(Domain::Edge).saturating_add(1 + extra_faces) > MAX_ELEMENTS
    {
        return Err(limit_err("dyntopo split exceeded mesh element limit"));
    }
    let (v_new, _e_new) = match mesh.split_edge(e, 0.5) {
        Ok(res) => res,
        Err(_) => return Ok(false),
    };
    for f in inc_faces {
        if !mesh.contains(f) {
            continue;
        }
        let mut queue = vec![f];
        while let Some(cur) = queue.pop() {
            if !mesh.contains(cur) {
                continue;
            }
            let corners: Vec<_> = mesh.face_corners(cur).collect();
            if corners.len() <= 3 {
                continue;
            }
            let pos = corners
                .iter()
                .position(|&c| mesh.corner_vertex(c) == v_new)
                .unwrap_or(0);
            let c_new = corners[pos];
            let c_opp = corners[(pos + 2) % corners.len()];
            if mesh.corner_vertex(c_new) == mesh.corner_vertex(c_opp) {
                continue;
            }
            if let Ok((_new_edge, new_face)) = mesh.split_face(c_new, c_opp) {
                queue.push(cur);
                queue.push(new_face);
            }
        }
    }
    Ok(true)
}

fn vertex_neighbors(mesh: &Mesh, v: Vertex) -> BTreeSet<Vertex> {
    let mut out = BTreeSet::new();
    for e in mesh.vertex_edges(v) {
        let [a, b] = mesh.edge_vertices(e);
        if a == v {
            out.insert(b);
        } else {
            out.insert(a);
        }
    }
    out
}

fn triangle_normal(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> Option<[f64; 3]> {
    normalize(cross(sub(b, a), sub(c, a)))
}

fn can_collapse_manifold(mesh: &Mesh, e: Edge, new_pos: [f64; 3]) -> bool {
    let [u, v] = mesh.edge_vertices(e);
    let faces = mesh.edge_faces(e);
    if faces.len() != 2 || faces[0] == faces[1] {
        return false;
    }
    // Collect opposite vertices of the two triangles sharing e.
    let mut opps = Vec::with_capacity(2);
    for f in &faces {
        let corners: Vec<_> = mesh.face_corners(*f).collect();
        if corners.len() != 3 {
            return false;
        }
        let opp = corners
            .iter()
            .map(|&c| mesh.corner_vertex(c))
            .find(|&vx| vx != u && vx != v);
        let Some(opp) = opp else {
            return false;
        };
        opps.push(opp);
    }
    if opps[0] == opps[1] {
        return false;
    }
    // Manifold link condition: common neighbors of u and v must be EXACTLY {opps[0], opps[1]}.
    let nu = vertex_neighbors(mesh, u);
    let nv = vertex_neighbors(mesh, v);
    let common: Vec<Vertex> = nu.intersection(&nv).copied().collect();
    if common.len() != 2 {
        return false;
    }
    // Avoid creating valence-2 vertices on opposite corners.
    for &opp in &opps {
        if mesh.vertex_edges(opp).len() < 4 {
            return false;
        }
    }
    // Verify neither vertex touches a boundary edge (closed manifold preservation).
    for &vx in &[u, v] {
        for ve in mesh.vertex_edges(vx) {
            if mesh.edge_faces(ve).len() != 2 {
                return false;
            }
        }
    }
    // Ensure collapsing u and v to `new_pos` does not invert or collapse any surviving triangle.
    let removed: BTreeSet<Face> = faces.into_iter().collect();
    let mut checked = BTreeSet::new();
    for &vx in &[u, v] {
        for ve in mesh.vertex_edges(vx) {
            for f in mesh.edge_faces(ve) {
                if removed.contains(&f) || !checked.insert(f) {
                    continue;
                }
                let corners: Vec<_> = mesh.face_corners(f).collect();
                if corners.len() != 3 {
                    return false;
                }
                let old_pts: [[f64; 3]; 3] = [
                    mesh.position(mesh.corner_vertex(corners[0])),
                    mesh.position(mesh.corner_vertex(corners[1])),
                    mesh.position(mesh.corner_vertex(corners[2])),
                ];
                let new_pts: [[f64; 3]; 3] = [0, 1, 2].map(|k| {
                    let cv = mesh.corner_vertex(corners[k]);
                    if cv == u || cv == v {
                        new_pos
                    } else {
                        old_pts[k]
                    }
                });
                let Some(old_n) = triangle_normal(old_pts[0], old_pts[1], old_pts[2]) else {
                    return false;
                };
                let Some(new_n) = triangle_normal(new_pts[0], new_pts[1], new_pts[2]) else {
                    return false;
                };
                if dot(old_n, new_n) <= 0.1 {
                    return false;
                }
            }
        }
    }
    true
}

/// Attempts a Delaunay-style edge flip on interior manifold edges inside the brush sphere.
fn flip_edges_pass(mesh: &mut Mesh, center: [f64; 3], radius: f64) -> bool {
    let candidates: Vec<(usize, Edge)> = mesh
        .edges()
        .enumerate()
        .filter(|&(_, e)| {
            let [u, v] = mesh.edge_vertices(e);
            distance(mesh.position(u), center) < radius
                && distance(mesh.position(v), center) < radius
                && mesh.edge_faces(e).len() == 2
        })
        .collect();
    let mut flipped = false;
    for (_idx, e) in candidates {
        if !mesh.contains(e) {
            continue;
        }
        let faces = mesh.edge_faces(e);
        if faces.len() != 2 || faces[0] == faces[1] {
            continue;
        }
        let c0: Vec<_> = mesh.face_corners(faces[0]).collect();
        let c1: Vec<_> = mesh.face_corners(faces[1]).collect();
        if c0.len() != 3 || c1.len() != 3 {
            continue;
        }
        let [u, v] = mesh.edge_vertices(e);
        let Some(a) = c0
            .iter()
            .map(|&c| mesh.corner_vertex(c))
            .find(|&vx| vx != u && vx != v)
        else {
            continue;
        };
        let Some(b) = c1
            .iter()
            .map(|&c| mesh.corner_vertex(c))
            .find(|&vx| vx != u && vx != v)
        else {
            continue;
        };
        if a == b || mesh.edge_between(a, b).is_some() {
            continue;
        }
        let pu = mesh.position(u);
        let pv = mesh.position(v);
        let pa = mesh.position(a);
        let pb = mesh.position(b);
        // Only flip when the opposite diagonal is meaningfully shorter and keeps orientation.
        let cur_len = distance(pu, pv);
        let alt_len = distance(pa, pb);
        if alt_len >= cur_len * 0.98 {
            continue;
        }
        // Check old vs new triangle normals agree in direction.
        let Some(n0_old) = triangle_normal(pu, pv, pa) else {
            continue;
        };
        let Some(n1_old) = triangle_normal(pv, pu, pb) else {
            continue;
        };
        let Some(n0_new) = triangle_normal(pu, pb, pa) else {
            continue;
        };
        let Some(n1_new) = triangle_normal(pv, pa, pb) else {
            continue;
        };
        if dot(n0_new, n0_old) <= 0.1 || dot(n1_new, n1_old) <= 0.1 {
            continue;
        }
        // Avoid creating valence <= 3.
        if mesh.vertex_edges(u).len() <= 4 || mesh.vertex_edges(v).len() <= 4 {
            continue;
        }
        let Ok(quad) = mesh.join_faces(e) else {
            continue;
        };
        let q_corners: Vec<_> = mesh.face_corners(quad).collect();
        if q_corners.len() != 4 {
            flipped = true;
            continue;
        }
        let ca = q_corners
            .iter()
            .copied()
            .find(|&c| mesh.corner_vertex(c) == a);
        let cb = q_corners
            .iter()
            .copied()
            .find(|&c| mesh.corner_vertex(c) == b);
        if let (Some(ca), Some(cb)) = (ca, cb) {
            if mesh.split_face(ca, cb).is_ok() {
                flipped = true;
                continue;
            }
        }
        // Restore original diagonal if flipped split failed; mark changed if restore also fails.
        let cu = q_corners
            .iter()
            .copied()
            .find(|&c| mesh.corner_vertex(c) == u);
        let cv = q_corners
            .iter()
            .copied()
            .find(|&c| mesh.corner_vertex(c) == v);
        if let (Some(cu), Some(cv)) = (cu, cv) {
            if mesh.split_face(cu, cv).is_err() {
                flipped = true;
            }
        } else {
            flipped = true;
        }
    }
    flipped
}

/// Runs dynamic topology refinement inside the sphere `(center, radius)` for `detail_size`.
/// Returns `true` if any face or edge topology change occurred.
pub fn refine(
    mesh: &mut Mesh,
    center: [f64; 3],
    radius: f64,
    detail_size: f64,
) -> Result<bool, Error> {
    let max_len = MAX_EDGE_FACTOR * detail_size;
    let min_len = MIN_EDGE_FACTOR * detail_size;
    let mut any_changed = triangulate_brush_region(mesh, center, radius)?;

    for _pass in 0..MAX_PASSES {
        let mut pass_changed = false;

        // 1. Split edges longer than max_len (longest first, tie-broken by edge index).
        let mut split_list: Vec<(f64, usize, Edge)> = mesh
            .edges()
            .filter_map(|e| {
                let mid = edge_midpoint(mesh, e);
                if distance(mid, center) >= radius {
                    return None;
                }
                let l = edge_length(mesh, e);
                if l > max_len {
                    Some((l, e.index(), e))
                } else {
                    None
                }
            })
            .collect();
        split_list.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_l, _idx, e) in split_list {
            if !mesh.contains(e) {
                continue;
            }
            if edge_length(mesh, e) > max_len && split_edge_manifold(mesh, e)? {
                pass_changed = true;
                any_changed = true;
            }
        }

        // 2. Collapse edges shorter than min_len (shortest first, both endpoints inside & unmasked).
        let masks = read_masks(mesh);
        let mut collapse_list: Vec<(f64, usize, Edge)> = mesh
            .edges()
            .filter_map(|e| {
                let [u, v] = mesh.edge_vertices(e);
                if distance(mesh.position(u), center) >= radius
                    || distance(mesh.position(v), center) >= radius
                {
                    return None;
                }
                if masks[u.index()] > 0.0 || masks[v.index()] > 0.0 {
                    return None;
                }
                let l = edge_length(mesh, e);
                if l < min_len {
                    Some((l, e.index(), e))
                } else {
                    None
                }
            })
            .collect();
        collapse_list.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_l, _idx, e) in collapse_list {
            if !mesh.contains(e) {
                continue;
            }
            let [u, v] = mesh.edge_vertices(e);
            if distance(mesh.position(u), center) >= radius
                || distance(mesh.position(v), center) >= radius
            {
                continue;
            }
            let l = edge_length(mesh, e);
            if l >= min_len {
                continue;
            }
            let new_pos = scale(add(mesh.position(u), mesh.position(v)), 0.5);
            if !can_collapse_manifold(mesh, e, new_pos) {
                continue;
            }
            let old_u_pos = mesh.position(u);
            if mesh.set_position(u, new_pos).is_err() {
                continue;
            }
            if mesh.join_vertices(u, v).is_ok() {
                pass_changed = true;
                any_changed = true;
            } else {
                let _ = mesh.set_position(u, old_u_pos);
            }
        }

        // 3. Flip edges to improve triangle quality inside the brush.
        if flip_edges_pass(mesh, center, radius) {
            pass_changed = true;
            any_changed = true;
        }

        if !pass_changed {
            break;
        }
    }

    // Final split pass in case flips or collapses pushed an edge past max_len.
    let mut final_splits: Vec<(f64, usize, Edge)> = mesh
        .edges()
        .filter_map(|e| {
            let mid = edge_midpoint(mesh, e);
            if distance(mid, center) >= radius {
                return None;
            }
            let l = edge_length(mesh, e);
            if l > max_len {
                Some((l, e.index(), e))
            } else {
                None
            }
        })
        .collect();
    final_splits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_l, _idx, e) in final_splits {
        if mesh.contains(e) && edge_length(mesh, e) > max_len && split_edge_manifold(mesh, e)? {
            any_changed = true;
        }
    }

    Ok(any_changed)
}
