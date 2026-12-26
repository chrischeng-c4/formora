//! Mesh transforms, coordinate spaces, pivots, proportional editing, snapping,
//! and object transform/origin operations. See `docs/mesh-transform.md`.
pub mod proportional;
pub mod snap;
pub mod space;

use self::proportional::{ProportionalConfig, compute_weights};
use self::snap::{
    DEFAULT_GRID_SIZE, SnapTarget, collect_snap_edges, collect_snap_triangles,
    collect_snap_vertices, nearest_edge_in, nearest_face_in, nearest_vertex_in, snap_to_grid,
};
use self::space::{
    PivotMode, bounds_center_position, face_centroid, median_position, quat_from_euler_xyz,
    resolve_entity_for_mesh, resolve_space_basis, transform_point,
};
use crate::selection::{SelectorInput, resolve_selector};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{Domain, Face, Mesh, Vertex};
use formora_core::operation::{
    EditContext, Operation, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{
    EntityKind, Geometry, SelectionDomain, Transform, unknown_entity, unknown_mesh,
};
use formora_core::transforms::{
    Delta, NamedSpace, TransformSpace, decompose, invert_affine, local_matrix, world_matrix,
};
use glam::{DMat3, DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// Registers `mesh.transform`, `object.apply_transform`, `object.set_origin`, and `mesh.snap`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || {
        (
            "mesh.primitive_cube",
            json!({"mesh": "seat", "size": [1, 1, 1]}),
        )
    };
    let entity = || {
        (
            "scene.create",
            json!({"id": "chair", "kind": "mesh", "mesh": "seat", "scale": [2, 1, 1]}),
        )
    };
    for operation in [
        Operation::edit(
            "mesh.transform",
            "Translate, rotate, and scale selected mesh elements in a coordinate space and pivot with optional proportional editing",
            transform_op,
        )
        .example_after(
            [cube()],
            json!({
                "mesh": "seat",
                "select": "all",
                "translation": [0, 0, 0.5],
                "space": "world",
                "pivot": "median"
            }),
        ),
        Operation::edit(
            "object.apply_transform",
            "Bake selected entity transform channels into its mesh asset, flipping face winding on negative determinant",
            apply_transform_op,
        )
        .example_after(
            [cube(), entity()],
            json!({"entity": "chair", "channels": ["rotation", "scale"]}),
        ),
        Operation::edit(
            "object.set_origin",
            "Move an object's origin without changing world-space vertex positions",
            set_origin_op,
        )
        .example_after(
            [cube(), entity()],
            json!({"entity": "chair", "to": "bounds_center"}),
        ),
        Operation::edit(
            "mesh.snap",
            "Snap selected mesh vertices to a grid or to the nearest vertex, edge, or face of a target mesh",
            snap_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "select": "all", "to": "grid", "grid_size": 0.1}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

fn default_select_all() -> SelectorInput {
    SelectorInput::Name("all".to_owned())
}

/// Resolves a `SelectorInput` for transform/snap operations, treating `"all"` as all live
/// vertices when no saved selection named `"all"` exists.
fn resolve_transform_selection(
    cx: &mut EditContext,
    mesh_id: &str,
    mesh: &Mesh,
    select: &SelectorInput,
) -> Result<(Vec<Vertex>, Vec<Face>, SelectionDomain)> {
    match select {
        SelectorInput::Name(name)
            if name == "all"
                && !cx
                    .scene()
                    .mesh_selections
                    .get(mesh_id)
                    .is_some_and(|m| m.contains_key("all")) =>
        {
            let verts: Vec<Vertex> = mesh.vertices().collect();
            Ok((verts, Vec::new(), SelectionDomain::Vertex))
        }
        sel => {
            let resolved = resolve_selector(cx.scene(), mesh_id, mesh, sel, None, "/select")?;
            let mut vset = BTreeSet::new();
            let mut faces = Vec::new();
            match resolved.domain {
                SelectionDomain::Vertex => {
                    for id in &resolved.ids {
                        if let Ok(v) = mesh.vertex(id) {
                            vset.insert(v);
                        }
                    }
                }
                SelectionDomain::Edge => {
                    for id in &resolved.ids {
                        if let Ok(e) = mesh.edge(id) {
                            for v in mesh.edge_vertices(e) {
                                vset.insert(v);
                            }
                        }
                    }
                }
                SelectionDomain::Face => {
                    for id in &resolved.ids {
                        if let Ok(f) = mesh.face(id) {
                            faces.push(f);
                            for c in mesh.face_corners(f) {
                                vset.insert(mesh.corner_vertex(c));
                            }
                        }
                    }
                }
            }
            let verts: Vec<Vertex> = mesh.vertices().filter(|v| vset.contains(v)).collect();
            Ok((verts, faces, resolved.domain))
        }
    }
}

fn load_mesh(cx: &EditContext, path: &str, mesh_id: &str) -> Result<Mesh> {
    let Some(handle) = cx.scene().mesh_assets.get(mesh_id) else {
        return Err(unknown_mesh(path, mesh_id));
    };
    let (mesh, _) = cx.scene().mesh_handle_to_topology(handle)?;
    Ok(mesh)
}

trait SceneMeshExt {
    fn mesh_handle_to_topology(
        &self,
        handle: &MeshHandle,
    ) -> Result<(Mesh, Option<formora_core::mesh::topology::AssetRest>)>;
}

impl SceneMeshExt for formora_core::scene::Scene {
    fn mesh_handle_to_topology(
        &self,
        handle: &MeshHandle,
    ) -> Result<(Mesh, Option<formora_core::mesh::topology::AssetRest>)> {
        let (mesh, rest) = handle.topology()?;
        Ok((mesh.clone(), rest.clone()))
    }
}

fn save_mesh(
    cx: &mut EditContext,
    mesh_id: &str,
    mesh: Mesh,
    rest: Option<formora_core::mesh::topology::AssetRest>,
) -> Result<()> {
    let handle = MeshHandle::from_topology(mesh, rest);
    cx.scene_mut()
        .mesh_assets
        .insert(mesh_id.to_owned(), handle);
    Ok(())
}

fn check_finite3(path: &str, v: [f64; 3], name: &str) -> Result<DVec3> {
    if !v.iter().all(|n| n.is_finite()) {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            format!("{name} values must be finite"),
        ));
    }
    Ok(DVec3::from_array(v))
}

