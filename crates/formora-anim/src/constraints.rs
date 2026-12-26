//! Deterministic bone/entity constraints, analytical 2-bone IK, Aristidou & Lasenby (2011)
//! FABRIK multi-bone IK, `Stage::Constraint` evaluation, and `constraint.*` / `rig.match_pose`
//! operations. See `docs/constraints.md`.
use crate::eval::sample_scene;
use formora_core::anim::{PropertyTarget, parse_target};
use formora_core::constraints::{
    Constraint, ConstraintAxis, ConstraintOwner, ConstraintParams, ConstraintSpace,
    ConstraintTarget, DEFAULT_IK_MAX_ITERATIONS, DEFAULT_IK_TOLERANCE, MAX_CONSTRAINTS_PER_SCENE,
    MAX_IK_ITERATIONS, default_axes, default_identity_mat4, default_influence, resolve_ik_chain,
    topological_owner_order,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::{EvaluatedScene, Evaluator, Stage};
use formora_core::motion::{BonePose, Rig, RigData, euler_degrees_to_quat, quat_to_euler_degrees};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{Scene, check_new_id};
use formora_core::transforms::{local_matrix as entity_local_matrix, parents_first};
use glam::{DMat3, DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_QUERY_LIMIT: usize = 100;
const MAX_QUERY_LIMIT: usize = 1000;

/// Output of a pure-Rust IK solver (`solve_two_bone_ik` or `solve_fabrik`).
#[derive(Debug, Clone, PartialEq)]
pub struct IkSolveResult {
    /// Solved joint positions `[root, ..., effector]` in world metres.
    pub joints: Vec<DVec3>,
    /// Final Euclidean distance between solved effector and target (metres).
    pub residual_error: f64,
    /// Number of solver iterations performed (`1` for analytical 2-bone IK).
    pub iterations: usize,
    /// Remaining distance when the target lies outside chain reach; `None` if reachable.
    pub unreachable_distance: Option<f64>,
}

/// Exact analytical 2-bone law-of-cosines IK solver (original MIT implementation).
///
/// Keeps `root` fixed, preserves bone lengths `|mid - root|` and `|eff - mid|`, and uses
/// optional `pole` (plus `pole_angle_radians` rotation around `root -> target`) to choose the
/// bend plane. Straightens/folds cleanly and reports `unreachable_distance` when unreachable.
pub fn solve_two_bone_ik(
    root: DVec3,
    mid: DVec3,
    eff: DVec3,
    target: DVec3,
    pole: Option<DVec3>,
    pole_angle_radians: f64,
) -> IkSolveResult {
    let l1 = (mid - root).length();
    let l2 = (eff - mid).length();
    let to_target = target - root;
    let d = to_target.length();
    if d <= 1e-12 {
        let dir = (mid - root).normalize_or(DVec3::Z);
        let new_mid = root + dir * l1;
        let new_eff = new_mid + (eff - mid).normalize_or(-dir) * l2;
        return IkSolveResult {
            joints: vec![root, new_mid, new_eff],
            residual_error: (new_eff - target).length(),
            iterations: 1,
            unreachable_distance: None,
        };
    }
    let u = to_target / d;
    let max_reach = l1 + l2;
    let min_reach = libm::fabs(l1 - l2);

    if d >= max_reach - 1e-12 {
        let new_mid = root + u * l1;
        let new_eff = new_mid + u * l2;
        let unreach = (d > max_reach + 1e-12).then_some(d - max_reach);
        return IkSolveResult {
            joints: vec![root, new_mid, new_eff],
            residual_error: (new_eff - target).length(),
            iterations: 1,
            unreachable_distance: unreach,
        };
    }
    if d < min_reach - 1e-12 {
        let new_mid = root + u * l1;
        let new_eff = new_mid - u * l2;
        return IkSolveResult {
            joints: vec![root, new_mid, new_eff],
            residual_error: (new_eff - target).length(),
            iterations: 1,
            unreachable_distance: Some(min_reach - d),
        };
    }

    let cos_alpha = ((l1 * l1 + d * d - l2 * l2) / (2.0 * l1 * d)).clamp(-1.0, 1.0);
    let sin_alpha = libm::sqrt((1.0 - cos_alpha * cos_alpha).max(0.0));
    let mut bend = choose_bend_axis(root, mid, u, pole);
    if libm::fabs(pole_angle_radians) > 0.0 {
        let c = libm::cos(pole_angle_radians);
        let s = libm::sin(pole_angle_radians);
        bend = (bend * c + u.cross(bend) * s).normalize_or(bend);
    }
    let new_mid = root + u * (l1 * cos_alpha) + bend * (l1 * sin_alpha);
    let eff_dir = (target - new_mid).normalize_or(u);
    let new_eff = new_mid + eff_dir * l2;
    IkSolveResult {
        joints: vec![root, new_mid, new_eff],
        residual_error: (new_eff - target).length(),
        iterations: 1,
        unreachable_distance: None,
    }
}

fn choose_bend_axis(root: DVec3, mid: DVec3, u: DVec3, pole: Option<DVec3>) -> DVec3 {
    if let Some(p) = pole {
        let raw = p - root;
        let proj = raw - u * raw.dot(u);
        if proj.length_squared() > 1e-18 {
            return proj.normalize();
        }
    }
    let fk_raw = mid - root;
    let fk_proj = fk_raw - u * fk_raw.dot(u);
    if fk_proj.length_squared() > 1e-18 {
        return fk_proj.normalize();
    }
    let fallback_hint = if libm::fabs(u.y) < 0.999 {
        DVec3::Y
    } else {
        DVec3::X
    };
    (fallback_hint - u * fallback_hint.dot(u)).normalize()
}

/// Aristidou & Lasenby (2011) FABRIK iterative IK solver for multi-bone chains.
///
/// Keeps `joints[0]` fixed at its root position and preserves every segment length `lengths[i]`
/// across backward and forward reaching passes until `residual_error <= tolerance` or
/// `max_iterations` is reached.
pub fn solve_fabrik(
    joints: &[DVec3],
    lengths: &[f64],
    target: DVec3,
    pole: Option<DVec3>,
    tolerance: f64,
    max_iterations: usize,
) -> IkSolveResult {
    let n = lengths.len();
    if n == 0 || joints.len() != n + 1 {
        return IkSolveResult {
            joints: joints.to_vec(),
            residual_error: joints.last().map_or(0.0, |eff| (*eff - target).length()),
            iterations: 0,
            unreachable_distance: None,
        };
    }
    let root = joints[0];
    let total_len: f64 = lengths.iter().sum();
    let to_target = target - root;
    let dist = to_target.length();
    let u = to_target.normalize_or(DVec3::Z);

    let mut out = joints.to_vec();
    if dist >= total_len - 1e-12 {
        out[0] = root;
        for i in 0..n {
            out[i + 1] = out[i] + u * lengths[i];
        }
        let unreach = (dist > total_len + 1e-12).then_some(dist - total_len);
        return IkSolveResult {
            joints: out,
            residual_error: (root + u * total_len - target).length(),
            iterations: 1,
            unreachable_distance: unreach,
        };
    }

    // If the chain starts collinear with root->target, nudge interior joints gently toward the
    // bend axis so FABRIK escapes the straight-line singular configuration immediately.
    let bend_axis = choose_bend_axis(root, joints[n / 2], u, pole);
    let max_off_axis = out[1..n]
        .iter()
        .map(|p| {
            let v = *p - root;
            (v - u * v.dot(u)).length()
        })
        .fold(0.0_f64, f64::max);
    if max_off_axis < 1e-6 * total_len.max(1.0) {
        let mid_idx = n / 2;
        for (i, joint) in out.iter_mut().enumerate().take(n).skip(1) {
            let t = 1.0 - (i as f64 - mid_idx as f64).abs() / (n as f64 * 0.5).max(1.0);
            *joint += bend_axis * (0.05 * total_len * t.max(0.1));
        }
    }

    let mut iterations = 0usize;
    let max_iter = max_iterations.max(1);
    while iterations < max_iter {
        if (out[n] - target).length() <= tolerance {
            break;
        }
        iterations += 1;
        // Backward reaching: effector -> root.
        out[n] = target;
        for i in (0..n).rev() {
            let seg = out[i] - out[i + 1];
            let seg_len = seg.length();
            let dir = if seg_len > 1e-15 { seg / seg_len } else { -u };
            out[i] = out[i + 1] + dir * lengths[i];
        }
        // Forward reaching: root -> effector.
        out[0] = root;
        for i in 0..n {
            let seg = out[i + 1] - out[i];
            let seg_len = seg.length();
            let dir = if seg_len > 1e-15 { seg / seg_len } else { u };
            out[i + 1] = out[i] + dir * lengths[i];
        }
    }

    IkSolveResult {
        residual_error: (out[n] - target).length(),
        joints: out,
        iterations,
        unreachable_distance: None,
    }
}

/// Returns the canonical `Stage::Constraint` evaluator registered with core.
pub fn evaluator() -> Evaluator {
    Evaluator {
        stage: Stage::Constraint,
        name: "constraint",
        run: evaluate_scene,
    }
}

/// Registers `Stage::Constraint`, `constraint.*` (4 ops), and `rig.match_pose`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.add_evaluator(evaluator())?;

    let setup_rig = || {
        (
            "rig.template",
            json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
        )
    };
    let setup_target = || {
        (
            "scene.create",
            json!({"id": "foot_target", "kind": "empty", "translation": [0.1, 0.0, 0.2]}),
        )
    };
    let add_ik = || {
        (
            "constraint.add",
            json!({
                "id": "ik_leg_l",
                "rig": "hero",
                "bone": "shin.L",
                "type": "ik",
                "chain_length": 2,
                "target": "foot_target",
                "influence": 1.0
            }),
        )
    };

    for operation in [
        Operation::edit(
            "constraint.add",
            "Add an IK or transform constraint to a rig bone or scene entity",
            add_op,
        )
        .example_after(
            [setup_rig(), setup_target()],
            json!({
                "id": "ik_leg_l",
                "rig": "hero",
                "bone": "shin.L",
                "type": "ik",
                "chain_length": 2,
                "target": "foot_target",
                "influence": 1.0
            }),
        ),
        Operation::edit(
            "constraint.set",
            "Update constraint parameters, influence, enabled flag, or stack index",
            set_op,
        )
        .example_after(
            [setup_rig(), setup_target(), add_ik()],
            json!({"constraint": "ik_leg_l", "influence": 0.5}),
        ),
        Operation::edit(
            "constraint.remove",
            "Remove a constraint (fails with scene.in_use if animated or driven)",
            remove_op,
        )
        .example_after(
            [setup_rig(), setup_target(), add_ik()],
            json!({"constraint": "ik_leg_l"}),
        ),
        Operation::query(
            "constraint.query",
            "Query constraint stack, evaluated world transforms, IK residual errors, and warnings",
            query_op,
        )
        .example_after(
            [setup_rig(), setup_target(), add_ik()],
            json!({"rig": "hero"}),
        ),
        Operation::edit(
            "rig.match_pose",
            "Match an IK constraint result into FK local bone rotations (--to fk) or move the target to the FK tail (--to ik)",
            match_pose_op,
        )
        .example_after(
            [setup_rig(), setup_target(), add_ik()],
            json!({"rig": "hero", "constraint": "ik_leg_l", "to": "fk"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- Transform decomposition & swing helpers ----

fn decompose_trs(mat: DMat4) -> (DVec3, DQuat, DVec3) {
    let translation = mat.w_axis.truncate();
    let cx = mat.x_axis.truncate();
    let cy = mat.y_axis.truncate();
    let cz = mat.z_axis.truncate();
    let sx = cx.length().max(1e-12);
    let sy = cy.length().max(1e-12);
    let sz = cz.length().max(1e-12);
    let rot_mat = DMat3::from_cols(cx / sx, cy / sy, cz / sz);
    let mut scale = DVec3::new(sx, sy, sz);
    let rot_mat = if rot_mat.determinant() < 0.0 {
        scale.x = -scale.x;
        DMat3::from_cols(-cx / sx, cy / sy, cz / sz)
    } else {
        rot_mat
    };
    let rotation = DQuat::from_mat3(&rot_mat).normalize();
    (translation, rotation, scale)
}

fn compose_trs(translation: DVec3, rotation: DQuat, scale: DVec3) -> DMat4 {
    DMat4::from_scale_rotation_translation(scale, rotation.normalize(), translation)
}

fn blend_world(fk: DMat4, constrained: DMat4, influence: f64) -> DMat4 {
    let t = influence.clamp(0.0, 1.0);
    if t <= 0.0 {
        return fk;
    }
    if t >= 1.0 {
        return constrained;
    }
    let (ft, fr, fs) = decompose_trs(fk);
    let (ct, cr, cs) = decompose_trs(constrained);
    let cr_aligned = if fr.dot(cr) < 0.0 { -cr } else { cr };
    compose_trs(
        ft.lerp(ct, t),
        fr.slerp(cr_aligned, t).normalize(),
        fs.lerp(cs, t),
    )
}

fn rotation_arc_deterministic(from: DVec3, to: DVec3, fallback_axis: DVec3) -> DQuat {
    let a = from.normalize_or(DVec3::Y);
    let b = to.normalize_or(a);
    let d = a.dot(b);
    if d >= 1.0 - 1e-14 {
        return DQuat::IDENTITY;
    }
    if d <= -1.0 + 1e-12 {
        let proj = fallback_axis - a * fallback_axis.dot(a);
        let axis = if proj.length_squared() > 1e-18 {
            proj.normalize()
        } else {
            let h = if libm::fabs(a.x) < 0.9 {
                DVec3::X
            } else {
                DVec3::Z
            };
            (h - a * h.dot(a)).normalize()
        };
        return DQuat::from_axis_angle(axis, std::f64::consts::PI);
    }
    DQuat::from_rotation_arc(a, b)
}

fn rotate_bone_world(old_world: DMat4, new_head: DVec3, old_dir: DVec3, new_dir: DVec3) -> DMat4 {
    let (_, old_rot, scale) = decompose_trs(old_world);
    let fallback = old_world.x_axis.truncate().normalize_or(DVec3::X);
    let swing = rotation_arc_deterministic(old_dir, new_dir, fallback);
    let new_rot = (swing * old_rot).normalize();
    compose_trs(new_head, new_rot, scale)
}

// ---- Shared deterministic scene + constraint evaluator ----

pub struct RigRuntimeState {
    pub compiled: Rig,
    pub names: Vec<String>,
    pub name_to_idx: BTreeMap<String, usize>,
    pub fk_locals: Vec<DMat4>,
    pub world_matrices: Vec<DMat4>,
    pub lengths: Vec<f64>,
    parents: Vec<Option<usize>>,
}

impl RigRuntimeState {
    fn from_rig(rig_id: &str, rig_data: &RigData, sampled: &BTreeMap<String, f64>) -> Result<Self> {
        let (compiled, names) = Rig::from_bones(&rig_data.bones)?;
        let name_to_idx: BTreeMap<String, usize> = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i))
            .collect();
        let mut pose_map = rig_data.pose.clone();
        let mut euler_touched: BTreeMap<String, [f64; 3]> = BTreeMap::new();
        let mut quat_touched: BTreeMap<String, [f64; 4]> = BTreeMap::new();
        for (ptr, &val) in sampled {
            match parse_target(ptr) {
                Some(PropertyTarget::RigBoneTranslation { rig, bone, axis }) if rig == rig_id => {
                    if rig_data.bones.contains_key(&bone) {
                        pose_map.entry(bone).or_default().translation[axis] = val;
                    }
                }
                Some(PropertyTarget::RigBoneScale { rig, bone, axis }) if rig == rig_id => {
                    if rig_data.bones.contains_key(&bone) {
                        pose_map.entry(bone).or_default().scale[axis] = val;
                    }
                }
                Some(PropertyTarget::RigBoneRotationQuat {
                    rig,
                    bone,
                    component,
                }) if rig == rig_id => {
                    if rig_data.bones.contains_key(&bone) {
                        let base = pose_map
                            .get(&bone)
                            .map_or([0.0, 0.0, 0.0, 1.0], |p| p.rotation);
                        quat_touched.entry(bone).or_insert(base)[component] = val;
                    }
                }
                Some(PropertyTarget::RigBoneRotationEulerDegrees { rig, bone, axis })
                    if rig == rig_id =>
                {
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
        let mut fk_locals = Vec::with_capacity(names.len());
        let mut lengths = Vec::with_capacity(names.len());
        let mut parents = Vec::with_capacity(names.len());
        for name in &names {
            let mat = match pose_map.get(name) {
                Some(p) => p.local_matrix()?,
                None => DMat4::IDENTITY,
            };
            fk_locals.push(mat);
            let bone = &rig_data.bones[name];
            lengths.push(bone.length());
            parents.push(
                bone.parent
                    .as_ref()
                    .and_then(|p| name_to_idx.get(p).copied()),
            );
        }
        let world_matrices = compiled.posed_world_matrices_f64(&fk_locals)?;
        Ok(Self {
            compiled,
            names,
            name_to_idx,
            fk_locals,
            world_matrices,
            lengths,
            parents,
        })
    }

    fn set_world_and_propagate(&mut self, idx: usize, new_world: DMat4) {
        let parent_world = self.parents[idx].map_or(DMat4::IDENTITY, |p| self.world_matrices[p]);
        let eff_local = parent_world.inverse() * new_world;
        self.fk_locals[idx] = self.compiled.rest_local_matrices()[idx].inverse() * eff_local;
        self.world_matrices[idx] = new_world;
        // Recompute descendants in topological order.
        for &node in self.compiled.order() {
            let eff = self.compiled.rest_local_matrices()[node] * self.fk_locals[node];
            self.world_matrices[node] =
                self.parents[node].map_or(eff, |p| self.world_matrices[p] * eff);
        }
    }

    fn tail_world(&self, idx: usize) -> DVec3 {
        let m = self.world_matrices[idx];
        m.w_axis.truncate() + m.y_axis.truncate().normalize_or(DVec3::Y) * self.lengths[idx]
    }
}

/// Complete output of evaluating all scene constraints at one time step.
pub struct ConstraintEvalOutput {
    pub entity_worlds: BTreeMap<String, DMat4>,
    pub entity_locals: BTreeMap<String, DMat4>,
    pub rigs: BTreeMap<String, RigRuntimeState>,
    pub ik_errors: BTreeMap<String, f64>,
    pub ik_iterations: BTreeMap<String, usize>,
    pub warnings: Vec<Warning>,
}

fn entity_worlds_from_sampled(
    scene: &Scene,
    sampled: &BTreeMap<String, f64>,
) -> Result<(BTreeMap<String, DMat4>, BTreeMap<String, DMat4>)> {
    let order =
        parents_first(&scene.entities).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
    let mut locals = BTreeMap::new();
    let mut worlds = BTreeMap::new();
    for id in order {
        let entity = &scene.entities[id];
        let mut transform = entity.transform.clone();
        let mut euler_touched: Option<[f64; 3]> = None;
        let mut quat_touched: Option<[f64; 4]> = None;
        for (ptr, &val) in sampled {
            match parse_target(ptr) {
                Some(PropertyTarget::EntityTranslation { id: eid, axis }) if eid == id => {
                    transform.translation[axis] = val;
                }
                Some(PropertyTarget::EntityScale { id: eid, axis }) if eid == id => {
                    transform.scale[axis] = val;
                }
                Some(PropertyTarget::EntityRotationQuat { id: eid, component }) if eid == id => {
                    let base = transform.rotation.quaternion().to_array();
                    quat_touched.get_or_insert(base)[component] = val;
                }
                Some(PropertyTarget::EntityRotationEulerDegrees { id: eid, axis }) if eid == id => {
                    let base = quat_to_euler_degrees(transform.rotation.quaternion().to_array());
                    euler_touched.get_or_insert(base)[axis] = val;
                }
                _ => {}
            }
        }
        if let Some(q) = quat_touched {
            let dq = DQuat::from_array(q).normalize();
            transform.rotation =
                formora_core::transforms::TransformRotation::Quaternion(dq.to_array());
        }
        if let Some(deg) = euler_touched {
            let dq = euler_degrees_to_quat(deg);
            transform.rotation =
                formora_core::transforms::TransformRotation::Quaternion(dq.to_array());
        }
        let local = entity_local_matrix(&transform)
            .map_err(|e| Error::new(Code::SceneInvalid, "", format!("entity {id}: {e}")))?;
        let world = entity.parent.as_ref().map_or(local, |p| worlds[p] * local);
        locals.insert(id.to_owned(), local);
        worlds.insert(id.to_owned(), world);
    }
    Ok((worlds, locals))
}

fn target_world_matrix(
    target: &ConstraintTarget,
    entity_worlds: &BTreeMap<String, DMat4>,
    rigs: &BTreeMap<String, RigRuntimeState>,
) -> Result<DMat4> {
    match target {
        ConstraintTarget::Entity { id } => entity_worlds.get(id).copied().ok_or_else(|| {
            Error::new(
                Code::ConstraintTargetNotFound,
                "/target",
                format!("target entity {} does not exist", quoted(id)),
            )
        }),
        ConstraintTarget::Bone { rig, bone } => {
            let r = rigs.get(rig).ok_or_else(|| {
                Error::new(
                    Code::ConstraintTargetNotFound,
                    "/target",
                    format!("target rig {} does not exist", quoted(rig)),
                )
            })?;
            let &idx = r.name_to_idx.get(bone).ok_or_else(|| {
                Error::new(
                    Code::ConstraintTargetNotFound,
                    "/target",
                    format!(
                        "target bone {} does not exist in rig {}",
                        quoted(bone),
                        quoted(rig)
                    ),
                )
            })?;
            Ok(r.world_matrices[idx])
        }
    }
}

fn owner_world_matrix(
    owner: &ConstraintOwner,
    entity_worlds: &BTreeMap<String, DMat4>,
    rigs: &BTreeMap<String, RigRuntimeState>,
) -> DMat4 {
    match owner {
        ConstraintOwner::Entity { entity } => entity_worlds[entity],
        ConstraintOwner::Bone { rig, bone } => {
            let r = &rigs[rig];
            r.world_matrices[r.name_to_idx[bone]]
        }
    }
}

fn owner_parent_world(
    scene: &Scene,
    owner: &ConstraintOwner,
    entity_worlds: &BTreeMap<String, DMat4>,
    rigs: &BTreeMap<String, RigRuntimeState>,
) -> DMat4 {
    match owner {
        ConstraintOwner::Entity { entity } => scene.entities[entity]
            .parent
            .as_ref()
            .map_or(DMat4::IDENTITY, |p| entity_worlds[p]),
        ConstraintOwner::Bone { rig, bone } => {
            let r = &rigs[rig];
            let idx = r.name_to_idx[bone];
            r.parents[idx].map_or(DMat4::IDENTITY, |p| r.world_matrices[p])
        }
    }
}

fn apply_owner_world(
    scene: &Scene,
    owner: &ConstraintOwner,
    new_world: DMat4,
    entity_worlds: &mut BTreeMap<String, DMat4>,
    entity_locals: &mut BTreeMap<String, DMat4>,
    rigs: &mut BTreeMap<String, RigRuntimeState>,
) {
    match owner {
        ConstraintOwner::Entity { entity } => {
            let parent_world = scene.entities[entity]
                .parent
                .as_ref()
                .map_or(DMat4::IDENTITY, |p| entity_worlds[p]);
            entity_locals.insert(entity.clone(), parent_world.inverse() * new_world);
            entity_worlds.insert(entity.clone(), new_world);
            // Propagate to descendants in parent-before-child order.
            if let Ok(order) = parents_first(&scene.entities) {
                for id in order {
                    if let Some(p) = &scene.entities[id].parent {
                        let w = entity_worlds[p] * entity_locals[id];
                        entity_worlds.insert(id.to_owned(), w);
                    }
                }
            }
        }
        ConstraintOwner::Bone { rig, bone } => {
            let r = rigs.get_mut(rig).expect("rig exists");
            let idx = r.name_to_idx[bone];
            r.set_world_and_propagate(idx, new_world);
        }
    }
}

fn aim_rotation(
    pos: DVec3,
    target_pos: DVec3,
    aim_axis: ConstraintAxis,
    up_axis: ConstraintAxis,
) -> Option<DQuat> {
    let dir = target_pos - pos;
    if dir.length_squared() <= 1e-18 {
        return None;
    }
    let aim_world = dir.normalize();
    let up_hint = if libm::fabs(aim_world.dot(DVec3::Z)) < 0.999 {
        DVec3::Z
    } else {
        DVec3::Y
    };
    let right_world = aim_world.cross(up_hint).normalize();
    let ortho_up_world = right_world.cross(aim_world).normalize();

    let a_local = DVec3::from_array(aim_axis.vector());
    let u_local = DVec3::from_array(up_axis.vector());
    let r_local = a_local.cross(u_local).normalize();
    let local_basis = DMat3::from_cols(a_local, u_local, r_local);
    let world_basis = DMat3::from_cols(aim_world, ortho_up_world, right_world);
    let rot_mat = world_basis * local_basis.transpose();
    Some(DQuat::from_mat3(&rot_mat).normalize())
}

fn mask_euler_clamp(
    euler_deg: [f64; 3],
    min_deg: &[Option<f64>; 3],
    max_deg: &[Option<f64>; 3],
) -> [f64; 3] {
    let mut out = euler_deg;
    for i in 0..3 {
        if let Some(lo) = min_deg[i] {
            if out[i] < lo {
                out[i] = lo;
            }
        }
        if let Some(hi) = max_deg[i] {
            if out[i] > hi {
                out[i] = hi;
            }
        }
    }
    out
}

/// Evaluates all authored constraints (and any `#159` drivers targeting entity/bone transforms or
/// `/constraints/<id>/influence`) at `time` in deterministic topological order.
pub fn evaluate_all_constraints(scene: &Scene, time: f64) -> Result<ConstraintEvalOutput> {
    let sampled = if !scene.drivers.is_empty() {
        sample_scene(scene, None, time)?
    } else {
        BTreeMap::new()
    };
    let (mut entity_worlds, mut entity_locals) = entity_worlds_from_sampled(scene, &sampled)?;
    let mut rigs = BTreeMap::new();
    for (rig_id, rig_data) in &scene.rigs {
        rigs.insert(
            rig_id.clone(),
            RigRuntimeState::from_rig(rig_id, rig_data, &sampled)?,
        );
    }

    let mut ik_errors = BTreeMap::new();
    let mut ik_iterations = BTreeMap::new();
    let mut warnings = Vec::new();

    if scene.constraints.is_empty() {
        return Ok(ConstraintEvalOutput {
            entity_worlds,
            entity_locals,
            rigs,
            ik_errors,
            ik_iterations,
            warnings,
        });
    }

    let owner_order = topological_owner_order(scene, &scene.constraints)?;
    let mut by_owner: BTreeMap<ConstraintOwner, Vec<(&String, &Constraint)>> = BTreeMap::new();
    for (id, c) in &scene.constraints {
        by_owner.entry(c.owner.clone()).or_default().push((id, c));
    }
    for list in by_owner.values_mut() {
        list.sort_by(|(id_a, a), (id_b, b)| a.order.cmp(&b.order).then_with(|| id_a.cmp(id_b)));
    }

    for owner in owner_order {
        let Some(stack) = by_owner.get(&owner) else {
            continue;
        };
        for &(cid, constraint) in stack {
            if !constraint.enabled {
                continue;
            }
            let inf_ptr = format!("/constraints/{cid}/influence");
            let influence = sampled
                .get(&inf_ptr)
                .copied()
                .unwrap_or(constraint.influence)
                .clamp(0.0, 1.0);

            match &constraint.params {
                ConstraintParams::Ik {
                    target,
                    pole,
                    pole_angle_degrees,
                    chain_length,
                    tolerance,
                    max_iterations,
                } => {
                    let ConstraintOwner::Bone { rig, bone } = &constraint.owner else {
                        continue;
                    };
                    let chain_names = resolve_ik_chain(scene, rig, bone, *chain_length)?;
                    let target_pos = target_world_matrix(target, &entity_worlds, &rigs)?
                        .w_axis
                        .truncate();
                    let pole_pos = match pole {
                        Some(p) => Some(
                            target_world_matrix(p, &entity_worlds, &rigs)?
                                .w_axis
                                .truncate(),
                        ),
                        None => None,
                    };
                    let rig_state = &rigs[rig];
                    let chain_indices: Vec<usize> = chain_names
                        .iter()
                        .map(|n| rig_state.name_to_idx[n])
                        .collect();
                    let fk_worlds: Vec<DMat4> = chain_indices
                        .iter()
                        .map(|&i| rig_state.world_matrices[i])
                        .collect();

                    let mut joints: Vec<DVec3> = chain_indices
                        .iter()
                        .map(|&i| rig_state.world_matrices[i].w_axis.truncate())
                        .collect();
                    let tip_idx = *chain_indices.last().expect("chain non-empty");
                    joints.push(rig_state.tail_world(tip_idx));

                    let lengths: Vec<f64> = (0..chain_indices.len())
                        .map(|k| (joints[k + 1] - joints[k]).length())
                        .collect();

                    let solve = match chain_indices.len() {
                        1 => {
                            let root = joints[0];
                            let l = lengths[0];
                            let dir = (target_pos - root).normalize_or(
                                rig_state.world_matrices[tip_idx]
                                    .y_axis
                                    .truncate()
                                    .normalize_or(DVec3::Y),
                            );
                            let eff = root + dir * l;
                            let d = (target_pos - root).length();
                            let unreach = (d > l + 1e-12).then_some(d - l);
                            IkSolveResult {
                                joints: vec![root, eff],
                                residual_error: (eff - target_pos).length(),
                                iterations: 1,
                                unreachable_distance: unreach,
                            }
                        }
                        2 => solve_two_bone_ik(
                            joints[0],
                            joints[1],
                            joints[2],
                            target_pos,
                            pole_pos,
                            pole_angle_degrees * (std::f64::consts::PI / 180.0),
                        ),
                        _ => solve_fabrik(
                            &joints,
                            &lengths,
                            target_pos,
                            pole_pos,
                            *tolerance,
                            *max_iterations,
                        ),
                    };

                    if let Some(rem) = solve.unreachable_distance {
                        warnings.push(Warning {
                            code: Code::AnimIkUnreachable,
                            message: format!(
                                "IK constraint {} target is unreachable by {rem:.6} m; chain straightened toward target",
                                quoted(cid)
                            ),
                            path: format!("/constraints/{cid}/target"),
                        });
                    }

                    // Record residual error for the evaluated pose (or IK solution).
                    if influence <= 0.0 {
                        ik_errors.insert(
                            cid.clone(),
                            (joints[chain_indices.len()] - target_pos).length(),
                        );
                        ik_iterations.insert(cid.clone(), solve.iterations);
                        continue;
                    }

                    let r_mut = rigs.get_mut(rig).expect("rig exists");
                    for k in 0..chain_indices.len() {
                        let idx = chain_indices[k];
                        let old_dir = (joints[k + 1] - joints[k]).normalize_or(DVec3::Y);
                        let new_dir = (solve.joints[k + 1] - solve.joints[k]).normalize_or(old_dir);
                        let ik_world =
                            rotate_bone_world(fk_worlds[k], solve.joints[k], old_dir, new_dir);
                        // Keep every bone head connected to its parent's propagated tail across
                        // all influence values in (0, 1] by blending rotations parent-to-child.
                        let (fk_t, fk_r, fk_s) = decompose_trs(fk_worlds[k]);
                        let (_, ik_r, _) = decompose_trs(ik_world);
                        let ik_r_aligned = if fk_r.dot(ik_r) < 0.0 { -ik_r } else { ik_r };
                        let blended_rot = fk_r.slerp(ik_r_aligned, influence).normalize();
                        let new_head = if k == 0 {
                            fk_t
                        } else {
                            r_mut.world_matrices[idx].w_axis.truncate()
                        };
                        r_mut
                            .set_world_and_propagate(idx, compose_trs(new_head, blended_rot, fk_s));
                    }
                    let final_eff = r_mut.tail_world(tip_idx);
                    ik_errors.insert(cid.clone(), (final_eff - target_pos).length());
                    ik_iterations.insert(cid.clone(), solve.iterations);
                }
                ConstraintParams::CopyLocation {
                    target,
                    axes,
                    offset,
                } => {
                    if influence <= 0.0 {
                        continue;
                    }
                    let src = target_world_matrix(target, &entity_worlds, &rigs)?;
                    let fk = owner_world_matrix(&owner, &entity_worlds, &rigs);
                    let (mut t, r, s) = decompose_trs(fk);
                    let src_t = src.w_axis.truncate();
                    for axis in 0..3 {
                        if axes[axis] {
                            t[axis] = if *offset {
                                t[axis] + src_t[axis]
                            } else {
                                src_t[axis]
                            };
                        }
                    }
                    let out = blend_world(fk, compose_trs(t, r, s), influence);
                    apply_owner_world(
                        scene,
                        &owner,
                        out,
                        &mut entity_worlds,
                        &mut entity_locals,
                        &mut rigs,
                    );
                }
                ConstraintParams::CopyRotation { target, axes } => {
                    if influence <= 0.0 {
                        continue;
                    }
                    let src = target_world_matrix(target, &entity_worlds, &rigs)?;
                    let fk = owner_world_matrix(&owner, &entity_worlds, &rigs);
                    let (t, r, s) = decompose_trs(fk);
                    let (_, src_r, _) = decompose_trs(src);
                    let new_r = if *axes == [true, true, true] {
                        src_r
                    } else {
                        let mut cur_e = quat_to_euler_degrees(r.to_array());
                        let src_e = quat_to_euler_degrees(src_r.to_array());
                        for axis in 0..3 {
                            if axes[axis] {
                                cur_e[axis] = src_e[axis];
                            }
                        }
                        euler_degrees_to_quat(cur_e)
                    };
                    let out = blend_world(fk, compose_trs(t, new_r, s), influence);
                    apply_owner_world(
                        scene,
                        &owner,
                        out,
                        &mut entity_worlds,
                        &mut entity_locals,
                        &mut rigs,
                    );
                }
                ConstraintParams::CopyTransforms { target } => {
                    if influence <= 0.0 {
                        continue;
                    }
                    let src = target_world_matrix(target, &entity_worlds, &rigs)?;
                    let fk = owner_world_matrix(&owner, &entity_worlds, &rigs);
                    let out = blend_world(fk, src, influence);
                    apply_owner_world(
                        scene,
                        &owner,
                        out,
                        &mut entity_worlds,
                        &mut entity_locals,
                        &mut rigs,
                    );
                }
                ConstraintParams::LimitLocation { min, max, space } => {
                    if influence <= 0.0 {
                        continue;
                    }
                    let fk = owner_world_matrix(&owner, &entity_worlds, &rigs);
                    let target_w = match space {
                        ConstraintSpace::World => {
                            let (mut t, r, s) = decompose_trs(fk);
                            for axis in 0..3 {
                                if let Some(lo) = min[axis] {
                                    t[axis] = t[axis].max(lo);
                                }
                                if let Some(hi) = max[axis] {
                                    t[axis] = t[axis].min(hi);
                                }
                            }
                            compose_trs(t, r, s)
                        }
                        ConstraintSpace::Local => {
                            let parent_w = owner_parent_world(scene, &owner, &entity_worlds, &rigs);
                            let local = parent_w.inverse() * fk;
                            let (mut t, r, s) = decompose_trs(local);
                            for axis in 0..3 {
                                if let Some(lo) = min[axis] {
                                    t[axis] = t[axis].max(lo);
                                }
                                if let Some(hi) = max[axis] {
                                    t[axis] = t[axis].min(hi);
                                }
                            }
                            parent_w * compose_trs(t, r, s)
                        }
                    };
                    let out = blend_world(fk, target_w, influence);
                    apply_owner_world(
                        scene,
                        &owner,
                        out,
                        &mut entity_worlds,
                        &mut entity_locals,
                        &mut rigs,
                    );
                }
                ConstraintParams::LimitRotation {
                    min_degrees,
                    max_degrees,
                    space,
                } => {
                    if influence <= 0.0 {
                        continue;
                    }
                    let fk = owner_world_matrix(&owner, &entity_worlds, &rigs);
                    let target_w = match space {
                        ConstraintSpace::World => {
                            let (t, r, s) = decompose_trs(fk);
                            let clamped = mask_euler_clamp(
                                quat_to_euler_degrees(r.to_array()),
                                min_degrees,
                                max_degrees,
                            );
                            compose_trs(t, euler_degrees_to_quat(clamped), s)
                        }
                        ConstraintSpace::Local => {
                            let parent_w = owner_parent_world(scene, &owner, &entity_worlds, &rigs);
                            let local = parent_w.inverse() * fk;
                            let (t, r, s) = decompose_trs(local);
                            let clamped = mask_euler_clamp(
                                quat_to_euler_degrees(r.to_array()),
                                min_degrees,
                                max_degrees,
                            );
                            parent_w * compose_trs(t, euler_degrees_to_quat(clamped), s)
                        }
                    };
                    let out = blend_world(fk, target_w, influence);
                    apply_owner_world(
                        scene,
                        &owner,
                        out,
                        &mut entity_worlds,
                        &mut entity_locals,
                        &mut rigs,
                    );
                }
                ConstraintParams::Aim {
                    target,
                    aim_axis,
                    up_axis,
                } => {
                    if influence <= 0.0 {
                        continue;
                    }
                    let src_pos = target_world_matrix(target, &entity_worlds, &rigs)?
                        .w_axis
                        .truncate();
                    let fk = owner_world_matrix(&owner, &entity_worlds, &rigs);
                    let (t, _, s) = decompose_trs(fk);
                    if let Some(new_r) = aim_rotation(t, src_pos, *aim_axis, *up_axis) {
                        let out = blend_world(fk, compose_trs(t, new_r, s), influence);
                        apply_owner_world(
                            scene,
                            &owner,
                            out,
                            &mut entity_worlds,
                            &mut entity_locals,
                            &mut rigs,
                        );
                    }
                }
                ConstraintParams::ChildOf {
                    target,
                    inverse_matrix,
                } => {
                    if influence <= 0.0 {
                        continue;
                    }
                    let src = target_world_matrix(target, &entity_worlds, &rigs)?;
                    let inv = DMat4::from_cols_array_2d(inverse_matrix);
                    let fk = owner_world_matrix(&owner, &entity_worlds, &rigs);
                    let target_w = src * inv * fk;
                    let out = blend_world(fk, target_w, influence);
                    apply_owner_world(
                        scene,
                        &owner,
                        out,
                        &mut entity_worlds,
                        &mut entity_locals,
                        &mut rigs,
                    );
                }
            }
        }
    }

    Ok(ConstraintEvalOutput {
        entity_worlds,
        entity_locals,
        rigs,
        ik_errors,
        ik_iterations,
        warnings,
    })
}

/// Result returned by [`evaluate_rig_worlds`].
pub type RigWorlds = (Rig, Vec<String>, Vec<DMat4>, Vec<Warning>);

/// Evaluates constrained bone world matrices for `rig_id` at `time`.
/// Shared by `rig.query`, `Stage::Skinning`, and `constraint.query`.
pub fn evaluate_rig_worlds(scene: &Scene, rig_id: &str, time: f64) -> Result<RigWorlds> {
    let eval = evaluate_all_constraints(scene, time)?;
    let state = eval.rigs.get(rig_id).ok_or_else(|| {
        Error::new(
            Code::RigNotFound,
            "/rig",
            format!("there is no rig {}", quoted(rig_id)),
        )
    })?;
    Ok((
        state.compiled.clone(),
        state.names.clone(),
        state.world_matrices.clone(),
        eval.warnings,
    ))
}

fn evaluate_scene(scene: &Scene, evaluated: &mut EvaluatedScene) -> Result<()> {
    if scene.constraints.is_empty() {
        return Ok(());
    }
    let has_entity_constraint = scene
        .constraints
        .values()
        .any(|c| matches!(c.owner, ConstraintOwner::Entity { .. }));
    if !has_entity_constraint {
        return Ok(());
    }
    let output = evaluate_all_constraints(scene, scene.time_seconds)?;
    for (id, element) in &mut evaluated.elements {
        // Only update authored entities (skip expanded instance copies like `inst/member`).
        if id.contains('/') {
            continue;
        }
        if let (Some(&w), Some(&l)) = (output.entity_worlds.get(id), output.entity_locals.get(id)) {
            element.world = w.transpose().to_cols_array_2d();
            element.local = l.transpose().to_cols_array_2d();
        }
    }
    Ok(())
}

// ---- Input resolution helpers ----

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
enum TargetInput {
    Name(String),
    Bone { rig: String, bone: String },
}

fn resolve_target_input(
    scene: &Scene,
    owner: &ConstraintOwner,
    input: TargetInput,
    path: &str,
) -> Result<ConstraintTarget> {
    match input {
        TargetInput::Bone { rig, bone } => {
            let Some(rig_data) = scene.rigs.get(&rig) else {
                return Err(Error::new(
                    Code::ConstraintTargetNotFound,
                    path,
                    format!("target rig {} does not exist", quoted(&rig)),
                ));
            };
            if !rig_data.bones.contains_key(&bone) {
                return Err(Error::new(
                    Code::ConstraintTargetNotFound,
                    path,
                    format!(
                        "target bone {} does not exist in rig {}",
                        quoted(&bone),
                        quoted(&rig)
                    ),
                ));
            }
            Ok(ConstraintTarget::Bone { rig, bone })
        }
        TargetInput::Name(name) => {
            if scene.entities.contains_key(&name) {
                return Ok(ConstraintTarget::Entity { id: name });
            }
            if let ConstraintOwner::Bone { rig, .. } = owner {
                if scene
                    .rigs
                    .get(rig)
                    .is_some_and(|rd| rd.bones.contains_key(&name))
                {
                    return Ok(ConstraintTarget::Bone {
                        rig: rig.clone(),
                        bone: name,
                    });
                }
            }
            Err(Error::new(
                Code::ConstraintTargetNotFound,
                path,
                format!("constraint target {} does not exist", quoted(&name)),
            )
            .hint("create the target entity or bone before adding the constraint"))
        }
    }
}

fn sanitize_id_part(raw: &str) -> String {
    raw.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                b as char
            } else {
                '_'
            }
        })
        .collect()
}

fn generate_constraint_id(scene: &Scene, owner: &ConstraintOwner, kind: &str) -> String {
    let base = match owner {
        ConstraintOwner::Bone { rig, bone } => {
            format!(
                "{}_{}_{}",
                sanitize_id_part(rig),
                sanitize_id_part(bone),
                kind
            )
        }
        ConstraintOwner::Entity { entity } => format!("{}_{}", sanitize_id_part(entity), kind),
    };
    let base: String = base.chars().take(120).collect();
    if !scene.constraints.contains_key(&base) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}_{n}");
        if !scene.constraints.contains_key(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn reindex_owner_stack(
    constraints: &mut BTreeMap<String, Constraint>,
    owner: &ConstraintOwner,
    target_id: &str,
    insert_at: usize,
) {
    let mut items: Vec<(u32, String)> = constraints
        .iter()
        .filter(|(id, c)| c.owner == *owner && id.as_str() != target_id)
        .map(|(id, c)| (c.order, id.clone()))
        .collect();
    items.sort();
    let idx = insert_at.min(items.len());
    items.insert(idx, (0, target_id.to_owned()));
    for (pos, (_, id)) in items.into_iter().enumerate() {
        if let Some(c) = constraints.get_mut(&id) {
            c.order = pos as u32;
        }
    }
}

fn check_influence(val: f64, path: &str) -> Result<f64> {
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(Error::new(
            Code::ConstraintInvalidValue,
            path,
            format!("influence {val} must be finite and in 0.0..=1.0"),
        ));
    }
    Ok(val)
}

fn check_limit_vec(
    min: [Option<f64>; 3],
    max: [Option<f64>; 3],
    min_path: &str,
    max_path: &str,
) -> Result<()> {
    for axis in 0..3 {
        if let Some(lo) = min[axis] {
            if !lo.is_finite() {
                return Err(Error::new(
                    Code::ConstraintInvalidValue,
                    format!("{min_path}/{axis}"),
                    "limit bound must be finite",
                ));
            }
        }
        if let Some(hi) = max[axis] {
            if !hi.is_finite() {
                return Err(Error::new(
                    Code::ConstraintInvalidValue,
                    format!("{max_path}/{axis}"),
                    "limit bound must be finite",
                ));
            }
        }
        if let (Some(lo), Some(hi)) = (min[axis], max[axis]) {
            if lo > hi {
                return Err(Error::new(
                    Code::ConstraintInvalidValue,
                    format!("{min_path}/{axis}"),
                    format!("minimum bound {lo} exceeds maximum bound {hi}"),
                ));
            }
        }
    }
    Ok(())
}

fn find_constraint_referrers(scene: &Scene, id: &str) -> BTreeSet<String> {
    let target_ptr = format!("/constraints/{id}/influence");
    let mut users = BTreeSet::new();
    for (action_id, action) in &scene.actions {
        if action.channels.contains_key(&target_ptr) {
            users.insert(format!("action/{action_id}"));
        }
    }
    for (drv_ptr, driver) in &scene.drivers {
        if drv_ptr == &target_ptr || driver.variables.values().any(|p| p == &target_ptr) {
            users.insert(format!("driver/{drv_ptr}"));
        }
    }
    users
}

// ---- 1. constraint.add ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddInput {
    /// Optional constraint ID (deterministic default generated if omitted).
    id: Option<String>,
    /// Rig ID when attaching to a bone (mutually exclusive with entity).
    rig: Option<String>,
    /// Bone name when attaching to a bone (requires rig).
    bone: Option<String>,
    /// Scene entity ID when attaching to an entity (mutually exclusive with rig/bone).
    entity: Option<String>,
    /// Constraint type: ik, copy_location, copy_rotation, copy_transforms, limit_location, limit_rotation, aim, child_of.
    #[serde(rename = "type")]
    kind: String,
    /// Target entity ID, same-rig bone name, or {"rig": ..., "bone": ...}.
    target: Option<TargetInput>,
    /// Optional IK pole target entity ID, same-rig bone name, or {"rig": ..., "bone": ...}.
    pole: Option<TargetInput>,
    /// Optional IK pole angle rotation in degrees around root->target (default 0.0).
    pole_angle_degrees: Option<f64>,
    /// IK chain length (1..=32; required for type "ik").
    chain_length: Option<usize>,
    /// FABRIK convergence tolerance in metres (default 1e-5).
    tolerance: Option<f64>,
    /// FABRIK maximum iterations (default 64, range 1..=1024).
    max_iterations: Option<usize>,
    /// Axes enabled for copy_location / copy_rotation (default [true, true, true]).
    axes: Option<[bool; 3]>,
    /// Add target offset instead of replacing position (copy_location).
    offset: Option<bool>,
    /// Minimum location limits [x, y, z] in metres (limit_location).
    min: Option<[Option<f64>; 3]>,
    /// Maximum location limits [x, y, z] in metres (limit_location).
    max: Option<[Option<f64>; 3]>,
    /// Minimum rotation limits [x, y, z] in degrees (limit_rotation).
    min_degrees: Option<[Option<f64>; 3]>,
    /// Maximum rotation limits [x, y, z] in degrees (limit_rotation).
    max_degrees: Option<[Option<f64>; 3]>,
    /// Coordinate space for limits (local default, or world).
    space: Option<ConstraintSpace>,
    /// Local axis pointing at target for aim (default pos_y).
    aim_axis: Option<ConstraintAxis>,
    /// Local up axis for aim (default pos_z).
    up_axis: Option<ConstraintAxis>,
    /// For child_of: compute inverse matrix from current target world transform (default true).
    set_inverse: Option<bool>,
    /// Explicit column-major 4x4 inverse matrix for child_of.
    inverse_matrix: Option<[[f64; 4]; 4]>,
    /// Evaluation weight in 0.0..=1.0 (default 1.0).
    #[serde(default = "default_influence")]
    influence: f64,
    /// Whether this constraint is active (default true).
    #[serde(default = "default_true")]
    enabled: bool,
    /// Optional zero-based insertion index in the owner's stack (default: append).
    index: Option<usize>,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, JsonSchema)]
struct AddResult {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    order: u32,
}

fn add_op(cx: &mut EditContext, input: AddInput) -> Result<AddResult> {
    let influence = check_influence(input.influence, "/influence")?;
    let owner = match (input.rig, input.bone, input.entity) {
        (Some(rig), Some(bone), None) => {
            let Some(rig_data) = cx.scene().rigs.get(&rig) else {
                return Err(Error::new(
                    Code::RigNotFound,
                    "/rig",
                    format!("there is no rig {}", quoted(&rig)),
                ));
            };
            if !rig_data.bones.contains_key(&bone) {
                return Err(Error::new(
                    Code::RigBoneNotFound,
                    "/bone",
                    format!("rig {} has no bone {}", quoted(&rig), quoted(&bone)),
                ));
            }
            ConstraintOwner::Bone { rig, bone }
        }
        (None, None, Some(entity)) => {
            if !cx.scene().entities.contains_key(&entity) {
                return Err(Error::new(
                    Code::EntityNotFound,
                    "/entity",
                    format!("there is no entity {}", quoted(&entity)),
                ));
            }
            ConstraintOwner::Entity { entity }
        }
        _ => {
            return Err(Error::new(
                Code::ConstraintInvalidValue,
                "",
                "provide either (rig and bone) or entity, not both or neither",
            ));
        }
    };

    if cx.scene().constraints.len() >= MAX_CONSTRAINTS_PER_SCENE {
        return Err(Error::new(
            Code::ConstraintInvalidValue,
            "",
            format!("scene already has {MAX_CONSTRAINTS_PER_SCENE} constraints"),
        ));
    }

    let id = match input.id {
        Some(explicit) => {
            check_new_id("/id", &explicit)?;
            if cx.scene().constraints.contains_key(&explicit) {
                return Err(Error::new(
                    Code::ConstraintExists,
                    "/id",
                    format!("constraint {} already exists", quoted(&explicit)),
                ));
            }
            explicit
        }
        None => generate_constraint_id(cx.scene(), &owner, &input.kind),
    };

    let scene = cx.scene();
    let params = match input.kind.as_str() {
        "ik" => {
            let ConstraintOwner::Bone { rig, bone } = &owner else {
                return Err(Error::new(
                    Code::ConstraintChainInvalid,
                    "/entity",
                    "IK constraints can only be attached to a rig bone",
                ));
            };
            let chain_length = input.chain_length.ok_or_else(|| {
                Error::new(
                    Code::ConstraintChainInvalid,
                    "/chain_length",
                    "IK constraint requires chain_length (1..=32)",
                )
            })?;
            resolve_ik_chain(scene, rig, bone, chain_length)?;
            let target_in = input.target.ok_or_else(|| {
                Error::new(
                    Code::ConstraintTargetNotFound,
                    "/target",
                    "IK constraint requires target",
                )
            })?;
            let target = resolve_target_input(scene, &owner, target_in, "/target")?;
            let pole = match input.pole {
                Some(p) => Some(resolve_target_input(scene, &owner, p, "/pole")?),
                None => None,
            };
            let pole_angle_degrees = input.pole_angle_degrees.unwrap_or(0.0);
            if !pole_angle_degrees.is_finite() {
                return Err(Error::new(
                    Code::ConstraintInvalidValue,
                    "/pole_angle_degrees",
                    "pole_angle_degrees must be finite",
                ));
            }
            let tolerance = input.tolerance.unwrap_or(DEFAULT_IK_TOLERANCE);
            if !tolerance.is_finite() || tolerance <= 0.0 {
                return Err(Error::new(
                    Code::ConstraintInvalidValue,
                    "/tolerance",
                    "IK tolerance must be finite and > 0",
                ));
            }
            let max_iterations = input.max_iterations.unwrap_or(DEFAULT_IK_MAX_ITERATIONS);
            if !(1..=MAX_IK_ITERATIONS).contains(&max_iterations) {
                return Err(Error::new(
                    Code::ConstraintInvalidValue,
                    "/max_iterations",
                    format!("IK max_iterations must be in 1..={MAX_IK_ITERATIONS}"),
                ));
            }
            ConstraintParams::Ik {
                target,
                pole,
                pole_angle_degrees,
                chain_length,
                tolerance,
                max_iterations,
            }
        }
        "copy_location" => {
            let target_in = input.target.ok_or_else(|| {
                Error::new(
                    Code::ConstraintTargetNotFound,
                    "/target",
                    "copy_location requires target",
                )
            })?;
            ConstraintParams::CopyLocation {
                target: resolve_target_input(scene, &owner, target_in, "/target")?,
                axes: input.axes.unwrap_or_else(default_axes),
                offset: input.offset.unwrap_or(false),
            }
        }
        "copy_rotation" => {
            let target_in = input.target.ok_or_else(|| {
                Error::new(
                    Code::ConstraintTargetNotFound,
                    "/target",
                    "copy_rotation requires target",
                )
            })?;
            ConstraintParams::CopyRotation {
                target: resolve_target_input(scene, &owner, target_in, "/target")?,
                axes: input.axes.unwrap_or_else(default_axes),
            }
        }
        "copy_transforms" => {
            let target_in = input.target.ok_or_else(|| {
                Error::new(
                    Code::ConstraintTargetNotFound,
                    "/target",
                    "copy_transforms requires target",
                )
            })?;
            ConstraintParams::CopyTransforms {
                target: resolve_target_input(scene, &owner, target_in, "/target")?,
            }
        }
        "limit_location" => {
            let min = input.min.unwrap_or([None; 3]);
            let max = input.max.unwrap_or([None; 3]);
            check_limit_vec(min, max, "/min", "/max")?;
            ConstraintParams::LimitLocation {
                min,
                max,
                space: input.space.unwrap_or_default(),
            }
        }
        "limit_rotation" => {
            let min_degrees = input.min_degrees.unwrap_or([None; 3]);
            let max_degrees = input.max_degrees.unwrap_or([None; 3]);
            check_limit_vec(min_degrees, max_degrees, "/min_degrees", "/max_degrees")?;
            ConstraintParams::LimitRotation {
                min_degrees,
                max_degrees,
                space: input.space.unwrap_or_default(),
            }
        }
        "aim" => {
            let target_in = input.target.ok_or_else(|| {
                Error::new(
                    Code::ConstraintTargetNotFound,
                    "/target",
                    "aim requires target",
                )
            })?;
            let aim_axis = input.aim_axis.unwrap_or_else(ConstraintAxis::default_aim);
            let up_axis = input.up_axis.unwrap_or_else(ConstraintAxis::default_up);
            if aim_axis.is_collinear(up_axis) {
                return Err(Error::new(
                    Code::ConstraintInvalidValue,
                    "/up_axis",
                    "aim_axis and up_axis must not be collinear",
                ));
            }
            ConstraintParams::Aim {
                target: resolve_target_input(scene, &owner, target_in, "/target")?,
                aim_axis,
                up_axis,
            }
        }
        "child_of" => {
            let target_in = input.target.ok_or_else(|| {
                Error::new(
                    Code::ConstraintTargetNotFound,
                    "/target",
                    "child_of requires target",
                )
            })?;
            let target = resolve_target_input(scene, &owner, target_in, "/target")?;
            let inverse_matrix = if let Some(mat) = input.inverse_matrix {
                let dmat = DMat4::from_cols_array_2d(&mat);
                if !dmat.is_finite() || dmat.determinant() == 0.0 {
                    return Err(Error::new(
                        Code::ConstraintInvalidValue,
                        "/inverse_matrix",
                        "child_of inverse_matrix must be finite and invertible",
                    ));
                }
                mat
            } else if input.set_inverse.unwrap_or(true) {
                let eval = evaluate_all_constraints(scene, scene.time_seconds)?;
                target_world_matrix(&target, &eval.entity_worlds, &eval.rigs)?
                    .inverse()
                    .to_cols_array_2d()
            } else {
                default_identity_mat4()
            };
            ConstraintParams::ChildOf {
                target,
                inverse_matrix,
            }
        }
        other => {
            return Err(Error::new(
                Code::ConstraintInvalidValue,
                "/type",
                format!("unknown constraint type {}", quoted(other)),
            )
            .hint("use ik, copy_location, copy_rotation, copy_transforms, limit_location, limit_rotation, aim, or child_of"));
        }
    };

    let stack_len = scene
        .constraints
        .values()
        .filter(|c| c.owner == owner)
        .count();
    let constraint = Constraint {
        owner: owner.clone(),
        order: stack_len as u32,
        enabled: input.enabled,
        influence,
        params,
    };

    // Validate acyclicity before mutating scene.
    let mut trial = scene.constraints.clone();
    trial.insert(id.clone(), constraint);
    if let Some(idx) = input.index {
        reindex_owner_stack(&mut trial, &owner, &id, idx);
    }
    let _ = topological_owner_order(scene, &trial)?;

    let order = trial[&id].order;
    let kind_name = trial[&id].params.kind_name().to_owned();
    cx.scene_mut().constraints = trial;

    // Emit any anim.ik_unreachable warnings from evaluating the new state.
    let eval = evaluate_all_constraints(cx.scene(), cx.scene().time_seconds)?;
    for w in eval.warnings {
        cx.warn(w);
    }

    Ok(AddResult {
        id,
        kind: kind_name,
        order,
    })
}

// ---- 2. constraint.set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetInput {
    /// Existing constraint ID.
    constraint: String,
    /// Updated evaluation weight in 0.0..=1.0.
    influence: Option<f64>,
    /// Enable or disable the constraint.
    enabled: Option<bool>,
    /// New zero-based stack index within the owner's stack.
    index: Option<usize>,
    /// Updated target entity ID, same-rig bone name, or {"rig": ..., "bone": ...}.
    target: Option<TargetInput>,
    /// Updated IK pole target (set to null to clear? omit to leave unchanged).
    pole: Option<TargetInput>,
    /// Clear existing IK pole target.
    #[serde(default)]
    clear_pole: bool,
    /// Updated IK pole angle in degrees.
    pole_angle_degrees: Option<f64>,
    /// Updated IK chain length (1..=32).
    chain_length: Option<usize>,
    /// Updated FABRIK tolerance in metres.
    tolerance: Option<f64>,
    /// Updated FABRIK max iterations (1..=1024).
    max_iterations: Option<usize>,
    /// Updated axes mask for copy_location / copy_rotation.
    axes: Option<[bool; 3]>,
    /// Updated offset flag for copy_location.
    offset: Option<bool>,
    /// Updated minimum location bounds (limit_location).
    min: Option<[Option<f64>; 3]>,
    /// Updated maximum location bounds (limit_location).
    max: Option<[Option<f64>; 3]>,
    /// Updated minimum rotation bounds in degrees (limit_rotation).
    min_degrees: Option<[Option<f64>; 3]>,
    /// Updated maximum rotation bounds in degrees (limit_rotation).
    max_degrees: Option<[Option<f64>; 3]>,
    /// Updated coordinate space (limit_location / limit_rotation).
    space: Option<ConstraintSpace>,
    /// Updated aim axis (aim).
    aim_axis: Option<ConstraintAxis>,
    /// Updated up axis (aim).
    up_axis: Option<ConstraintAxis>,
}

#[derive(Serialize, JsonSchema)]
struct SetResult {
    id: String,
    enabled: bool,
    influence: f64,
    order: u32,
}

fn set_op(cx: &mut EditContext, input: SetInput) -> Result<SetResult> {
    let scene = cx.scene();
    if !scene.constraints.contains_key(&input.constraint) {
        return Err(Error::new(
            Code::ConstraintNotFound,
            "/constraint",
            format!("there is no constraint {}", quoted(&input.constraint)),
        ));
    }
    let mut trial = scene.constraints.clone();
    let owner = trial[&input.constraint].owner.clone();
    let c = trial.get_mut(&input.constraint).expect("checked");

    if let Some(inf) = input.influence {
        c.influence = check_influence(inf, "/influence")?;
    }
    if let Some(en) = input.enabled {
        c.enabled = en;
    }

    match &mut c.params {
        ConstraintParams::Ik {
            target,
            pole,
            pole_angle_degrees,
            chain_length,
            tolerance,
            max_iterations,
        } => {
            if let Some(t) = input.target {
                *target = resolve_target_input(scene, &owner, t, "/target")?;
            }
            if input.clear_pole {
                *pole = None;
            } else if let Some(p) = input.pole {
                *pole = Some(resolve_target_input(scene, &owner, p, "/pole")?);
            }
            if let Some(ang) = input.pole_angle_degrees {
                if !ang.is_finite() {
                    return Err(Error::new(
                        Code::ConstraintInvalidValue,
                        "/pole_angle_degrees",
                        "pole_angle_degrees must be finite",
                    ));
                }
                *pole_angle_degrees = ang;
            }
            if let Some(len) = input.chain_length {
                let ConstraintOwner::Bone { rig, bone } = &owner else {
                    return Err(Error::new(
                        Code::ConstraintChainInvalid,
                        "/chain_length",
                        "IK requires a bone owner",
                    ));
                };
                resolve_ik_chain(scene, rig, bone, len)?;
                *chain_length = len;
            }
            if let Some(tol) = input.tolerance {
                if !tol.is_finite() || tol <= 0.0 {
                    return Err(Error::new(
                        Code::ConstraintInvalidValue,
                        "/tolerance",
                        "IK tolerance must be finite and > 0",
                    ));
                }
                *tolerance = tol;
            }
            if let Some(iters) = input.max_iterations {
                if !(1..=MAX_IK_ITERATIONS).contains(&iters) {
                    return Err(Error::new(
                        Code::ConstraintInvalidValue,
                        "/max_iterations",
                        format!("IK max_iterations must be in 1..={MAX_IK_ITERATIONS}"),
                    ));
                }
                *max_iterations = iters;
            }
        }
        ConstraintParams::CopyLocation {
            target,
            axes,
            offset,
        } => {
            if let Some(t) = input.target {
                *target = resolve_target_input(scene, &owner, t, "/target")?;
            }
            if let Some(a) = input.axes {
                *axes = a;
            }
            if let Some(o) = input.offset {
                *offset = o;
            }
        }
        ConstraintParams::CopyRotation { target, axes } => {
            if let Some(t) = input.target {
                *target = resolve_target_input(scene, &owner, t, "/target")?;
            }
            if let Some(a) = input.axes {
                *axes = a;
            }
        }
        ConstraintParams::CopyTransforms { target } => {
            if let Some(t) = input.target {
                *target = resolve_target_input(scene, &owner, t, "/target")?;
            }
        }
        ConstraintParams::LimitLocation { min, max, space } => {
            let new_min = input.min.unwrap_or(*min);
            let new_max = input.max.unwrap_or(*max);
            check_limit_vec(new_min, new_max, "/min", "/max")?;
            *min = new_min;
            *max = new_max;
            if let Some(sp) = input.space {
                *space = sp;
            }
        }
        ConstraintParams::LimitRotation {
            min_degrees,
            max_degrees,
            space,
        } => {
            let new_min = input.min_degrees.unwrap_or(*min_degrees);
            let new_max = input.max_degrees.unwrap_or(*max_degrees);
            check_limit_vec(new_min, new_max, "/min_degrees", "/max_degrees")?;
            *min_degrees = new_min;
            *max_degrees = new_max;
            if let Some(sp) = input.space {
                *space = sp;
            }
        }
        ConstraintParams::Aim {
            target,
            aim_axis,
            up_axis,
        } => {
            if let Some(t) = input.target {
                *target = resolve_target_input(scene, &owner, t, "/target")?;
            }
            let new_aim = input.aim_axis.unwrap_or(*aim_axis);
            let new_up = input.up_axis.unwrap_or(*up_axis);
            if new_aim.is_collinear(new_up) {
                return Err(Error::new(
                    Code::ConstraintInvalidValue,
                    "/up_axis",
                    "aim_axis and up_axis must not be collinear",
                ));
            }
            *aim_axis = new_aim;
            *up_axis = new_up;
        }
        ConstraintParams::ChildOf { target, .. } => {
            if let Some(t) = input.target {
                *target = resolve_target_input(scene, &owner, t, "/target")?;
            }
        }
    }

    if let Some(idx) = input.index {
        reindex_owner_stack(&mut trial, &owner, &input.constraint, idx);
    }
    let _ = topological_owner_order(scene, &trial)?;

    let out = &trial[&input.constraint];
    let result = SetResult {
        id: input.constraint,
        enabled: out.enabled,
        influence: out.influence,
        order: out.order,
    };
    cx.scene_mut().constraints = trial;

    let eval = evaluate_all_constraints(cx.scene(), cx.scene().time_seconds)?;
    for w in eval.warnings {
        cx.warn(w);
    }
    Ok(result)
}

// ---- 3. constraint.remove ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveInput {
    /// Existing constraint ID to remove.
    constraint: String,
}

