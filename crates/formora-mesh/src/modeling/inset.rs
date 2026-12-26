//! `mesh.inset`: inset selected faces inward with uniform border thickness and optional depth.
use super::{
    CreatedTracker, ElementSelector, ModelingResult, avg_unit_normal, check_edge_manifold,
    copy_vertex_attrs, face_normal_or_fallback, find_mesh, mesh_err, miter_offset_in_plane,
    polygon_signed_area_along, resolve_element_selector, save_mesh, scale3,
};
use crate::uv::math::{add3, normalize3, sub3};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Face, Mesh, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InsetInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Faces to inset (default domain: `face`).
    pub select: ElementSelector,
    /// Uniform inward border thickness in metres (finite, `>= 0`).
    pub thickness: f64,
    /// Optional outward displacement along the face normal in metres (default `0.0`).
    #[serde(default)]
    pub depth: f64,
    /// If true, inset each selected face independently.
    #[serde(default)]
    pub individual: bool,
}

pub fn inset_op(cx: &mut EditContext, input: InsetInput) -> Result<ModelingResult> {
    if !input.thickness.is_finite() || input.thickness < 0.0 {
        return Err(Error::new(
            Code::MeshInvalidParameter,
            "/thickness",
            "thickness must be finite and >= 0",
        ));
    }
    if !input.depth.is_finite() {
        return Err(Error::new(
            Code::MeshInvalidParameter,
            "/depth",
            "depth must be finite",
        ));
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let resolved = resolve_element_selector(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.select,
        SelectionDomain::Face,
        &[SelectionDomain::Face],
        "/select",
    )?;
    let faces: Vec<Face> = resolved
        .ids
        .iter()
        .map(|id| mesh.face(id).map_err(|e| mesh_err("/select", e)))
        .collect::<Result<_>>()?;

    let tracker = CreatedTracker::start(&mesh);
    if input.individual {
        inset_faces_individual(&mut mesh, &faces, input.thickness, input.depth)?;
    } else {
        inset_faces_region(&mut mesh, &faces, input.thickness, input.depth)?;
    }
    Ok(save_mesh(cx, &input.mesh, mesh, rest, &tracker))
}

fn snapshot_face_layers(
    mesh: &Mesh,
    face: Face,
) -> Vec<(String, formora_core::mesh::topology::Value)> {
    let mut vals = Vec::new();
    for layer in mesh.layers() {
        if layer.domain == Domain::Face {
            if let Ok(v) = mesh.value(&layer.name, face) {
                vals.push((layer.name, v));
            }
        }
    }
    vals
}

fn snapshot_corner_layers(
    mesh: &Mesh,
    corner: formora_core::mesh::topology::Corner,
) -> Vec<(String, formora_core::mesh::topology::Value)> {
    let mut vals = Vec::new();
    for layer in mesh.layers() {
        if layer.domain == Domain::Corner {
            if let Ok(v) = mesh.value(&layer.name, corner) {
                vals.push((layer.name, v));
            }
        }
    }
    vals
}

fn compute_face_inset_positions(
    mesh: &Mesh,
    face: Face,
    thickness: f64,
    depth: f64,
) -> Result<(Vec<Vertex>, Vec<[f64; 3]>)> {
    let corners: Vec<_> = mesh.face_corners(face).collect();
    let verts: Vec<Vertex> = corners.iter().map(|c| mesh.corner_vertex(*c)).collect();
    let pts: Vec<[f64; 3]> = verts.iter().map(|v| mesh.position(*v)).collect();
    let n = face_normal_or_fallback(mesh, face);
    let orig_area = polygon_signed_area_along(&pts, n);
    if orig_area <= 1e-15 {
        return Err(Error::new(
            Code::MeshInvalidEdit,
            "/select",
            format!("face {} has zero area and cannot be inset", mesh.id(face)),
        ));
    }

    let k = pts.len();
    let mut new_pts = Vec::with_capacity(k);
    for i in 0..k {
        let prev = pts[(i + k - 1) % k];
        let cur = pts[i];
        let next = pts[(i + 1) % k];
        let Some(d_prev) = normalize3(sub3(cur, prev)) else {
            return Err(Error::new(
                Code::MeshInvalidEdit,
                "/select",
                format!("face {} has a degenerate edge", mesh.id(face)),
            ));
        };
        let Some(d_next) = normalize3(sub3(next, cur)) else {
            return Err(Error::new(
                Code::MeshInvalidEdit,
                "/select",
                format!("face {} has a degenerate edge", mesh.id(face)),
            ));
        };
        let Some(offset_2d) = miter_offset_in_plane(d_prev, d_next, n, thickness) else {
            return Err(Error::new(
                Code::MeshInvalidEdit,
                "/thickness",
                format!(
                    "inset thickness {} is too sharp for face {}",
                    thickness,
                    mesh.id(face)
                ),
            ));
        };
        new_pts.push(add3(add3(cur, offset_2d), scale3(n, depth)));
    }

    // Check that the inset polygon did not collapse or invert (area > 0 and no edge flipped).
    let new_area = polygon_signed_area_along(&new_pts, n);
    if new_area <= 1e-12 {
        return Err(Error::new(
            Code::MeshInvalidEdit,
            "/thickness",
            format!(
                "inset thickness {} collapses or inverts face {}",
                thickness,
                mesh.id(face)
            ),
        ));
    }
    for i in 0..k {
        let j = (i + 1) % k;
        let orig_e = sub3(pts[j], pts[i]);
        let new_e = sub3(new_pts[j], new_pts[i]);
        if orig_e[0] * new_e[0] + orig_e[1] * new_e[1] + orig_e[2] * new_e[2] <= 1e-15 {
            return Err(Error::new(
                Code::MeshInvalidEdit,
                "/thickness",
                format!(
                    "inset thickness {} collapses or flips an edge of face {}",
                    thickness,
                    mesh.id(face)
                ),
            ));
        }
    }

    Ok((verts, new_pts))
}

fn inset_faces_individual(
    mesh: &mut Mesh,
    faces: &[Face],
    thickness: f64,
    depth: f64,
) -> Result<()> {
    // Compute & validate all target positions first so a failure leaves mesh untouched.
    let mut plans = Vec::with_capacity(faces.len());
    for &f in faces {
        let (verts, new_pts) = compute_face_inset_positions(mesh, f, thickness, depth)?;
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let f_vals = snapshot_face_layers(mesh, f);
        let c_vals: Vec<_> = corners
            .iter()
            .map(|c| snapshot_corner_layers(mesh, *c))
            .collect();
        plans.push((f, verts, new_pts, f_vals, c_vals));
    }

    for (f, verts, new_pts, f_vals, c_vals) in plans {
        let mut new_verts = Vec::with_capacity(verts.len());
        for (v, pos) in verts.iter().zip(new_pts.iter()) {
            let nv = mesh.add_vertex(*pos).map_err(|e| mesh_err("/select", e))?;
            copy_vertex_attrs(mesh, nv, *v).map_err(|e| mesh_err("/select", e))?;
            new_verts.push(nv);
        }
        mesh.remove_face(f).map_err(|e| mesh_err("/select", e))?;
        let k = verts.len();
        for i in 0..k {
            let j = (i + 1) % k;
            let bf = mesh
                .add_face(&[verts[i], verts[j], new_verts[j], new_verts[i]])
                .map_err(|e| mesh_err("/select", e))?;
            for (name, val) in &f_vals {
                let _ = mesh.set_value(name, bf, val.clone());
            }
            let bc: Vec<_> = mesh.face_corners(bf).collect();
            for (name, val) in &c_vals[i] {
                let _ = mesh.set_value(name, bc[0], val.clone());
                let _ = mesh.set_value(name, bc[3], val.clone());
            }
            for (name, val) in &c_vals[j] {
                let _ = mesh.set_value(name, bc[1], val.clone());
                let _ = mesh.set_value(name, bc[2], val.clone());
            }
        }
        let inner_f = mesh
            .add_face(&new_verts)
            .map_err(|e| mesh_err("/select", e))?;
        for (name, val) in &f_vals {
            let _ = mesh.set_value(name, inner_f, val.clone());
        }
        let ic: Vec<_> = mesh.face_corners(inner_f).collect();
        for (ci, vals) in c_vals.iter().enumerate() {
            for (name, val) in vals {
                let _ = mesh.set_value(name, ic[ci], val.clone());
            }
        }
    }
    Ok(())
}

fn inset_faces_region(mesh: &mut Mesh, faces: &[Face], thickness: f64, depth: f64) -> Result<()> {
    if faces.len() == 1 {
        return inset_faces_individual(mesh, faces, thickness, depth);
    }

    let selected: BTreeSet<Face> = faces.iter().copied().collect();
    let mut touched_edges = BTreeSet::new();
    for &f in faces {
        for c in mesh.face_corners(f) {
            touched_edges.insert(mesh.corner_edge(c));
        }
    }
    for &e in &touched_edges {
        check_edge_manifold(mesh, e, "/select")?;
    }

    // Collect boundary half-edges and incident region face normals.
    let mut boundary_sides = Vec::new();
    let mut vert_offsets: BTreeMap<Vertex, Vec<[f64; 3]>> = BTreeMap::new();
    let mut vert_normals: BTreeMap<Vertex, Vec<[f64; 3]>> = BTreeMap::new();
    let mut region_verts = BTreeSet::new();
    let mut boundary_verts = BTreeSet::new();

    // Map directed boundary incoming/outgoing edges per vertex for miter calculation.
    type DirNormalList = Vec<([f64; 3], [f64; 3])>;
    let mut incoming: BTreeMap<Vertex, DirNormalList> = BTreeMap::new();
    let mut outgoing: BTreeMap<Vertex, DirNormalList> = BTreeMap::new();

    for &f in faces {
        let n = face_normal_or_fallback(mesh, f);
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let len = corners.len();
        for i in 0..len {
            let c0 = corners[i];
            let c1 = corners[(i + 1) % len];
            let v0 = mesh.corner_vertex(c0);
            let v1 = mesh.corner_vertex(c1);
            region_verts.insert(v0);
            vert_normals.entry(v0).or_default().push(n);
            let edge = mesh.corner_edge(c0);
            let inc_sel = mesh
                .edge_faces(edge)
                .into_iter()
                .filter(|ef| selected.contains(ef))
                .count();
            if inc_sel == 1 {
                let p0 = mesh.position(v0);
                let p1 = mesh.position(v1);
                let Some(dir) = normalize3(sub3(p1, p0)) else {
                    return Err(Error::new(
                        Code::MeshInvalidEdit,
                        "/select",
                        format!("face {} has a degenerate boundary edge", mesh.id(f)),
                    ));
                };
                boundary_sides.push((f, v0, v1, c0, c1));
                boundary_verts.insert(v0);
                boundary_verts.insert(v1);
                outgoing.entry(v0).or_default().push((dir, n));
                incoming.entry(v1).or_default().push((dir, n));
            }
        }
    }

    // Compute inner positions and verify none of the selected faces collapse or flip.
    let mut target_pos: BTreeMap<Vertex, [f64; 3]> = BTreeMap::new();
    for &v in &region_verts {
        let avg_n = avg_unit_normal(&vert_normals[&v]).unwrap_or([0.0, 0.0, 1.0]);
        let mut pos = add3(mesh.position(v), scale3(avg_n, depth));
        if boundary_verts.contains(&v) {
            let in_list = incoming.get(&v).map(Vec::as_slice).unwrap_or(&[]);
            let out_list = outgoing.get(&v).map(Vec::as_slice).unwrap_or(&[]);
            if !in_list.is_empty() && !out_list.is_empty() {
                for (d_in, n_in) in in_list {
                    for (d_out, n_out) in out_list {
                        let pair_n = avg_unit_normal(&[*n_in, *n_out]).unwrap_or(avg_n);
                        if let Some(off) = miter_offset_in_plane(*d_in, *d_out, pair_n, thickness) {
                            vert_offsets.entry(v).or_default().push(off);
                        }
                    }
                }
            }
            if let Some(offs) = vert_offsets.get(&v) {
                let count = offs.len() as f64;
                let mut sum = [0.0; 3];
                for o in offs {
                    sum = add3(sum, *o);
                }
                pos = add3(pos, scale3(sum, 1.0 / count));
            }
        }
        target_pos.insert(v, pos);
    }

    for &f in faces {
        let n = face_normal_or_fallback(mesh, f);
        let verts: Vec<Vertex> = mesh
            .face_corners(f)
            .map(|c| mesh.corner_vertex(c))
            .collect();
        let orig_pts: Vec<[f64; 3]> = verts.iter().map(|v| mesh.position(*v)).collect();
        let new_pts: Vec<[f64; 3]> = verts.iter().map(|v| target_pos[v]).collect();
        if polygon_signed_area_along(&new_pts, n) <= 1e-12 {
            return Err(Error::new(
                Code::MeshInvalidEdit,
                "/thickness",
                format!(
                    "inset thickness {} collapses or inverts face {}",
                    thickness,
                    mesh.id(f)
                ),
            ));
        }
        let k = verts.len();
        for i in 0..k {
            let j = (i + 1) % k;
            let orig_e = sub3(orig_pts[j], orig_pts[i]);
            let new_e = sub3(new_pts[j], new_pts[i]);
            if orig_e[0] * new_e[0] + orig_e[1] * new_e[1] + orig_e[2] * new_e[2] <= 1e-15 {
                return Err(Error::new(
                    Code::MeshInvalidEdit,
                    "/thickness",
                    format!(
                        "inset thickness {} collapses or flips an edge of face {}",
                        thickness,
                        mesh.id(f)
                    ),
                ));
            }
        }
    }

    // Snapshot attributes before topology edits.
    let mut face_plans = Vec::with_capacity(faces.len());
    for &f in faces {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let verts: Vec<Vertex> = corners.iter().map(|c| mesh.corner_vertex(*c)).collect();
        let f_vals = snapshot_face_layers(mesh, f);
        let c_vals: Vec<_> = corners
            .iter()
            .map(|c| snapshot_corner_layers(mesh, *c))
            .collect();
        face_plans.push((f, verts, f_vals, c_vals));
    }
    let side_plans: Vec<_> = boundary_sides
        .iter()
        .map(|&(f, v0, v1, c0, c1)| {
            (
                v0,
                v1,
                snapshot_face_layers(mesh, f),
                snapshot_corner_layers(mesh, c0),
                snapshot_corner_layers(mesh, c1),
            )
        })
        .collect();

    // Create new inner vertices for boundary vertices (or pinch vertices touching unselected faces);
    // move strictly interior vertices directly.
    let mut vert_map: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    for &v in &region_verts {
        let pos = target_pos[&v];
        let touches_outside = mesh
            .vertex_edges(v)
            .into_iter()
            .flat_map(|e| mesh.edge_faces(e))
            .any(|f| !selected.contains(&f));
        if boundary_verts.contains(&v) || touches_outside {
            let nv = mesh.add_vertex(pos).map_err(|e| mesh_err("/select", e))?;
            copy_vertex_attrs(mesh, nv, v).map_err(|e| mesh_err("/select", e))?;
            vert_map.insert(v, nv);
        } else {
            mesh.set_position(v, pos)
                .map_err(|e| mesh_err("/select", e))?;
            vert_map.insert(v, v);
        }
    }

    for &(f, _, _, _) in &face_plans {
        mesh.remove_face(f).map_err(|e| mesh_err("/select", e))?;
    }
    for (v0, v1, f_vals, c0_vals, c1_vals) in side_plans {
        let bf = mesh
            .add_face(&[v0, v1, vert_map[&v1], vert_map[&v0]])
            .map_err(|e| mesh_err("/select", e))?;
        for (name, val) in &f_vals {
            let _ = mesh.set_value(name, bf, val.clone());
        }
        let bc: Vec<_> = mesh.face_corners(bf).collect();
        for (name, val) in &c0_vals {
            let _ = mesh.set_value(name, bc[0], val.clone());
            let _ = mesh.set_value(name, bc[3], val.clone());
        }
        for (name, val) in &c1_vals {
            let _ = mesh.set_value(name, bc[1], val.clone());
            let _ = mesh.set_value(name, bc[2], val.clone());
        }
    }
    for (_, verts, f_vals, c_vals) in face_plans {
        let new_verts: Vec<Vertex> = verts.iter().map(|v| vert_map[v]).collect();
        let inner_f = mesh
            .add_face(&new_verts)
            .map_err(|e| mesh_err("/select", e))?;
        for (name, val) in &f_vals {
            let _ = mesh.set_value(name, inner_f, val.clone());
        }
        let ic: Vec<_> = mesh.face_corners(inner_f).collect();
        for (ci, vals) in c_vals.iter().enumerate() {
            for (name, val) in vals {
                let _ = mesh.set_value(name, ic[ci], val.clone());
            }
        }
    }
    for &e in &touched_edges {
        if mesh.contains(e) && mesh.edge_corners(e).is_empty() {
            let _ = mesh.remove_edge(e);
        }
    }
    for &v in &region_verts {
        if mesh.contains(v) && mesh.vertex_edges(v).is_empty() {
            let _ = mesh.remove_vertex(v);
        }
    }
    Ok(())
}
