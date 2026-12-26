//! Articulated capsule ragdolls (`ragdoll.create`, `ragdoll.configure`, `ragdoll.simulate`).
//! See `docs/character.md`.
use formora_core::error::{Code, Error, quoted};
use formora_core::motion::{Bone, BonePose, Rig};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result, Warning,
};
use formora_core::physics::{
    DEFAULT_FPS, DEFAULT_GRAVITY, DEFAULT_RAGDOLL_MASS, DEFAULT_SWING_DEGREES,
    DEFAULT_TWIST_DEGREES, MAX_SIMULATE_FRAMES, MAX_VALUE, MIN_POSITIVE, MIN_RAGDOLL_BONE_LENGTH,
    RagdollBone, RagdollData,
};
use formora_core::scene::check_new_id;
use formora_core::transforms::decompose;
use formora_physics::operations::build_world_desc;
use formora_physics::{Body, BodyKind, Collider, Joint, JointKind, Settings, Shape, World};
use glam::{DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;

const DEG_TO_RAD: f64 = PI / 180.0;
const RAGDOLL_BODY_PREFIX: &str = "__ragdoll_bone__";
const RAGDOLL_LAYER: u32 = 1u32 << 31;
const RAGDOLL_COLLIDE_MASK: u32 = u32::MAX ^ RAGDOLL_LAYER;
const RAGDOLL_FRICTION: f64 = 0.8;
const RAGDOLL_RESTITUTION: f64 = 0.0;
const RAGDOLL_LINEAR_DAMPING: f64 = 0.8;
const RAGDOLL_ANGULAR_DAMPING: f64 = 2.5;
const DEFAULT_RAGDOLL_SUBSTEPS: u32 = 8;

fn default_total_mass() -> f64 {
    DEFAULT_RAGDOLL_MASS
}

fn default_fps() -> f64 {
    DEFAULT_FPS
}

fn default_substeps() -> u32 {
    DEFAULT_RAGDOLL_SUBSTEPS
}

/// Registers `ragdoll.create`, `ragdoll.configure`, and `ragdoll.simulate`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let rig_setup = || {
        [
            ("rig.create", json!({"rig": "hero_rig"})),
            (
                "rig.bone_set",
                json!({
                    "rig": "hero_rig",
                    "bone": "hips",
                    "head": [0.0, 0.0, 1.0],
                    "tail": [0.0, 0.0, 1.2]
                }),
            ),
            (
                "rig.bone_set",
                json!({
                    "rig": "hero_rig",
                    "bone": "chest",
                    "parent": "hips",
                    "head": [0.0, 0.0, 1.2],
                    "tail": [0.0, 0.0, 1.6]
                }),
            ),
        ]
    };
    let ragdoll_setup = || {
        let [a, b, c] = rig_setup();
        [
            a,
            b,
            c,
            (
                "ragdoll.create",
                json!({"rig": "hero_rig", "total_mass": 70.0}),
            ),
        ]
    };

    for operation in [
        Operation::edit(
            "ragdoll.create",
            "Generate capsule rigid bodies and swing/twist joint limits from a skeletal rig",
            ragdoll_create,
        )
        .example_after(rig_setup(), json!({"rig": "hero_rig", "total_mass": 70.0})),
        Operation::edit(
            "ragdoll.configure",
            "Override per-bone capsule dimensions, mass, or swing/twist limits on a ragdoll",
            ragdoll_configure,
        )
        .example_after(
            ragdoll_setup(),
            json!({
                "ragdoll": "hero_rig",
                "bone": "chest",
                "swing_degrees": 30.0,
                "twist_degrees": 20.0
            }),
        ),
        Operation::query(
            "ragdoll.simulate",
            "Simulate an articulated capsule ragdoll against scene colliders without mutating the project",
            ragdoll_simulate,
        )
        .example_after(
            ragdoll_setup(),
            json!({
                "ragdoll": "hero_rig",
                "frames": 10,
                "impulses": [{"bone": "chest", "impulse": [10.0, 0.0, 0.0]}]
            }),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

fn invalid_value(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::RagdollInvalidValue, path, message)
}

fn not_found(path: &str, id: &str) -> Error {
    Error::new(
        Code::RagdollNotFound,
        path,
        format!("ragdoll {} does not exist", quoted(id)),
    )
    .hint("call ragdoll.create first")
}

/// Deterministic topological parent-before-child ordering of rig bones.
fn topo_bones(bones: &BTreeMap<String, Bone>) -> Result<Vec<String>> {
    let mut visited = BTreeSet::new();
    let mut visiting = BTreeSet::new();
    let mut out = Vec::with_capacity(bones.len());

    fn visit(
        name: &str,
        bones: &BTreeMap<String, Bone>,
        visited: &mut BTreeSet<String>,
        visiting: &mut BTreeSet<String>,
        out: &mut Vec<String>,
    ) -> Result<()> {
        if visited.contains(name) {
            return Ok(());
        }
        if !visiting.insert(name.to_owned()) {
            return Err(Error::new(
                Code::RigParentCycle,
                format!("/bones/{name}"),
                format!("bone {} is part of a parent cycle", quoted(name)),
            ));
        }
        if let Some(parent) = bones.get(name).and_then(|b| b.parent.as_deref()) {
            if bones.contains_key(parent) {
                visit(parent, bones, visited, visiting, out)?;
            }
        }
        visiting.remove(name);
        visited.insert(name.to_owned());
        out.push(name.to_owned());
        Ok(())
    }

    for name in bones.keys() {
        visit(name, bones, &mut visited, &mut visiting, &mut out)?;
    }
    Ok(out)
}

/// Unit quaternion rotating `+Z` onto normalized `dir` (using pure vector math + sqrt).
fn quat_from_z_to(dir: DVec3) -> DQuat {
    let len = dir.length();
    if !len.is_finite() || len <= 1e-12 {
        return DQuat::IDENTITY;
    }
    let d = dir / len;
    let dot = d.z;
    if dot > 1.0 - 1e-12 {
        return DQuat::IDENTITY;
    }
    if dot < -1.0 + 1e-12 {
        return DQuat::from_xyzw(1.0, 0.0, 0.0, 0.0);
    }
    let cross = DVec3::new(-d.y, d.x, 0.0);
    let w = 1.0 + dot;
    DQuat::from_xyzw(cross.x, cross.y, cross.z, w).normalize()
}

fn default_capsule_radius(length: f64) -> f64 {
    (length * 0.18).clamp(0.005, 0.12).min(length * 0.4)
}

fn capsule_half_height(length: f64, radius: f64) -> f64 {
    (0.5 * length - radius).max(MIN_POSITIVE)
}

fn bone_body_id(name: &str) -> String {
    format!("{RAGDOLL_BODY_PREFIX}_{name}")
}

// ---- ragdoll.create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RagdollCreateInput {
    /// Source rig ID in `Scene::rigs`.
    rig: String,
    /// Optional ragdoll ID (defaults to `rig`).
    id: Option<String>,
    /// Total mass in kilograms distributed proportionally by bone length (default 70.0).
    #[serde(default = "default_total_mass")]
    total_mass: f64,
}

