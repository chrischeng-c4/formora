//! Coordinate spaces, pivots, and deterministic affine transforms on mesh vertices.
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::topology::{Face, Mesh, Vertex};
use formora_core::scene::{EntityKind, Geometry, Scene};
use formora_core::transforms::{
    NamedSpace, TransformSpace, custom_basis_mat3, invert_affine, local_matrix,
    orthonormal_basis_from_mat4, world_matrix,
};
use glam::{DMat3, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Pivot mode for `mesh.transform`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PivotMode {
    /// Mesh local origin `[0, 0, 0]`.
    Origin,
    /// Arithmetic mean of selected vertex positions.
    #[default]
    Median,
    /// Center of the axis-aligned bounding box of selected vertices.
    BoundsCenter,
    /// Each selected face transforms about its own centroid (or each vertex about itself).
    Individual,
    /// First selected element's position or centroid in mesh creation order.
    Active,
    /// Explicit coordinates supplied via `pivot_point`.
    Point,
}

/// Converts Euler angles (radians, XYZ order) to a unit quaternion using `libm`.
pub fn quat_from_euler_xyz(angles: [f64; 3]) -> DQuat {
    let [(sx, cx), (sy, cy), (sz, cz)] = angles.map(|a| libm::sincos(a * 0.5));
    let qx = DQuat::from_xyzw(sx, 0.0, 0.0, cx);
    let qy = DQuat::from_xyzw(0.0, sy, 0.0, cy);
    let qz = DQuat::from_xyzw(0.0, 0.0, sz, cz);
    (qz * qy * qx).normalize()
}

/// Returns the average Newell normal of the given faces, or the sum of incident face normals
/// for vertices when `faces` is empty.
pub fn average_selection_normal(
    mesh: &Mesh,
    selected_faces: &[Face],
    selected_vertices: &[Vertex],
) -> Option<DVec3> {
    let mut sum = DVec3::ZERO;
    if !selected_faces.is_empty() {
        for &face in selected_faces {
            sum += face_normal(mesh, face);
        }
    } else {
        let vset: BTreeSet<Vertex> = selected_vertices.iter().copied().collect();
        for face in mesh.faces() {
            if mesh
                .face_corners(face)
                .any(|c| vset.contains(&mesh.corner_vertex(c)))
            {
                sum += face_normal(mesh, face);
            }
        }
    }
    let len = sum.length();
    (len > 1e-15).then(|| sum / len)
}

/// Newell's area-weighted face normal.
pub fn face_normal(mesh: &Mesh, face: Face) -> DVec3 {
    let pts: Vec<DVec3> = mesh
        .face_corners(face)
        .map(|c| DVec3::from_array(mesh.position(mesh.corner_vertex(c))))
        .collect();
    let n = pts.len();
    if n < 3 {
        return DVec3::ZERO;
    }
    let mut normal = DVec3::ZERO;
    for i in 0..n {
        let cur = pts[i];
        let next = pts[(i + 1) % n];
        normal.x += (cur.y - next.y) * (cur.z + next.z);
        normal.y += (cur.z - next.z) * (cur.x + next.x);
        normal.z += (cur.x - next.x) * (cur.y + next.y);
    }
    normal
}

/// Builds a right-handed orthonormal basis whose `+Z` axis is `normal`.
pub fn basis_from_normal(normal: DVec3) -> DMat3 {
    let z = normal.normalize();
    let up = if z.dot(DVec3::Z).abs() < 0.99 {
        DVec3::Z
    } else {
        DVec3::X
    };
    let x = up.cross(z).normalize();
    let y = z.cross(x).normalize();
    DMat3::from_cols(x, y, z)
}

/// Finds the entity ID to use for `local`/`parent` space resolution on `mesh`.
pub fn resolve_entity_for_mesh(
    scene: &Scene,
    mesh_id: &str,
    explicit: Option<&str>,
) -> std::result::Result<Option<String>, Error> {
    if let Some(entity_id) = explicit {
        if !scene.entities.contains_key(entity_id) {
            return Err(formora_core::scene::unknown_entity(
                scene, "/entity", entity_id,
            ));
        }
        return Ok(Some(entity_id.to_owned()));
    }
    let matches: Vec<String> = scene
        .entities
        .iter()
        .filter_map(|(eid, e)| match &e.content {
            EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                ..
            } if id == mesh_id => Some(eid.clone()),
            _ => None,
        })
        .collect();
    if matches.len() == 1 {
        Ok(matches.into_iter().next())
    } else {
        Ok(None)
    }
}

