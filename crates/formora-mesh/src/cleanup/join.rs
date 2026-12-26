//! `mesh.join`: join multiple meshes into one while preserving vertices, faces, and attribute layers.
use super::{
    MeshCounts, copy_layers, ensure_layer, invalid_param, load_topology, mesh_err, store_topology,
};
use formora_core::mesh::topology::{Domain, Edge, Face, Layer, Mesh, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct JoinInput {
    /// Non-empty list of source mesh asset IDs to join.
    pub meshes: Vec<String>,
    /// Destination mesh asset ID.
    pub into: String,
    /// When true, removes source mesh assets other than `into` (default false).
    pub remove_sources: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct JoinResult {
    pub mesh: String,
    pub asset: String,
    pub sources: Vec<String>,
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub corners: usize,
    pub euler_characteristic: i64,
    pub uv_count: usize,
}

pub(crate) fn join_op(cx: &mut EditContext, input: JoinInput) -> Result<JoinResult> {
    if input.meshes.is_empty() {
        return Err(invalid_param("/meshes", "meshes must not be empty"));
    }
    check_new_id("/into", &input.into)?;

    let mut sources: Vec<Mesh> = Vec::with_capacity(input.meshes.len());
    for mesh_id in &input.meshes {
        let (m, _) = load_topology(cx.scene(), mesh_id)?;
        sources.push(m);
    }

    let mut dst = Mesh::default();
    // Pre-register the union of all layers and verify there are no domain/type conflicts.
    for src in &sources {
        let layers: Vec<Layer> = src.layers();
        for layer in &layers {
            ensure_layer(&mut dst, &layer.name, layer.domain, layer.kind)?;
        }
    }

    for src in &sources {
        let mut vert_map: BTreeMap<Vertex, Vertex> = BTreeMap::new();
        let mut edge_map: BTreeMap<Edge, Edge> = BTreeMap::new();
        let mut face_map: BTreeMap<Face, Face> = BTreeMap::new();
        let mut corner_map = Vec::new();

        for v in src.vertices() {
            let nv = dst
                .add_vertex(src.position(v))
                .map_err(|e| mesh_err("/meshes", e))?;
            vert_map.insert(v, nv);
        }
        for e in src.edges() {
            if src.edge_faces(e).is_empty() {
                let [a, b] = src.edge_vertices(e);
                let ne = dst
                    .add_edge(vert_map[&a], vert_map[&b])
                    .map_err(|e| mesh_err("/meshes", e))?;
                edge_map.insert(e, ne);
            }
        }
        for f in src.faces() {
            let old_corners: Vec<_> = src.face_corners(f).collect();
            let new_verts: Vec<Vertex> = old_corners
                .iter()
                .map(|&c| vert_map[&src.corner_vertex(c)])
                .collect();
            let nf = dst
                .add_face(&new_verts)
                .map_err(|e| mesh_err("/meshes", e))?;
            face_map.insert(f, nf);
            let new_corners: Vec<_> = dst.face_corners(nf).collect();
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
    }

    let has_uv = dst
        .layers()
        .iter()
        .any(|l| (l.name == "uv" || l.name.starts_with("uv:")) && l.domain == Domain::Corner);
    let uv_count = if has_uv { dst.count(Domain::Corner) } else { 0 };

    if input.remove_sources.unwrap_or(false) {
        // Refuse to remove any source mesh still referenced by an entity.
        for mesh_id in &input.meshes {
            if mesh_id == &input.into {
                continue;
            }
            for (entity_id, entity) in &cx.scene().entities {
                if let formora_core::scene::EntityKind::Mesh {
                    geometry: formora_core::scene::Geometry::Asset { ref id },
                    ..
                } = entity.content
                {
                    if id == mesh_id {
                        return Err(formora_core::error::Error::new(
                            formora_core::error::Code::SceneInUse,
                            "/remove_sources",
                            format!(
                                "source mesh {:?} is still used by entity {:?}",
                                mesh_id, entity_id
                            ),
                        ));
                    }
                }
            }
        }
    }

    let counts = MeshCounts::of(&dst);
    let asset = store_topology(cx, &input.into, dst, None);
    if input.remove_sources.unwrap_or(false) {
        for mesh_id in &input.meshes {
            if mesh_id != &input.into {
                cx.scene_mut().mesh_assets.remove(mesh_id);
                cx.scene_mut().mesh_selections.remove(mesh_id);
            }
        }
    }

    Ok(JoinResult {
        mesh: input.into,
        asset,
        sources: input.meshes,
        vertices: counts.vertices,
        edges: counts.edges,
        faces: counts.faces,
        corners: counts.corners,
        euler_characteristic: counts.euler_characteristic,
        uv_count,
    })
}