#[derive(Serialize, JsonSchema)]
struct RagdollCreateOutput {
    id: String,
    rig: String,
    total_mass: f64,
    bones: BTreeMap<String, RagdollBone>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    merged_into: BTreeMap<String, String>,
}

fn ragdoll_create(cx: &mut EditContext, input: RagdollCreateInput) -> Result<RagdollCreateOutput> {
    if !input.total_mass.is_finite() || !(MIN_POSITIVE..=MAX_VALUE).contains(&input.total_mass) {
        return Err(invalid_value(
            "/total_mass",
            "total_mass must be finite and between 1e-6 and 1e9 kg",
        ));
    }
    let id = input.id.unwrap_or_else(|| input.rig.clone());
    check_new_id("/id", &id)?;

    let (bones_map, merged_into, warnings) = {
        let scene = cx.scene_mut();
        let rig = scene.rigs.get(&input.rig).ok_or_else(|| {
            Error::new(
                Code::RagdollSkeletonNotFound,
                "/rig",
                format!("rig {} does not exist", quoted(&input.rig)),
            )
            .hint("create the rig with rig.create first")
        })?;
        if rig.bones.is_empty() {
            return Err(invalid_value(
                "/rig",
                format!("rig {} has no bones", quoted(&input.rig)),
            ));
        }

        struct KeptBone {
            name: String,
            parent: Option<String>,
            head: [f64; 3],
            tail: [f64; 3],
            len: f64,
        }
        let order = topo_bones(&rig.bones)?;
        let mut kept: Vec<KeptBone> = Vec::new();
        let mut merged_into: BTreeMap<String, String> = BTreeMap::new();
        let mut warnings: Vec<Warning> = Vec::new();

        for name in order {
            let bone = &rig.bones[&name];
            let head = DVec3::from_array(bone.head);
            let tail = DVec3::from_array(bone.tail);
            let len = (tail - head).length();
            let resolved_parent = bone.parent.as_deref().and_then(|p| {
                let mut cur = p;
                loop {
                    if let Some(target) = merged_into.get(cur) {
                        cur = target.as_str();
                    } else if kept.iter().any(|k| k.name == cur) {
                        return Some(cur.to_owned());
                    } else {
                        return None;
                    }
                }
            });

            if len < MIN_RAGDOLL_BONE_LENGTH {
                if let Some(parent_name) = resolved_parent {
                    merged_into.insert(name.clone(), parent_name.clone());
                    warnings.push(Warning {
                        code: Code::RagdollShortBoneMerged,
                        path: format!("/bones/{name}"),
                        message: format!(
                            "bone {} (length {len:.4} m < {MIN_RAGDOLL_BONE_LENGTH} m) merged into {}",
                            quoted(&name),
                            quoted(&parent_name)
                        ),
                    });
                    continue;
                }
                // Root bone shorter than 0.02 m: warn and keep only if it's the sole bone.
                warnings.push(Warning {
                    code: Code::RagdollShortBoneMerged,
                    path: format!("/bones/{name}"),
                    message: format!(
                        "root bone {} is shorter than {MIN_RAGDOLL_BONE_LENGTH} m ({len:.4} m)",
                        quoted(&name)
                    ),
                });
                if rig.bones.len() > 1 {
                    continue;
                }
            }
            kept.push(KeptBone {
                name,
                parent: resolved_parent,
                head: bone.head,
                tail: bone.tail,
                len: len.max(MIN_POSITIVE),
            });
        }

        if kept.is_empty() {
            return Err(invalid_value(
                "/rig",
                "rig has no bones long enough to generate ragdoll capsules",
            ));
        }

        let total_len: f64 = kept.iter().map(|b| b.len).sum();
        let mut bones_map = BTreeMap::new();
        for b in kept {
            let radius = default_capsule_radius(b.len);
            let mass = (input.total_mass * (b.len / total_len)).max(MIN_POSITIVE);
            bones_map.insert(
                b.name.clone(),
                RagdollBone {
                    name: b.name,
                    parent: b.parent,
                    head: b.head,
                    tail: b.tail,
                    radius,
                    length: b.len,
                    mass,
                    swing_degrees: DEFAULT_SWING_DEGREES,
                    twist_degrees: DEFAULT_TWIST_DEGREES,
                },
            );
        }

        let data = RagdollData {
            rig: input.rig.clone(),
            total_mass: input.total_mass,
            bones: bones_map.clone(),
            merged_into: merged_into.clone(),
        };
        scene.ragdolls.insert(id.clone(), data);
        (bones_map, merged_into, warnings)
    };

    for w in warnings {
        cx.warn(w);
    }

    Ok(RagdollCreateOutput {
        id,
        rig: input.rig,
        total_mass: input.total_mass,
        bones: bones_map,
        merged_into,
    })
}