// ---- mesh.transform ----

fn default_space_world() -> TransformSpace {
    TransformSpace::Named(NamedSpace::World)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MeshTransformInput {
    /// Mesh asset ID to edit.
    mesh: String,
    /// Optional entity ID referencing this mesh, used for `local` and `parent` spaces.
    entity: Option<String>,
    /// Selection of vertices, edges, or faces (`"all"`, saved name, or inline `{ domain, where }`).
    #[serde(default = "default_select_all")]
    select: SelectorInput,
    /// Translation in metres in the chosen coordinate space.
    translation: Option<[f64; 3]>,
    /// Unit quaternion `[x, y, z, w]` rotation in the chosen coordinate space.
    rotation: Option<[f64; 4]>,
    /// Euler rotation in degrees (XYZ order) in the chosen coordinate space.
    rotation_euler_degrees: Option<[f64; 3]>,
    /// Scale factors `[x, y, z]` in the chosen coordinate space.
    scale: Option<[f64; 3]>,
    /// Coordinate space: `world`, `local`, `parent`, `normal`, or custom basis `{ x, y, z }`.
    #[serde(default = "default_space_world")]
    space: TransformSpace,
    /// Pivot mode: `origin`, `median`, `bounds_center`, `individual`, `active`, or `point`.
    pivot: Option<PivotMode>,
    /// Explicit pivot coordinates (mesh local space, metres) when `pivot` is `point`.
    pivot_point: Option<[f64; 3]>,
    /// Optional proportional editing falloff configuration.
    proportional: Option<ProportionalConfig>,
}

#[derive(Serialize, JsonSchema)]
struct MeshTransformOutput {
    mesh: String,
    transformed_vertices: usize,
    affected_vertices: usize,
    pivot_position: [f64; 3],
}

fn transform_op(cx: &mut EditContext, input: MeshTransformInput) -> Result<MeshTransformOutput> {
    if input.rotation.is_some() && input.rotation_euler_degrees.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "/rotation_euler_degrees",
            "give either rotation or rotation_euler_degrees",
        ));
    }
    let translation = check_finite3(
        "/translation",
        input.translation.unwrap_or([0.0; 3]),
        "translation",
    )?;
    let scale = check_finite3("/scale", input.scale.unwrap_or([1.0; 3]), "scale")?;
    let rotation = if let Some(q) = input.rotation {
        check_finite3("/rotation", [q[0], q[1], q[2]], "rotation")?;
        if !q[3].is_finite() {
            return Err(Error::new(
                Code::InputInvalid,
                "/rotation",
                "rotation values must be finite",
            ));
        }
        let norm_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
        if (norm_sq - 1.0).abs() > 1e-6 {
            return Err(Error::new(
                Code::InputInvalid,
                "/rotation",
                "rotation quaternion must have unit length",
            ));
        }
        DQuat::from_array(q).normalize()
    } else if let Some(deg) = input.rotation_euler_degrees {
        let deg_v = check_finite3("/rotation_euler_degrees", deg, "rotation_euler_degrees")?;
        quat_from_euler_xyz([
            deg_v.x.to_radians(),
            deg_v.y.to_radians(),
            deg_v.z.to_radians(),
        ])
    } else {
        DQuat::IDENTITY
    };

    let pivot_mode = input.pivot.unwrap_or_default();
    if pivot_mode == PivotMode::Point && input.pivot_point.is_none() {
        return Err(Error::new(
            Code::InputInvalid,
            "/pivot_point",
            "pivot_point is required when pivot is point",
        ));
    }
    if pivot_mode != PivotMode::Point && input.pivot_point.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "/pivot_point",
            "pivot_point is only used when pivot is point",
        ));
    }
    if pivot_mode == PivotMode::Individual && input.proportional.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "/proportional",
            "proportional editing cannot be combined with pivot individual",
        ));
    }
    if let Some(prop) = input.proportional {
        if !(prop.radius.is_finite() && prop.radius > 0.0) {
            return Err(Error::new(
                Code::InputInvalid,
                "/proportional/radius",
                "proportional radius must be finite and greater than 0",
            ));
        }
    }

    let Some(handle) = cx.scene().mesh_assets.get(&input.mesh).cloned() else {
        return Err(unknown_mesh("/mesh", &input.mesh));
    };
    let (mut mesh, rest) = cx.scene().mesh_handle_to_topology(&handle)?;
    let (selected_verts, selected_faces, sel_domain) =
        resolve_transform_selection(cx, &input.mesh, &mesh, &input.select)?;

    if selected_verts.is_empty() {
        cx.warn(Warning {
            code: Code::MeshSelectionEmpty,
            path: "/select".into(),
            message: format!(
                "selection on mesh {} matched no elements",
                quoted(&input.mesh)
            ),
        });
        return Ok(MeshTransformOutput {
            mesh: input.mesh,
            transformed_vertices: 0,
            affected_vertices: 0,
            pivot_position: [0.0; 3],
        });
    }

    let space = input.space;
    let basis = resolve_space_basis(
        cx.scene(),
        &input.mesh,
        input.entity.as_deref(),
        space,
        &mesh,
        &selected_faces,
        &selected_verts,
    )?;

    let global_pivot = match pivot_mode {
        PivotMode::Origin => DVec3::ZERO,
        PivotMode::Median | PivotMode::Individual => median_position(&mesh, &selected_verts),
        PivotMode::BoundsCenter => bounds_center_position(&mesh, &selected_verts),
        PivotMode::Active => {
            if let Some(&f) = selected_faces.first() {
                face_centroid(&mesh, f)
            } else {
                DVec3::from_array(mesh.position(selected_verts[0]))
            }
        }
        PivotMode::Point => {
            check_finite3("/pivot_point", input.pivot_point.unwrap(), "pivot_point")?
        }
    };

    let selected_set: BTreeSet<Vertex> = selected_verts.iter().copied().collect();
    let mut updates: BTreeMap<Vertex, DVec3> = BTreeMap::new();

    if pivot_mode == PivotMode::Individual
        && sel_domain == SelectionDomain::Face
        && !selected_faces.is_empty()
    {
        let mut accum: BTreeMap<Vertex, (DVec3, usize)> = BTreeMap::new();
        for &face in &selected_faces {
            let c = face_centroid(&mesh, face);
            for corner in mesh.face_corners(face) {
                let v = mesh.corner_vertex(corner);
                let p = DVec3::from_array(mesh.position(v));
                let tp = transform_point(p, c, basis, scale, rotation, translation);
                let entry = accum.entry(v).or_insert((DVec3::ZERO, 0));
                entry.0 += tp;
                entry.1 += 1;
            }
        }
        for (v, (sum, count)) in accum {
            updates.insert(v, sum / (count as f64));
        }
    } else if pivot_mode == PivotMode::Individual && selected_faces.is_empty() {
        for &v in &selected_verts {
            let p = DVec3::from_array(mesh.position(v));
            let tp = transform_point(p, p, basis, scale, rotation, translation);
            updates.insert(v, tp);
        }
    } else if let Some(prop) = input.proportional {
        let weights = compute_weights(&mesh, &selected_set, prop);
        for (v, w) in weights {
            let p = DVec3::from_array(mesh.position(v));
            let tp = transform_point(p, global_pivot, basis, scale, rotation, translation);
            updates.insert(v, p + (tp - p) * w);
        }
    } else {
        for &v in &selected_verts {
            let p = DVec3::from_array(mesh.position(v));
            let tp = transform_point(p, global_pivot, basis, scale, rotation, translation);
            updates.insert(v, tp);
        }
    }

    let affected_vertices = updates.len();
    for (v, new_pos) in updates {
        let arr = new_pos.to_array();
        if !arr.iter().all(|n| n.is_finite()) {
            return Err(Error::new(
                Code::MeshInvalidValue,
                "/mesh",
                "transform produced a non-finite vertex position",
            ));
        }
        mesh.set_position(v, arr)
            .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
    }

    save_mesh(cx, &input.mesh, mesh, rest)?;
    Ok(MeshTransformOutput {
        mesh: input.mesh,
        transformed_vertices: selected_verts.len(),
        affected_vertices,
        pivot_position: global_pivot.to_array(),
    })
}