/// Resolves the orthonormal 3x3 basis matrix whose columns express `space` axes in
/// **mesh-local** coordinates.
pub fn resolve_space_basis(
    scene: &Scene,
    mesh_id: &str,
    entity_hint: Option<&str>,
    space: TransformSpace,
    mesh: &Mesh,
    selected_faces: &[Face],
    selected_vertices: &[Vertex],
) -> std::result::Result<DMat3, Error> {
    match space {
        TransformSpace::Named(NamedSpace::Normal) => {
            if let Some(n) = average_selection_normal(mesh, selected_faces, selected_vertices) {
                Ok(basis_from_normal(n))
            } else {
                Ok(DMat3::IDENTITY)
            }
        }
        TransformSpace::Named(NamedSpace::Local) => {
            if let Some(entity_id) = resolve_entity_for_mesh(scene, mesh_id, entity_hint)? {
                let entity = &scene.entities[&entity_id];
                let local_m = local_matrix(&entity.transform)
                    .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
                if invert_affine(local_m).is_none() {
                    return Err(Error::new(
                        Code::TransformSingular,
                        "/space",
                        format!(
                            "entity {} has a singular local transform (for example a scale component is 0)",
                            quoted(&entity_id)
                        ),
                    )
                    .hint(
                        "set non-zero scale values before querying or transforming in local space",
                    ));
                }
                let world_m = world_matrix(scene, &entity_id)
                    .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
                if orthonormal_basis_from_mat4(world_m).is_none() {
                    return Err(Error::new(
                        Code::TransformSingular,
                        "/space",
                        format!(
                            "entity {} has a singular world transform",
                            quoted(&entity_id)
                        ),
                    )
                    .hint("ensure the entity and its parents have non-zero scale"));
                }
            }
            // Vertices already live in mesh-local space, so the local basis is identity.
            Ok(DMat3::IDENTITY)
        }
        TransformSpace::Named(NamedSpace::World) => {
            let Some(entity_id) = resolve_entity_for_mesh(scene, mesh_id, entity_hint)? else {
                return Ok(DMat3::IDENTITY);
            };
            let world_m = world_matrix(scene, &entity_id)
                .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
            let r_ent = orthonormal_basis_from_mat4(world_m).ok_or_else(|| {
                Error::new(
                    Code::TransformSingular,
                    "/space",
                    format!(
                        "entity {} has a singular world transform",
                        quoted(&entity_id)
                    ),
                )
                .hint("ensure the entity and its parents have non-zero scale")
            })?;
            Ok(r_ent.transpose())
        }
        TransformSpace::Named(NamedSpace::Parent) => {
            let Some(entity_id) = resolve_entity_for_mesh(scene, mesh_id, entity_hint)? else {
                return Ok(DMat3::IDENTITY);
            };
            let world_m = world_matrix(scene, &entity_id)
                .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
            let r_ent = orthonormal_basis_from_mat4(world_m).ok_or_else(|| {
                Error::new(
                    Code::TransformSingular,
                    "/space",
                    format!(
                        "entity {} has a singular world transform",
                        quoted(&entity_id)
                    ),
                )
                .hint("ensure the entity and its parents have non-zero scale")
            })?;
            let r_parent = match scene.entities[&entity_id].parent.as_deref() {
                Some(parent_id) => {
                    let parent_world = world_matrix(scene, parent_id)
                        .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
                    orthonormal_basis_from_mat4(parent_world).ok_or_else(|| {
                        Error::new(
                            Code::TransformSingular,
                            "/space",
                            format!(
                                "parent entity {} has a singular world transform",
                                quoted(parent_id)
                            ),
                        )
                        .hint("ensure parent entities have non-zero scale")
                    })?
                }
                None => DMat3::IDENTITY,
            };
            Ok(r_ent.transpose() * r_parent)
        }
        TransformSpace::Custom(custom) => {
            let custom_mat = custom_basis_mat3(&custom)
                .map_err(|msg| Error::new(Code::InputInvalid, "/space", msg))?;
            let Some(entity_id) = resolve_entity_for_mesh(scene, mesh_id, entity_hint)? else {
                return Ok(custom_mat);
            };
            let world_m = world_matrix(scene, &entity_id)
                .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
            let r_ent = orthonormal_basis_from_mat4(world_m).ok_or_else(|| {
                Error::new(
                    Code::TransformSingular,
                    "/space",
                    format!(
                        "entity {} has a singular world transform",
                        quoted(&entity_id)
                    ),
                )
                .hint("ensure the entity and its parents have non-zero scale")
            })?;
            Ok(r_ent.transpose() * custom_mat)
        }
    }
}

/// Computes the arithmetic mean of vertex positions.
pub fn median_position(mesh: &Mesh, vertices: &[Vertex]) -> DVec3 {
    if vertices.is_empty() {
        return DVec3::ZERO;
    }
    let mut sum = DVec3::ZERO;
    for &v in vertices {
        sum += DVec3::from_array(mesh.position(v));
    }
    sum / (vertices.len() as f64)
}

/// Computes the axis-aligned bounding box center of vertex positions.
pub fn bounds_center_position(mesh: &Mesh, vertices: &[Vertex]) -> DVec3 {
    let Some(&first) = vertices.first() else {
        return DVec3::ZERO;
    };
    let mut min = DVec3::from_array(mesh.position(first));
    let mut max = min;
    for &v in &vertices[1..] {
        let p = DVec3::from_array(mesh.position(v));
        min = min.min(p);
        max = max.max(p);
    }
    (min + max) * 0.5
}

/// Computes the centroid of a face's vertex positions.
pub fn face_centroid(mesh: &Mesh, face: Face) -> DVec3 {
    let mut sum = DVec3::ZERO;
    let mut count = 0usize;
    for corner in mesh.face_corners(face) {
        sum += DVec3::from_array(mesh.position(mesh.corner_vertex(corner)));
        count += 1;
    }
    if count == 0 {
        DVec3::ZERO
    } else {
        sum / (count as f64)
    }
}

/// Applies scale -> rotate -> translate in the given orthonormal `basis` about `pivot`.
pub fn transform_point(
    point: DVec3,
    pivot: DVec3,
    basis: DMat3,
    scale: DVec3,
    rotation: DQuat,
    translation: DVec3,
) -> DVec3 {
    let local = basis.transpose() * (point - pivot);
    let scaled = local * scale;
    let rotated = rotation * scaled;
    let translated = rotated + translation;
    pivot + basis * translated
}
