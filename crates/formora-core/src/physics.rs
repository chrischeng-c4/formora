//! Authored physics data stored in a [`Scene`]. Units: metres, kilograms, seconds, degrees.
use crate::scene::{Scene, SceneError, fail, unit_rotation, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MAX_DYNAMIC_KINEMATIC_BODIES: usize = 10_000;
pub const MAX_STATIC_BODIES: usize = 100_000;
pub const MAX_HULL_POINTS: usize = 4_096;
pub const MAX_TRIANGLES: usize = 1_000_000;
pub const MAX_JOINTS: usize = 10_000;
pub const MAX_FIELDS: usize = 64;
pub const MAX_VALUE: f64 = 1e9;
pub const MIN_POSITIVE: f64 = 1e-6;
pub const DEFAULT_DENSITY: f64 = 1000.0;
pub const DEFAULT_FRICTION: f64 = 0.5;
pub const DEFAULT_LAYERS: u32 = 1;
pub const DEFAULT_MASK: u32 = u32::MAX;
pub const DEFAULT_GRAVITY: [f64; 3] = [0.0, 0.0, -9.81];
pub const DEFAULT_FPS: f64 = 60.0;
pub const MAX_SIMULATE_FRAMES: u64 = 100_000;
pub const DEFAULT_CHARACTER_RADIUS: f64 = 0.35;
pub const DEFAULT_CHARACTER_HEIGHT: f64 = 1.8;
pub const DEFAULT_MAX_SLOPE_DEGREES: f64 = 45.0;
pub const DEFAULT_STEP_HEIGHT: f64 = 0.35;
pub const MIN_RAGDOLL_BONE_LENGTH: f64 = 0.02;
pub const DEFAULT_RAGDOLL_MASS: f64 = 70.0;
pub const DEFAULT_SWING_DEGREES: f64 = 45.0;
pub const DEFAULT_TWIST_DEGREES: f64 = 30.0;

fn default_gravity() -> [f64; 3] {
    DEFAULT_GRAVITY
}

fn default_character_radius() -> f64 {
    DEFAULT_CHARACTER_RADIUS
}

fn default_character_height() -> f64 {
    DEFAULT_CHARACTER_HEIGHT
}

fn default_max_slope_degrees() -> f64 {
    DEFAULT_MAX_SLOPE_DEGREES
}

fn default_step_height() -> f64 {
    DEFAULT_STEP_HEIGHT
}

fn default_swing_degrees() -> f64 {
    DEFAULT_SWING_DEGREES
}

fn default_twist_degrees() -> f64 {
    DEFAULT_TWIST_DEGREES
}

fn is_default_gravity(g: &[f64; 3]) -> bool {
    *g == DEFAULT_GRAVITY
}

/// Kinematic capsule character controller configuration stored per entity in `Scene::characters`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CharacterConfig {
    /// Capsule radius in metres (default 0.35).
    #[serde(default = "default_character_radius")]
    pub radius: f64,
    /// Total capsule height in metres including both hemisphere caps (default 1.8).
    #[serde(default = "default_character_height")]
    pub height: f64,
    /// Maximum walkable slope angle from horizontal in degrees (default 45.0, range 0.0..=89.9).
    #[serde(default = "default_max_slope_degrees")]
    pub max_slope_degrees: f64,
    /// Maximum auto-step obstacle height in metres (default 0.35, range 0.0..=height).
    #[serde(default = "default_step_height")]
    pub step_height: f64,
    /// Gravity acceleration vector in m/s^2 (default [0, 0, -9.81]).
    #[serde(
        default = "default_gravity",
        skip_serializing_if = "is_default_gravity"
    )]
    pub gravity: [f64; 3],
}

impl Default for CharacterConfig {
    fn default() -> Self {
        Self {
            radius: DEFAULT_CHARACTER_RADIUS,
            height: DEFAULT_CHARACTER_HEIGHT,
            max_slope_degrees: DEFAULT_MAX_SLOPE_DEGREES,
            step_height: DEFAULT_STEP_HEIGHT,
            gravity: DEFAULT_GRAVITY,
        }
    }
}