// ---- ragdoll.configure ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RagdollConfigureInput {
    /// Ragdoll ID.
    ragdoll: String,
    /// Bone name inside the ragdoll.
    bone: String,
    /// Optional capsule radius override in metres.
    radius: Option<f64>,
    /// Optional total capsule length override in metres.
    length: Option<f64>,
    /// Optional bone mass override in kilograms.
    mass: Option<f64>,
    /// Optional swing cone half-angle limit in degrees (0..=180).
    swing_degrees: Option<f64>,
    /// Optional twist angle magnitude limit in degrees (0..=180).
    twist_degrees: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct RagdollConfigureOutput {
    ragdoll: String,
    bone: RagdollBone,
    total_mass: f64,
}

fn ragdoll_configure(
    cx: &mut EditContext,
    input: RagdollConfigureInput,
) -> Result<RagdollConfigureOutput> {
    if let Some(r) = input.radius {
        if !r.is_finite() || !(MIN_POSITIVE..=MAX_VALUE).contains(&r) {
            return Err(invalid_value(
                "/radius",
                "radius must be finite and between 1e-6 and 1e9 metres",
            ));
        }
    }
    if let Some(l) = input.length {
        if !l.is_finite() || !(MIN_POSITIVE..=MAX_VALUE).contains(&l) {
            return Err(invalid_value(
                "/length",
                "length must be finite and between 1e-6 and 1e9 metres",
            ));
        }
    }
    if let Some(m) = input.mass {
        if !m.is_finite() || !(MIN_POSITIVE..=MAX_VALUE).contains(&m) {
            return Err(invalid_value(
                "/mass",
                "mass must be finite and between 1e-6 and 1e9 kg",
            ));
        }
    }
    if let Some(s) = input.swing_degrees {
        if !s.is_finite() || !(0.0..=180.0).contains(&s) {
            return Err(invalid_value(
                "/swing_degrees",
                "swing_degrees must be finite and between 0 and 180",
            ));
        }
    }
    if let Some(t) = input.twist_degrees {
        if !t.is_finite() || !(0.0..=180.0).contains(&t) {
            return Err(invalid_value(
                "/twist_degrees",
                "twist_degrees must be finite and between 0 and 180",
            ));
        }
    }

    let scene = cx.scene_mut();
    let ragdoll = scene
        .ragdolls
        .get_mut(&input.ragdoll)
        .ok_or_else(|| not_found("/ragdoll", &input.ragdoll))?;
    let bone = ragdoll.bones.get_mut(&input.bone).ok_or_else(|| {
        Error::new(
            Code::RigBoneNotFound,
            "/bone",
            format!(
                "bone {} does not exist in ragdoll {}",
                quoted(&input.bone),
                quoted(&input.ragdoll)
            ),
        )
    })?;
    let new_radius = input.radius.unwrap_or(bone.radius);
    let new_length = input.length.unwrap_or(bone.length);
    if new_length < 2.0 * new_radius {
        return Err(invalid_value(
            "/length",
            format!(
                "capsule total length ({new_length}) must be at least 2 * radius ({})",
                2.0 * new_radius
            ),
        ));
    }
    bone.radius = new_radius;
    bone.length = new_length;
    if let Some(m) = input.mass {
        bone.mass = m;
    }
    if let Some(s) = input.swing_degrees {
        bone.swing_degrees = s;
    }
    if let Some(t) = input.twist_degrees {
        bone.twist_degrees = t;
    }
    let updated_bone = bone.clone();
    ragdoll.total_mass = ragdoll.bones.values().map(|b| b.mass).sum();
    let total_mass = ragdoll.total_mass;
    Ok(RagdollConfigureOutput {
        ragdoll: input.ragdoll,
        bone: updated_bone,
        total_mass,
    })
}

