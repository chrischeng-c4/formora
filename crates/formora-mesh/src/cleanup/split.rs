//! `mesh.split`: rip edges or separate selected faces into a new mesh.
use super::{MeshCounts, copy_layers, load_topology, mesh_err, resolve_ids, store_topology};
use crate::selection::SelectorInput;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Edge, Face, Mesh, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::{SelectionDomain, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SplitInput {
    /// Source mesh asset ID.
    pub mesh: String,
    /// Selector identifying edges to rip or faces to detach/separate.
    pub select: SelectorInput,
    /// Optional new mesh asset ID to move selected faces into (requires face selection).
    pub to_mesh: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct SplitResult {
    pub mesh: String,
    pub asset: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_mesh: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_asset: Option<String>,
    pub moved_faces: usize,
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub corners: usize,
    pub euler_characteristic: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_vertices: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_edges: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_faces: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_corners: Option<usize>,
}

/// Copies a subset of faces from `src` into a fresh `Mesh`, preserving all attribute layers.
fn extract_faces_mesh(src: &Mesh, faces: &[Face]) -> Result<Mesh> {
    let mut dst = Mesh::default();
    let mut vert_map: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    let mut edge_map: BTreeMap<Edge, Edge> = BTreeMap::new();
    let mut face_map: BTreeMap<Face, Face> = BTreeMap::new();
    let mut corner_map = Vec::new();

    for &f in faces {
        let old_corners: Vec<_> = src.face_corners(f).collect();
        let mut new_verts = Vec::with_capacity(old_corners.len());
        for &c in &old_corners {
            let old_v = src.corner_vertex(c);
            let new_v = match vert_map.get(&old_v) {
                Some(&v) => v,
                None => {
                    let v = dst
                        .add_vertex(src.position(old_v))
                        .map_err(|e| mesh_err("/mesh", e))?;
                    vert_map.insert(old_v, v);
                    v
                }
            };
            new_verts.push(new_v);
        }
        let new_f = dst.add_face(&new_verts).map_err(|e| mesh_err("/mesh", e))?;
        face_map.insert(f, new_f);
        let new_corners: Vec<_> = dst.face_corners(new_f).collect();
        for (old_c, new_c) in old_corners.into_iter().zip(new_corners) {
            corner_map.push((old_c, new_c));
            edge_map
                .entry(src.corner_edge(old_c))
                .or_insert_with(|| dst.corner_edge(new_c));
        }
    }

    let layers = src.layers();
    copy_layers(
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

/// Removes `faces` and any edges/vertices no longer used by remaining faces.
fn remove_faces_cleanup(mesh: &mut Mesh, faces: &[Face]) -> Result<()> {
    let mut maybe_edges = BTreeSet::new();
    let mut maybe_verts = BTreeSet::new();
    for &f in faces {
        for c in mesh.face_corners(f) {
            maybe_edges.insert(mesh.corner_edge(c));
            maybe_verts.insert(mesh.corner_vertex(c));
        }
    }
    for &f in faces {
        mesh.remove_face(f).map_err(|e| mesh_err("/mesh", e))?;
    }
    for e in maybe_edges {
        if mesh.contains(e) && mesh.edge_faces(e).is_empty() {
            mesh.remove_edge(e).map_err(|e| mesh_err("/mesh", e))?;
        }
    }
    for v in maybe_verts {
        if mesh.contains(v) && mesh.vertex_edges(v).is_empty() {
            mesh.remove_vertex(v).map_err(|e| mesh_err("/mesh", e))?;
        }
    }
    Ok(())
}

/// Detaches `selected_faces` into their own disconnected shell within the same mesh by rebuilding.
fn detach_faces_in_place(src: &Mesh, selected_faces: &BTreeSet<Face>) -> Result<Mesh> {
    let mut dst = Mesh::default();
    let mut vert_map_unselected: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    let mut vert_map_selected: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    let mut edge_map_unselected: BTreeMap<Edge, Edge> = BTreeMap::new();
    let mut edge_map_selected: BTreeMap<Edge, Edge> = BTreeMap::new();
    let mut face_map: BTreeMap<Face, Face> = BTreeMap::new();
    let mut corner_map = Vec::new();
    let mut vert_copy_all: Vec<(Vertex, Vertex)> = Vec::new();

    for f in src.faces() {
        let is_sel = selected_faces.contains(&f);
        let old_corners: Vec<_> = src.face_corners(f).collect();
        let mut new_verts = Vec::with_capacity(old_corners.len());
        for &c in &old_corners {
            let old_v = src.corner_vertex(c);
            let map = if is_sel {
                &mut vert_map_selected
            } else {
                &mut vert_map_unselected
            };
            let new_v = match map.get(&old_v) {
                Some(&v) => v,
                None => {
                    let v = dst
                        .add_vertex(src.position(old_v))
                        .map_err(|e| mesh_err("/mesh", e))?;
                    map.insert(old_v, v);
                    vert_copy_all.push((old_v, v));
                    v
                }
            };
            new_verts.push(new_v);
        }
        let new_f = dst.add_face(&new_verts).map_err(|e| mesh_err("/mesh", e))?;
        face_map.insert(f, new_f);
        let new_corners: Vec<_> = dst.face_corners(new_f).collect();
        let emap = if is_sel {
            &mut edge_map_selected
        } else {
            &mut edge_map_unselected
        };
        for (old_c, new_c) in old_corners.into_iter().zip(new_corners) {
            corner_map.push((old_c, new_c));
            emap.entry(src.corner_edge(old_c))
                .or_insert_with(|| dst.corner_edge(new_c));
        }
    }

    let layers = src.layers();
    for layer in &layers {
        super::ensure_layer(&mut dst, &layer.name, layer.domain, layer.kind)?;
        match layer.domain {
            formora_core::mesh::topology::Domain::Vertex => {
                for &(old_v, new_v) in &vert_copy_all {
                    if let Ok(val) = src.value(&layer.name, old_v) {
                        dst.set_value(&layer.name, new_v, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            formora_core::mesh::topology::Domain::Edge => {
                for (&old_e, &new_e) in edge_map_unselected.iter().chain(edge_map_selected.iter()) {
                    if let Ok(val) = src.value(&layer.name, old_e) {
                        dst.set_value(&layer.name, new_e, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            formora_core::mesh::topology::Domain::Face => {
                for (&old_f, &new_f) in &face_map {
                    if let Ok(val) = src.value(&layer.name, old_f) {
                        dst.set_value(&layer.name, new_f, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            formora_core::mesh::topology::Domain::Corner => {
                for &(old_c, new_c) in &corner_map {
                    if let Ok(val) = src.value(&layer.name, old_c) {
                        dst.set_value(&layer.name, new_c, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
        }
    }
    Ok(dst)
}

/// Rips selected edges apart by duplicating vertices shared across cut boundaries.
fn rip_edges_in_place(src: &Mesh, cut_edges: &BTreeSet<Edge>) -> Result<Mesh> {
    // Group faces incident to each vertex into components connected by NON-cut edges.
    let mut dst = Mesh::default();
    let mut face_map: BTreeMap<Face, Face> = BTreeMap::new();
    let mut vert_copy_all: Vec<(Vertex, Vertex)> = Vec::new();
    let mut edge_copy_all: Vec<(Edge, Edge)> = Vec::new();
    let mut corner_map = Vec::new();

    // Precompute per-vertex face fan assignment using union-find over non-cut edges.
    let mut assigned_vert: BTreeMap<(Vertex, Face), Vertex> = BTreeMap::new();
    for v in src.vertices() {
        let mut incident_faces: BTreeSet<Face> = BTreeSet::new();
        let edges = src.vertex_edges(v);
        for &e in &edges {
            for f in src.edge_faces(e) {
                incident_faces.insert(f);
            }
        }
        let faces: Vec<Face> = incident_faces.into_iter().collect();
        if faces.is_empty() {
            continue;
        }
        let mut parent: Vec<usize> = (0..faces.len()).collect();
        let find = |p: &mut [usize], mut x: usize| {
            while p[x] != x {
                p[x] = p[p[x]];
                x = p[x];
            }
            x
        };
        let idx_of: BTreeMap<Face, usize> =
            faces.iter().enumerate().map(|(i, &f)| (f, i)).collect();
        for &e in &edges {
            if cut_edges.contains(&e) {
                continue;
            }
            let e_faces = src.edge_faces(e);
            if e_faces.len() == 2 {
                let ra = find(&mut parent, idx_of[&e_faces[0]]);
                let rb = find(&mut parent, idx_of[&e_faces[1]]);
                if ra != rb {
                    parent[ra.max(rb)] = ra.min(rb);
                }
            }
        }
        let mut root_to_new: BTreeMap<usize, Vertex> = BTreeMap::new();
        for (i, &f) in faces.iter().enumerate() {
            let r = find(&mut parent, i);
            let nv = match root_to_new.get(&r) {
                Some(&nv) => nv,
                None => {
                    let nv = dst
                        .add_vertex(src.position(v))
                        .map_err(|e| mesh_err("/mesh", e))?;
                    root_to_new.insert(r, nv);
                    vert_copy_all.push((v, nv));
                    nv
                }
            };
            assigned_vert.insert((v, f), nv);
        }
    }

    for f in src.faces() {
        let old_corners: Vec<_> = src.face_corners(f).collect();
        let new_verts: Vec<Vertex> = old_corners
            .iter()
            .map(|&c| assigned_vert[&(src.corner_vertex(c), f)])
            .collect();
        let new_f = dst.add_face(&new_verts).map_err(|e| mesh_err("/mesh", e))?;
        face_map.insert(f, new_f);
        let new_corners: Vec<_> = dst.face_corners(new_f).collect();
        for (old_c, new_c) in old_corners.into_iter().zip(new_corners) {
            corner_map.push((old_c, new_c));
            edge_copy_all.push((src.corner_edge(old_c), dst.corner_edge(new_c)));
        }
    }

    let layers = src.layers();
    for layer in &layers {
        super::ensure_layer(&mut dst, &layer.name, layer.domain, layer.kind)?;
        match layer.domain {
            formora_core::mesh::topology::Domain::Vertex => {
                for &(old_v, new_v) in &vert_copy_all {
                    if let Ok(val) = src.value(&layer.name, old_v) {
                        dst.set_value(&layer.name, new_v, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            formora_core::mesh::topology::Domain::Edge => {
                for &(old_e, new_e) in &edge_copy_all {
                    if let Ok(val) = src.value(&layer.name, old_e) {
                        dst.set_value(&layer.name, new_e, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            formora_core::mesh::topology::Domain::Face => {
                for (&old_f, &new_f) in &face_map {
                    if let Ok(val) = src.value(&layer.name, old_f) {
                        dst.set_value(&layer.name, new_f, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            formora_core::mesh::topology::Domain::Corner => {
                for &(old_c, new_c) in &corner_map {
                    if let Ok(val) = src.value(&layer.name, old_c) {
                        dst.set_value(&layer.name, new_c, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
        }
    }
    Ok(dst)
}

pub(crate) fn split_op(cx: &mut EditContext, input: SplitInput) -> Result<SplitResult> {
    let (mut mesh, rest) = load_topology(cx.scene(), &input.mesh)?;

    if let Some(ref to_mesh) = input.to_mesh {
        check_new_id("/to_mesh", to_mesh)?;
        if cx.scene().mesh_assets.contains_key(to_mesh) {
            return Err(Error::new(
                Code::MeshAlreadyExists,
                "/to_mesh",
                format!("mesh asset {:?} already exists", to_mesh),
            ));
        }
        let (_, ids) = resolve_ids(
            cx.scene(),
            &input.mesh,
            &mesh,
            &input.select,
            Some(SelectionDomain::Face),
            "/select",
        )?;
        let faces: Vec<Face> = ids
            .into_iter()
            .filter_map(|id| mesh.face(&id).ok())
            .collect();
        let separated = extract_faces_mesh(&mesh, &faces)?;
        remove_faces_cleanup(&mut mesh, &faces)?;

        let src_counts = MeshCounts::of(&mesh);
        let dst_counts = MeshCounts::of(&separated);
        let asset = store_topology(cx, &input.mesh, mesh, rest);
        let to_asset = store_topology(cx, to_mesh, separated, None);
        return Ok(SplitResult {
            mesh: input.mesh,
            asset,
            to_mesh: Some(to_mesh.clone()),
            to_asset: Some(to_asset),
            moved_faces: faces.len(),
            vertices: src_counts.vertices,
            edges: src_counts.edges,
            faces: src_counts.faces,
            corners: src_counts.corners,
            euler_characteristic: src_counts.euler_characteristic,
            to_vertices: Some(dst_counts.vertices),
            to_edges: Some(dst_counts.edges),
            to_faces: Some(dst_counts.faces),
            to_corners: Some(dst_counts.corners),
        });
    }

    let (domain, ids) = resolve_ids(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.select,
        None,
        "/select",
    )?;
    let (new_mesh, moved_faces) = match domain {
        SelectionDomain::Face => {
            let faces: BTreeSet<Face> = ids
                .into_iter()
                .filter_map(|id| mesh.face(&id).ok())
                .collect();
            let count = faces.len();
            (detach_faces_in_place(&mesh, &faces)?, count)
        }
        SelectionDomain::Edge => {
            let edges: BTreeSet<Edge> = ids
                .into_iter()
                .filter_map(|id| mesh.edge(&id).ok())
                .collect();
            (rip_edges_in_place(&mesh, &edges)?, 0)
        }
        SelectionDomain::Vertex => {
            return Err(Error::new(
                Code::MeshInvalidSelector,
                "/select",
                "mesh.split requires edge or face selection",
            ));
        }
    };
    let counts = MeshCounts::of(&new_mesh);
    let asset = store_topology(cx, &input.mesh, new_mesh, rest);
    Ok(SplitResult {
        mesh: input.mesh,
        asset,
        to_mesh: None,
        to_asset: None,
        moved_faces,
        vertices: counts.vertices,
        edges: counts.edges,
        faces: counts.faces,
        corners: counts.corners,
        euler_characteristic: counts.euler_characteristic,
        to_vertices: None,
        to_edges: None,
        to_faces: None,
        to_corners: None,
    })
}
