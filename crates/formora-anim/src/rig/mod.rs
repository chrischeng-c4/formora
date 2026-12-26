//! Skeletal rigging, LBS/DQS skinning (`Stage::Skinning`), automatic weights, and `rig.*` operations.
//! See `docs/rig.md`.
pub mod template;
pub mod weights;

use crate::eval::sample_scene;
use formora_core::anim::{PropertyTarget, parse_target};
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::{EvaluatedScene, Evaluator, Stage};
use formora_core::mesh::{MeshAsset, MeshHandle, encode_topology, topology};
use formora_core::motion::{
    Bone, BonePose, DualQuat, MAX_BONES_PER_RIG, MAX_SKIN_VERTICES, MIN_BONE_LENGTH, Rig, RigData,
    SkinBinding, SkinMethod, euler_degrees_to_quat, quat_to_euler_degrees,
};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{
    Entity, EntityKind, Geometry, Scene, Transform, check_new_id, check_vertex_group_id,
};
use formora_core::shapekey::topology_sha256;
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_SMOOTH_ITERATIONS: usize = 100;

/// Returns the canonical `Stage::Skinning` evaluator registered with core.
pub fn evaluator() -> Evaluator {
    Evaluator {
        stage: Stage::Skinning,
        name: "skinning",
        run: evaluate_scene,
    }
}