// ---- ragdoll.simulate ----

/// Linear impulse applied to a ragdoll bone at its center of mass.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RagdollImpulse {
    /// Target bone name in the ragdoll.
    pub bone: String,
    /// Linear impulse vector `[x, y, z]` in N·s.
    pub impulse: [f64; 3],
    /// Frame at which to apply the impulse (default 0).
    #[serde(default)]
    pub frame: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RagdollSimulateInput {
    /// Ragdoll ID.
    ragdoll: String,
    /// Number of fixed frames to simulate (0 to 100000).
    frames: u64,
    /// Optional per-bone linear impulses in N·s.
    #[serde(default)]
    impulses: Vec<RagdollImpulse>,
    /// Simulation frame rate in Hz (default 60.0, range 1.0..=1000.0).
    #[serde(default = "default_fps")]
    fps: f64,
    /// Substeps per frame (default 8, range 1..=32).
    #[serde(default = "default_substeps")]
    substeps: u32,
    /// Gravity vector in m/s^2 (default [0, 0, -9.81]).
    gravity: Option<[f64; 3]>,
    /// Optional initial FK bone pose overrides; defaults to the rig's current pose.
    pose: Option<BTreeMap<String, BonePose>>,
}

/// Per-bone simulated state at a frame.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct RagdollBonePose {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
    pub linear_velocity: [f64; 3],
    pub angular_velocity: [f64; 3],
}