#[derive(Serialize, JsonSchema)]
struct RemoveResult {
    removed: String,
}

fn remove_op(cx: &mut EditContext, input: RemoveInput) -> Result<RemoveResult> {
    {
        let scene = cx.scene();
        if !scene.constraints.contains_key(&input.constraint) {
            return Err(Error::new(
                Code::ConstraintNotFound,
                "/constraint",
                format!("there is no constraint {}", quoted(&input.constraint)),
            ));
        }
        let users = find_constraint_referrers(scene, &input.constraint);
        if !users.is_empty() {
            let mut message = format!("constraint {} is used", quoted(&input.constraint));
            if let Some(first) = users.first() {
                message = format!("{message} by {first}");
            }
            if users.len() > 1 {
                message = format!("{message} and {} more", users.len() - 1);
            }
            let details = Map::from_iter([("referenced_by".into(), users.into_iter().collect())]);
            return Err(Error::new(Code::SceneInUse, "/constraint", message)
                .hint("first remove the referencing action channels or drivers in details.referenced_by")
                .details(details));
        }
    }
    cx.scene_mut().constraints.remove(&input.constraint);
    Ok(RemoveResult {
        removed: input.constraint,
    })
}

// ---- 4. constraint.query ----

fn default_limit() -> usize {
    DEFAULT_QUERY_LIMIT
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryInput {
    /// Filter to constraints owned by this rig ID.
    rig: Option<String>,
    /// Filter to constraints owned by this bone name (with rig).
    bone: Option<String>,
    /// Filter to constraints owned by this entity ID.
    entity: Option<String>,
    /// Filter to a single constraint ID.
    constraint: Option<String>,
    /// Optional sample time in seconds (defaults to scene time).
    time: Option<f64>,
    /// Maximum constraint rows per page (1..=1000, default 100).
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 1000))]
    limit: usize,
    /// Zero-based pagination offset.
    #[serde(default)]
    offset: usize,
}