/// Registers the `Stage::Skinning` evaluator and all 10 `rig.*` operations.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.add_evaluator(evaluator())?;

    let tpl = || {
        (
            "rig.template",
            json!({
                "kind": "biped",
                "rig": "hero",
                "mesh": "body",
                "height": 1.8
            }),
        )
    };
    let bind = || {
        (
            "rig.bind",
            json!({
                "rig": "hero",
                "mesh": "body",
                "method": "linear"
            }),
        )
    };
    let auto_w = || {
        (
            "rig.weights_auto",
            json!({
                "mesh": "body",
                "rig": "hero",
                "max_influences": 4
            }),
        )
    };

    for operation in [
        Operation::edit("rig.create", "Create an empty skeletal rig", create)
            .example(json!({"rig": "hero"})),
        Operation::edit(
            "rig.bone_set",
            "Add or update a bone (head, tail, roll, parent) on a rig",
            bone_set,
        )
        .example_after(
            [("rig.create", json!({"rig": "hero"}))],
            json!({
                "rig": "hero",
                "bone": "spine",
                "head": [0.0, 0.0, 0.9],
                "tail": [0.0, 0.0, 1.3]
            }),
        ),
        Operation::edit(
            "rig.bone_remove",
            "Remove a bone and reparent its direct children to its parent",
            bone_remove,
        )
        .example_after([tpl()], json!({"rig": "hero", "bone": "neck"})),
        Operation::edit(
            "rig.template",
            "Generate a symmetric biped skeleton, humanoid mesh asset, and scene entity",
            template_op,
        )
        .example(json!({
            "kind": "biped",
            "rig": "hero",
            "mesh": "body",
            "height": 1.8
        })),
        Operation::edit(
            "rig.bind",
            "Bind a mesh asset to a rig with inverse-bind matrices and topology hash",
            bind_op,
        )
        .example_after(
            [tpl()],
            json!({"rig": "hero", "mesh": "body", "method": "dual_quaternion"}),
        ),
        Operation::edit(
            "rig.weights_auto",
            "Compute Baran & Popovic (2007) heat-diffusion vertex weights on weight:<bone> layers",
            weights_auto,
        )
        .example_after(
            [tpl(), bind()],
            json!({"mesh": "body", "max_influences": 4}),
        ),
        Operation::edit(
            "rig.weights_edit",
            "Smooth vertex weights or mirror .L/.R weights across an axis",
            weights_edit,
        )
        .example_after(
            [tpl(), bind(), auto_w()],
            json!({"mesh": "body", "mode": "mirror", "from": ".L"}),
        ),
        Operation::edit(
            "rig.pose_set",
            "Set local FK pose overrides for bones or reset the rig to rest pose",
            pose_set,
        )
        .example_after(
            [tpl()],
            json!({
                "rig": "hero",
                "bones": {
                    "shin.L": { "rotation_euler_degrees": [45.0, 0.0, 0.0] }
                }
            }),
        ),
        Operation::query(
            "rig.query",
            "Query bones, world matrices, vertex weights, deformed vertices, and/or bounds",
            query,
        )
        .example_after(
            [tpl(), bind(), auto_w()],
            json!({"rig": "hero", "mesh": "body", "select": "bounds"}),
        ),
        Operation::query(
            "rig.validate",
            "Check unbound vertices, weight sums, zero-length bones, cycles, and stale bindings",
            validate_op,
        )
        .example_after(
            [tpl(), bind(), auto_w()],
            json!({"rig": "hero", "mesh": "body"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- shared helpers ----

fn rig_not_found(rig_id: &str) -> Error {
    Error::new(
        Code::RigNotFound,
        "/rig",
        format!("there is no rig {}", quoted(rig_id)),
    )
    .hint("create one with rig.create or rig.template")
}

fn mesh_not_found(mesh_id: &str) -> Error {
    Error::new(
        Code::MeshNotFound,
        "/mesh",
        format!("mesh asset {} does not exist", quoted(mesh_id)),
    )
}

fn check_binding_fresh(mesh_id: &str, asset: &MeshAsset, binding: &SkinBinding) -> Result<()> {
    let current_hash = topology_sha256(asset);
    if asset.vertices.len() != binding.vertex_count as usize
        || current_hash != binding.topology_sha256
    {
        return Err(Error::new(
            Code::RigBindingStale,
            format!("/skin_bindings/{mesh_id}"),
            format!(
                "skin binding on mesh {} is stale because its topology changed",
                quoted(mesh_id)
            ),
        )
        .hint("re-bind the mesh with rig.bind"));
    }
    Ok(())
}

fn has_rig_driver(scene: &Scene, rig_id: &str) -> bool {
    scene.drivers.keys().any(|ptr| match parse_target(ptr) {
        Some(
            PropertyTarget::RigBoneTranslation { rig, .. }
            | PropertyTarget::RigBoneScale { rig, .. }
            | PropertyTarget::RigBoneRotationQuat { rig, .. }
            | PropertyTarget::RigBoneRotationEulerDegrees { rig, .. },
        ) => rig == rig_id,
        _ => false,
    })
}

fn apply_sampled_pose_overrides(
    rig_id: &str,
    rig_data: &RigData,
    sampled: &BTreeMap<String, f64>,
) -> BTreeMap<String, BonePose> {
    let mut pose_map = rig_data.pose.clone();
    let mut euler_touched: BTreeMap<String, [f64; 3]> = BTreeMap::new();
    let mut quat_touched: BTreeMap<String, [f64; 4]> = BTreeMap::new();

    for (ptr, &val) in sampled {
        let Some(target) = parse_target(ptr) else {
            continue;
        };
        match target {
            PropertyTarget::RigBoneTranslation { rig, bone, axis } if rig == rig_id => {
                if rig_data.bones.contains_key(&bone) {
                    pose_map.entry(bone).or_default().translation[axis] = val;
                }
            }
            PropertyTarget::RigBoneScale { rig, bone, axis } if rig == rig_id => {
                if rig_data.bones.contains_key(&bone) {
                    pose_map.entry(bone).or_default().scale[axis] = val;
                }
            }
            PropertyTarget::RigBoneRotationQuat {
                rig,
                bone,
                component,
            } if rig == rig_id => {
                if rig_data.bones.contains_key(&bone) {
                    let base = pose_map
                        .get(&bone)
                        .map_or([0.0, 0.0, 0.0, 1.0], |p| p.rotation);
                    quat_touched.entry(bone).or_insert(base)[component] = val;
                }
            }
            PropertyTarget::RigBoneRotationEulerDegrees { rig, bone, axis } if rig == rig_id => {
                if rig_data.bones.contains_key(&bone) {
                    let base = pose_map
                        .get(&bone)
                        .map_or([0.0, 0.0, 0.0, 1.0], |p| p.rotation);
                    let init_deg = quat_to_euler_degrees(base);
                    euler_touched.entry(bone).or_insert(init_deg)[axis] = val;
                }
            }
            _ => {}
        }
    }
    for (bone, q) in quat_touched {
        pose_map.entry(bone).or_default().rotation = q;
    }
    for (bone, deg) in euler_touched {
        pose_map.entry(bone).or_default().rotation = euler_degrees_to_quat(deg).to_array();
    }
    pose_map
}

fn bone_local_deltas(
    names: &[String],
    pose_map: &BTreeMap<String, BonePose>,
) -> Result<Vec<DMat4>> {
    let mut locals = Vec::with_capacity(names.len());
    for name in names {
        let mat = match pose_map.get(name) {
            Some(p) => p.local_matrix()?,
            None => DMat4::IDENTITY,
        };
        locals.push(mat);
    }
    Ok(locals)
}

fn binding_inverse_override(names: &[String], binding: &SkinBinding, compiled: &Rig) -> Vec<DMat4> {
    let rest_worlds = compiled.rest_world_matrices();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| match binding.inverse_bind.get(name) {
            Some(cols) => DMat4::from_cols_array_2d(cols),
            None => rest_worlds[i].inverse(),
        })
        .collect()
}

/// Deforms every vertex of `mesh_asset` (using canonical `weight:<bone>` layers from `topo`)
/// according to `binding` and `skin_matrices`, returning positions in sorted vertex ID order.
fn deform_mesh_positions(
    mesh_asset: &MeshAsset,
    topo: &topology::Mesh,
    binding: &SkinBinding,
    bone_names: &[String],
    skin_matrices: &[DMat4],
) -> Result<BTreeMap<String, [f64; 3]>> {
    let bone_index: BTreeMap<&str, usize> = bone_names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let active_groups: Vec<(String, usize)> = topology::vertex_groups(topo)
        .into_iter()
        .filter_map(|g| bone_index.get(g.as_str()).map(|&bi| (g, bi)))
        .collect();

    let dual_quats = match binding.method {
        SkinMethod::Linear => None,
        SkinMethod::DualQuaternion => {
            let mut dqs = Vec::with_capacity(skin_matrices.len());
            for (i, mat) in skin_matrices.iter().enumerate() {
                dqs.push(DualQuat::from_matrix_checked(*mat, &bone_names[i])?);
            }
            Some(dqs)
        }
    };

    let mut out = BTreeMap::new();
    for (vid, &rest_pos) in &mesh_asset.vertices {
        let p = DVec3::from_array(rest_pos);
        let Ok(v) = topo.vertex(vid) else {
            out.insert(vid.clone(), rest_pos);
            continue;
        };
        let mut influences: Vec<(usize, f64)> = Vec::new();
        for (g, bi) in &active_groups {
            if let Ok(w) = topology::vertex_group_weight(topo, g, v) {
                if w > 0.0 {
                    influences.push((*bi, w));
                }
            }
        }
        if influences.is_empty() {
            out.insert(vid.clone(), rest_pos);
            continue;
        }
        let deformed = match &dual_quats {
            None => {
                let mut acc = DVec3::ZERO;
                for (bi, w) in influences {
                    acc += skin_matrices[bi].transform_point3(p) * w;
                }
                acc
            }
            Some(dqs) => {
                // Pick highest-weight influence (tie-break ascending bone index) as hemisphere ref.
                let mut ref_idx = influences[0].0;
                let mut ref_w = influences[0].1;
                for &(bi, w) in &influences[1..] {
                    if w > ref_w || (w == ref_w && bi < ref_idx) {
                        ref_w = w;
                        ref_idx = bi;
                    }
                }
                let q_ref = dqs[ref_idx].real;
                let mut b_real = glam::DQuat::from_xyzw(0.0, 0.0, 0.0, 0.0);
                let mut b_dual = glam::DQuat::from_xyzw(0.0, 0.0, 0.0, 0.0);
                let mut s_blend = 0.0;
                let mut w_sum = 0.0;
                for (bi, w) in influences {
                    let dq = dqs[bi].aligned_to(q_ref);
                    b_real = glam::DQuat::from_xyzw(
                        b_real.x + dq.real.x * w,
                        b_real.y + dq.real.y * w,
                        b_real.z + dq.real.z * w,
                        b_real.w + dq.real.w * w,
                    );
                    b_dual = glam::DQuat::from_xyzw(
                        b_dual.x + dq.dual.x * w,
                        b_dual.y + dq.dual.y * w,
                        b_dual.z + dq.dual.z * w,
                        b_dual.w + dq.dual.w * w,
                    );
                    s_blend += dq.scale * w;
                    w_sum += w;
                }
                let scale = if w_sum > 0.0 { s_blend / w_sum } else { 1.0 };
                let blended = DualQuat {
                    real: b_real,
                    dual: b_dual,
                    scale,
                }
                .normalize();
                blended.transform_point(p)
            }
        };
        if !deformed.is_finite() {
            return Err(Error::new(
                Code::RigInvalidValue,
                "/mesh",
                format!(
                    "skinning vertex {} produced a non-finite position",
                    quoted(vid)
                ),
            ));
        }
        out.insert(vid.clone(), deformed.to_array());
    }
    Ok(out)
}

fn evaluate_binding_at_time(
    scene: &Scene,
    mesh_id: &str,
    mesh_asset: &MeshAsset,
    topo: &topology::Mesh,
    binding: &SkinBinding,
    time: f64,
) -> Result<BTreeMap<String, [f64; 3]>> {
    let (compiled, names, worlds) = if !scene.constraints.is_empty() {
        let (c, n, w, _) = crate::constraints::evaluate_rig_worlds(scene, &binding.rig, time)?;
        (c, n, w)
    } else {
        let rig_data = scene
            .rigs
            .get(&binding.rig)
            .ok_or_else(|| rig_not_found(&binding.rig))?;
        let (compiled, names) = Rig::from_bones(&rig_data.bones)?;
        let pose_map = if has_rig_driver(scene, &binding.rig) {
            let sampled = sample_scene(scene, None, time)?;
            apply_sampled_pose_overrides(&binding.rig, rig_data, &sampled)
        } else {
            rig_data.pose.clone()
        };
        let locals = bone_local_deltas(&names, &pose_map)?;
        let worlds = compiled.posed_world_matrices_f64(&locals)?;
        (compiled, names, worlds)
    };
    let inv_override = binding_inverse_override(&names, binding, &compiled);
    let palette: Vec<DMat4> = worlds
        .iter()
        .zip(inv_override.iter())
        .map(|(w, inv)| *w * *inv)
        .collect();
    let _ = mesh_id;
    deform_mesh_positions(mesh_asset, topo, binding, &names, &palette)
}

fn evaluate_scene(scene: &Scene, evaluated: &mut EvaluatedScene) -> Result<()> {
    if scene.skin_bindings.is_empty() {
        return Ok(());
    }
    for (mesh_id, binding) in &scene.skin_bindings {
        let Some(eval_mesh) = evaluated.meshes.get_mut(mesh_id) else {
            continue;
        };
        // Check topology staleness and read canonical `#145` `weight:<bone>` layers from the
        // authored mesh asset (Stage::ShapeKey may have converted `eval_mesh.mesh` via make_mut(),
        // which drops `topology::Mesh` layers into `AssetRest`).
        let weights_handle = scene.mesh_assets.get(mesh_id).unwrap_or(&eval_mesh.mesh);
        if let Some(orig_handle) = scene.mesh_assets.get(mesh_id) {
            check_binding_fresh(mesh_id, orig_handle.get()?, binding)?;
        }
        let (topo, _) = weights_handle.topology()?;
        // Read deformed input vertices coming OUT of Stage::ShapeKey!
        let input_asset = eval_mesh.mesh.get()?.clone();
        let current = evaluate_binding_at_time(
            scene,
            mesh_id,
            &input_asset,
            topo,
            binding,
            scene.time_seconds,
        )?;
        let prev = match scene.previous_time_seconds {
            Some(prev_t) => {
                evaluate_binding_at_time(scene, mesh_id, &input_asset, topo, binding, prev_t)?
            }
            None => current.clone(),
        };
        let asset = eval_mesh.mesh.make_mut()?;
        for (vid, pos) in current {
            if let Some(dst) = asset.vertices.get_mut(&vid) {
                *dst = pos;
            }
        }
        eval_mesh.previous_positions = Some(prev);
    }
    Ok(())
}

// ---- 1. rig.create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateInput {
    /// New rig ID (1 to 128 of A-Z a-z 0-9 _ -).
    #[schemars(length(min = 1, max = 128))]
    rig: String,
}

#[derive(Serialize, JsonSchema)]
struct CreateResult {
    rig: String,
}

fn create(cx: &mut EditContext, input: CreateInput) -> Result<CreateResult> {
    check_new_id("/rig", &input.rig)?;
    let scene = cx.scene_mut();
    if scene.rigs.contains_key(&input.rig) {
        return Err(Error::new(
            Code::RigExists,
            "/rig",
            format!("rig {} already exists", quoted(&input.rig)),
        ));
    }
    scene.rigs.insert(input.rig.clone(), RigData::default());
    Ok(CreateResult { rig: input.rig })
}

// ---- 2. rig.bone_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BoneSetInput {
    /// Existing rig ID.
    rig: String,
    /// Bone name (1 to 128 of A-Z a-z 0-9 _ - .).
    #[schemars(length(min = 1, max = 128))]
    bone: String,
    /// Optional parent bone name within the same rig.
    parent: Option<String>,
    /// Bone head position [x, y, z] in metres.
    head: [f64; 3],
    /// Bone tail position [x, y, z] in metres.
    tail: [f64; 3],
    /// Roll angle around local +Y in radians (default 0.0).
    roll: Option<f64>,
    /// Roll angle around local +Y in degrees (mutually exclusive with roll).
    roll_degrees: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct BoneSetResult {
    rig: String,
    bone: String,
    parent: Option<String>,
    length: f64,
}

fn bone_set(cx: &mut EditContext, input: BoneSetInput) -> Result<BoneSetResult> {
    check_vertex_group_id("/bone", &input.bone)?;
    if input.roll.is_some() && input.roll_degrees.is_some() {
        return Err(Error::new(
            Code::RigInvalidValue,
            "/roll",
            "provide at most one of roll or roll_degrees",
        ));
    }
    let roll = match (input.roll, input.roll_degrees) {
        (Some(r), None) => r,
        (None, Some(d)) => d * (std::f64::consts::PI / 180.0),
        (None, None) => 0.0,
        (Some(_), Some(_)) => unreachable!(),
    };
    let candidate = Bone {
        parent: input.parent.clone(),
        head: input.head,
        tail: input.tail,
        roll,
    };
    // Validate bone endpoints / length before mutating scene.
    let _ = candidate.rest_world_matrix("/head")?;
    let length = candidate.length();

    let scene = cx.scene();
    let rig_data = scene
        .rigs
        .get(&input.rig)
        .ok_or_else(|| rig_not_found(&input.rig))?;
    if !rig_data.bones.contains_key(&input.bone) && rig_data.bones.len() >= MAX_BONES_PER_RIG {
        return Err(Error::new(
            Code::RigLimitExceeded,
            "/bone",
            format!(
                "rig {} already has {MAX_BONES_PER_RIG} bones",
                quoted(&input.rig)
            ),
        ));
    }
    let mut trial = rig_data.bones.clone();
    trial.insert(input.bone.clone(), candidate.clone());
    // Reject missing parents or cycles without modifying scene.
    let _ = Rig::from_bones(&trial)?;

    let rig_mut = cx.scene_mut().rigs.get_mut(&input.rig).expect("checked");
    rig_mut.bones.insert(input.bone.clone(), candidate);
    Ok(BoneSetResult {
        rig: input.rig,
        bone: input.bone,
        parent: input.parent,
        length,
    })
}

// ---- 3. rig.bone_remove ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BoneRemoveInput {
    /// Existing rig ID.
    rig: String,
    /// Bone name to remove.
    bone: String,
}

#[derive(Serialize, JsonSchema)]
struct BoneRemoveResult {
    rig: String,
    removed: String,
    reparented: Vec<String>,
}

fn find_bone_referrers(scene: &Scene, rig_id: &str, bone_name: &str) -> BTreeSet<String> {
    let matches_bone = |ptr: &str| match parse_target(ptr) {
        Some(
            PropertyTarget::RigBoneTranslation { rig, bone, .. }
            | PropertyTarget::RigBoneScale { rig, bone, .. }
            | PropertyTarget::RigBoneRotationQuat { rig, bone, .. }
            | PropertyTarget::RigBoneRotationEulerDegrees { rig, bone, .. },
        ) => rig == rig_id && bone == bone_name,
        _ => false,
    };
    let mut users = BTreeSet::new();
    for (action_id, action) in &scene.actions {
        if action.channels.keys().any(|ptr| matches_bone(ptr)) {
            users.insert(format!("action/{action_id}"));
        }
    }
    for (target_ptr, driver) in &scene.drivers {
        if matches_bone(target_ptr) || driver.variables.values().any(|p| matches_bone(p)) {
            users.insert(format!("driver/{target_ptr}"));
        }
    }
    for (constraint_id, constraint) in &scene.constraints {
        if constraint.references_bone_in_scene(scene, rig_id, bone_name) {
            users.insert(format!("constraint/{constraint_id}"));
        }
    }
    users
}

fn bone_remove(cx: &mut EditContext, input: BoneRemoveInput) -> Result<BoneRemoveResult> {
    {
        let scene = cx.scene();
        let rig_data = scene
            .rigs
            .get(&input.rig)
            .ok_or_else(|| rig_not_found(&input.rig))?;
        if !rig_data.bones.contains_key(&input.bone) {
            return Err(Error::new(
                Code::RigBoneNotFound,
                "/bone",
                format!(
                    "rig {} has no bone {}",
                    quoted(&input.rig),
                    quoted(&input.bone)
                ),
            ));
        }
        let users = find_bone_referrers(scene, &input.rig, &input.bone);
        if !users.is_empty() {
            let mut message = format!(
                "bone {} on rig {} is used",
                quoted(&input.bone),
                quoted(&input.rig)
            );
            if let Some(first) = users.first() {
                message = format!("{message} by {first}");
            }
            if users.len() > 1 {
                message = format!("{message} and {} more", users.len() - 1);
            }
            let details = Map::from_iter([("referenced_by".into(), users.into_iter().collect())]);
            return Err(Error::new(Code::SceneInUse, "/bone", message)
                .hint("first remove the referencing action channels or drivers in details.referenced_by")
                .details(details));
        }
    }
    let rig_data = cx.scene_mut().rigs.get_mut(&input.rig).expect("checked");
    let removed = rig_data.bones.remove(&input.bone).expect("checked");
    rig_data.pose.remove(&input.bone);
    let mut reparented = Vec::new();
    for (name, bone) in &mut rig_data.bones {
        if bone.parent.as_deref() == Some(input.bone.as_str()) {
            bone.parent = removed.parent.clone();
            reparented.push(name.clone());
        }
    }
    Ok(BoneRemoveResult {
        rig: input.rig,
        removed: input.bone,
        reparented,
    })
}

// ---- 4. rig.template ----

fn default_height() -> f64 {
    1.8
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TemplateInput {
    /// Template kind (currently "biped").
    kind: String,
    /// New rig ID.
    rig: String,
    /// New mesh asset and scene entity ID.
    mesh: String,
    /// Total height in metres (default 1.8).
    #[serde(default = "default_height")]
    height: f64,
}

#[derive(Serialize, JsonSchema)]
struct TemplateResult {
    rig: String,
    mesh: String,
    entity: String,
    bone_count: usize,
    vertex_count: usize,
    asset: String,
}

fn template_op(cx: &mut EditContext, input: TemplateInput) -> Result<TemplateResult> {
    if input.kind != "biped" {
        return Err(Error::new(
            Code::RigInvalidValue,
            "/kind",
            format!("unknown rig template kind {}", quoted(&input.kind)),
        )
        .hint("supported kind is \"biped\""));
    }
    check_new_id("/rig", &input.rig)?;
    check_new_id("/mesh", &input.mesh)?;
    if cx.scene().rigs.contains_key(&input.rig) {
        return Err(Error::new(
            Code::RigExists,
            "/rig",
            format!("rig {} already exists", quoted(&input.rig)),
        ));
    }
    if cx.scene().mesh_assets.contains_key(&input.mesh) {
        return Err(Error::new(
            Code::MeshExists,
            "/mesh",
            format!("mesh asset {} already exists", quoted(&input.mesh)),
        ));
    }
    if cx.scene().entities.contains_key(&input.mesh) {
        return Err(Error::new(
            Code::EntityExists,
            "/mesh",
            format!("entity {} already exists", quoted(&input.mesh)),
        ));
    }
    let rig_data = template::biped_rig(input.height)?;
    let mesh = template::biped_mesh(input.height)?;
    let bone_count = rig_data.bones.len();
    let vertex_count = mesh.count(topology::Domain::Vertex);

    let bytes = encode_topology(&mesh, None);
    let asset_id = cx.add_asset(bytes)?;
    let handle = MeshHandle::from_topology(mesh, None);

    let scene = cx.scene_mut();
    scene.rigs.insert(input.rig.clone(), rig_data);
    scene.mesh_assets.insert(input.mesh.clone(), handle);
    scene.entities.insert(
        input.mesh.clone(),
        Entity {
            name: input.mesh.clone(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Asset {
                    id: input.mesh.clone(),
                },
                material: None,
            },
        },
    );
    Ok(TemplateResult {
        rig: input.rig,
        mesh: input.mesh.clone(),
        entity: input.mesh,
        bone_count,
        vertex_count,
        asset: asset_id.to_string(),
    })
}

// ---- 5. rig.bind ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BindInput {
    /// Existing rig ID.
    rig: String,
    /// Existing mesh asset ID.
    mesh: String,
    /// Skinning method: linear (default) or dual_quaternion.
    #[serde(default)]
    method: SkinMethod,
}

#[derive(Serialize, JsonSchema)]
struct BindResult {
    rig: String,
    mesh: String,
    method: SkinMethod,
    vertex_count: u32,
    bone_count: usize,
    topology_sha256: String,
}

fn bind_op(cx: &mut EditContext, input: BindInput) -> Result<BindResult> {
    let scene = cx.scene();
    let rig_data = scene
        .rigs
        .get(&input.rig)
        .ok_or_else(|| rig_not_found(&input.rig))?;
    let mesh_handle = scene
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| mesh_not_found(&input.mesh))?;
    let asset = mesh_handle.get()?;
    let vertex_count = asset.vertices.len();
    if vertex_count > MAX_SKIN_VERTICES {
        return Err(Error::new(
            Code::RigLimitExceeded,
            "/mesh",
            format!(
                "mesh {} has {vertex_count} vertices, exceeding limit of {MAX_SKIN_VERTICES}",
                quoted(&input.mesh)
            ),
        ));
    }
    let (compiled, names) = Rig::from_bones(&rig_data.bones)?;
    let rest_worlds = compiled.rest_world_matrices();
    let mut inverse_bind = BTreeMap::new();
    for (i, name) in names.iter().enumerate() {
        inverse_bind.insert(name.clone(), rest_worlds[i].inverse().to_cols_array_2d());
    }
    let topo_hash = topology_sha256(asset);
    let vertex_count_u32 = vertex_count as u32;
    let bone_count = names.len();

    cx.scene_mut().skin_bindings.insert(
        input.mesh.clone(),
        SkinBinding {
            rig: input.rig.clone(),
            method: input.method,
            vertex_count: vertex_count_u32,
            topology_sha256: topo_hash.clone(),
            inverse_bind,
        },
    );
    Ok(BindResult {
        rig: input.rig,
        mesh: input.mesh,
        method: input.method,
        vertex_count: vertex_count_u32,
        bone_count,
        topology_sha256: topo_hash,
    })
}