// ---- object.apply_transform ----

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
enum ApplyChannel {
    Translation,
    Rotation,
    Scale,
}

fn default_apply_channels() -> Vec<ApplyChannel> {
    vec![
        ApplyChannel::Translation,
        ApplyChannel::Rotation,
        ApplyChannel::Scale,
    ]
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ApplyTransformInput {
    /// Entity ID referencing a mesh asset.
    entity: String,
    /// Transform channels to bake into the mesh asset (default: all three).
    #[serde(default = "default_apply_channels")]
    channels: Vec<ApplyChannel>,
}

#[derive(Serialize, JsonSchema)]
struct ApplyTransformOutput {
    entity: String,
    mesh: String,
    channels: Vec<ApplyChannel>,
    flipped_winding: bool,
}

/// Rebuilds a mesh with reversed winding on every face while preserving vertex/edge/face/corner
/// attribute layers.
fn flip_all_face_winding(mesh: &Mesh) -> Result<Mesh> {
    let vertices: Vec<Vertex> = mesh.vertices().collect();
    let v_index: BTreeMap<Vertex, u32> = vertices
        .iter()
        .enumerate()
        .map(|(i, &v)| (v, i as u32))
        .collect();
    let positions: Vec<[f64; 3]> = vertices.iter().map(|&v| mesh.position(v)).collect();

    let old_faces: Vec<Face> = mesh.faces().collect();
    let mut new_faces: Vec<Vec<u32>> = Vec::with_capacity(old_faces.len());
    let mut old_corners_per_face = Vec::with_capacity(old_faces.len());
    for &f in &old_faces {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let mut rev: Vec<u32> = corners
            .iter()
            .rev()
            .map(|c| v_index[&mesh.corner_vertex(*c)])
            .collect();
        if rev.is_empty() {
            continue;
        }
        old_corners_per_face.push(corners);
        new_faces.push(std::mem::take(&mut rev));
    }

    let mut flipped = Mesh::from_faces(&positions, &new_faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;

    let new_verts: Vec<Vertex> = flipped.vertices().collect();
    let new_face_handles: Vec<Face> = flipped.faces().collect();

    for layer in mesh.layers() {
        flipped
            .add_layer(&layer.name, layer.domain, layer.kind)
            .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;
        match layer.domain {
            Domain::Vertex => {
                for (&old_v, &new_v) in vertices.iter().zip(new_verts.iter()) {
                    if let Ok(val) = mesh.value(&layer.name, old_v) {
                        let _ = flipped.set_value(&layer.name, new_v, val);
                    }
                }
            }
            Domain::Face => {
                for (&old_f, &new_f) in old_faces.iter().zip(new_face_handles.iter()) {
                    if let Ok(val) = mesh.value(&layer.name, old_f) {
                        let _ = flipped.set_value(&layer.name, new_f, val);
                    }
                }
            }
            Domain::Corner => {
                for (old_cs, &new_f) in old_corners_per_face.iter().zip(new_face_handles.iter()) {
                    let new_cs: Vec<_> = flipped.face_corners(new_f).collect();
                    for (&old_c, &new_c) in old_cs.iter().rev().zip(new_cs.iter()) {
                        if let Ok(val) = mesh.value(&layer.name, old_c) {
                            let _ = flipped.set_value(&layer.name, new_c, val);
                        }
                    }
                }
            }
            Domain::Edge => {
                // Edge handles are matched by their endpoint vertex pair.
                for old_e in mesh.edges() {
                    if let Ok(val) = mesh.value(&layer.name, old_e) {
                        let [a, b] = mesh.edge_vertices(old_e);
                        let na = new_verts[v_index[&a] as usize];
                        let nb = new_verts[v_index[&b] as usize];
                        if let Some(new_e) = flipped.edge_between(na, nb) {
                            let _ = flipped.set_value(&layer.name, new_e, val);
                        }
                    }
                }
            }
        }
    }

    Ok(flipped)
}

fn apply_transform_op(
    cx: &mut EditContext,
    input: ApplyTransformInput,
) -> Result<ApplyTransformOutput> {
    let Some(entity) = cx.scene().entities.get(&input.entity).cloned() else {
        return Err(unknown_entity(cx.scene(), "/entity", &input.entity));
    };
    let EntityKind::Mesh {
        geometry: Geometry::Asset { id: mesh_id },
        ..
    } = &entity.content
    else {
        return Err(Error::new(
            Code::InputInvalid,
            "/entity",
            format!(
                "entity {} does not reference a mesh asset",
                quoted(&input.entity)
            ),
        ));
    };
    let mesh_id = mesh_id.clone();

    let mut apply_t = false;
    let mut apply_r = false;
    let mut apply_s = false;
    let mut channels_out = Vec::new();
    for ch in input.channels {
        match ch {
            ApplyChannel::Translation => {
                if !apply_t {
                    apply_t = true;
                    channels_out.push(ch);
                }
            }
            ApplyChannel::Rotation => {
                if !apply_r {
                    apply_r = true;
                    channels_out.push(ch);
                }
            }
            ApplyChannel::Scale => {
                if !apply_s {
                    apply_s = true;
                    channels_out.push(ch);
                }
            }
        }
    }
    if channels_out.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/channels",
            "channels must contain at least one of translation, rotation, scale",
        ));
    }

    let full_local = local_matrix(&entity.transform)
        .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
    let mut new_transform: Transform = entity.transform.clone();
    if apply_t {
        new_transform.translation = [0.0; 3];
        new_transform.delta.translation = [0.0; 3];
    }
    if apply_r {
        new_transform.rotation = [0.0, 0.0, 0.0, 1.0].into();
        let def = Delta::default();
        new_transform.delta.euler = def.euler;
        new_transform.delta.quaternion_wxyz = def.quaternion_wxyz;
    }
    if apply_s {
        new_transform.scale = [1.0; 3];
        new_transform.delta.scale = [1.0; 3];
    }
    let rem_local =
        local_matrix(&new_transform).map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
    let rem_inv = invert_affine(rem_local).ok_or_else(|| {
        Error::new(
            Code::TransformSingular,
            "/channels",
            format!(
                "remaining transform of entity {} is singular after applying channels",
                quoted(&input.entity)
            ),
        )
        .hint("include scale in channels or set non-zero scale values first")
    })?;
    let bake_mat = rem_inv * full_local;
    let det = DMat3::from_cols(
        bake_mat.x_axis.truncate(),
        bake_mat.y_axis.truncate(),
        bake_mat.z_axis.truncate(),
    )
    .determinant();
    let flip = det < 0.0;

    let Some(handle) = cx.scene().mesh_assets.get(&mesh_id).cloned() else {
        return Err(unknown_mesh("/entity", &mesh_id));
    };
    let (mut mesh, rest) = cx.scene().mesh_handle_to_topology(&handle)?;

    for v in mesh.vertices().collect::<Vec<_>>() {
        let p = DVec3::from_array(mesh.position(v));
        let np = bake_mat.transform_point3(p).to_array();
        if !np.iter().all(|n| n.is_finite()) {
            return Err(Error::new(
                Code::MeshInvalidValue,
                "/entity",
                "applying transform produced a non-finite vertex position",
            ));
        }
        mesh.set_position(v, np)
            .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;
    }

    let final_mesh = if flip {
        flip_all_face_winding(&mesh)?
    } else {
        mesh
    };

    save_mesh(cx, &mesh_id, final_mesh, rest)?;
    if let Some(ent) = cx.scene_mut().entities.get_mut(&input.entity) {
        ent.transform = new_transform;
    }

    Ok(ApplyTransformOutput {
        entity: input.entity,
        mesh: mesh_id,
        channels: channels_out,
        flipped_winding: flip,
    })
}

