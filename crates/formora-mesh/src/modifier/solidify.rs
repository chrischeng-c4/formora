//! Solidify modifier: offsets a shell along vertex normals and caps open boundaries.
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::modifier::{MAX_EVALUATED_FACES, SolidifyParams};
use formora_core::operation::Result;
use glam::DVec3;
use std::collections::BTreeMap;

/// Computes area-weighted unit vertex normals.
pub(super) fn vertex_normals(mesh: &Mesh) -> Vec<DVec3> {
    let v_idx: BTreeMap<_, usize> = mesh.vertices().enumerate().map(|(i, v)| (v, i)).collect();
    let mut normals = vec![DVec3::ZERO; v_idx.len()];
    for f in mesh.faces() {
        let pts: Vec<(usize, DVec3)> = mesh
            .face_corners(f)
            .map(|c| {
                let v = mesh.corner_vertex(c);
                (v_idx[&v], DVec3::from_array(mesh.position(v)))
            })
            .collect();
        if pts.len() < 3 {
            continue;
        }
        let mut fn_sum = DVec3::ZERO;
        let p0 = pts[0].1;
        for i in 1..(pts.len() - 1) {
            fn_sum += (pts[i].1 - p0).cross(pts[i + 1].1 - p0);
        }
        for (vi, _) in pts {
            normals[vi] += fn_sum;
        }
    }
    for n in &mut normals {
        let len = n.length();
        if len > 1e-18 {
            *n /= len;
        } else {
            *n = DVec3::Z;
        }
    }
    normals
}

/// Applies the solidify modifier to `input`.
pub fn apply(input: &Mesh, params: &SolidifyParams) -> Result<Mesh> {
    let nv = input.count(Domain::Vertex);
    let nf = input.count(Domain::Face);
    if nf == 0 {
        return Ok(input.clone());
    }

    let boundary_edges: Vec<_> = input
        .edges()
        .filter(|&e| input.edge_corners(e).len() == 1)
        .collect();

    let est_faces = nf
        .checked_mul(2)
        .and_then(|v| v.checked_add(boundary_edges.len()))
        .ok_or_else(|| {
            Error::new(
                Code::ModifierLimitExceeded,
                "/params/thickness",
                "solidify face count overflow",
            )
        })?;
    if est_faces > MAX_EVALUATED_FACES {
        return Err(Error::new(
            Code::ModifierLimitExceeded,
            "/params/thickness",
            format!(
                "solidify would produce {est_faces} faces, exceeding limit of {MAX_EVALUATED_FACES}"
            ),
        ));
    }

    let v_idx: BTreeMap<_, usize> = input.vertices().enumerate().map(|(i, v)| (v, i)).collect();
    let normals = vertex_normals(input);

    // offset = 0 -> symmetric [-t/2, +t/2]; offset = 1 -> [0, +t]; offset = -1 -> [-t, 0].
    let outer_off = params.thickness * (params.offset + 1.0) * 0.5;
    let inner_off = params.thickness * (params.offset - 1.0) * 0.5;
    let flip = params.thickness < 0.0;

    let mut positions: Vec<[f64; 3]> = Vec::with_capacity(nv * 2);
    for (i, v) in input.vertices().enumerate() {
        let p = DVec3::from_array(input.position(v));
        positions.push((p + normals[i] * outer_off).to_array());
    }
    for (i, v) in input.vertices().enumerate() {
        let p = DVec3::from_array(input.position(v));
        positions.push((p + normals[i] * inner_off).to_array());
    }

    let mut faces: Vec<Vec<u32>> = Vec::with_capacity(est_faces);
    for f in input.faces() {
        let corners: Vec<u32> = input
            .face_corners(f)
            .map(|c| v_idx[&input.corner_vertex(c)] as u32)
            .collect();
        let mut outer = corners.clone();
        let mut inner: Vec<u32> = corners.iter().rev().map(|&i| i + nv as u32).collect();
        if flip {
            outer.reverse();
            inner.reverse();
        }
        faces.push(outer);
        faces.push(inner);
    }

    // Rim quads connecting boundary half-edges between outer and inner shells.
    for e in boundary_edges {
        let corners = input.edge_corners(e);
        let c = corners[0];
        let a = v_idx[&input.corner_vertex(c)] as u32;
        let b = v_idx[&input.corner_vertex(input.next_corner(c))] as u32;
        let a_in = a + nv as u32;
        let b_in = b + nv as u32;
        if flip {
            faces.push(vec![a, b, b_in, a_in]);
        } else {
            faces.push(vec![b, a, a_in, b_in]);
        }
    }

    Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))
}
