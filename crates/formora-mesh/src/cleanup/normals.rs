//! `mesh.normals`: orientability check, recalculate outside/inside, flip, smooth/sharp normals.
use super::{
    ANGLE_EPS_DEGREES, DEFAULT_SHARP_ANGLE_DEGREES, MeshCounts, angle_between_unit_degrees,
    ensure_layer, faces_signed_volume, invalid_param, load_topology, mesh_err, store_topology,
    unit_face_normal, vec3_normalize,
};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{
    AttributeType, Domain, Edge, Face, Mesh, Value as Attr, Vertex,
};
use formora_core::operation::{EditContext, Result};
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Normal recalculation / shading mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NormalsMode {
    RecalculateOutside,
    RecalculateInside,
    Flip,
    Smooth,
    Sharp,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NormalsInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Mode: `recalculate_outside`, `recalculate_inside`, `flip`, `smooth`, or `sharp`.
    pub mode: NormalsMode,
    /// Sharp edge dihedral angle threshold in degrees (`0..=180`, default 30.0).
    pub sharp_angle_degrees: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct NormalsResult {
    pub mesh: String,
    pub asset: String,
    pub flipped_faces: usize,
    pub sharp_edges: usize,
    pub signed_volume: f64,
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub corners: usize,
    pub euler_characteristic: i64,
}

/// Rebuilds `src` reversing the corner loop order of every face in `flip_set`, preserving all layers.
fn rebuild_with_flips(src: &Mesh, flip_set: &BTreeSet<Face>) -> Result<Mesh> {
    let mut dst = Mesh::default();
    let layers = src.layers();
    let mut vert_map: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    let mut edge_map: BTreeMap<Edge, Edge> = BTreeMap::new();
    let mut face_map: BTreeMap<Face, Face> = BTreeMap::new();
    let mut corner_map = Vec::new();

    for v in src.vertices() {
        let nv = dst
            .add_vertex(src.position(v))
            .map_err(|e| mesh_err("/mesh", e))?;
        vert_map.insert(v, nv);
    }

    for f in src.faces() {
        let mut old_corners: Vec<_> = src.face_corners(f).collect();
        if flip_set.contains(&f) {
            old_corners.reverse();
        }
        let new_verts: Vec<Vertex> = old_corners
            .iter()
            .map(|&c| vert_map[&src.corner_vertex(c)])
            .collect();
        let nf = dst.add_face(&new_verts).map_err(|e| mesh_err("/mesh", e))?;
        face_map.insert(f, nf);
        let new_corners: Vec<_> = dst.face_corners(nf).collect();
        for (old_c, new_c) in old_corners.into_iter().zip(new_corners) {
            corner_map.push((old_c, new_c));
            edge_map
                .entry(src.corner_edge(old_c))
                .or_insert_with(|| dst.corner_edge(new_c));
        }
    }

    super::copy_layers(
        src,
        &mut dst,
        &layers,
        &vert_map,
        &edge_map,
        &face_map,
        &corner_map,
    )?;
    Ok(dst)
}

/// Checks orientability on every manifold component via BFS and returns the set of faces to flip.
fn compute_consistent_flips(mesh: &Mesh, outward: bool) -> Result<BTreeSet<Face>> {
    let all_faces: Vec<Face> = mesh.faces().collect();
    let mut flip_bit: BTreeMap<Face, bool> = BTreeMap::new();
    let mut to_flip: BTreeSet<Face> = BTreeSet::new();

    for &start in &all_faces {
        if flip_bit.contains_key(&start) {
            continue;
        }
        let mut component: Vec<Face> = Vec::new();
        let mut queue = VecDeque::new();
        flip_bit.insert(start, false);
        queue.push_back(start);

        while let Some(f) = queue.pop_front() {
            let f_flip = flip_bit[&f];
            component.push(f);
            for c in mesh.face_corners(f) {
                let edge = mesh.corner_edge(c);
                let sides = mesh.edge_corners(edge);
                if sides.len() != 2 {
                    continue;
                }
                let other_c = if sides[0] == c { sides[1] } else { sides[0] };
                let other_f = mesh.corner_face(other_c);
                if other_f == f {
                    continue;
                }
                // Same starting vertex along the edge means SAME direction -> inconsistent!
                let same_dir = mesh.corner_vertex(c) == mesh.corner_vertex(other_c);
                let needed_flip = if same_dir { !f_flip } else { f_flip };
                if let Some(&existing) = flip_bit.get(&other_f) {
                    if existing != needed_flip {
                        return Err(Error::new(
                            Code::MeshNotOrientable,
                            "/mesh",
                            format!(
                                "surface is not orientable at edge {} between faces {} and {}",
                                mesh.id(edge),
                                mesh.id(f),
                                mesh.id(other_f)
                            ),
                        ));
                    }
                } else {
                    flip_bit.insert(other_f, needed_flip);
                    queue.push_back(other_f);
                }
            }
        }

        // Compute signed volume of this oriented component to align outward/inward.
        let mut vol = 0.0;
        for &f in &component {
            let mut pts: Vec<DVec3> = mesh
                .face_corners(f)
                .map(|c| DVec3::from_array(mesh.position(mesh.corner_vertex(c))))
                .collect();
            if flip_bit[&f] {
                pts.reverse();
            }
            if pts.len() < 3 {
                continue;
            }
            let a = pts[0];
            for i in 1..(pts.len() - 1) {
                vol += a.dot(pts[i].cross(pts[i + 1])) / 6.0;
            }
        }
        let invert_comp = if outward { vol < 0.0 } else { vol > 0.0 };
        for &f in &component {
            let final_flip = flip_bit[&f] ^ invert_comp;
            if final_flip {
                to_flip.insert(f);
            }
        }
    }

    Ok(to_flip)
}

/// Computes interior corner angle in radians at `corner` inside its face.
fn corner_angle_radians(mesh: &Mesh, corner: formora_core::mesh::topology::Corner) -> f64 {
    let f = mesh.corner_face(corner);
    let corners: Vec<_> = mesh.face_corners(f).collect();
    let n = corners.len();
    if n < 3 {
        return 0.0;
    }
    let Some(idx) = corners.iter().position(|&c| c == corner) else {
        return 0.0;
    };
    let p_cur = DVec3::from_array(mesh.position(mesh.corner_vertex(corners[idx])));
    let p_prev = DVec3::from_array(mesh.position(mesh.corner_vertex(corners[(idx + n - 1) % n])));
    let p_next = DVec3::from_array(mesh.position(mesh.corner_vertex(corners[(idx + 1) % n])));
    let Some(d0) = vec3_normalize(p_prev - p_cur) else {
        return 0.0;
    };
    let Some(d1) = vec3_normalize(p_next - p_cur) else {
        return 0.0;
    };
    libm::acos(d0.dot(d1).clamp(-1.0, 1.0))
}

/// Marks sharp edges, updates `smooth` face layer, and computes face-angle-weighted corner normals.
fn compute_corner_normals(
    mesh: &mut Mesh,
    sharp_angle_degrees: f64,
    force_flat_faces: bool,
) -> Result<usize> {
    ensure_layer(mesh, "sharp", Domain::Edge, AttributeType::Bool)?;
    ensure_layer(mesh, "smooth", Domain::Face, AttributeType::Bool)?;
    ensure_layer(mesh, "normal", Domain::Corner, AttributeType::Vec3)?;

    let mut face_normals: BTreeMap<Face, DVec3> = BTreeMap::new();
    let all_faces: Vec<Face> = mesh.faces().collect();
    for f in all_faces {
        if let Some(n) = unit_face_normal(mesh, f) {
            face_normals.insert(f, n);
        }
    }

    let mut sharp_set: BTreeSet<Edge> = BTreeSet::new();
    let all_edges: Vec<Edge> = mesh.edges().collect();
    for e in all_edges {
        let fs = mesh.edge_faces(e);
        let is_sharp = if fs.len() == 2 {
            match (face_normals.get(&fs[0]), face_normals.get(&fs[1])) {
                (Some(&na), Some(&nb)) => {
                    angle_between_unit_degrees(na, nb) >= sharp_angle_degrees - ANGLE_EPS_DEGREES
                }
                _ => true,
            }
        } else {
            false
        };
        if is_sharp {
            sharp_set.insert(e);
        }
        mesh.set_value("sharp", e, Attr::Bool(is_sharp))
            .map_err(|e| mesh_err("/mesh", e))?;
    }

    let all_faces: Vec<Face> = mesh.faces().collect();
    for f in all_faces {
        let is_smooth = !force_flat_faces;
        mesh.set_value("smooth", f, Attr::Bool(is_smooth))
            .map_err(|e| mesh_err("/mesh", e))?;
    }

    // Build per-vertex list of (face, corner) pairs for smooth group flood-fill.
    let mut vert_corners: BTreeMap<Vertex, Vec<(Face, formora_core::mesh::topology::Corner)>> =
        BTreeMap::new();
    let all_faces: Vec<Face> = mesh.faces().collect();
    for f in all_faces {
        for c in mesh.face_corners(f) {
            vert_corners
                .entry(mesh.corner_vertex(c))
                .or_default()
                .push((f, c));
        }
    }

    for (v, entries) in vert_corners {
        for &(seed_face, seed_corner) in &entries {
            let Some(&seed_normal) = face_normals.get(&seed_face) else {
                mesh.set_value("normal", seed_corner, Attr::Vec3([0.0, 0.0, 1.0]))
                    .map_err(|e| mesh_err("/mesh", e))?;
                continue;
            };
            if force_flat_faces {
                mesh.set_value("normal", seed_corner, Attr::Vec3(seed_normal.to_array()))
                    .map_err(|e| mesh_err("/mesh", e))?;
                continue;
            }
            // BFS across non-sharp manifold edges incident to vertex `v`.
            let mut visited: BTreeSet<Face> = BTreeSet::new();
            let mut queue = VecDeque::new();
            visited.insert(seed_face);
            queue.push_back(seed_face);
            let mut accum = DVec3::ZERO;

            while let Some(f) = queue.pop_front() {
                if let Some(&fnrm) = face_normals.get(&f) {
                    if let Some(&(_, fc)) = entries.iter().find(|&&(ef, _)| ef == f) {
                        let angle = corner_angle_radians(mesh, fc);
                        accum += fnrm * angle;
                    }
                }
                for c in mesh.face_corners(f) {
                    let e = mesh.corner_edge(c);
                    let [a, b] = mesh.edge_vertices(e);
                    if a != v && b != v {
                        continue;
                    }
                    if sharp_set.contains(&e) {
                        continue;
                    }
                    let e_faces = mesh.edge_faces(e);
                    if e_faces.len() == 2 {
                        let other = if e_faces[0] == f {
                            e_faces[1]
                        } else {
                            e_faces[0]
                        };
                        if !visited.contains(&other) {
                            visited.insert(other);
                            queue.push_back(other);
                        }
                    }
                }
            }
            let final_n = vec3_normalize(accum).unwrap_or(seed_normal);
            mesh.set_value("normal", seed_corner, Attr::Vec3(final_n.to_array()))
                .map_err(|e| mesh_err("/mesh", e))?;
        }
    }

    Ok(sharp_set.len())
}

pub(crate) fn normals_op(cx: &mut EditContext, input: NormalsInput) -> Result<NormalsResult> {
    let sharp_angle = input
        .sharp_angle_degrees
        .unwrap_or(DEFAULT_SHARP_ANGLE_DEGREES);
    if !sharp_angle.is_finite() || !(0.0..=180.0).contains(&sharp_angle) {
        return Err(invalid_param(
            "/sharp_angle_degrees",
            "sharp_angle_degrees must be finite and in 0..=180",
        ));
    }

    let (mut mesh, rest) = load_topology(cx.scene(), &input.mesh)?;
    let mut flipped_faces = 0usize;

    let sharp_edges = match input.mode {
        NormalsMode::RecalculateOutside => {
            let to_flip = compute_consistent_flips(&mesh, true)?;
            flipped_faces = to_flip.len();
            if !to_flip.is_empty() {
                mesh = rebuild_with_flips(&mesh, &to_flip)?;
            }
            compute_corner_normals(&mut mesh, sharp_angle, false)?
        }
        NormalsMode::RecalculateInside => {
            let to_flip = compute_consistent_flips(&mesh, false)?;
            flipped_faces = to_flip.len();
            if !to_flip.is_empty() {
                mesh = rebuild_with_flips(&mesh, &to_flip)?;
            }
            compute_corner_normals(&mut mesh, sharp_angle, false)?
        }
        NormalsMode::Flip => {
            let all_faces: BTreeSet<Face> = mesh.faces().collect();
            flipped_faces = all_faces.len();
            mesh = rebuild_with_flips(&mesh, &all_faces)?;
            compute_corner_normals(&mut mesh, sharp_angle, false)?
        }
        NormalsMode::Smooth => compute_corner_normals(&mut mesh, sharp_angle, false)?,
        NormalsMode::Sharp => compute_corner_normals(&mut mesh, sharp_angle, false)?,
    };

    let all_faces: Vec<Face> = mesh.faces().collect();
    let signed_volume = faces_signed_volume(&mesh, &all_faces);
    let counts = MeshCounts::of(&mesh);
    let asset = store_topology(cx, &input.mesh, mesh, rest);
    Ok(NormalsResult {
        mesh: input.mesh,
        asset,
        flipped_faces,
        sharp_edges,
        signed_volume,
        vertices: counts.vertices,
        edges: counts.edges,
        faces: counts.faces,
        corners: counts.corners,
        euler_characteristic: counts.euler_characteristic,
    })
}