/// One bone segment capsule body inside a [`RagdollData`] definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RagdollBone {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub head: [f64; 3],
    pub tail: [f64; 3],
    /// Capsule radius in metres.
    pub radius: f64,
    /// Total capsule length along its axis in metres.
    pub length: f64,
    /// Body mass in kilograms.
    pub mass: f64,
    /// Maximum swing cone half-angle in degrees (0..=180).
    #[serde(default = "default_swing_degrees")]
    pub swing_degrees: f64,
    /// Maximum twist angle magnitude in degrees (0..=180).
    #[serde(default = "default_twist_degrees")]
    pub twist_degrees: f64,
}

/// Articulated capsule ragdoll definition keyed by ragdoll ID in `Scene::ragdolls`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RagdollData {
    pub rig: String,
    pub total_mass: f64,
    pub bones: std::collections::BTreeMap<String, RagdollBone>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub merged_into: std::collections::BTreeMap<String, String>,
}

fn default_density() -> f64 {
    DEFAULT_DENSITY
}

fn default_friction() -> f64 {
    DEFAULT_FRICTION
}

fn default_layers() -> u32 {
    DEFAULT_LAYERS
}

fn default_mask() -> u32 {
    DEFAULT_MASK
}

fn default_true() -> bool {
    true
}