fn query_op(cx: &mut QueryContext, input: QueryInput) -> Result<Value> {
    if !(1..=MAX_QUERY_LIMIT).contains(&input.limit) {
        return Err(Error::new(
            Code::InputInvalid,
            "/limit",
            format!("limit must be between 1 and {MAX_QUERY_LIMIT}"),
        ));
    }
    let scene = cx.scene()?;
    let time = input.time.unwrap_or(scene.time_seconds);
    let eval = evaluate_all_constraints(scene, time)?;
    for w in &eval.warnings {
        cx.warn(w.clone());
    }

    let mut rows: Vec<(u32, String, Value)> = Vec::new();
    for (id, c) in &scene.constraints {
        if input.constraint.as_deref().is_some_and(|f| f != id) {
            continue;
        }
        if let Some(rig_f) = &input.rig {
            if !matches!(&c.owner, ConstraintOwner::Bone { rig, .. } if rig == rig_f) {
                continue;
            }
        }
        if let Some(bone_f) = &input.bone {
            if !matches!(&c.owner, ConstraintOwner::Bone { bone, .. } if bone == bone_f) {
                continue;
            }
        }
        if let Some(ent_f) = &input.entity {
            if !matches!(&c.owner, ConstraintOwner::Entity { entity } if entity == ent_f) {
                continue;
            }
        }
        let world_mat = owner_world_matrix(&c.owner, &eval.entity_worlds, &eval.rigs);
        let mut obj = Map::new();
        obj.insert("id".into(), json!(id));
        obj.insert("owner".into(), json!(c.owner));
        obj.insert("order".into(), json!(c.order));
        obj.insert("enabled".into(), json!(c.enabled));
        obj.insert("influence".into(), json!(c.influence));
        obj.insert("params".into(), json!(c.params));
        obj.insert("world_matrix".into(), json!(world_mat.to_cols_array_2d()));
        if let Some(&err) = eval.ik_errors.get(id) {
            obj.insert("ik_error".into(), json!(err));
        }
        if let Some(&iters) = eval.ik_iterations.get(id) {
            obj.insert("ik_iterations".into(), json!(iters));
        }
        rows.push((c.order, id.clone(), Value::Object(obj)));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let total = rows.len();
    let start = input.offset.min(total);
    let end = start.saturating_add(input.limit).min(total);
    let constraints: Vec<Value> = rows
        .into_iter()
        .skip(start)
        .take(end - start)
        .map(|(_, _, v)| v)
        .collect();

    let mut out = Map::new();
    out.insert("constraints".into(), Value::Array(constraints));
    out.insert("total".into(), json!(total));
    out.insert(
        "warnings".into(),
        json!(
            eval.warnings
                .iter()
                .map(|w| json!({"code": w.code.as_str(), "message": w.message, "path": w.path}))
                .collect::<Vec<_>>()
        ),
    );
    if let Some(ent_f) = &input.entity {
        if let Some(&w) = eval.entity_worlds.get(ent_f) {
            out.insert("world_transform".into(), json!(w.to_cols_array_2d()));
        }
    } else if let Some(rig_f) = &input.rig {
        if let Some(bone_f) = &input.bone {
            if let Some(r) = eval.rigs.get(rig_f) {
                if let Some(&idx) = r.name_to_idx.get(bone_f) {
                    out.insert(
                        "world_transform".into(),
                        json!(r.world_matrices[idx].to_cols_array_2d()),
                    );
                }
            }
        }
    }
    Ok(Value::Object(out))
}

// ---- 5. rig.match_pose ----

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum MatchDirection {
    Fk,
    Ik,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MatchPoseInput {
    /// Rig ID owning the IK constraint.
    rig: String,
    /// IK constraint ID to match.
    constraint: String,
    /// Match direction: "fk" (bake IK result into FK pose) or "ik" (move IK target to FK tail).
    to: MatchDirection,
}

#[derive(Serialize, JsonSchema)]
struct MatchPoseResult {
    rig: String,
    constraint: String,
    to: String,
    updated_bones: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    moved_target: Option<String>,
}

fn match_pose_op(cx: &mut EditContext, input: MatchPoseInput) -> Result<MatchPoseResult> {
    let scene = cx.scene();
    let constraint = scene.constraints.get(&input.constraint).ok_or_else(|| {
        Error::new(
            Code::ConstraintNotFound,
            "/constraint",
            format!("there is no constraint {}", quoted(&input.constraint)),
        )
    })?;
    let (owner_rig, owner_bone) = match &constraint.owner {
        ConstraintOwner::Bone { rig, bone } if rig == &input.rig => (rig.clone(), bone.clone()),
        _ => {
            return Err(Error::new(
                Code::ConstraintInvalidValue,
                "/constraint",
                format!(
                    "constraint {} does not belong to rig {}",
                    quoted(&input.constraint),
                    quoted(&input.rig)
                ),
            ));
        }
    };
    let (target, chain_length) = match &constraint.params {
        ConstraintParams::Ik {
            target,
            chain_length,
            ..
        } => (target.clone(), *chain_length),
        _ => {
            return Err(Error::new(
                Code::ConstraintInvalidValue,
                "/constraint",
                format!(
                    "constraint {} is not an IK constraint",
                    quoted(&input.constraint)
                ),
            ));
        }
    };
    let chain_names = resolve_ik_chain(scene, &owner_rig, &owner_bone, chain_length)?;

    match input.to {
        MatchDirection::Fk => {
            let eval = evaluate_all_constraints(scene, scene.time_seconds)?;
            let r_state = &eval.rigs[&owner_rig];
            let mut new_poses = Vec::with_capacity(chain_names.len());
            for name in &chain_names {
                let idx = r_state.name_to_idx[name];
                let (t, q, s) = decompose_trs(r_state.fk_locals[idx]);
                new_poses.push((
                    name.clone(),
                    BonePose {
                        translation: t.to_array(),
                        rotation: q.to_array(),
                        scale: s.to_array(),
                    },
                ));
            }
            let rig_mut = cx.scene_mut().rigs.get_mut(&owner_rig).expect("rig exists");
            for (name, pose) in new_poses {
                if pose.is_identity() {
                    rig_mut.pose.remove(&name);
                } else {
                    rig_mut.pose.insert(name, pose);
                }
            }
            Ok(MatchPoseResult {
                rig: owner_rig,
                constraint: input.constraint,
                to: "fk".into(),
                updated_bones: chain_names,
                moved_target: None,
            })
        }
        MatchDirection::Ik => {
            // Evaluate FK pose without constraints on this rig to get current FK bone tail.
            let sampled = if !scene.drivers.is_empty() {
                sample_scene(scene, None, scene.time_seconds)?
            } else {
                BTreeMap::new()
            };
            let (entity_worlds, _) = entity_worlds_from_sampled(scene, &sampled)?;
            let r_fk = RigRuntimeState::from_rig(&owner_rig, &scene.rigs[&owner_rig], &sampled)?;
            let tip_idx = r_fk.name_to_idx[&owner_bone];
            let fk_tail = r_fk.tail_world(tip_idx);

            match target {
                ConstraintTarget::Entity { id: target_eid } => {
                    let parent_w = scene.entities[&target_eid]
                        .parent
                        .as_ref()
                        .map_or(DMat4::IDENTITY, |p| entity_worlds[p]);
                    let local_pos = parent_w.inverse().transform_point3(fk_tail);
                    let ent_mut = cx
                        .scene_mut()
                        .entities
                        .get_mut(&target_eid)
                        .expect("entity exists");
                    ent_mut.transform.translation = local_pos.to_array();
                    Ok(MatchPoseResult {
                        rig: owner_rig,
                        constraint: input.constraint,
                        to: "ik".into(),
                        updated_bones: Vec::new(),
                        moved_target: Some(target_eid),
                    })
                }
                ConstraintTarget::Bone {
                    rig: t_rig,
                    bone: t_bone,
                } => {
                    let t_state = RigRuntimeState::from_rig(&t_rig, &scene.rigs[&t_rig], &sampled)?;
                    let t_idx = t_state.name_to_idx[&t_bone];
                    let parent_w = t_state.parents[t_idx]
                        .map_or(DMat4::IDENTITY, |p| t_state.world_matrices[p]);
                    let eff_local =
                        parent_w.inverse() * compose_trs(fk_tail, DQuat::IDENTITY, DVec3::ONE);
                    let rest_inv = t_state.compiled.rest_local_matrices()[t_idx].inverse();
                    let delta_local = rest_inv * eff_local;
                    let (t, _, _) = decompose_trs(delta_local);
                    let rig_mut = cx.scene_mut().rigs.get_mut(&t_rig).expect("rig exists");
                    rig_mut.pose.entry(t_bone.clone()).or_default().translation = t.to_array();
                    Ok(MatchPoseResult {
                        rig: owner_rig,
                        constraint: input.constraint,
                        to: "ik".into(),
                        updated_bones: Vec::new(),
                        moved_target: Some(format!("{t_rig}/{t_bone}")),
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::operation::Project;

    fn reg() -> Registry {
        let mut r = Registry::new();
        formora_core::operations::register(&mut r).unwrap();
        crate::operations::register(&mut r).unwrap();
        r
    }

    fn run(r: &Registry, scene: &Scene, op: &str, input: Value) -> Scene {
        r.run(op, input, Some(Project::of(scene)))
            .unwrap_or_else(|e| panic!("{op} failed: {e}"))
            .scene
            .unwrap()
    }

    fn err(r: &Registry, scene: &Scene, op: &str, input: Value) -> Code {
        r.run(op, input, Some(Project::of(scene))).unwrap_err().code
    }

    #[test]
    fn solver_edge_cases_two_bone_and_fabrik() {
        // Zero distance target.
        let z = solve_two_bone_ik(
            DVec3::ZERO,
            DVec3::new(0.0, 0.0, 1.0),
            DVec3::new(0.0, 0.0, 2.0),
            DVec3::ZERO,
            None,
            0.0,
        );
        assert_eq!(z.joints.len(), 3);
        assert!(z.unreachable_distance.is_none());

        // Too-close target when bone lengths differ (min_reach = 1.0, d = 0.2).
        let close = solve_two_bone_ik(
            DVec3::ZERO,
            DVec3::new(0.0, 0.0, 2.0),
            DVec3::new(0.0, 0.0, 3.0),
            DVec3::new(0.0, 0.0, 0.2),
            Some(DVec3::new(0.0, 1.0, 0.0)),
            std::f64::consts::FRAC_PI_4,
        );
        assert!((close.unreachable_distance.unwrap() - 0.8).abs() < 1e-6);

        // Pole on the line -> fallback to FK hint / deterministic orthogonal vector.
        let straight = solve_two_bone_ik(
            DVec3::ZERO,
            DVec3::new(0.0, 1.0, 0.0),
            DVec3::new(0.0, 2.0, 0.0),
            DVec3::new(0.0, 1.4, 0.0),
            Some(DVec3::new(0.0, 3.0, 0.0)),
            0.0,
        );
        assert!(straight.residual_error < 1e-6);

        // FABRIK empty / mismatched lengths guard.
        let empty = solve_fabrik(&[], &[], DVec3::X, None, 1e-5, 16);
        assert_eq!(empty.iterations, 0);

        // FABRIK unreachable target.
        let j = vec![
            DVec3::ZERO,
            DVec3::new(0.0, 0.0, 1.0),
            DVec3::new(0.0, 0.0, 2.0),
            DVec3::new(0.0, 0.0, 3.0),
        ];
        let lens = vec![1.0, 1.0, 1.0];
        let unr = solve_fabrik(&j, &lens, DVec3::new(0.0, 0.0, 4.5), None, 1e-5, 64);
        assert!((unr.unreachable_distance.unwrap() - 1.5).abs() < 1e-6);
        assert!((unr.residual_error - 1.5).abs() < 1e-6);

        // Antiparallel rotation arc helper.
        let q = rotation_arc_deterministic(DVec3::Z, -DVec3::Z, DVec3::X);
        let flipped = q.mul_vec3(DVec3::Z);
        assert!((flipped + DVec3::Z).length() < 1e-9);
        let q2 = rotation_arc_deterministic(DVec3::Z, -DVec3::Z, DVec3::Z);
        assert!((q2.mul_vec3(DVec3::Z) + DVec3::Z).length() < 1e-9);
        assert_eq!(
            rotation_arc_deterministic(DVec3::Z, DVec3::Z, DVec3::X),
            DQuat::IDENTITY
        );

        // Reflected decompose_trs + blend_world boundary checks.
        let reflected = DMat4::from_scale(DVec3::new(-1.0, 1.0, 1.0));
        let (_, _, sc) = decompose_trs(reflected);
        assert!(sc.x < 0.0);
        assert_eq!(
            blend_world(DMat4::IDENTITY, reflected, 0.0),
            DMat4::IDENTITY
        );
        assert_eq!(blend_world(DMat4::IDENTITY, reflected, 1.0), reflected);
        assert!(
            aim_rotation(
                DVec3::ZERO,
                DVec3::ZERO,
                ConstraintAxis::PosY,
                ConstraintAxis::PosZ
            )
            .is_none()
        );
    }

    #[test]
    fn constraint_operations_stack_drivers_and_errors() {
        let r = reg();
        let mut s = Scene::default();
        s = run(&r, &s, "rig.create", json!({"rig": "hero"}));
        s = run(
            &r,
            &s,
            "rig.bone_set",
            json!({"rig": "hero", "bone": "upper", "head": [0, 0, 0], "tail": [0, 0, 1]}),
        );
        s = run(
            &r,
            &s,
            "rig.bone_set",
            json!({"rig": "hero", "bone": "lower", "parent": "upper", "head": [0, 0, 1], "tail": [0, 0, 2]}),
        );
        s = run(
            &r,
            &s,
            "rig.bone_set",
            json!({"rig": "hero", "bone": "target_bone", "head": [0.5, 0, 1.2], "tail": [0.5, 0, 1.4]}),
        );
        s = run(
            &r,
            &s,
            "scene.create",
            json!({"id": "a", "kind": "empty", "translation": [0, 0, 0]}),
        );
        s = run(
            &r,
            &s,
            "scene.create",
            json!({"id": "b", "kind": "empty", "translation": [2, 1, 3]}),
        );
        s = run(
            &r,
            &s,
            "scene.create",
            json!({"id": "c", "kind": "empty", "parent": "a", "translation": [0, 0, 1]}),
        );

        // Auto-generated IDs + duplicate suffix.
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"entity": "a", "type": "copy_location", "target": "b", "offset": true, "axes": [true, false, true]}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"entity": "a", "type": "copy_location", "target": "b", "index": 0}),
        );
        assert!(s.constraints.contains_key("a_copy_location"));
        assert!(s.constraints.contains_key("a_copy_location_2"));

        // copy_rotation masked, limit_location/rotation world space, aim, child_of identity, chain_length 1.
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "cr_mask", "entity": "a", "type": "copy_rotation", "target": "b", "axes": [true, false, false], "influence": 0.5}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "ll_w", "entity": "a", "type": "limit_location", "min": [0, 0, 0], "max": [1, 1, 1], "space": "world"}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "lr_w", "entity": "a", "type": "limit_rotation", "min_degrees": [-30, -30, -30], "max_degrees": [30, 30, 30], "space": "world"}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "aim_a", "entity": "a", "type": "aim", "target": "b", "aim_axis": "pos_x", "up_axis": "pos_z"}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "co_id", "entity": "a", "type": "child_of", "target": "b", "set_inverse": false}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "ik1", "rig": "hero", "bone": "lower", "type": "ik", "chain_length": 1, "target": {"rig": "hero", "bone": "target_bone"}, "pole_angle_degrees": 10.0}),
        );

        // Evaluate Stage::Constraint through Registry::evaluate.
        let evaluated = r.evaluate(&s).unwrap();
        assert!(evaluated.elements.contains_key("a"));
        assert!(evaluated.elements.contains_key("c"));

        // Drive /constraints/ik1/influence via #159 driver.
        s = run(
            &r,
            &s,
            "anim.driver_set",
            json!({
                "target": "/constraints/ik1/influence",
                "expression": "clamp(0.5, 0, 1)",
                "variables": {}
            }),
        );
        let _ = evaluate_rig_worlds(&s, "hero", 0.0).unwrap();

        // Update via constraint.set across variants + reorder index.
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({
                "constraint": "ik1",
                "influence": 0.75,
                "enabled": true,
                "pole": "target_bone",
                "pole_angle_degrees": 5.0,
                "tolerance": 1e-4,
                "max_iterations": 32
            }),
        );
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({"constraint": "ik1", "clear_pole": true, "chain_length": 2}),
        );
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({"constraint": "a_copy_location", "offset": false, "axes": [true, true, true], "index": 1}),
        );
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({"constraint": "cr_mask", "axes": [true, true, true]}),
        );
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({"constraint": "ll_w", "min": [-2, -2, -2], "max": [2, 2, 2], "space": "local"}),
        );
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({"constraint": "lr_w", "min_degrees": [-90, -90, -90], "max_degrees": [90, 90, 90], "space": "local"}),
        );
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({"constraint": "aim_a", "aim_axis": "pos_y", "up_axis": "pos_z"}),
        );
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({"constraint": "co_id", "target": "b"}),
        );

        // rig.match_pose --to ik with a bone target.
        s = run(
            &r,
            &s,
            "rig.match_pose",
            json!({"rig": "hero", "constraint": "ik1", "to": "ik"}),
        );
        // rig.match_pose --to fk with influence=1 and constraint.query filtering by rig+bone.
        s = run(
            &r,
            &s,
            "rig.match_pose",
            json!({"rig": "hero", "constraint": "ik1", "to": "fk"}),
        );
        let q = r
            .run(
                "constraint.query",
                json!({"rig": "hero", "bone": "lower"}),
                Some(Project::of(&s)),
            )
            .unwrap();
        assert!(q.result["world_transform"].is_array());

        // Error branches for add, set, remove, query, match_pose.
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"rig": "missing", "bone": "x", "type": "limit_location"})
            ),
            Code::RigNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"rig": "hero", "bone": "missing", "type": "limit_location"})
            ),
            Code::RigBoneNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "missing", "type": "limit_location"})
            ),
            Code::EntityNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "a", "rig": "hero", "bone": "lower", "type": "limit_location"})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "a", "type": "ik", "chain_length": 2, "target": "b"})
            ),
            Code::ConstraintChainInvalid
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "a", "type": "unknown_kind"})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "a", "type": "aim", "target": "b", "aim_axis": "pos_z", "up_axis": "neg_z"})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "a", "type": "limit_location", "min": [5, 0, 0], "max": [1, 0, 0]})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "a", "type": "child_of", "target": "b", "inverse_matrix": [[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0]]})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "a", "type": "copy_location", "target": {"rig": "missing", "bone": "x"}})
            ),
            Code::ConstraintTargetNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "a", "type": "copy_location", "target": {"rig": "hero", "bone": "missing"}})
            ),
            Code::ConstraintTargetNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"rig": "hero", "bone": "lower", "type": "ik", "chain_length": 2, "target": "b", "tolerance": -1.0})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"rig": "hero", "bone": "lower", "type": "ik", "chain_length": 2, "target": "b", "max_iterations": 0})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(&r, &s, "constraint.set", json!({"constraint": "missing"})),
            Code::ConstraintNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "aim_a", "aim_axis": "pos_x", "up_axis": "neg_x"})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.remove",
                json!({"constraint": "missing"})
            ),
            Code::ConstraintNotFound
        );
        assert_eq!(
            err(&r, &s, "constraint.query", json!({"limit": 0})),
            Code::InputInvalid
        );
        assert_eq!(
            err(
                &r,
                &s,
                "rig.match_pose",
                json!({"rig": "hero", "constraint": "missing", "to": "fk"})
            ),
            Code::ConstraintNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "rig.match_pose",
                json!({"rig": "other", "constraint": "ik1", "to": "fk"})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "rig.match_pose",
                json!({"rig": "hero", "constraint": "a_copy_location", "to": "fk"})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "rig.bone_remove",
                json!({"rig": "hero", "bone": "target_bone"})
            ),
            Code::SceneInUse
        );
    }

    #[test]
    fn coverage_drivers_all_constraints_match_pose_and_set_errors() {
        let r = reg();
        let mut s = Scene::default();
        s = run(&r, &s, "rig.create", json!({"rig": "arm"}));
        let mut prev: Option<String> = None;
        for i in 0..5 {
            let name = format!("b{i}");
            let mut input = json!({
                "rig": "arm",
                "bone": name,
                "head": [0.0, 0.0, i as f64 * 0.5],
                "tail": [0.0, 0.0, (i + 1) as f64 * 0.5]
            });
            if let Some(p) = &prev {
                input["parent"] = json!(p);
            }
            s = run(&r, &s, "rig.bone_set", input);
            prev = Some(name);
        }
        s = run(
            &r,
            &s,
            "scene.create",
            json!({"id": "tgt", "kind": "empty", "translation": [1.0, 0.3, 1.3]}),
        );
        s = run(
            &r,
            &s,
            "scene.create",
            json!({"id": "pole_e", "kind": "empty", "translation": [0.0, 1.0, 1.0]}),
        );
        s = run(
            &r,
            &s,
            "scene.create",
            json!({"id": "src", "kind": "empty", "translation": [0.2, 0.4, 0.6]}),
        );
        s = run(
            &r,
            &s,
            "scene.create",
            json!({"id": "dst", "kind": "empty", "translation": [0.0, 0.0, 0.0]}),
        );

        // Drivers targeting entity AND bone channels (translation, scale, quat, euler).
        for (target, expr) in [
            ("/entities/src/translation/0", "0.5"),
            ("/entities/src/scale/0", "1.0"),
            ("/entities/src/rotation/3", "1.0"),
            ("/entities/dst/rotation_euler_degrees/2", "15.0"),
            ("/rigs/arm/bones/b0/translation/0", "0.0"),
            ("/rigs/arm/bones/b0/scale/1", "1.0"),
            ("/rigs/arm/bones/b0/rotation/3", "1.0"),
            ("/rigs/arm/bones/b1/rotation_euler_degrees/0", "5.0"),
        ] {
            s = run(
                &r,
                &s,
                "anim.driver_set",
                json!({"target": target, "expression": expr, "variables": {}}),
            );
        }

        // 2-bone IK (reachable + unreachable + influence=0) and 5-bone FABRIK.
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({
                "id": "ik5",
                "rig": "arm",
                "bone": "b4",
                "type": "ik",
                "chain_length": 5,
                "target": "tgt",
                "pole": "pole_e",
                "influence": 1.0
            }),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({
                "id": "ik2_zero",
                "rig": "arm",
                "bone": "b1",
                "type": "ik",
                "chain_length": 2,
                "target": "tgt",
                "influence": 0.0
            }),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "ct_dst", "entity": "dst", "type": "copy_transforms", "target": "src"}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "cl_dst", "entity": "dst", "type": "copy_location", "target": "src", "influence": 0.0}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "cr_dst", "entity": "dst", "type": "copy_rotation", "target": "src", "influence": 0.0}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "ll_dst", "entity": "dst", "type": "limit_location", "min": [-1, -1, -1], "max": [1, 1, 1]}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "lr_dst", "entity": "dst", "type": "limit_rotation", "min_degrees": [-45, -45, -45], "max_degrees": [45, 45, 45]}),
        );

        let eval = evaluate_all_constraints(&s, 0.0).unwrap();
        assert!(eval.ik_errors["ik5"] < 1e-4);
        assert!(eval.ik_errors.contains_key("ik2_zero"));

        // Match pose --to ik with entity target, and --to fk.
        s = run(
            &r,
            &s,
            "rig.match_pose",
            json!({"rig": "arm", "constraint": "ik5", "to": "fk"}),
        );
        s = run(
            &r,
            &s,
            "rig.match_pose",
            json!({"rig": "arm", "constraint": "ik5", "to": "ik"}),
        );

        // Move target out of reach and verify anim.ik_unreachable warning on set + query.
        s = run(
            &r,
            &s,
            "scene.set_transform",
            json!({"id": "tgt", "translation": [0.0, 0.0, 10.0]}),
        );
        let q = r
            .run(
                "constraint.query",
                json!({"entity": "dst", "constraint": "ct_dst"}),
                Some(Project::of(&s)),
            )
            .unwrap();
        assert!(q.warnings.iter().any(|w| w.code == Code::AnimIkUnreachable));
        assert!(q.result["world_transform"].is_array());
        let set_out = r
            .run(
                "constraint.set",
                json!({"constraint": "ik5", "influence": 1.0, "enabled": true}),
                Some(Project::of(&s)),
            )
            .unwrap();
        assert!(
            set_out
                .warnings
                .iter()
                .any(|w| w.code == Code::AnimIkUnreachable)
        );

        // Animate /constraints/ik5/influence and verify constraint.remove returns scene.in_use.
        s = run(
            &r,
            &s,
            "anim.action_create",
            json!({"action": "fade", "fps": 30, "start": 0, "end": 1}),
        );
        s = run(
            &r,
            &s,
            "anim.key_set",
            json!({
                "action": "fade",
                "target": "/constraints/ik5/influence",
                "keys": [{"time": 0, "value": 0}, {"time": 1, "value": 1}]
            }),
        );
        s = run(
            &r,
            &s,
            "anim.driver_set",
            json!({
                "target": "/constraints/ik5/influence",
                "expression": "0.5",
                "variables": {}
            }),
        );
        assert_eq!(
            err(&r, &s, "constraint.remove", json!({"constraint": "ik5"})),
            Code::SceneInUse
        );

        // Missing target errors for every target-bearing constraint type.
        for kind in [
            "ik",
            "copy_location",
            "copy_rotation",
            "copy_transforms",
            "aim",
            "child_of",
        ] {
            let mut input = json!({"rig": "arm", "bone": "b4", "type": kind});
            if kind == "ik" {
                input["chain_length"] = json!(2);
            }
            assert_eq!(
                err(&r, &s, "constraint.add", input),
                Code::ConstraintTargetNotFound,
                "missing target for {kind}"
            );
        }
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"rig": "arm", "bone": "b4", "type": "ik", "target": "tgt"})
            ),
            Code::ConstraintChainInvalid
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "ik5", "influence": 2.0})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "ik5", "tolerance": 0.0})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "ik5", "max_iterations": 0})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "ik5", "chain_length": 9})
            ),
            Code::ConstraintChainInvalid
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "ct_dst", "target": "ghost"})
            ),
            Code::ConstraintTargetNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "ll_dst", "min": [5, 0, 0], "max": [1, 0, 0]})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "lr_dst", "min_degrees": [50, 0, 0], "max_degrees": [10, 0, 0]})
            ),
            Code::ConstraintInvalidValue
        );
        // Removing an unreferenced constraint succeeds.
        s = run(&r, &s, "constraint.remove", json!({"constraint": "ct_dst"}));
        assert!(!s.constraints.contains_key("ct_dst"));

        // Direct checks for empty/bone-only evaluate_scene, fallback bend axes, and target_world_matrix errors.
        let mut empty_eval = r.evaluate(&Scene::default()).unwrap();
        let _ = evaluate_scene(&Scene::default(), &mut empty_eval);
        let mut bone_only = s.clone();
        bone_only
            .constraints
            .retain(|_, c| matches!(c.owner, ConstraintOwner::Bone { .. }));
        let _ = evaluate_scene(&bone_only, &mut empty_eval);
        assert!(
            target_world_matrix(
                &ConstraintTarget::Entity { id: "ghost".into() },
                &BTreeMap::new(),
                &BTreeMap::new()
            )
            .is_err()
        );
        assert!(
            target_world_matrix(
                &ConstraintTarget::Bone {
                    rig: "ghost".into(),
                    bone: "x".into()
                },
                &BTreeMap::new(),
                &BTreeMap::new()
            )
            .is_err()
        );
        let no_pole = solve_two_bone_ik(
            DVec3::ZERO,
            DVec3::Y,
            DVec3::Y * 2.0,
            DVec3::Y * 1.4,
            None,
            0.0,
        );
        assert!(no_pole.residual_error < 1e-6);
        let mut straight_j = vec![
            DVec3::ZERO,
            DVec3::Z,
            DVec3::Z * 2.0,
            DVec3::Z * 3.0,
            DVec3::Z * 4.0,
        ];
        straight_j[2] = DVec3::new(0.0, 0.0, 2.0);
        let fab_col = solve_fabrik(
            &straight_j,
            &[1.0, 1.0, 1.0, 1.0],
            DVec3::new(0.0, 0.0, 2.5),
            None,
            1e-5,
            64,
        );
        assert!(fab_col.residual_error < 1e-4);

        // Additional add/set/remove validation error branches.
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"id": "ik5", "entity": "dst", "type": "limit_location"})
            ),
            Code::ConstraintExists
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"rig": "arm", "bone": "b4", "type": "ik", "chain_length": 2, "target": "tgt", "pole": "ghost"})
            ),
            Code::ConstraintTargetNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.add",
                json!({"entity": "dst", "type": "limit_location", "min": [0, 0, 0], "max": [1, 1, 1], "influence": 1.5})
            ),
            Code::ConstraintInvalidValue
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "cl_dst", "target": "ghost"})
            ),
            Code::ConstraintTargetNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "cr_dst", "target": "ghost"})
            ),
            Code::ConstraintTargetNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "ik2_zero", "target": "ghost"})
            ),
            Code::ConstraintTargetNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "ik2_zero", "pole": "ghost"})
            ),
            Code::ConstraintTargetNotFound
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "aim_t", "entity": "dst", "type": "aim", "target": "src"}),
        );
        s = run(
            &r,
            &s,
            "constraint.add",
            json!({"id": "co_t", "entity": "dst", "type": "child_of", "target": "src"}),
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "aim_t", "target": "ghost"})
            ),
            Code::ConstraintTargetNotFound
        );
        assert_eq!(
            err(
                &r,
                &s,
                "constraint.set",
                json!({"constraint": "co_t", "target": "ghost"})
            ),
            Code::ConstraintTargetNotFound
        );
        // Query pagination beyond total.
        let pq = r
            .run(
                "constraint.query",
                json!({"offset": 999}),
                Some(Project::of(&s)),
            )
            .unwrap();
        assert_eq!(pq.result["constraints"].as_array().unwrap().len(), 0);
        // Disabled constraint skipped cleanly.
        s = run(
            &r,
            &s,
            "constraint.set",
            json!({"constraint": "aim_t", "enabled": false}),
        );
        let _ = evaluate_all_constraints(&s, 0.0).unwrap();
    }
}
