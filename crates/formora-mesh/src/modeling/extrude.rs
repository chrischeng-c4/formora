//! `mesh.extrude`: extrude selected faces, edges, or vertices.
use super::{
    CreatedTracker, ElementSelector, ModelingResult, avg_unit_normal, check_edge_manifold,
    copy_corner_attrs, copy_face_attrs, copy_vertex_attrs, face_normal_or_fallback, find_mesh,
    is_finite3, mesh_err, resolve_element_selector, save_mesh, scale3, vertex_avg_normal,
};
use crate::uv::math::{add3, normalize3};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Edge, Face, Mesh, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExtrudeMode {
    /// Extrude connected face region together, keeping interior topology connected.
    #[default]
    Region,
    /// Extrude each selected face independently along its own normal.
    Individual,
    /// Extrude connected region, moving each vertex along its averaged selected-face normal.
    AlongNormals,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExtrudeInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Elements to extrude (default domain: `face`; supports `face`, `edge`, or `vertex`).
    pub select: ElementSelector,
    /// Signed displacement distance in metres along the extrusion normal or unit direction.
    pub distance: Option<f64>,
    /// Optional finite non-zero direction vector overriding the automatic normal.
    pub direction: Option<[f64; 3]>,
    /// Face extrusion mode: `region` (default), `individual`, or `along_normals`.
    #[serde(default)]
    pub mode: ExtrudeMode,
}