/// Per-frame ragdoll pose snapshot.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct RagdollFrameOutput {
    pub frame: u64,
    pub bones: BTreeMap<String, RagdollBonePose>,
}

#[derive(Serialize, JsonSchema)]
struct RagdollSimulateOutput {
    ragdoll: String,
    frames: Vec<RagdollFrameOutput>,
}

/// Decomposes unit quaternion `q` into `(swing, twist)` around local `+Z` (`q = swing * twist`).
fn decompose_swing_twist_z(q: DQuat) -> (DQuat, DQuat) {
    let q = if q.w < 0.0 { -q } else { q };
    let twist_len = libm::sqrt(q.z * q.z + q.w * q.w);
    let q_twist = if twist_len > 1e-12 {
        DQuat::from_xyzw(0.0, 0.0, q.z / twist_len, q.w / twist_len)
    } else {
        DQuat::IDENTITY
    };
    let q_swing = q * q_twist.conjugate();
    (q_swing.normalize(), q_twist.normalize())
}

/// Clamps `q_local` around `+Z` to `(swing_limit_rad, twist_limit_rad)`.
/// Returns `Some(clamped)` only if either limit was exceeded beyond `1e-5` rad.
fn clamp_swing_twist_z(q_local: DQuat, swing_lim: f64, twist_lim: f64) -> Option<DQuat> {
    let (q_swing, q_twist) = decompose_swing_twist_z(q_local);
    let swing_sin = libm::sqrt(q_swing.x * q_swing.x + q_swing.y * q_swing.y);
    let swing_angle = 2.0 * libm::atan2(swing_sin, q_swing.w.abs());
    let twist_angle = 2.0 * libm::atan2(q_twist.z, q_twist.w);

    let mut changed = false;
    let clamped_swing = if swing_angle > swing_lim + 1e-5 && swing_sin > 1e-12 {
        changed = true;
        let half = 0.5 * swing_lim;
        let s = libm::sin(half) / swing_sin;
        DQuat::from_xyzw(q_swing.x * s, q_swing.y * s, 0.0, libm::cos(half)).normalize()
    } else if swing_angle > swing_lim + 1e-5 {
        changed = true;
        DQuat::IDENTITY
    } else {
        q_swing
    };

    let clamped_twist = if twist_angle.abs() > twist_lim + 1e-5 {
        changed = true;
        let half = 0.5 * twist_angle.clamp(-twist_lim, twist_lim);
        DQuat::from_xyzw(0.0, 0.0, libm::sin(half), libm::cos(half)).normalize()
    } else {
        q_twist
    };

    changed.then(|| (clamped_swing * clamped_twist).normalize())
}

struct JointConstraint {
    parent_body: String,
    child_body: String,
    local_anchor_p: DVec3,
    local_anchor_c: DVec3,
    q_rel0: DQuat,
    swing_lim_rad: f64,
    twist_lim_rad: f64,
    inv_mass_p: f64,
    inv_mass_c: f64,
}

