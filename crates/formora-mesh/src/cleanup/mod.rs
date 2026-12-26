//! Mesh cleanup, separation, symmetry, normals, and join operations. See `docs/mesh-cleanup.md`.
pub mod delete;
pub mod dissolve;
pub mod join;
pub mod merge;
pub mod normals;
pub mod split;
pub mod symmetrize;

use crate::selection::{SelectorInput, resolve_selector};
use crate::triangulate;
use formora_core::error::{Code, Error};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{
    AttributeType, Domain, Element, Face, Layer, Mesh, MeshError, Value as Attr, Vertex,
};
use formora_core::operation::{EditContext, Operation, RegistrationError, Registry, Result};
use formora_core::scene::{Scene, SelectionDomain, unknown_mesh};
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::f64::consts::PI;

/// Default merge / seam-weld distance tolerance in metres (0.1 mm).
pub const DEFAULT_TOLERANCE: f64 = 0.0001;

/// Default sharp edge angle threshold in degrees.
pub const DEFAULT_SHARP_ANGLE_DEGREES: f64 = 30.0;

/// Small angular tolerance in degrees for dihedral and collinear checks.
pub(crate) const ANGLE_EPS_DEGREES: f64 = 1e-12;

/// Small vector length threshold before treating a vector as degenerate/zero.
pub(crate) const ZERO_LEN_EPS: f64 = 1e-15;