// ---- object.set_origin ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum OriginTarget {
    /// Center of the entity's world-space geometry bounding box.
    BoundsCenter,
    /// Arithmetic mean of the entity's world-space vertices.
    Median,
    /// World origin `[0, 0, 0]`.
    WorldOrigin,
    /// Explicit world-space point supplied in `point`.
    Point,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetOriginInput {
    /// Entity ID referencing a mesh asset.
    entity: String,
    /// Target origin location: `bounds_center`, `median`, `world_origin`, or `point`.
    to: OriginTarget,
    /// World-space target origin in metres when `to` is `point`.
    point: Option<[f64; 3]>,
}

#[derive(Serialize, JsonSchema)]
struct SetOriginOutput {
    entity: String,
    mesh: String,
    origin_world: [f64; 3],
    offset_local: [f64; 3],
}

fn set_origin_op(cx: &mut EditContext, input: SetOriginInput) -> Result<SetOriginOutput> {
    if input.to == OriginTarget::Point && input.point.is_none() {
        return Err(Error::new(
            Code::InputInvalid,
            "/point",
            "point is required when to is point",
        ));
    }
    if input.to != OriginTarget::Point && input.point.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "/point",
            "point is only used when to is point",
        ));
    }
    let Some(entity) = cx.scene().entities.get(&input.entity).cloned() else {
        return Err(unknown_entity(cx.scene(), "/entity", &input.entity));
    };
    let EntityKind::Mesh {
        geometry: Geometry::Asset { id: mesh_id },
        ..
    } = &entity.content
    else {
        return Err(Error::new(
            Code::InputInvalid,
            "/entity",
            format!(
                "entity {} does not reference a mesh asset",
                quoted(&input.entity)
            ),
        ));
    };
    let mesh_id = mesh_id.clone();

    let world_m = world_matrix(cx.scene(), &input.entity)
        .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?;
    let world_inv = invert_affine(world_m).ok_or_else(|| {
        Error::new(
            Code::TransformSingular,
            "/entity",
            format!(
                "entity {} has a singular world transform",
                quoted(&input.entity)
            ),
        )
        .hint("ensure the entity and its parents have non-zero scale")
    })?;

    let parent_world = match &entity.parent {
        Some(pid) => world_matrix(cx.scene(), pid)
            .map_err(|e| Error::new(Code::SceneInvalid, "/entity", e.0))?,
        None => DMat4::IDENTITY,
    };
    let parent_inv = if entity.parent.is_some() {
        invert_affine(parent_world).ok_or_else(|| {
            Error::new(
                Code::TransformSingular,
                "/entity",
                "parent entity has a singular world transform",
            )
            .hint("ensure parent entities have non-zero scale")
        })?
    } else {
        DMat4::IDENTITY
    };

    let Some(handle) = cx.scene().mesh_assets.get(&mesh_id).cloned() else {
        return Err(unknown_mesh("/entity", &mesh_id));
    };
    let (mut mesh, rest) = cx.scene().mesh_handle_to_topology(&handle)?;

    let verts: Vec<Vertex> = mesh.vertices().collect();
    let target_world = match input.to {
        OriginTarget::WorldOrigin => DVec3::ZERO,
        OriginTarget::Point => check_finite3("/point", input.point.unwrap(), "point")?,
        OriginTarget::Median => {
            if verts.is_empty() {
                world_m.w_axis.truncate()
            } else {
                let mut sum = DVec3::ZERO;
                for &v in &verts {
                    sum += world_m.transform_point3(DVec3::from_array(mesh.position(v)));
                }
                sum / (verts.len() as f64)
            }
        }
        OriginTarget::BoundsCenter => {
            if verts.is_empty() {
                world_m.w_axis.truncate()
            } else {
                let mut min = world_m.transform_point3(DVec3::from_array(mesh.position(verts[0])));
                let mut max = min;
                for &v in &verts[1..] {
                    let wp = world_m.transform_point3(DVec3::from_array(mesh.position(v)));
                    min = min.min(wp);
                    max = max.max(wp);
                }
                (min + max) * 0.5
            }
        }
    };

    let offset_local = world_inv.transform_point3(target_world);
    for v in verts {
        let p = DVec3::from_array(mesh.position(v)) - offset_local;
        let arr = p.to_array();
        if !arr.iter().all(|n| n.is_finite()) {
            return Err(Error::new(
                Code::MeshInvalidValue,
                "/entity",
                "set_origin produced a non-finite vertex position",
            ));
        }
        mesh.set_position(v, arr)
            .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;
    }

    let mut new_world = world_m;
    new_world.w_axis = target_world.extend(1.0);
    let new_local = if entity.parent.is_some() {
        parent_inv * new_world
    } else {
        new_world
    };
    let (new_t, new_r, new_s) = decompose(new_local, DVec3::from_array(entity.transform.scale));
    let mut new_transform = entity.transform.clone();
    new_transform.translation = new_t.to_array();
    new_transform.rotation = new_r.to_array().into();
    new_transform.scale = new_s.to_array();
    new_transform.delta = Delta::default();

    save_mesh(cx, &mesh_id, mesh, rest)?;
    if let Some(ent) = cx.scene_mut().entities.get_mut(&input.entity) {
        ent.transform = new_transform;
    }

    Ok(SetOriginOutput {
        entity: input.entity,
        mesh: mesh_id,
        origin_world: target_world.to_array(),
        offset_local: offset_local.to_array(),
    })
}