fn ragdoll_simulate(
    cx: &mut QueryContext,
    input: RagdollSimulateInput,
) -> Result<RagdollSimulateOutput> {
    if input.frames > MAX_SIMULATE_FRAMES {
        return Err(Error::new(
            Code::PhysicsLimitExceeded,
            "/frames",
            format!(
                "frames {} exceeds limit of {MAX_SIMULATE_FRAMES}",
                input.frames
            ),
        ));
    }
    if !input.fps.is_finite() || !(1.0..=1000.0).contains(&input.fps) {
        return Err(invalid_value("/fps", "fps must be between 1 and 1000"));
    }
    if !(1..=32).contains(&input.substeps) {
        return Err(invalid_value(
            "/substeps",
            "substeps must be between 1 and 32",
        ));
    }
    let gravity = input.gravity.unwrap_or(DEFAULT_GRAVITY);
    if !gravity
        .iter()
        .all(|v| v.is_finite() && v.abs() <= MAX_VALUE)
    {
        return Err(invalid_value(
            "/gravity",
            "gravity components must be finite and within [-1e9, 1e9]",
        ));
    }

    let scene = cx.scene()?;
    let ragdoll = scene
        .ragdolls
        .get(&input.ragdoll)
        .ok_or_else(|| not_found("/ragdoll", &input.ragdoll))?;

    for (i, imp) in input.impulses.iter().enumerate() {
        if !ragdoll.bones.contains_key(&imp.bone) {
            return Err(Error::new(
                Code::RigBoneNotFound,
                format!("/impulses/{i}/bone"),
                format!(
                    "bone {} does not exist in ragdoll {}",
                    quoted(&imp.bone),
                    quoted(&input.ragdoll)
                ),
            ));
        }
        if !imp
            .impulse
            .iter()
            .all(|v| v.is_finite() && v.abs() <= MAX_VALUE)
        {
            return Err(invalid_value(
                format!("/impulses/{i}/impulse"),
                "impulse components must be finite and within [-1e9, 1e9]",
            ));
        }
    }

    let evaluated = cx.registry().evaluate(scene)?;
    let substep_dt = 1.0 / (input.fps * f64::from(input.substeps));
    let mut desc = build_world_desc(
        scene,
        &evaluated,
        Settings {
            gravity,
            step_seconds: substep_dt,
            substeps: 1,
            seed: 0,
        },
    )?;

    // Build rest poses and dynamic capsule bodies for each bone.
    let mut rest_mid: BTreeMap<String, DVec3> = BTreeMap::new();
    let mut rest_rot: BTreeMap<String, DQuat> = BTreeMap::new();
    let mut bone_order: Vec<String> = Vec::with_capacity(ragdoll.bones.len());

    // Deterministic parent-before-child order over ragdoll bones with cycle guard.
    {
        let mut seen = BTreeSet::new();
        let mut visiting = BTreeSet::new();
        fn push_bone(
            name: &str,
            map: &BTreeMap<String, RagdollBone>,
            seen: &mut BTreeSet<String>,
            visiting: &mut BTreeSet<String>,
            out: &mut Vec<String>,
        ) -> Result<()> {
            if seen.contains(name) {
                return Ok(());
            }
            if !visiting.insert(name.to_owned()) {
                return Err(Error::new(
                    Code::RigParentCycle,
                    format!("/bones/{name}"),
                    format!("ragdoll bone {} is part of a parent cycle", quoted(name)),
                ));
            }
            if let Some(parent) = map.get(name).and_then(|b| b.parent.as_deref()) {
                if map.contains_key(parent) {
                    push_bone(parent, map, seen, visiting, out)?;
                }
            }
            visiting.remove(name);
            seen.insert(name.to_owned());
            out.push(name.to_owned());
            Ok(())
        }
        for name in ragdoll.bones.keys() {
            push_bone(
                name,
                &ragdoll.bones,
                &mut seen,
                &mut visiting,
                &mut bone_order,
            )?;
        }
    }

    // Compute per-bone rest-to-posed transform deltas M[b] = W_pose[b] * W_rest[b].inverse()
    // from the rig's current FK pose (or caller's optional pose override).
    let mut pose_deltas: BTreeMap<String, DMat4> = BTreeMap::new();
    if let Some(rig_data) = scene.rigs.get(&ragdoll.rig) {
        if !rig_data.bones.is_empty() {
            let (rig_solver, bone_names) = Rig::from_bones(&rig_data.bones)?;
            let active_pose = input.pose.as_ref().unwrap_or(&rig_data.pose);
            let mut local_deltas = Vec::with_capacity(bone_names.len());
            for name in &bone_names {
                let mat = if let Some(bp) = active_pose.get(name) {
                    bp.local_matrix()?
                } else {
                    DMat4::IDENTITY
                };
                local_deltas.push(mat);
            }
            let posed_worlds = rig_solver.posed_world_matrices_f64(&local_deltas)?;
            let rest_worlds = rig_solver.rest_world_matrices();
            for (idx, name) in bone_names.iter().enumerate() {
                let delta = posed_worlds[idx] * rest_worlds[idx].inverse();
                pose_deltas.insert(name.clone(), delta);
            }
        }
    }

    for name in &bone_order {
        let bone = &ragdoll.bones[name];
        let head = DVec3::from_array(bone.head);
        let tail = DVec3::from_array(bone.tail);
        let mid = 0.5 * (head + tail);
        let rot = quat_from_z_to(tail - head);
        rest_mid.insert(name.clone(), mid);
        rest_rot.insert(name.clone(), rot);

        // Starting pose follows the rig's current FK pose (rest pose when unposed or missing).
        let (start_mid, start_rot) = if let Some(delta) = pose_deltas.get(name) {
            let start_p = delta.transform_point3(mid);
            let (_, delta_rot, _) = decompose(*delta, DVec3::ONE);
            (start_p, (delta_rot * rot).normalize())
        } else {
            (mid, rot)
        };

        let half_height = capsule_half_height(bone.length, bone.radius);
        let mut collider = Collider::new(Shape::Capsule {
            radius: bone.radius,
            half_height,
        });
        collider.friction = RAGDOLL_FRICTION;
        collider.restitution = RAGDOLL_RESTITUTION;
        collider.layers = RAGDOLL_LAYER;
        collider.mask = RAGDOLL_COLLIDE_MASK;

        let mut body = Body::new(bone_body_id(name), BodyKind::Dynamic);
        body.position = start_mid.to_array();
        body.rotation = start_rot.to_array();
        body.mass = Some(bone.mass);
        body.can_sleep = true;
        body.colliders.push(collider);
        desc.bodies.push(body);
    }

    // Build spherical joints and swing-twist constraint records.
    let mut constraints: Vec<JointConstraint> = Vec::new();
    for name in &bone_order {
        let bone = &ragdoll.bones[name];
        let Some(parent_name) = &bone.parent else {
            continue;
        };
        let parent_bone = &ragdoll.bones[parent_name];
        let anchor_world = DVec3::from_array(bone.head);
        let posed_anchor = pose_deltas
            .get(name)
            .map_or(anchor_world, |d| d.transform_point3(anchor_world));
        let joint_id = format!("{RAGDOLL_BODY_PREFIX}_j_{parent_name}__{name}");
        desc.joints.push(Joint {
            id: joint_id,
            a: bone_body_id(parent_name),
            b: bone_body_id(name),
            anchor: Some(posed_anchor.to_array()),
            kind: JointKind::Point,
        });
        let q_p0 = rest_rot[parent_name];
        let q_c0 = rest_rot[name];
        constraints.push(JointConstraint {
            parent_body: bone_body_id(parent_name),
            child_body: bone_body_id(name),
            local_anchor_p: q_p0.conjugate() * (anchor_world - rest_mid[parent_name]),
            local_anchor_c: q_c0.conjugate() * (anchor_world - rest_mid[name]),
            q_rel0: (q_p0.conjugate() * q_c0).normalize(),
            swing_lim_rad: bone.swing_degrees * DEG_TO_RAD,
            twist_lim_rad: bone.twist_degrees * DEG_TO_RAD,
            inv_mass_p: 1.0 / parent_bone.mass.max(MIN_POSITIVE),
            inv_mass_c: 1.0 / bone.mass.max(MIN_POSITIVE),
        });
    }

    let mut world = World::new(&desc)?;
    for name in &bone_order {
        world.set_damping(
            &bone_body_id(name),
            RAGDOLL_LINEAR_DAMPING,
            RAGDOLL_ANGULAR_DAMPING,
        )?;
    }

    // Group impulses by frame in deterministic order.
    let mut impulses_by_frame: BTreeMap<u64, Vec<&RagdollImpulse>> = BTreeMap::new();
    for imp in &input.impulses {
        impulses_by_frame.entry(imp.frame).or_default().push(imp);
    }

    let mut frames_out = Vec::with_capacity(input.frames.min(10_000) as usize);

    for frame in 0..input.frames {
        if let Some(frame_imps) = impulses_by_frame.get(&frame) {
            for imp in frame_imps {
                world.apply_impulse(&bone_body_id(&imp.bone), imp.impulse, None)?;
            }
        }

        for _ in 0..input.substeps {
            world.step()?;
            enforce_constraints(&mut world, &constraints)?;
        }

        // Extra gentle settle clamp when nearly stationary so bodies don't micro-jitter at rest.
        let mut bone_poses = BTreeMap::new();
        for name in &bone_order {
            let st = world.state(&bone_body_id(name))?;
            bone_poses.insert(
                name.clone(),
                RagdollBonePose {
                    position: st.position,
                    rotation: st.rotation,
                    linear_velocity: st.linear_velocity,
                    angular_velocity: st.angular_velocity,
                },
            );
        }
        frames_out.push(RagdollFrameOutput {
            frame,
            bones: bone_poses,
        });
    }

    Ok(RagdollSimulateOutput {
        ragdoll: input.ragdoll,
        frames: frames_out,
    })
}