// ---- 6. rig.weights_auto ----

fn default_max_influences() -> usize {
    4
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WeightsAutoInput {
    /// Existing mesh asset ID.
    mesh: String,
    /// Rig ID (optional if the mesh is already bound via rig.bind).
    rig: Option<String>,
    /// Maximum nonzero bone influences kept per vertex (1..=8, default 4).
    #[serde(default = "default_max_influences")]
    max_influences: usize,
}

#[derive(Serialize, JsonSchema)]
struct WeightsAutoResult {
    mesh: String,
    rig: String,
    asset: String,
    vertices_weighted: usize,
    bones_used: Vec<String>,
    max_influences: usize,
    fallback_components: Vec<usize>,
}

fn weights_auto(cx: &mut EditContext, input: WeightsAutoInput) -> Result<WeightsAutoResult> {
    if !(1..=8).contains(&input.max_influences) {
        return Err(Error::new(
            Code::RigInvalidValue,
            "/max_influences",
            format!(
                "max_influences {} must be between 1 and 8",
                input.max_influences
            ),
        ));
    }
    let rig_id = match input.rig {
        Some(r) => r,
        None => cx
            .scene()
            .skin_bindings
            .get(&input.mesh)
            .map(|b| b.rig.clone())
            .ok_or_else(|| {
                Error::new(
                    Code::RigNotFound,
                    "/rig",
                    format!(
                        "mesh {} is not bound to a rig; pass --rig or run rig.bind first",
                        quoted(&input.mesh)
                    ),
                )
            })?,
    };
    let (rig_data, mut mesh, rest) = {
        let scene = cx.scene();
        let rig_data = scene
            .rigs
            .get(&rig_id)
            .ok_or_else(|| rig_not_found(&rig_id))?
            .clone();
        let handle = scene
            .mesh_assets
            .get(&input.mesh)
            .ok_or_else(|| mesh_not_found(&input.mesh))?;
        let (topo, rest) = handle.topology()?;
        if topo.count(topology::Domain::Vertex) > MAX_SKIN_VERTICES {
            return Err(Error::new(
                Code::RigLimitExceeded,
                "/mesh",
                format!(
                    "mesh {} exceeds vertex limit of {MAX_SKIN_VERTICES}",
                    quoted(&input.mesh)
                ),
            ));
        }
        (rig_data, topo.clone(), rest.clone())
    };
    let outcome = weights::compute_auto_weights(&mut mesh, &rig_data, input.max_influences)?;
    for &ci in &outcome.fallback_components {
        cx.warn(Warning {
            code: Code::RigWeightsFallback,
            message: format!(
                "connected component {ci} of mesh {} had no visible bones and used smooth distance weights",
                quoted(&input.mesh)
            ),
            path: "/mesh".into(),
        });
    }
    let bytes = encode_topology(&mesh, rest.as_ref());
    let asset_id = cx.add_asset(bytes)?;
    let handle = MeshHandle::from_topology(mesh, rest);
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(WeightsAutoResult {
        mesh: input.mesh,
        rig: rig_id,
        asset: asset_id.to_string(),
        vertices_weighted: outcome.vertices_weighted,
        bones_used: outcome.bones_used,
        max_influences: input.max_influences,
        fallback_components: outcome.fallback_components,
    })
}

// ---- 7. rig.weights_edit ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum WeightEditMode {
    Smooth,
    Mirror,
}