// ---- mesh.snap ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MeshSnapInput {
    /// Source mesh asset ID.
    mesh: String,
    /// Selection of vertices, edges, or faces (`"all"`, saved name, or inline `{ domain, where }`).
    #[serde(default = "default_select_all")]
    select: SelectorInput,
    /// Target snap mode: `grid`, `vertex`, `edge`, or `face`.
    to: SnapTarget,
    /// Target mesh asset ID or mesh entity ID (required for `vertex`, `edge`, `face`).
    target: Option<String>,
    /// Grid spacing in metres for `to: "grid"` (default `0.1` m).
    #[schemars(extend("exclusiveMinimum" = 0))]
    grid_size: Option<f64>,
    /// Maximum allowed snap distance in metres. Vertices farther away remain unchanged with a warning.
    #[schemars(range(min = 0))]
    max_distance: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct MeshSnapOutput {
    mesh: String,
    to: SnapTarget,
    snapped_vertices: usize,
    skipped_vertices: usize,
    max_applied_distance: f64,
}

fn snap_op(cx: &mut EditContext, input: MeshSnapInput) -> Result<MeshSnapOutput> {
    if input.to == SnapTarget::Grid && input.target.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "/target",
            "target is not used when snapping to grid",
        ));
    }
    if input.to != SnapTarget::Grid && input.target.is_none() {
        return Err(Error::new(
            Code::InputInvalid,
            "/target",
            "target is required when snapping to vertex, edge, or face",
        ));
    }
    let grid_size = input.grid_size.unwrap_or(DEFAULT_GRID_SIZE);
    if !(grid_size.is_finite() && grid_size > 0.0) {
        return Err(Error::new(
            Code::InputInvalid,
            "/grid_size",
            "grid_size must be finite and greater than 0",
        ));
    }
    let max_distance = input.max_distance.unwrap_or(f64::INFINITY);
    if input.max_distance.is_some() && !(max_distance.is_finite() && max_distance >= 0.0) {
        return Err(Error::new(
            Code::InputInvalid,
            "/max_distance",
            "max_distance must be finite and non-negative",
        ));
    }

    let Some(handle) = cx.scene().mesh_assets.get(&input.mesh).cloned() else {
        return Err(unknown_mesh("/mesh", &input.mesh));
    };
    let (mut mesh, rest) = cx.scene().mesh_handle_to_topology(&handle)?;
    let (selected_verts, _, _) =
        resolve_transform_selection(cx, &input.mesh, &mesh, &input.select)?;
    if selected_verts.is_empty() {
        cx.warn(Warning {
            code: Code::MeshSelectionEmpty,
            path: "/select".into(),
            message: format!(
                "selection on mesh {} matched no elements",
                quoted(&input.mesh)
            ),
        });
        return Ok(MeshSnapOutput {
            mesh: input.mesh,
            to: input.to,
            snapped_vertices: 0,
            skipped_vertices: 0,
            max_applied_distance: 0.0,
        });
    }

    let (target_xform, target_mesh) = match input.to {
        SnapTarget::Grid => (DMat4::IDENTITY, None),
        SnapTarget::Vertex | SnapTarget::Edge | SnapTarget::Face => {
            let target_id = input.target.as_deref().unwrap();
            if cx.scene().mesh_assets.contains_key(target_id) {
                (DMat4::IDENTITY, Some(load_mesh(cx, "/target", target_id)?))
            } else if let Some(EntityKind::Mesh {
                geometry: Geometry::Asset { id: asset_id },
                ..
            }) = cx.scene().entities.get(target_id).map(|e| &e.content)
            {
                let target_world = world_matrix(cx.scene(), target_id)
                    .map_err(|e| Error::new(Code::SceneInvalid, "/target", e.0))?;
                let src_world_inv = match resolve_entity_for_mesh(cx.scene(), &input.mesh, None)? {
                    Some(src_eid) => {
                        let sw = world_matrix(cx.scene(), &src_eid)
                            .map_err(|e| Error::new(Code::SceneInvalid, "/mesh", e.0))?;
                        invert_affine(sw).ok_or_else(|| {
                            Error::new(
                                Code::TransformSingular,
                                "/mesh",
                                format!(
                                    "source entity {} has a singular world transform",
                                    quoted(&src_eid)
                                ),
                            )
                        })?
                    }
                    None => DMat4::IDENTITY,
                };
                (
                    src_world_inv * target_world,
                    Some(load_mesh(cx, "/target", asset_id)?),
                )
            } else {
                return Err(unknown_mesh("/target", target_id));
            }
        }
    };

    // Precompute target geometry once before iterating source vertices.
    let snap_verts = match (&input.to, &target_mesh) {
        (SnapTarget::Vertex, Some(tm)) => Some(collect_snap_vertices(tm, target_xform)),
        _ => None,
    };
    let snap_edges = match (&input.to, &target_mesh) {
        (SnapTarget::Edge, Some(tm)) => Some(collect_snap_edges(tm, target_xform)),
        _ => None,
    };
    let snap_tris = match (&input.to, &target_mesh) {
        (SnapTarget::Face, Some(tm)) => Some(collect_snap_triangles(tm, target_xform)),
        _ => None,
    };

    let mut snapped_vertices = 0usize;
    let mut skipped_vertices = 0usize;
    let mut max_applied_distance = 0.0_f64;

    for v in selected_verts {
        let p = DVec3::from_array(mesh.position(v));
        let candidate = match input.to {
            SnapTarget::Grid => {
                let q = snap_to_grid(p, grid_size);
                Some((q, (p - q).length()))
            }
            SnapTarget::Vertex => nearest_vertex_in(p, snap_verts.as_deref().unwrap()),
            SnapTarget::Edge => nearest_edge_in(p, snap_edges.as_deref().unwrap()),
            SnapTarget::Face => nearest_face_in(p, snap_tris.as_deref().unwrap()),
        };
        let Some((q, d)) = candidate else {
            skipped_vertices += 1;
            continue;
        };
        if d > max_distance {
            skipped_vertices += 1;
            continue;
        }
        mesh.set_position(v, q.to_array())
            .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
        snapped_vertices += 1;
        if d > max_applied_distance {
            max_applied_distance = d;
        }
    }

    if skipped_vertices > 0 && input.max_distance.is_some() {
        cx.warn(Warning {
            code: Code::MeshSnapOutOfRange,
            path: "/max_distance".into(),
            message: format!(
                "{skipped_vertices} vertex(es) exceeded max_distance ({max_distance:.6} m) and were not snapped"
            ),
        });
    }

    if snapped_vertices > 0 {
        save_mesh(cx, &input.mesh, mesh, rest)?;
    }

    Ok(MeshSnapOutput {
        mesh: input.mesh,
        to: input.to,
        snapped_vertices,
        skipped_vertices,
        max_applied_distance,
    })
}