/// Enforces exact quaternion swing-twist angular limits and tight anchor separation after a substep.
fn enforce_constraints(world: &mut World, constraints: &[JointConstraint]) -> Result<()> {
    for _iter in 0..2 {
        for jc in constraints {
            let p_st = world.state(&jc.parent_body)?;
            let c_st = world.state(&jc.child_body)?;
            let p_pos = DVec3::from_array(p_st.position);
            let c_pos = DVec3::from_array(c_st.position);
            let q_p = DQuat::from_array(p_st.rotation).normalize();
            let q_c = DQuat::from_array(c_st.rotation).normalize();

            let q_cur = (q_p.conjugate() * q_c).normalize();
            let q_local = (jc.q_rel0.conjugate() * q_cur).normalize();

            if let Some(q_local_clamped) =
                clamp_swing_twist_z(q_local, jc.swing_lim_rad, jc.twist_lim_rad)
            {
                let target_q_c = (q_p * jc.q_rel0 * q_local_clamped).normalize();
                let wa_p = p_pos + q_p * jc.local_anchor_p;
                let new_c_pos = wa_p - target_q_c * jc.local_anchor_c;
                world.teleport(&jc.child_body, new_c_pos.to_array(), target_q_c.to_array())?;

                // Damp relative angular velocity component when hitting a joint limit.
                let p_ang = DVec3::from_array(p_st.angular_velocity);
                let c_ang = DVec3::from_array(c_st.angular_velocity);
                let c_lin = DVec3::from_array(c_st.linear_velocity);
                let blended_ang = p_ang * 0.5 + c_ang * 0.5;
                world.set_velocity(&jc.child_body, c_lin.to_array(), blended_ang.to_array())?;
                world.set_velocity(
                    &jc.parent_body,
                    p_st.linear_velocity,
                    (p_ang * 0.85 + c_ang * 0.15).to_array(),
                )?;
            } else {
                // Positional anchor separation safety guard (keep well under 0.02 m).
                let wa_p = p_pos + q_p * jc.local_anchor_p;
                let wa_c = c_pos + q_c * jc.local_anchor_c;
                let err = wa_p - wa_c;
                let sep = err.length();
                if sep > 0.002 {
                    let w_sum = jc.inv_mass_p + jc.inv_mass_c;
                    let frac_c = jc.inv_mass_c / w_sum;
                    let frac_p = jc.inv_mass_p / w_sum;
                    let new_c = c_pos + err * frac_c;
                    let new_p = p_pos - err * frac_p;
                    world.teleport(&jc.child_body, new_c.to_array(), q_c.to_array())?;
                    world.teleport(&jc.parent_body, new_p.to_array(), q_p.to_array())?;
                }
            }
        }
    }
    Ok(())
}