/// Registers the seven mesh cleanup operations in `registry`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || {
        (
            "mesh.primitive_cube",
            json!({"mesh": "seat", "size": [1, 1, 1]}),
        )
    };
    let cube_b = || {
        (
            "mesh.primitive_cube",
            json!({"mesh": "leg", "size": [0.2, 0.2, 0.5]}),
        )
    };
    let top_face = json!({"domain": "face", "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1}}});
    for operation in [
        Operation::edit(
            "mesh.merge",
            "Merge mesh vertices by distance or to a single target position",
            merge::merge_op,
        )
        .example_after([cube()], json!({"mesh": "seat", "by_distance": 0.0001})),
        Operation::edit(
            "mesh.dissolve",
            "Dissolve vertices, edges, faces, or flat edges by angle while preserving surface",
            dissolve::dissolve_op,
        )
        .example_after([cube()], json!({"mesh": "seat", "angle_degrees": 1.0})),
        Operation::edit(
            "mesh.delete",
            "Delete selected vertices, edges, faces, or only faces",
            delete::delete_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "select": top_face.clone(), "mode": "faces"}),
        ),
        Operation::edit(
            "mesh.split",
            "Rip edges or separate selected faces into a new mesh",
            split::split_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "select": top_face, "to_mesh": "cushion"}),
        ),
        Operation::edit(
            "mesh.symmetrize",
            "Replace one half of a mesh across x=0, y=0, or z=0 with the mirror of the other",
            symmetrize::symmetrize_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "axis": "x", "keep": "positive"}),
        ),
        Operation::edit(
            "mesh.normals",
            "Recalculate outward/inward winding, flip faces, or compute angle-weighted normals",
            normals::normals_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "mode": "recalculate_outside"}),
        ),
        Operation::edit(
            "mesh.join",
            "Join multiple meshes into one while preserving all vertices, faces, and layers",
            join::join_op,
        )
        .example_after(
            [cube(), cube_b()],
            json!({"meshes": ["seat", "leg"], "into": "chair"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

/// Basic mesh counts returned by cleanup operations.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MeshCounts {
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub corners: usize,
    pub euler_characteristic: i64,
}

impl MeshCounts {
    pub(crate) fn of(mesh: &Mesh) -> Self {
        let vertices = mesh.count(Domain::Vertex);
        let edges = mesh.count(Domain::Edge);
        let faces = mesh.count(Domain::Face);
        let corners = mesh.count(Domain::Corner);
        Self {
            vertices,
            edges,
            faces,
            corners,
            euler_characteristic: vertices as i64 - edges as i64 + faces as i64,
        }
    }
}

pub(crate) fn load_topology(
    scene: &Scene,
    mesh_id: &str,
) -> Result<(Mesh, Option<formora_core::mesh::topology::AssetRest>)> {
    let handle = scene
        .mesh_assets
        .get(mesh_id)
        .ok_or_else(|| unknown_mesh("/mesh", mesh_id))?;
    let (mesh, rest) = handle.topology()?;
    Ok((mesh.clone(), rest.clone()))
}

pub(crate) fn store_topology(
    cx: &mut EditContext,
    mesh_id: &str,
    mesh: Mesh,
    rest: Option<formora_core::mesh::topology::AssetRest>,
) -> String {
    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    if let Ok((topo, _)) = handle.topology() {
        cx.scene_mut().prune_mesh_selections(mesh_id, topo);
    }
    cx.scene_mut()
        .mesh_assets
        .insert(mesh_id.to_owned(), handle);
    asset
}

pub(crate) fn mesh_err(path: impl Into<String>, error: MeshError) -> Error {
    Error::new(error.code.as_code(), path, error.message)
}

pub(crate) fn invalid_param(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::MeshInvalidParameter, path, message)
}

pub(crate) fn resolve_ids(
    scene: &Scene,
    mesh_id: &str,
    mesh: &Mesh,
    input: &SelectorInput,
    expected: Option<SelectionDomain>,
    path: &str,
) -> Result<(SelectionDomain, Vec<String>)> {
    let resolved = resolve_selector(scene, mesh_id, mesh, input, expected, path)?;
    Ok((resolved.domain, resolved.ids))
}

pub(crate) fn vec3_len(v: DVec3) -> f64 {
    libm::sqrt(v.x * v.x + v.y * v.y + v.z * v.z)
}

pub(crate) fn vec3_normalize(v: DVec3) -> Option<DVec3> {
    let len = vec3_len(v);
    if len <= ZERO_LEN_EPS || !len.is_finite() {
        None
    } else {
        Some(v / len)
    }
}

/// Newell's area-weighted unit face normal (right-handed CCW).
pub(crate) fn unit_face_normal(mesh: &Mesh, face: Face) -> Option<DVec3> {
    let pts: Vec<DVec3> = mesh
        .face_corners(face)
        .map(|c| DVec3::from_array(mesh.position(mesh.corner_vertex(c))))
        .collect();
    if pts.len() < 3 {
        return None;
    }
    let mut n = DVec3::ZERO;
    for i in 0..pts.len() {
        let p = pts[i];
        let q = pts[(i + 1) % pts.len()];
        n.x += (p.y - q.y) * (p.z + q.z);
        n.y += (p.z - q.z) * (p.x + q.x);
        n.z += (p.x - q.x) * (p.y + q.y);
    }
    vec3_normalize(n)
}

/// Angle in degrees in `[0, 180]` between two unit vectors, computed via `libm::acos`.
pub(crate) fn angle_between_unit_degrees(a: DVec3, b: DVec3) -> f64 {
    let d = a.dot(b).clamp(-1.0, 1.0);
    libm::acos(d) * (180.0 / PI)
}

/// Dihedral angle in degrees between two faces, or `None` if either face is degenerate.
pub(crate) fn dihedral_degrees(mesh: &Mesh, a: Face, b: Face) -> Option<f64> {
    let na = unit_face_normal(mesh, a)?;
    let nb = unit_face_normal(mesh, b)?;
    Some(angle_between_unit_degrees(na, nb))
}

/// Signed volume of a subset of faces (or the whole mesh).
pub(crate) fn faces_signed_volume(mesh: &Mesh, faces: &[Face]) -> f64 {
    let all_faces = faces.len() == mesh.count(Domain::Face);
    if all_faces {
        let tri = triangulate(mesh);
        let mut vol = 0.0;
        for [c0, c1, c2] in tri.triangles {
            let a = DVec3::from_array(mesh.position(mesh.corner_vertex(c0)));
            let b = DVec3::from_array(mesh.position(mesh.corner_vertex(c1)));
            let c = DVec3::from_array(mesh.position(mesh.corner_vertex(c2)));
            vol += a.dot(b.cross(c)) / 6.0;
        }
        return vol;
    }
    let mut vol = 0.0;
    for &f in faces {
        let verts: Vec<DVec3> = mesh
            .face_corners(f)
            .map(|c| DVec3::from_array(mesh.position(mesh.corner_vertex(c))))
            .collect();
        if verts.len() < 3 {
            continue;
        }
        let a = verts[0];
        for i in 1..(verts.len() - 1) {
            vol += a.dot(verts[i].cross(verts[i + 1])) / 6.0;
        }
    }
    vol
}

/// Ensures a layer with the given name, domain, and type exists on `mesh`.
pub(crate) fn ensure_layer(
    mesh: &mut Mesh,
    name: &str,
    domain: Domain,
    kind: AttributeType,
) -> Result<()> {
    if let Some(existing) = mesh.layers().into_iter().find(|l| l.name == name) {
        if existing.domain != domain || existing.kind != kind {
            return Err(Error::new(
                Code::MeshAttributeMismatch,
                "/mesh",
                format!(
                    "layer {:?} already exists with domain {:?} and type {:?}",
                    name, existing.domain, existing.kind
                ),
            ));
        }
        return Ok(());
    }
    mesh.add_layer(name, domain, kind)
        .map_err(|e| mesh_err("/mesh", e))
}

/// Copies all attribute layer values from `src` elements to `dst` elements using the provided mappings.
pub(crate) fn copy_layers(
    src: &Mesh,
    dst: &mut Mesh,
    layers: &[Layer],
    vert_map: &BTreeMap<Vertex, Vertex>,
    edge_map: &BTreeMap<formora_core::mesh::topology::Edge, formora_core::mesh::topology::Edge>,
    face_map: &BTreeMap<Face, Face>,
    corner_map: &[(
        formora_core::mesh::topology::Corner,
        formora_core::mesh::topology::Corner,
    )],
) -> Result<()> {
    for layer in layers {
        ensure_layer(dst, &layer.name, layer.domain, layer.kind)?;
        match layer.domain {
            Domain::Vertex => {
                for (&old_v, &new_v) in vert_map {
                    if let Ok(val) = src.value(&layer.name, old_v) {
                        dst.set_value(&layer.name, new_v, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            Domain::Edge => {
                for (&old_e, &new_e) in edge_map {
                    if let Ok(val) = src.value(&layer.name, old_e) {
                        dst.set_value(&layer.name, new_e, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            Domain::Face => {
                for (&old_f, &new_f) in face_map {
                    if let Ok(val) = src.value(&layer.name, old_f) {
                        dst.set_value(&layer.name, new_f, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
            Domain::Corner => {
                for &(old_c, new_c) in corner_map {
                    if let Ok(val) = src.value(&layer.name, old_c) {
                        dst.set_value(&layer.name, new_c, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Linearly interpolates two attribute values (`t` in `[0, 1]`).
/// Discrete types pick `a` when `t <= 0.5`, else `b`.
pub(crate) fn lerp_attr(a: &Attr, b: &Attr, t: f64) -> Attr {
    let s = 1.0 - t;
    match (a, b) {
        (Attr::F64(x), Attr::F64(y)) => Attr::F64(x * s + y * t),
        (Attr::Vec2(x), Attr::Vec2(y)) => Attr::Vec2([x[0] * s + y[0] * t, x[1] * s + y[1] * t]),
        (Attr::Vec3(x), Attr::Vec3(y)) => Attr::Vec3([
            x[0] * s + y[0] * t,
            x[1] * s + y[1] * t,
            x[2] * s + y[2] * t,
        ]),
        (Attr::Vec4(x), Attr::Vec4(y)) => Attr::Vec4([
            x[0] * s + y[0] * t,
            x[1] * s + y[1] * t,
            x[2] * s + y[2] * t,
            x[3] * s + y[3] * t,
        ]),
        (other_a, other_b) => {
            if t <= 0.5 {
                other_a.clone()
            } else {
                other_b.clone()
            }
        }
    }
}

/// Reads an attribute value as `Element` without panicking.
pub(crate) fn get_attr(mesh: &Mesh, name: &str, elem: impl Into<Element>) -> Option<Attr> {
    mesh.value(name, elem).ok()
}