pub fn extrude_op(cx: &mut EditContext, input: ExtrudeInput) -> Result<ModelingResult> {
    let dir_unit = match input.direction {
        Some(d) => {
            if !is_finite3(d) {
                return Err(Error::new(
                    Code::MeshInvalidParameter,
                    "/direction",
                    "direction must contain finite numbers",
                ));
            }
            let Some(u) = normalize3(d) else {
                return Err(Error::new(
                    Code::MeshInvalidParameter,
                    "/direction",
                    "direction must be non-zero",
                ));
            };
            Some((d, u))
        }
        None => None,
    };
    if let Some(dist) = input.distance {
        if !dist.is_finite() {
            return Err(Error::new(
                Code::MeshInvalidParameter,
                "/distance",
                "distance must be finite",
            ));
        }
    }
    if input.distance.is_none() && input.direction.is_none() {
        return Err(Error::new(
            Code::MeshInvalidParameter,
            "/distance",
            "provide either distance or direction",
        ));
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let resolved = resolve_element_selector(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.select,
        SelectionDomain::Face,
        &[
            SelectionDomain::Face,
            SelectionDomain::Edge,
            SelectionDomain::Vertex,
        ],
        "/select",
    )?;
    let tracker = CreatedTracker::start(&mesh);

    let explicit_vec = match (input.distance, dir_unit) {
        (Some(dist), Some((_, u))) => Some(scale3(u, dist)),
        (None, Some((raw, _))) => Some(raw),
        _ => None,
    };
    let dist_scalar = input.distance.unwrap_or(0.0);

    match resolved.domain {
        SelectionDomain::Face => {
            let faces: Vec<Face> = resolved
                .ids
                .iter()
                .map(|id| mesh.face(id).map_err(|e| mesh_err("/select", e)))
                .collect::<Result<_>>()?;
            match input.mode {
                ExtrudeMode::Region => {
                    extrude_faces_region(&mut mesh, &faces, dist_scalar, explicit_vec, false)?
                }
                ExtrudeMode::AlongNormals => {
                    extrude_faces_region(&mut mesh, &faces, dist_scalar, explicit_vec, true)?
                }
                ExtrudeMode::Individual => {
                    extrude_faces_individual(&mut mesh, &faces, dist_scalar, explicit_vec)?
                }
            }
        }
        SelectionDomain::Edge => {
            let edges: Vec<Edge> = resolved
                .ids
                .iter()
                .map(|id| mesh.edge(id).map_err(|e| mesh_err("/select", e)))
                .collect::<Result<_>>()?;
            extrude_edges(&mut mesh, &edges, dist_scalar, explicit_vec)?;
        }
        SelectionDomain::Vertex => {
            let verts: Vec<Vertex> = resolved
                .ids
                .iter()
                .map(|id| mesh.vertex(id).map_err(|e| mesh_err("/select", e)))
                .collect::<Result<_>>()?;
            extrude_vertices(&mut mesh, &verts, dist_scalar, explicit_vec)?;
        }
    }

    Ok(save_mesh(cx, &input.mesh, mesh, rest, &tracker))
}

fn extrude_faces_region(
    mesh: &mut Mesh,
    faces: &[Face],
    distance: f64,
    explicit_vec: Option<[f64; 3]>,
    along_normals: bool,
) -> Result<()> {
    let selected: BTreeSet<Face> = faces.iter().copied().collect();

    // Check manifoldness of all edges touched by selected faces.
    let mut touched_edges = BTreeSet::new();
    for &f in faces {
        for c in mesh.face_corners(f) {
            touched_edges.insert(mesh.corner_edge(c));
        }
    }
    for &e in &touched_edges {
        check_edge_manifold(mesh, e, "/select")?;
    }

    // Collect boundary half-edges of the region: (src_face, from_v, to_v, from_corner, to_corner)
    let mut boundary_sides = Vec::new();
    let mut boundary_verts = BTreeSet::new();
    let mut region_verts = BTreeSet::new();
    let mut face_normals: BTreeMap<Face, [f64; 3]> = BTreeMap::new();
    let mut vert_normals: BTreeMap<Vertex, Vec<[f64; 3]>> = BTreeMap::new();

    for &f in faces {
        let n = face_normal_or_fallback(mesh, f);
        face_normals.insert(f, n);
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
                boundary_sides.push((f, v0, v1, c0, c1));
                boundary_verts.insert(v0);
                boundary_verts.insert(v1);
            }
        }
    }

    let region_normal = avg_unit_normal(&faces.iter().map(|f| face_normals[f]).collect::<Vec<_>>())
        .unwrap_or([0.0, 0.0, 1.0]);

    let offset_for = |v: Vertex| -> [f64; 3] {
        if let Some(vec) = explicit_vec {
            return vec;
        }
        if along_normals {
            let n = vert_normals
                .get(&v)
                .and_then(|ns| avg_unit_normal(ns))
                .unwrap_or(region_normal);
            scale3(n, distance)
        } else {
            scale3(region_normal, distance)
        }
    };

    // Snapshot original face loops and corner handles for attribute blending.
    let mut old_face_data = Vec::with_capacity(faces.len());
    for &f in faces {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let verts: Vec<_> = corners.iter().map(|c| mesh.corner_vertex(*c)).collect();
        old_face_data.push((f, corners, verts));
    }

    // Create new vertices for boundary vertices (or pinch vertices touching unselected faces);
    // move strictly interior vertices in place.
    let mut vert_map: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    for &v in &region_verts {
        let pos = add3(mesh.position(v), offset_for(v));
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

    // Snapshot attribute data for new caps and side quads before removing old faces.
    let cap_attr_layers = mesh.layers();
    let mut cap_face_attrs = Vec::with_capacity(old_face_data.len());
    let mut cap_corner_attrs = Vec::with_capacity(old_face_data.len());
    for &(f, ref corners, _) in &old_face_data {
        let mut f_vals = Vec::new();
        for layer in &cap_attr_layers {
            if layer.domain == formora_core::mesh::topology::Domain::Face {
                if let Ok(val) = mesh.value(&layer.name, f) {
                    f_vals.push((layer.name.clone(), val));
                }
            }
        }
        cap_face_attrs.push(f_vals);
        let mut c_vals_list = Vec::with_capacity(corners.len());
        for &c in corners {
            let mut c_vals = Vec::new();
            for layer in &cap_attr_layers {
                if layer.domain == formora_core::mesh::topology::Domain::Corner {
                    if let Ok(val) = mesh.value(&layer.name, c) {
                        c_vals.push((layer.name.clone(), val));
                    }
                }
            }
            c_vals_list.push(c_vals);
        }
        cap_corner_attrs.push(c_vals_list);
    }

    let mut side_face_attrs = Vec::with_capacity(boundary_sides.len());
    let mut side_corner_attrs = Vec::with_capacity(boundary_sides.len());
    for &(f, _, _, c0, c1) in &boundary_sides {
        let mut f_vals = Vec::new();
        for layer in &cap_attr_layers {
            if layer.domain == formora_core::mesh::topology::Domain::Face {
                if let Ok(val) = mesh.value(&layer.name, f) {
                    f_vals.push((layer.name.clone(), val));
                }
            }
        }
        side_face_attrs.push(f_vals);
        let mut c0_vals = Vec::new();
        let mut c1_vals = Vec::new();
        for layer in &cap_attr_layers {
            if layer.domain == formora_core::mesh::topology::Domain::Corner {
                if let Ok(val) = mesh.value(&layer.name, c0) {
                    c0_vals.push((layer.name.clone(), val));
                }
                if let Ok(val) = mesh.value(&layer.name, c1) {
                    c1_vals.push((layer.name.clone(), val));
                }
            }
        }
        side_corner_attrs.push((c0_vals, c1_vals));
    }

    // Remove original selected faces.
    for &(f, _, _) in &old_face_data {
        mesh.remove_face(f).map_err(|e| mesh_err("/select", e))?;
    }

    // Add side quads connecting each boundary side to its extruded counterpart.
    for (idx, &(_, v0, v1, _, _)) in boundary_sides.iter().enumerate() {
        let nv0 = vert_map[&v0];
        let nv1 = vert_map[&v1];
        let side_f = mesh
            .add_face(&[v0, v1, nv1, nv0])
            .map_err(|e| mesh_err("/select", e))?;
        for (name, val) in &side_face_attrs[idx] {
            let _ = mesh.set_value(name, side_f, val.clone());
        }
        let sc: Vec<_> = mesh.face_corners(side_f).collect();
        let (ref c0_vals, ref c1_vals) = side_corner_attrs[idx];
        for (name, val) in c0_vals {
            let _ = mesh.set_value(name, sc[0], val.clone());
            let _ = mesh.set_value(name, sc[3], val.clone());
        }
        for (name, val) in c1_vals {
            let _ = mesh.set_value(name, sc[1], val.clone());
            let _ = mesh.set_value(name, sc[2], val.clone());
        }
    }

    // Add cap faces.
    for (idx, (_, _, verts)) in old_face_data.iter().enumerate() {
        let new_verts: Vec<Vertex> = verts.iter().map(|v| vert_map[v]).collect();
        let cap_f = mesh
            .add_face(&new_verts)
            .map_err(|e| mesh_err("/select", e))?;
        for (name, val) in &cap_face_attrs[idx] {
            let _ = mesh.set_value(name, cap_f, val.clone());
        }
        let cc: Vec<_> = mesh.face_corners(cap_f).collect();
        for (ci, c_vals) in cap_corner_attrs[idx].iter().enumerate() {
            for (name, val) in c_vals {
                let _ = mesh.set_value(name, cc[ci], val.clone());
            }
        }
    }

    // Remove interior edges of the original region that are no longer used by any face
    // (for example, old edges linking a duplicated boundary vertex to a moved interior vertex).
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

fn extrude_faces_individual(
    mesh: &mut Mesh,
    faces: &[Face],
    distance: f64,
    explicit_vec: Option<[f64; 3]>,
) -> Result<()> {
    let layers = mesh.layers();
    let mut snapshots = Vec::with_capacity(faces.len());
    for &f in faces {
        let n = face_normal_or_fallback(mesh, f);
        let offset = explicit_vec.unwrap_or_else(|| scale3(n, distance));
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let verts: Vec<_> = corners.iter().map(|c| mesh.corner_vertex(*c)).collect();
        let mut f_vals = Vec::new();
        for layer in &layers {
            if layer.domain == formora_core::mesh::topology::Domain::Face {
                if let Ok(val) = mesh.value(&layer.name, f) {
                    f_vals.push((layer.name.clone(), val));
                }
            }
        }
        let mut c_vals_list = Vec::with_capacity(corners.len());
        for &c in &corners {
            let mut c_vals = Vec::new();
            for layer in &layers {
                if layer.domain == formora_core::mesh::topology::Domain::Corner {
                    if let Ok(val) = mesh.value(&layer.name, c) {
                        c_vals.push((layer.name.clone(), val));
                    }
                }
            }
            c_vals_list.push(c_vals);
        }
        snapshots.push((f, verts, offset, f_vals, c_vals_list));
    }

    for (f, verts, offset, f_vals, c_vals_list) in snapshots {
        let mut new_verts = Vec::with_capacity(verts.len());
        for &v in &verts {
            let nv = mesh
                .add_vertex(add3(mesh.position(v), offset))
                .map_err(|e| mesh_err("/select", e))?;
            copy_vertex_attrs(mesh, nv, v).map_err(|e| mesh_err("/select", e))?;
            new_verts.push(nv);
        }
        mesh.remove_face(f).map_err(|e| mesh_err("/select", e))?;
        let k = verts.len();
        for i in 0..k {
            let j = (i + 1) % k;
            let sf = mesh
                .add_face(&[verts[i], verts[j], new_verts[j], new_verts[i]])
                .map_err(|e| mesh_err("/select", e))?;
            for (name, val) in &f_vals {
                let _ = mesh.set_value(name, sf, val.clone());
            }
            let sc: Vec<_> = mesh.face_corners(sf).collect();
            for (name, val) in &c_vals_list[i] {
                let _ = mesh.set_value(name, sc[0], val.clone());
                let _ = mesh.set_value(name, sc[3], val.clone());
            }
            for (name, val) in &c_vals_list[j] {
                let _ = mesh.set_value(name, sc[1], val.clone());
                let _ = mesh.set_value(name, sc[2], val.clone());
            }
        }
        let cap_f = mesh
            .add_face(&new_verts)
            .map_err(|e| mesh_err("/select", e))?;
        for (name, val) in &f_vals {
            let _ = mesh.set_value(name, cap_f, val.clone());
        }
        let cc: Vec<_> = mesh.face_corners(cap_f).collect();
        for (ci, c_vals) in c_vals_list.iter().enumerate() {
            for (name, val) in c_vals {
                let _ = mesh.set_value(name, cc[ci], val.clone());
            }
        }
    }
    Ok(())
}

fn extrude_edges(
    mesh: &mut Mesh,
    edges: &[Edge],
    distance: f64,
    explicit_vec: Option<[f64; 3]>,
) -> Result<()> {
    let mut vert_set = BTreeSet::new();
    let mut edge_pairs = Vec::with_capacity(edges.len());
    for &e in edges {
        let [a, b] = mesh.edge_vertices(e);
        vert_set.insert(a);
        vert_set.insert(b);
        let inc_faces = mesh.edge_faces(e);
        let n = avg_unit_normal(
            &inc_faces
                .iter()
                .map(|f| face_normal_or_fallback(mesh, *f))
                .collect::<Vec<_>>(),
        )
        .unwrap_or([0.0, 0.0, 1.0]);
        let src_face = inc_faces.first().copied();
        edge_pairs.push((e, a, b, n, src_face));
    }
    let avg_n = avg_unit_normal(&edge_pairs.iter().map(|t| t.3).collect::<Vec<_>>())
        .unwrap_or([0.0, 0.0, 1.0]);
    let offset = explicit_vec.unwrap_or_else(|| scale3(avg_n, distance));

    let mut vert_map: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    for v in vert_set {
        let nv = mesh
            .add_vertex(add3(mesh.position(v), offset))
            .map_err(|e| mesh_err("/select", e))?;
        copy_vertex_attrs(mesh, nv, v).map_err(|e| mesh_err("/select", e))?;
        vert_map.insert(v, nv);
    }

    for (_, a, b, _, src_face) in edge_pairs {
        let na = vert_map[&a];
        let nb = vert_map[&b];
        let nf = mesh
            .add_face(&[a, b, nb, na])
            .map_err(|e| mesh_err("/select", e))?;
        if let Some(sf) = src_face {
            let _ = copy_face_attrs(mesh, nf, sf);
            if let Some(ca) = super::face_corner_at(mesh, sf, a) {
                let nc: Vec<_> = mesh.face_corners(nf).collect();
                let _ = copy_corner_attrs(mesh, nc[0], ca);
                let _ = copy_corner_attrs(mesh, nc[3], ca);
            }
            if let Some(cb) = super::face_corner_at(mesh, sf, b) {
                let nc: Vec<_> = mesh.face_corners(nf).collect();
                let _ = copy_corner_attrs(mesh, nc[1], cb);
                let _ = copy_corner_attrs(mesh, nc[2], cb);
            }
        }
    }
    Ok(())
}

fn extrude_vertices(
    mesh: &mut Mesh,
    verts: &[Vertex],
    distance: f64,
    explicit_vec: Option<[f64; 3]>,
) -> Result<()> {
    for &v in verts {
        let n = vertex_avg_normal(mesh, v).unwrap_or([0.0, 0.0, 1.0]);
        let offset = explicit_vec.unwrap_or_else(|| scale3(n, distance));
        let nv = mesh
            .add_vertex(add3(mesh.position(v), offset))
            .map_err(|e| mesh_err("/select", e))?;
        copy_vertex_attrs(mesh, nv, v).map_err(|e| mesh_err("/select", e))?;
        mesh.add_edge(v, nv).map_err(|e| mesh_err("/select", e))?;
    }
    Ok(())
}