fn identity_rotation() -> [f64; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

fn is_zero_vec(v: &[f64; 3]) -> bool {
    *v == [0.0, 0.0, 0.0]
}

fn is_identity_rotation(q: &[f64; 4]) -> bool {
    *q == identity_rotation()
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(b: &bool) -> bool {
    *b
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PhysicsBodyKind {
    Static,
    Dynamic,
    Kinematic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PhysicsBody {
    pub kind: PhysicsBodyKind,
    /// kg/m^3. Used as the default density for this entity's collider.
    #[serde(default = "default_density")]
    pub density: f64,
    /// Optional explicit mass in kg overriding collider density.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mass: Option<f64>,
    #[serde(default, skip_serializing_if = "is_zero_vec")]
    pub linear_velocity: [f64; 3],
    #[serde(default, skip_serializing_if = "is_zero_vec")]
    pub angular_velocity: [f64; 3],
    #[serde(default, skip_serializing_if = "is_false")]
    pub ccd: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub can_sleep: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub asleep: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

impl PhysicsBody {
    pub fn new(kind: PhysicsBodyKind) -> Self {
        Self {
            kind,
            density: DEFAULT_DENSITY,
            mass: None,
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            ccd: false,
            can_sleep: true,
            asleep: false,
            enabled: true,
        }
    }
}

/// Collider shape in local entity space. Capsules and cylinders lie along Z.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhysicsShape {
    Sphere {
        /// Radius in metres.
        radius: f64,
    },
    Box {
        /// Half extents along X, Y, Z in metres.
        half_extents: [f64; 3],
    },
    Capsule {
        /// Radius in metres.
        radius: f64,
        /// Half height of the straight cylinder section along Z in metres.
        half_height: f64,
    },
    Cylinder {
        /// Radius in metres.
        radius: f64,
        /// Half height along Z in metres.
        half_height: f64,
    },
    ConvexHull {
        /// Local-space points in metres. Omit to derive from entity geometry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        points: Option<Vec<[f64; 3]>>,
    },
    Trimesh {
        /// Local-space vertices in metres. Omit with triangles to derive from entity geometry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vertices: Option<Vec<[f64; 3]>>,
        /// Triangle vertex indices.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        triangles: Option<Vec<[u32; 3]>>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PhysicsCollider {
    pub shape: PhysicsShape,
    #[serde(default, skip_serializing_if = "is_zero_vec")]
    pub position: [f64; 3],
    #[serde(
        default = "identity_rotation",
        skip_serializing_if = "is_identity_rotation"
    )]
    pub rotation: [f64; 4],
    #[serde(default = "default_friction")]
    pub friction: f64,
    #[serde(default)]
    pub restitution: f64,
    /// Optional density override in kg/m^3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<f64>,
    #[serde(default = "default_layers")]
    pub layers: u32,
    #[serde(default = "default_mask")]
    pub mask: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sensor: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PhysicsJoint {
    pub a: String,
    pub b: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<[f64; 3]>,
    pub kind: PhysicsJointKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhysicsJointKind {
    Fixed,
    Point,
    Hinge {
        axis: [f64; 3],
        /// `[min, max]` in degrees within -180 to 180 and span at most 270.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limits_degrees: Option<[f64; 2]>,
    },
    Slider {
        axis: [f64; 3],
        /// `[min, max]` in metres.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limits: Option<[f64; 2]>,
    },
    Spring {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_a: Option<[f64; 3]>,
        rest_length: f64,
        stiffness: f64,
        damping: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PhysicsField {
    pub kind: PhysicsFieldKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhysicsFieldKind {
    Uniform {
        force: [f64; 3],
    },
    Point {
        position: [f64; 3],
        strength: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
    },
    Vortex {
        position: [f64; 3],
        axis: [f64; 3],
        strength: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
    },
    Turbulence {
        strength: f64,
        size: f64,
        period: f64,
    },
    Drag {
        coefficient: f64,
    },
}

fn bounded(v: f64) -> bool {
    v.is_finite() && v.abs() <= MAX_VALUE
}

fn bounded_vec(v: &[f64; 3]) -> bool {
    v.iter().all(|n| bounded(*n))
}

fn positive(v: f64) -> bool {
    (MIN_POSITIVE..=MAX_VALUE).contains(&v)
}

fn check_vec_nonzero(v: &[f64; 3], label: &str) -> Result<(), SceneError> {
    if !bounded_vec(v) || (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt() < MIN_POSITIVE {
        return fail(label);
    }
    Ok(())
}

/// Validates authored physics maps on `scene`.
pub(crate) fn validate(scene: &Scene) -> Result<(), SceneError> {
    let mut dynamic_kinematic = 0usize;
    let mut statics = 0usize;
    for (id, body) in &scene.physics_bodies {
        if !valid_id(id) || !scene.entities.contains_key(id) {
            return fail(format!("invalid physics body entity: {id}"));
        }
        match body.kind {
            PhysicsBodyKind::Static => statics += 1,
            PhysicsBodyKind::Dynamic | PhysicsBodyKind::Kinematic => dynamic_kinematic += 1,
        }
        if !positive(body.density)
            || body.mass.is_some_and(|m| !positive(m))
            || !bounded_vec(&body.linear_velocity)
            || !bounded_vec(&body.angular_velocity)
            || (body.kind != PhysicsBodyKind::Dynamic
                && (body.linear_velocity != [0.0; 3] || body.angular_velocity != [0.0; 3]))
        {
            return fail(format!("invalid physics body: {id}"));
        }
    }
    if dynamic_kinematic > MAX_DYNAMIC_KINEMATIC_BODIES || statics > MAX_STATIC_BODIES {
        return fail("physics body limit exceeded");
    }
    for (id, collider) in &scene.physics_colliders {
        let Some(body) = scene.physics_bodies.get(id) else {
            return fail(format!("physics collider without body: {id}"));
        };
        if !bounded_vec(&collider.position)
            || !unit_rotation(&collider.rotation)
            || !(0.0..=MAX_VALUE).contains(&collider.friction)
            || !(0.0..=1.0).contains(&collider.restitution)
            || collider.density.is_some_and(|d| !positive(d))
        {
            return fail(format!("invalid physics collider: {id}"));
        }
        if body.kind == PhysicsBodyKind::Dynamic
            && matches!(collider.shape, PhysicsShape::Trimesh { .. })
        {
            return fail(format!(
                "physics.dynamic_trimesh: dynamic body {id} cannot have a trimesh collider"
            ));
        }
        validate_shape(&collider.shape, id)?;
    }
    if scene.physics_joints.len() > MAX_JOINTS {
        return fail("physics joint limit exceeded");
    }
    for (id, joint) in &scene.physics_joints {
        if !valid_id(id) || joint.a == joint.b {
            return fail(format!("invalid physics joint: {id}"));
        }
        let Some(body_a) = scene.physics_bodies.get(&joint.a) else {
            return fail(format!("physics joint {id}: missing body {}", joint.a));
        };
        let Some(body_b) = scene.physics_bodies.get(&joint.b) else {
            return fail(format!("physics joint {id}: missing body {}", joint.b));
        };
        if body_a.kind != PhysicsBodyKind::Dynamic && body_b.kind != PhysicsBodyKind::Dynamic {
            return fail(format!("physics joint {id}: requires a dynamic body"));
        }
        if joint.anchor.is_some_and(|a| !bounded_vec(&a)) {
            return fail(format!("invalid physics joint anchor: {id}"));
        }
        match &joint.kind {
            PhysicsJointKind::Fixed | PhysicsJointKind::Point => {}
            PhysicsJointKind::Hinge {
                axis,
                limits_degrees,
            } => {
                check_vec_nonzero(axis, &format!("invalid physics joint axis: {id}"))?;
                if let Some([min, max]) = limits_degrees {
                    if !bounded(*min)
                        || !bounded(*max)
                        || *min > *max
                        || *min < -180.0
                        || *max > 180.0
                        || max - min > 270.0
                    {
                        return fail(format!("invalid physics joint limits: {id}"));
                    }
                }
            }
            PhysicsJointKind::Slider { axis, limits } => {
                check_vec_nonzero(axis, &format!("invalid physics joint axis: {id}"))?;
                if let Some([min, max]) = limits {
                    if !bounded(*min) || !bounded(*max) || min > max {
                        return fail(format!("invalid physics joint limits: {id}"));
                    }
                }
            }
            PhysicsJointKind::Spring {
                anchor_a,
                rest_length,
                stiffness,
                damping,
            } => {
                if anchor_a.is_some_and(|a| !bounded_vec(&a))
                    || !(0.0..=MAX_VALUE).contains(rest_length)
                    || !(0.0..=MAX_VALUE).contains(stiffness)
                    || !(0.0..=MAX_VALUE).contains(damping)
                {
                    return fail(format!("invalid physics spring joint: {id}"));
                }
            }
        }
    }
    if scene.physics_fields.len() > MAX_FIELDS {
        return fail("physics field limit exceeded");
    }
    for (id, field) in &scene.physics_fields {
        if !valid_id(id) {
            return fail(format!("invalid physics field ID: {id}"));
        }
        match &field.kind {
            PhysicsFieldKind::Uniform { force } => {
                if !bounded_vec(force) {
                    return fail(format!("invalid physics field: {id}"));
                }
            }
            PhysicsFieldKind::Point {
                position,
                strength,
                radius,
            } => {
                if !bounded_vec(position)
                    || !bounded(*strength)
                    || radius.is_some_and(|r| !positive(r))
                {
                    return fail(format!("invalid physics field: {id}"));
                }
            }
            PhysicsFieldKind::Vortex {
                position,
                axis,
                strength,
                radius,
            } => {
                check_vec_nonzero(axis, &format!("invalid physics field axis: {id}"))?;
                if !bounded_vec(position)
                    || !bounded(*strength)
                    || radius.is_some_and(|r| !positive(r))
                {
                    return fail(format!("invalid physics field: {id}"));
                }
            }
            PhysicsFieldKind::Turbulence {
                strength,
                size,
                period,
            } => {
                if !bounded(*strength) || !positive(*size) || !positive(*period) {
                    return fail(format!("invalid physics field: {id}"));
                }
            }
            PhysicsFieldKind::Drag { coefficient } => {
                if !(0.0..=MAX_VALUE).contains(coefficient) {
                    return fail(format!("invalid physics field: {id}"));
                }
            }
        }
    }
    for (id, ch) in &scene.characters {
        if !valid_id(id) || !scene.entities.contains_key(id) {
            return fail(format!("invalid character entity: {id}"));
        }
        if !positive(ch.radius)
            || !positive(ch.height)
            || ch.height < 2.0 * ch.radius
            || !bounded(ch.max_slope_degrees)
            || !(0.0..=89.9).contains(&ch.max_slope_degrees)
            || !bounded(ch.step_height)
            || ch.step_height < 0.0
            || ch.step_height > ch.height
            || !bounded_vec(&ch.gravity)
        {
            return fail(format!("invalid character config: {id}"));
        }
    }
    for (id, ragdoll) in &scene.ragdolls {
        if !valid_id(id) || !scene.rigs.contains_key(&ragdoll.rig) {
            return fail(format!("invalid ragdoll rig reference: {id}"));
        }
        if !positive(ragdoll.total_mass) || ragdoll.bones.is_empty() {
            return fail(format!("invalid ragdoll: {id}"));
        }
        for (name, bone) in &ragdoll.bones {
            if name != &bone.name
                || !bounded_vec(&bone.head)
                || !bounded_vec(&bone.tail)
                || !positive(bone.radius)
                || !positive(bone.length)
                || bone.length < 2.0 * bone.radius
                || !positive(bone.mass)
                || !(0.0..=180.0).contains(&bone.swing_degrees)
                || !(0.0..=180.0).contains(&bone.twist_degrees)
            {
                return fail(format!("invalid ragdoll bone {id}/{name}"));
            }
            if let Some(parent) = &bone.parent {
                if parent == name || !ragdoll.bones.contains_key(parent) {
                    return fail(format!(
                        "invalid ragdoll bone parent {id}/{name} -> {parent}"
                    ));
                }
            }
        }
        // Reject multi-bone parent cycles on untrusted project.json files.
        for start in ragdoll.bones.keys() {
            let mut seen = std::collections::BTreeSet::new();
            let mut cur = Some(start.as_str());
            while let Some(name) = cur {
                if !seen.insert(name) {
                    return fail(format!("ragdoll parent cycle detected in {id} at {name}"));
                }
                cur = ragdoll.bones.get(name).and_then(|b| b.parent.as_deref());
            }
        }
    }
    Ok(())
}

fn validate_shape(shape: &PhysicsShape, id: &str) -> Result<(), SceneError> {
    let ok = match shape {
        PhysicsShape::Sphere { radius } => positive(*radius),
        PhysicsShape::Box { half_extents } => half_extents.iter().all(|v| positive(*v)),
        PhysicsShape::Capsule {
            radius,
            half_height,
        }
        | PhysicsShape::Cylinder {
            radius,
            half_height,
        } => positive(*radius) && positive(*half_height),
        PhysicsShape::ConvexHull { points } => points.as_ref().is_none_or(|pts| {
            (4..=MAX_HULL_POINTS).contains(&pts.len()) && pts.iter().all(bounded_vec)
        }),
        PhysicsShape::Trimesh {
            vertices,
            triangles,
        } => match (vertices, triangles) {
            (None, None) => true,
            (Some(verts), Some(tris)) => {
                !verts.is_empty()
                    && verts.len() <= MAX_TRIANGLES
                    && !tris.is_empty()
                    && tris.len() <= MAX_TRIANGLES
                    && verts.iter().all(bounded_vec)
                    && tris
                        .iter()
                        .all(|t| t.iter().all(|&idx| (idx as usize) < verts.len()))
            }
            _ => false,
        },
    };
    if !ok {
        return fail(format!("invalid physics collider shape: {id}"));
    }
    Ok(())
}