fn default_iterations() -> usize {
    1
}

fn default_factor() -> f64 {
    0.5
}

fn default_axis() -> String {
    "x".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WeightsEditInput {
    /// Existing mesh asset ID.
    mesh: String,
    /// Edit mode: smooth or mirror.
    mode: WeightEditMode,
    /// Source side for mirror mode (".L" or ".R").
    from: Option<String>,
    /// Smoothing iterations (default 1).
    #[serde(default = "default_iterations")]
    iterations: usize,
    /// Smoothing blend factor in [0.0, 1.0] (default 0.5).
    #[serde(default = "default_factor")]
    factor: f64,
    /// Mirror axis: "x" (default), "y", or "z".
    #[serde(default = "default_axis")]
    axis: String,
    /// Optional list of vertex IDs to edit.
    select: Option<Vec<String>>,
}

#[derive(Serialize, JsonSchema)]
struct WeightsEditResult {
    mesh: String,
    mode: String,
    asset: String,
    vertices_modified: usize,
}

fn weights_edit(cx: &mut EditContext, input: WeightsEditInput) -> Result<WeightsEditResult> {
    let (mut mesh, rest) = {
        let handle = cx
            .scene()
            .mesh_assets
            .get(&input.mesh)
            .ok_or_else(|| mesh_not_found(&input.mesh))?;
        let (topo, rest) = handle.topology()?;
        (topo.clone(), rest.clone())
    };
    let (mode_name, modified) = match input.mode {
        WeightEditMode::Smooth => {
            if input.iterations > MAX_SMOOTH_ITERATIONS {
                return Err(Error::new(
                    Code::RigInvalidValue,
                    "/iterations",
                    format!(
                        "smooth iterations {} exceeds maximum of {MAX_SMOOTH_ITERATIONS}",
                        input.iterations
                    ),
                ));
            }
            (
                "smooth",
                weights::smooth_weights(
                    &mut mesh,
                    input.iterations,
                    input.factor,
                    input.select.as_deref(),
                )?,
            )
        }
        WeightEditMode::Mirror => {
            let from = input.from.as_deref().ok_or_else(|| {
                Error::new(
                    Code::RigInvalidValue,
                    "/from",
                    "mirror mode requires \"from\" (\".L\" or \".R\")",
                )
            })?;
            let axis = match input.axis.as_str() {
                "x" | "X" => 0,
                "y" | "Y" => 1,
                "z" | "Z" => 2,
                other => {
                    return Err(Error::new(
                        Code::RigInvalidValue,
                        "/axis",
                        format!(
                            "invalid mirror axis {}; use \"x\", \"y\", or \"z\"",
                            quoted(other)
                        ),
                    ));
                }
            };
            (
                "mirror",
                weights::mirror_weights(&mut mesh, from, axis, input.select.as_deref())?,
            )
        }
    };
    let bytes = encode_topology(&mesh, rest.as_ref());
    let asset_id = cx.add_asset(bytes)?;
    let handle = MeshHandle::from_topology(mesh, rest);
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(WeightsEditResult {
        mesh: input.mesh,
        mode: mode_name.into(),
        asset: asset_id.to_string(),
        vertices_modified: modified,
    })
}

// ---- 8. rig.pose_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BonePoseInput {
    /// Local translation offset [x, y, z] in metres.
    translation: Option<[f64; 3]>,
    /// Local unit quaternion [x, y, z, w] (mutually exclusive with rotation_euler_degrees).
    rotation: Option<[f64; 4]>,
    /// Local fixed-XYZ Euler rotation in degrees (mutually exclusive with rotation).
    rotation_euler_degrees: Option<[f64; 3]>,
    /// Local scale factor [sx, sy, sz].
    scale: Option<[f64; 3]>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PoseSetInput {
    /// Existing rig ID.
    rig: String,
    /// Per-bone local pose updates keyed by bone name.
    #[serde(default)]
    bones: BTreeMap<String, BonePoseInput>,
    /// When true, reset all bones to rest pose before applying any `bones` overrides.
    #[serde(default)]
    reset: bool,
}

#[derive(Serialize, JsonSchema)]
struct PoseSetResult {
    rig: String,
    updated: Vec<String>,
    reset: bool,
}

fn pose_set(cx: &mut EditContext, input: PoseSetInput) -> Result<PoseSetResult> {
    let rig_data = cx
        .scene_mut()
        .rigs
        .get_mut(&input.rig)
        .ok_or_else(|| rig_not_found(&input.rig))?;
    if input.reset {
        rig_data.pose.clear();
    }
    let mut updated = Vec::new();
    for (bone_name, p) in input.bones {
        if !rig_data.bones.contains_key(&bone_name) {
            return Err(Error::new(
                Code::RigBoneNotFound,
                format!("/bones/{bone_name}"),
                format!(
                    "rig {} has no bone {}",
                    quoted(&input.rig),
                    quoted(&bone_name)
                ),
            ));
        }
        if p.rotation.is_some() && p.rotation_euler_degrees.is_some() {
            return Err(Error::new(
                Code::RigInvalidValue,
                format!("/bones/{bone_name}/rotation"),
                "provide at most one of rotation or rotation_euler_degrees",
            ));
        }
        let mut entry = rig_data.pose.get(&bone_name).cloned().unwrap_or_default();
        if let Some(t) = p.translation {
            entry.translation = t;
        }
        if let Some(q) = p.rotation {
            let dq = glam::DQuat::from_array(q);
            if !dq.is_finite() || dq.length_squared() <= 1e-24 {
                return Err(Error::new(
                    Code::RigInvalidValue,
                    format!("/bones/{bone_name}/rotation"),
                    "bone rotation quaternion must be finite and nonzero",
                ));
            }
            entry.rotation = dq.normalize().to_array();
        }
        if let Some(deg) = p.rotation_euler_degrees {
            if !deg.iter().all(|v| v.is_finite()) {
                return Err(Error::new(
                    Code::RigInvalidValue,
                    format!("/bones/{bone_name}/rotation_euler_degrees"),
                    "bone Euler rotation must be finite",
                ));
            }
            entry.rotation = euler_degrees_to_quat(deg).to_array();
        }
        if let Some(s) = p.scale {
            entry.scale = s;
        }
        // Validate complete pose matrix.
        let _ = entry.local_matrix()?;
        if entry.is_identity() {
            rig_data.pose.remove(&bone_name);
        } else {
            rig_data.pose.insert(bone_name.clone(), entry);
        }
        updated.push(bone_name);
    }
    Ok(PoseSetResult {
        rig: input.rig,
        updated,
        reset: input.reset,
    })
}

// ---- 9. rig.query ----

fn default_select() -> String {
    "all".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryInput {
    /// Existing rig ID.
    rig: String,
    /// Optional mesh asset ID to query weights, deformed vertices, or bounds.
    mesh: Option<String>,
    /// What to include: bones, weights, vertices, bounds, or all (default).
    #[serde(default = "default_select")]
    select: String,
    /// Optional sample time in seconds (defaults to scene time).
    time: Option<f64>,
}

fn query(cx: &mut QueryContext, input: QueryInput) -> Result<Value> {
    let scene = cx.scene()?;
    let rig_data = scene
        .rigs
        .get(&input.rig)
        .ok_or_else(|| rig_not_found(&input.rig))?;
    let time = input.time.unwrap_or(scene.time_seconds);
    let (compiled, names, worlds) = if !scene.constraints.is_empty() {
        let (c, n, w, _) = crate::constraints::evaluate_rig_worlds(scene, &input.rig, time)?;
        (c, n, w)
    } else {
        let (compiled, names) = Rig::from_bones(&rig_data.bones)?;
        let pose_map = if has_rig_driver(scene, &input.rig) {
            let sampled = sample_scene(scene, None, time)?;
            apply_sampled_pose_overrides(&input.rig, rig_data, &sampled)
        } else {
            rig_data.pose.clone()
        };
        let locals = bone_local_deltas(&names, &pose_map)?;
        let worlds = compiled.posed_world_matrices_f64(&locals)?;
        (compiled, names, worlds)
    };

    let want_all = input.select == "all";
    let want_bones = want_all || input.select == "bones";
    let want_weights = want_all || input.select == "weights";
    let want_vertices = want_all || input.select == "vertices";
    let want_bounds = want_all || input.select == "bounds";
    if !want_bones && !want_weights && !want_vertices && !want_bounds {
        return Err(Error::new(
            Code::RigInvalidValue,
            "/select",
            format!(
                "invalid select {}; use bones, weights, vertices, bounds, or all",
                quoted(&input.select)
            ),
        ));
    }

    let mut out = Map::new();
    out.insert("rig".into(), json!(input.rig));
    if let Some(m) = &input.mesh {
        out.insert("mesh".into(), json!(m));
    }

    if want_bones {
        let mut bones_json = Map::new();
        for (i, name) in names.iter().enumerate() {
            let b = &rig_data.bones[name];
            let w_mat = worlds[i];
            bones_json.insert(
                name.clone(),
                json!({
                    "parent": b.parent,
                    "head": b.head,
                    "tail": b.tail,
                    "roll": b.roll,
                    "length": b.length(),
                    "world_matrix": w_mat.to_cols_array_2d(),
                }),
            );
        }
        out.insert("bones".into(), Value::Object(bones_json));
    }

    if let Some(mesh_id) = &input.mesh {
        let handle = scene
            .mesh_assets
            .get(mesh_id)
            .ok_or_else(|| mesh_not_found(mesh_id))?;
        let asset = handle.get()?;
        let (topo, _) = handle.topology()?;

        if want_weights {
            let groups = topology::vertex_groups(topo);
            let mut weights_json = Map::new();
            for vid in asset.vertices.keys() {
                let mut vmap = Map::new();
                if let Ok(v) = topo.vertex(vid) {
                    for g in &groups {
                        let w = topology::vertex_group_weight(topo, g, v).unwrap_or(0.0);
                        if w > 0.0 {
                            vmap.insert(g.clone(), json!(w));
                        }
                    }
                }
                weights_json.insert(vid.clone(), Value::Object(vmap));
            }
            out.insert("weights".into(), Value::Object(weights_json));
        }

        if want_vertices || want_bounds {
            let deformed = match scene.skin_bindings.get(mesh_id) {
                Some(binding) if binding.rig == input.rig => {
                    check_binding_fresh(mesh_id, asset, binding)?;
                    let inv_override = binding_inverse_override(&names, binding, &compiled);
                    let palette: Vec<DMat4> = worlds
                        .iter()
                        .zip(inv_override.iter())
                        .map(|(w, inv)| *w * *inv)
                        .collect();
                    deform_mesh_positions(asset, topo, binding, &names, &palette)?
                }
                _ => asset.vertices.clone(),
            };
            if want_vertices {
                let mut verts_json = Map::new();
                for (vid, pos) in &deformed {
                    verts_json.insert(vid.clone(), json!(pos));
                }
                out.insert("vertices".into(), Value::Object(verts_json));
            }
            if want_bounds {
                let mut lo = DVec3::splat(f64::INFINITY);
                let mut hi = DVec3::splat(f64::NEG_INFINITY);
                for &pos in deformed.values() {
                    let p = DVec3::from_array(pos);
                    lo = lo.min(p);
                    hi = hi.max(p);
                }
                let bounds = if deformed.is_empty() {
                    Value::Null
                } else {
                    json!([lo.to_array(), hi.to_array()])
                };
                out.insert("bounds".into(), bounds);
            }
        }
    }

    Ok(Value::Object(out))
}

// ---- 10. rig.validate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ValidateInput {
    /// Existing rig ID.
    rig: String,
    /// Optional mesh asset ID to validate (defaults to all meshes bound to this rig).
    mesh: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct RigIssue {
    code: String,
    message: String,
    path: String,
}

#[derive(Serialize, JsonSchema)]
struct ValidateResult {
    passed: bool,
    rig: String,
    mesh: Option<String>,
    bone_count: usize,
    unbound_vertices: usize,
    invalid_weight_sums: usize,
    stale_bindings: Vec<String>,
    issues: Vec<RigIssue>,
}

fn validate_op(cx: &mut QueryContext, input: ValidateInput) -> Result<ValidateResult> {
    let scene = cx.scene()?;
    let rig_data = scene
        .rigs
        .get(&input.rig)
        .ok_or_else(|| rig_not_found(&input.rig))?;
    let mut issues = Vec::new();
    let mut unbound_vertices = 0usize;
    let mut invalid_weight_sums = 0usize;
    let mut stale_bindings = Vec::new();

    for (name, bone) in &rig_data.bones {
        if !bone.length().is_finite() || bone.length() <= MIN_BONE_LENGTH {
            issues.push(RigIssue {
                code: Code::RigBoneZeroLength.as_str().into(),
                message: format!("bone {} has zero length", quoted(name)),
                path: format!("/rigs/{}/bones/{name}", input.rig),
            });
        }
    }
    if let Err(err) = Rig::from_bones(&rig_data.bones) {
        issues.push(RigIssue {
            code: err.code.as_str().into(),
            message: err.message,
            path: err.path,
        });
    }

    let meshes_to_check: Vec<String> = match &input.mesh {
        Some(m) => vec![m.clone()],
        None => scene
            .skin_bindings
            .iter()
            .filter(|(_, b)| b.rig == input.rig)
            .map(|(mid, _)| mid.clone())
            .collect(),
    };

    for mesh_id in meshes_to_check {
        let Some(handle) = scene.mesh_assets.get(&mesh_id) else {
            return Err(mesh_not_found(&mesh_id));
        };
        let asset = handle.get()?;
        if let Some(binding) = scene.skin_bindings.get(&mesh_id) {
            if let Err(err) = check_binding_fresh(&mesh_id, asset, binding) {
                stale_bindings.push(mesh_id.clone());
                issues.push(RigIssue {
                    code: err.code.as_str().into(),
                    message: err.message,
                    path: err.path,
                });
            }
        }
        let (topo, _) = handle.topology()?;
        let groups = topology::vertex_groups(topo);
        let mut mesh_unbound = 0usize;
        let mut mesh_invalid_sums = 0usize;
        for v in topo.vertices() {
            let mut sum = 0.0;
            let mut has_pos = false;
            for g in &groups {
                if !rig_data.bones.contains_key(g) {
                    continue;
                }
                let w = topology::vertex_group_weight(topo, g, v).unwrap_or(0.0);
                if w > 0.0 {
                    has_pos = true;
                    sum += w;
                }
            }
            if !has_pos {
                mesh_unbound += 1;
            } else if (sum - 1.0).abs() > 1e-5 {
                mesh_invalid_sums += 1;
            }
        }
        unbound_vertices += mesh_unbound;
        invalid_weight_sums += mesh_invalid_sums;
        if mesh_unbound > 0 {
            issues.push(RigIssue {
                code: "rig.unbound_vertices".into(),
                message: format!(
                    "mesh {} has {mesh_unbound} unbound vertices",
                    quoted(&mesh_id)
                ),
                path: format!("/mesh_assets/{mesh_id}"),
            });
        }
        if mesh_invalid_sums > 0 {
            issues.push(RigIssue {
                code: "rig.weight_sum_invalid".into(),
                message: format!(
                    "mesh {} has {mesh_invalid_sums} vertices whose weight sum differs from 1.0",
                    quoted(&mesh_id)
                ),
                path: format!("/mesh_assets/{mesh_id}"),
            });
        }
    }

    let passed = issues.is_empty();
    Ok(ValidateResult {
        passed,
        rig: input.rig,
        mesh: input.mesh,
        bone_count: rig_data.bones.len(),
        unbound_vertices,
        invalid_weight_sums,
        stale_bindings,
        issues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::operation::Project;

    fn run(reg: &Registry, s: &Scene, op: &str, input: Value) -> (Scene, Value, Vec<Warning>) {
        let done = reg
            .run(op, input, Some(Project::of(s)))
            .unwrap_or_else(|e| panic!("{op} failed: {e}"));
        (
            done.scene.unwrap_or_else(|| s.clone()),
            done.result,
            done.warnings,
        )
    }

    fn err(reg: &Registry, s: &Scene, op: &str, input: Value) -> Code {
        reg.run(op, input, Some(Project::of(s)))
            .expect_err(&format!("{op} unexpectedly succeeded"))
            .code
    }

    fn registry() -> Registry {
        let mut r = Registry::new();
        formora_core::operations::register(&mut r).unwrap();
        crate::operations::register(&mut r).unwrap();
        r
    }

    #[test]
    fn rig_crud_errors_smooth_mirror_fallback_and_previous_time() {
        let reg = registry();
        let mut s = Scene::default();

        // Create & duplicate error & missing errors.
        (s, _, _) = run(&reg, &s, "rig.create", json!({"rig": "hero"}));
        assert_eq!(
            err(&reg, &s, "rig.create", json!({"rig": "hero"})),
            Code::RigExists
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.bone_remove",
                json!({"rig": "missing", "bone": "x"})
            ),
            Code::RigNotFound
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.bone_remove",
                json!({"rig": "hero", "bone": "missing"})
            ),
            Code::RigBoneNotFound
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.bone_set",
                json!({
                    "rig": "hero",
                    "bone": "b0",
                    "head": [0.0, 0.0, 0.0],
                    "tail": [0.0, 0.0, 1.0],
                    "roll": 0.1,
                    "roll_degrees": 5.0
                })
            ),
            Code::RigInvalidValue
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.bone_set",
            json!({"rig": "hero", "bone": "b0", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0], "roll_degrees": 15.0}),
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.bone_set",
            json!({"rig": "hero", "bone": "b1", "parent": "b0", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 2.0]}),
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.bone_set",
            json!({"rig": "hero", "bone": "b2", "parent": "b1", "head": [0.0, 0.0, 2.0], "tail": [0.0, 0.0, 3.0]}),
        );
        let (s2, rm, _) = run(
            &reg,
            &s,
            "rig.bone_remove",
            json!({"rig": "hero", "bone": "b1"}),
        );
        assert_eq!(rm["reparented"], json!(["b2"]));
        assert_eq!(s2.rigs["hero"].bones["b2"].parent.as_deref(), Some("b0"));

        // Biped template errors.
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.template",
                json!({"kind": "quadruped", "rig": "q", "mesh": "qm"})
            ),
            Code::RigInvalidValue
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.template",
                json!({"kind": "biped", "rig": "hero", "mesh": "body"})
            ),
            Code::RigExists
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.template",
                json!({"kind": "biped", "rig": "h2", "mesh": "body", "height": -1.0})
            ),
            Code::RigInvalidValue
        );

        // Build a template, bind, auto-weight, smooth, mirror, query all & errors.
        (s, _, _) = run(
            &reg,
            &s,
            "rig.template",
            json!({"kind": "biped", "rig": "bip", "mesh": "body", "height": 1.8}),
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.template",
                json!({"kind": "biped", "rig": "bip2", "mesh": "body"})
            ),
            Code::MeshExists
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.bind",
            json!({"rig": "bip", "mesh": "body", "method": "linear"}),
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.weights_auto",
                json!({"mesh": "body", "max_influences": 9})
            ),
            Code::RigInvalidValue
        );
        assert_eq!(
            err(&reg, &s, "rig.weights_auto", json!({"mesh": "missing"})),
            Code::RigNotFound
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.weights_auto",
            json!({"mesh": "body", "max_influences": 4}),
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.weights_edit",
            json!({"mesh": "body", "mode": "smooth", "iterations": 2, "factor": 0.5}),
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.weights_edit",
                json!({"mesh": "body", "mode": "smooth", "factor": 1.5})
            ),
            Code::RigInvalidValue
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.weights_edit",
                json!({"mesh": "body", "mode": "mirror"})
            ),
            Code::RigInvalidValue
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.weights_edit",
                json!({"mesh": "body", "mode": "mirror", "from": ".X"})
            ),
            Code::RigInvalidValue
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.weights_edit",
                json!({"mesh": "body", "mode": "mirror", "from": ".L", "axis": "w"})
            ),
            Code::RigInvalidValue
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.weights_edit",
            json!({"mesh": "body", "mode": "mirror", "from": ".R", "axis": "x"}),
        );

        // Pose set quaternion, identity cleanup, and errors.
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.pose_set",
                json!({"rig": "bip", "bones": {"no_bone": {"translation": [0, 0, 1]}}})
            ),
            Code::RigBoneNotFound
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.pose_set",
                json!({"rig": "bip", "bones": {"hips": {"rotation": [0, 0, 0, 1], "rotation_euler_degrees": [0, 0, 0]}}})
            ),
            Code::RigInvalidValue
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.pose_set",
                json!({"rig": "bip", "bones": {"hips": {"rotation": [0, 0, 0, 0]}}})
            ),
            Code::RigInvalidValue
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.pose_set",
            json!({"rig": "bip", "bones": {"hips": {"rotation": [0, 0, 0, 1], "translation": [0, 0, 0], "scale": [1, 1, 1]}}}),
        );
        assert!(s.rigs["bip"].pose.is_empty());

        // Query all + invalid select.
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.query",
                json!({"rig": "bip", "select": "nope"})
            ),
            Code::RigInvalidValue
        );
        let (_, q_all, _) = run(
            &reg,
            &s,
            "rig.query",
            json!({"rig": "bip", "mesh": "body", "select": "all"}),
        );
        assert!(q_all["bones"].is_object());
        assert!(q_all["weights"].is_object());
        assert!(q_all["vertices"].is_object());
        assert!(q_all["bounds"].is_array());

        // Validate clean biped (omitting mesh checks all bound meshes).
        let (_, v_ok, _) = run(&reg, &s, "rig.validate", json!({"rig": "bip"}));
        assert_eq!(v_ok["passed"], true);

        // Previous-time evaluation with driver targeting bone translation.
        (s, _, _) = run(
            &reg,
            &s,
            "scene.create",
            json!({"id": "drv_ctrl", "kind": "empty", "translation": [1.0, 0.0, 0.0]}),
        );
        (s, _, _) = run(
            &reg,
            &s,
            "anim.driver_set",
            json!({
                "target": "/rigs/bip/bones/hips/translation/0",
                "expression": "x",
                "variables": {"x": "/entities/drv_ctrl/translation/0"}
            }),
        );
        s.time_seconds = 1.0;
        s.previous_time_seconds = Some(0.0);
        let eval = reg.evaluate(&s).unwrap();
        assert!(eval.meshes["body"].previous_positions.is_some());

        // Unbound vertices and fallback warning on an occluded/isolated mesh.
        let mut isolated = MeshAsset::default();
        isolated.vertices.insert("v0".into(), [10.0, 10.0, 10.0]);
        isolated.vertices.insert("v1".into(), [10.1, 10.0, 10.0]);
        isolated.vertices.insert("v2".into(), [10.0, 10.1, 10.0]);
        isolated.triangles.insert(
            "t0".into(),
            formora_core::mesh::Triangle {
                vertices: ["v0".into(), "v1".into(), "v2".into()],
                uv_layers: BTreeMap::new(),
                corner_normals: None,
                corner_colors: None,
                material_slot: None,
            },
        );
        s.mesh_assets
            .insert("iso".into(), MeshHandle::from(isolated));
        let (_, v_bad, _) = run(
            &reg,
            &s,
            "rig.validate",
            json!({"rig": "bip", "mesh": "iso"}),
        );
        assert_eq!(v_bad["passed"], false);
        assert_eq!(v_bad["unbound_vertices"], 3);

        // Isolated vertex with no faces triggers rig.weights_fallback warning.
        let mut loose = MeshAsset::default();
        loose.vertices.insert("v0".into(), [5.0, 5.0, 5.0]);
        s.mesh_assets
            .insert("loose".into(), MeshHandle::from(loose));
        let (_s_fb, fb_res, warnings) = run(
            &reg,
            &s,
            "rig.weights_auto",
            json!({"mesh": "loose", "rig": "bip", "max_influences": 4}),
        );
        assert_eq!(fb_res["fallback_components"], json!([0]));
        assert!(
            warnings.iter().any(|w| w.code == Code::RigWeightsFallback),
            "expected rig.weights_fallback warning, got {warnings:?}"
        );
    }

    #[test]
    fn bone_limit_exceeded_at_1024_bones() {
        let reg = registry();
        let mut s = Scene::default();
        (s, _, _) = run(&reg, &s, "rig.create", json!({"rig": "big"}));
        let rig = s.rigs.get_mut("big").unwrap();
        for i in 0..MAX_BONES_PER_RIG {
            rig.bones.insert(
                format!("b{i:04}"),
                Bone {
                    parent: None,
                    head: [i as f64 * 0.1, 0.0, 0.0],
                    tail: [i as f64 * 0.1, 0.0, 1.0],
                    roll: 0.0,
                },
            );
        }
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.bone_set",
                json!({"rig": "big", "bone": "overflow", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]})
            ),
            Code::RigLimitExceeded
        );
    }

    #[test]
    fn extra_branches_drivers_scale_quat_validation_and_weights_errors() {
        let reg = registry();
        let mut s = Scene::default();
        (s, _, _) = run(
            &reg,
            &s,
            "rig.template",
            json!({"kind": "biped", "rig": "bip", "mesh": "body", "height": 1.8}),
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.bone_set",
            json!({"rig": "bip", "bone": "extra", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0], "roll": 0.25}),
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.bind",
                json!({"rig": "bip", "mesh": "absent"})
            ),
            Code::MeshNotFound
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.query",
                json!({"rig": "bip", "mesh": "absent"})
            ),
            Code::MeshNotFound
        );
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.weights_edit",
                json!({"mesh": "absent", "mode": "smooth"})
            ),
            Code::MeshNotFound
        );
        // weights_edit on mesh with no weight layers returns 0.
        let (_, sm0, _) = run(
            &reg,
            &s,
            "rig.weights_edit",
            json!({"mesh": "body", "mode": "smooth"}),
        );
        assert_eq!(sm0["vertices_modified"], 0);
        let (_, mir0, _) = run(
            &reg,
            &s,
            "rig.weights_edit",
            json!({"mesh": "body", "mode": "mirror", "from": ".L"}),
        );
        assert_eq!(mir0["vertices_modified"], 0);

        // Bind + auto weight + driver targeting scale & quat.
        (s, _, _) = run(
            &reg,
            &s,
            "rig.bind",
            json!({"rig": "bip", "mesh": "body", "method": "linear"}),
        );
        (s, _, _) = run(&reg, &s, "rig.weights_auto", json!({"mesh": "body"}));
        (s, _, _) = run(
            &reg,
            &s,
            "scene.create",
            json!({"id": "c1", "kind": "empty", "translation": [1.0, 0.0, 0.0]}),
        );
        (s, _, _) = run(
            &reg,
            &s,
            "anim.driver_set",
            json!({
                "target": "/rigs/bip/bones/hips/scale/0",
                "expression": "x",
                "variables": {"x": "/entities/c1/translation/0"}
            }),
        );
        (s, _, _) = run(
            &reg,
            &s,
            "anim.driver_set",
            json!({
                "target": "/rigs/bip/bones/hips/rotation/3",
                "expression": "x",
                "variables": {"x": "/entities/c1/translation/0"}
            }),
        );
        let eval = reg.evaluate(&s).unwrap();
        assert!(eval.meshes.contains_key("body"));

        // rig.validate reports invalid weight sums and zero-length bone.
        let mut s_bad_w = s.clone();
        s_bad_w.drivers.clear();
        let (mut bad_topo, bad_rest) = s_bad_w.mesh_assets["body"].topology().unwrap().clone();
        let first_v = bad_topo.vertices().next().unwrap();
        topology::set_vertex_group_weight(&mut bad_topo, "hips", first_v, 0.1).unwrap();
        s_bad_w
            .mesh_assets
            .insert("body".into(), MeshHandle::from_topology(bad_topo, bad_rest));
        let (_, vres, _) = run(
            &reg,
            &s_bad_w,
            "rig.validate",
            json!({"rig": "bip", "mesh": "body"}),
        );
        assert_eq!(vres["passed"], false);
        assert!(vres["invalid_weight_sums"].as_u64().unwrap() > 0);

        // weights_auto with empty rig fails cleanly.
        let mut s_empty_rig = s.clone();
        (s_empty_rig, _, _) = run(&reg, &s_empty_rig, "rig.create", json!({"rig": "empty"}));
        assert_eq!(
            err(
                &reg,
                &s_empty_rig,
                "rig.weights_auto",
                json!({"mesh": "body", "rig": "empty"})
            ),
            Code::RigInvalidValue
        );
        // Empty mesh bounds in rig.query return null.
        s_empty_rig
            .mesh_assets
            .insert("zero_m".into(), MeshHandle::from(MeshAsset::default()));
        let (_, qz, _) = run(
            &reg,
            &s_empty_rig,
            "rig.query",
            json!({"rig": "bip", "mesh": "zero_m", "select": "bounds"}),
        );
        assert!(qz["bounds"].is_null());

        // weights.rs degenerate segment/triangle helpers.
        let mut deg_mesh = topology::Mesh::from_faces(
            &[[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            &[[0_u32, 1, 2]],
        )
        .unwrap();
        let deg_rig = RigData {
            bones: BTreeMap::from([(
                "b0".into(),
                Bone {
                    parent: None,
                    head: [0.0, 0.0, 0.0],
                    tail: [0.0, 0.0, 0.0],
                    roll: 0.0,
                },
            )]),
            pose: BTreeMap::new(),
        };
        let out = weights::compute_auto_weights(&mut deg_mesh, &deg_rig, 4).unwrap();
        assert_eq!(out.vertices_weighted, 3);

        // Cover template EntityExists error, select filters in smooth/mirror, non-rig driver,
        // and non-finite scale / weights_edit on center vertex.
        (s_empty_rig, _, _) = run(
            &reg,
            &s_empty_rig,
            "scene.create",
            json!({"id": "taken_ent", "kind": "empty"}),
        );
        assert_eq!(
            err(
                &reg,
                &s_empty_rig,
                "rig.template",
                json!({"kind": "biped", "rig": "newrig", "mesh": "taken_ent"})
            ),
            Code::EntityExists
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.weights_edit",
            json!({"mesh": "body", "mode": "smooth", "select": ["v0"]}),
        );
        (s, _, _) = run(
            &reg,
            &s,
            "rig.weights_edit",
            json!({"mesh": "body", "mode": "mirror", "from": ".L", "select": ["v0"]}),
        );
        // Non-rig driver hits the `other` branch in has_rig_driver / apply_sampled_pose_overrides.
        let mut s_ent_drv = s.clone();
        s_ent_drv.drivers.clear();
        (s_ent_drv, _, _) = run(
            &reg,
            &s_ent_drv,
            "anim.driver_set",
            json!({
                "target": "/entities/c1/translation/2",
                "expression": "x",
                "variables": {"x": "/entities/c1/translation/0"}
            }),
        );
        let (_, _, _) = run(
            &reg,
            &s_ent_drv,
            "rig.query",
            json!({"rig": "bip", "mesh": "body", "select": "vertices", "time": 0.0}),
        );
        assert!(!has_rig_driver(&s_ent_drv, "bip"));
        // Calling apply_sampled_pose_overrides with non-bone pointer skips it cleanly.
        let _ = apply_sampled_pose_overrides(
            "bip",
            &s_ent_drv.rigs["bip"],
            &BTreeMap::from([
                ("/entities/c1/translation/2".into(), 5.0),
                ("/invalid".into(), 1.0),
            ]),
        );
        // Mirror bone name symmetry check.
        assert_eq!(weights::mirror_bone_name("arm.L"), "arm.R");
        assert_eq!(weights::mirror_bone_name("arm.R"), "arm.L");
        assert_eq!(weights::mirror_bone_name("spine"), "spine");
        // Cover rig.bone_set missing rig error and non-finite pose in deform.
        assert_eq!(
            err(
                &reg,
                &s,
                "rig.bone_set",
                json!({"rig": "absent", "bone": "b", "head": [0, 0, 0], "tail": [0, 0, 1]})
            ),
            Code::RigNotFound
        );
        let mut s_bad_bind = s.clone();
        let bad_mat = DMat4::from_scale(DVec3::splat(1e308));
        let (topo_b, _) = s_bad_bind.mesh_assets["body"].topology().unwrap();
        let asset_b = s_bad_bind.mesh_assets["body"].get().unwrap();
        let names_b: Vec<String> = s_bad_bind.rigs["bip"].bones.keys().cloned().collect();
        let mats_b = vec![bad_mat; names_b.len()];
        assert_eq!(
            deform_mesh_positions(
                asset_b,
                topo_b,
                &s_bad_bind.skin_bindings["body"],
                &names_b,
                &mats_b
            )
            .unwrap_err()
            .code,
            Code::RigInvalidValue
        );
        s_bad_bind.drivers.clear();
        s_bad_bind.skin_bindings.clear();
        s_bad_bind.rigs.clear();
        assert_eq!(
            err(
                &reg,
                &s_bad_bind,
                "rig.bind",
                json!({"rig": "bip", "mesh": "body"})
            ),
            Code::RigNotFound
        );

        // Cover find_bone_referrers with action + driver (target and variable) and scene.in_use.
        let mut s_ref = s.clone();
        s_ref.drivers.clear();
        (s_ref, _, _) = run(
            &reg,
            &s_ref,
            "anim.action_create",
            json!({"action": "a1", "fps": 30, "start": 0.0, "end": 1.0, "loop": false}),
        );
        (s_ref, _, _) = run(
            &reg,
            &s_ref,
            "anim.key_set",
            json!({
                "action": "a1",
                "target": "/rigs/bip/bones/neck/translation/0",
                "keys": [{"time": 0.0, "value": 0.0}]
            }),
        );
        (s_ref, _, _) = run(
            &reg,
            &s_ref,
            "anim.driver_set",
            json!({
                "target": "/rigs/bip/bones/neck/scale/0",
                "expression": "x + 1.0",
                "variables": {"x": "/rigs/bip/bones/neck/translation/0"}
            }),
        );
        assert_eq!(
            err(
                &reg,
                &s_ref,
                "rig.bone_remove",
                json!({"rig": "bip", "bone": "neck"})
            ),
            Code::SceneInUse
        );
        let refs = find_bone_referrers(&s_ref, "bip", "neck");
        assert_eq!(refs.len(), 2);
        // Non-matching driver and action do not reference unrelated bones.
        assert!(find_bone_referrers(&s_ref, "bip", "hips").is_empty());
    }
}
