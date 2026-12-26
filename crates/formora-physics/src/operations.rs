//! The eight `physics.*` operations registered once. See `docs/physics.md`.
use crate::{
    Body, BodyKind, BodyState, Collider, Contact, Field, FieldKind, Filter, Hit, Joint, JointKind,
    Settings, Shape, Simulator, World, WorldDesc,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::EvaluatedScene;
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::physics::{
    DEFAULT_FPS, DEFAULT_FRICTION, DEFAULT_GRAVITY, DEFAULT_LAYERS, DEFAULT_MASK,
    MAX_DYNAMIC_KINEMATIC_BODIES, MAX_FIELDS, MAX_JOINTS, MAX_SIMULATE_FRAMES, MAX_STATIC_BODIES,
    PhysicsBody, PhysicsBodyKind, PhysicsCollider, PhysicsField, PhysicsFieldKind, PhysicsJoint,
    PhysicsJointKind, PhysicsShape,
};
use formora_core::scene::{EntityKind, Geometry, Scene, check_new_id};
use formora_core::transforms::decompose;
use formora_mesh::tessellate_valid;
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const DEG_TO_RAD: f64 = std::f64::consts::PI / 180.0;

/// Calls [`Registry::add`] for each physics operation.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = |id: &str, z: f64| {
        (
            "scene.create",
            json!({"id": id, "kind": "cube", "translation": [0, 0, z]}),
        )
    };
    let body = |id: &str, kind: &str| ("physics.body_set", json!({"entity": id, "kind": kind}));
    let box_col = |id: &str| {
        (
            "physics.collider_set",
            json!({"entity": id, "shape": {"type": "box", "half_extents": [0.5, 0.5, 0.5]}}),
        )
    };
    for operation in [
        Operation::edit(
            "physics.body_set",
            "Set or remove a rigid body on an entity",
            body_set,
        )
        .example_after(
            [cube("ball", 2.0)],
            json!({"entity": "ball", "kind": "dynamic", "density": 1000}),
        ),
        Operation::edit(
            "physics.collider_set",
            "Set or remove a collider shape, layers and material on an entity body",
            collider_set,
        )
        .example_after(
            [cube("ball", 2.0), body("ball", "dynamic")],
            json!({
                "entity": "ball",
                "shape": {"type": "sphere", "radius": 0.5},
                "friction": 0.5,
                "restitution": 0.8
            }),
        ),
        Operation::edit(
            "physics.joint_set",
            "Create, update or remove a fixed, point, hinge, slider or spring joint",
            joint_set,
        )
        .example_after(
            [
                cube("frame", 0.0),
                body("frame", "static"),
                cube("door", 1.0),
                body("door", "dynamic"),
                box_col("door"),
            ],
            json!({
                "id": "h1",
                "type": "hinge",
                "a": "frame",
                "b": "door",
                "axis": [0, 0, 1],
                "limits_degrees": [0, 90]
            }),
        ),
        Operation::edit(
            "physics.field_set",
            "Create, update or remove a uniform, point, vortex, turbulence or drag force field",
            field_set,
        )
        .example(json!({"id": "wind", "type": "uniform", "force": [3, 0, 0]})),
        Operation::query(
            "physics.simulate",
            "Simulate N fixed frames without modifying the project and return body states",
            simulate,
        )
        .example_after(
            [cube("ball", 2.0), body("ball", "dynamic"), box_col("ball")],
            json!({"frames": 60, "ids": ["ball"], "seed": 1}),
        ),
        Operation::query(
            "physics.raycast",
            "Cast a ray against physics colliders in the evaluated scene",
            raycast,
        )
        .example_after(
            [
                cube("block", 0.0),
                body("block", "static"),
                box_col("block"),
            ],
            json!({"origin": [0, 0, 5], "direction": [0, 0, -1], "max_distance": 100}),
        ),
        Operation::query(
            "physics.shapecast",
            "Sweep a non-trimesh shape against physics colliders in the evaluated scene",
            shapecast,
        )
        .example_after(
            [
                cube("block", 0.0),
                body("block", "static"),
                box_col("block"),
            ],
            json!({
                "shape": {"type": "sphere", "radius": 0.2},
                "from": [0, 0, 5],
                "to": [0, 0, -5]
            }),
        ),
        Operation::query(
            "physics.overlap",
            "List sorted IDs of physics bodies overlapping a non-trimesh shape",
            overlap,
        )
        .example_after(
            [
                cube("block", 0.0),
                body("block", "static"),
                box_col("block"),
            ],
            json!({
                "shape": {"type": "box", "half_extents": [1, 1, 1]},
                "position": [0, 0, 0]
            }),
        ),
    ] {
        registry.add(operation)?;
    }
    crate::character::register(registry)?;
    crate::cloth::register(registry)?;
    crate::softbody::register(registry)?;
    crate::cache::register(registry)?;
    crate::particles::register(registry)?;
    crate::fracture::register(registry)?;
    crate::gas::ops::register(registry)?;
    crate::liquid::ops::register(registry)?;
    Ok(())
}

// ---- shared helpers ----

#[derive(Serialize, JsonSchema)]
struct Target {
    /// The ID of the entity, joint or field modified.
    id: String,
}

fn entity_not_found(path: &str, id: &str) -> Error {
    Error::new(
        Code::PhysicsEntityNotFound,
        path,
        format!("entity {} does not exist", quoted(id)),
    )
}

fn body_not_found(path: &str, id: &str) -> Error {
    Error::new(
        Code::PhysicsBodyNotFound,
        path,
        format!("entity {} has no rigid body", quoted(id)),
    )
    .hint("call physics.body_set first")
}

fn invalid_value(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::PhysicsInvalidValue, path, message)
}

fn dynamic_trimesh(path: &str, entity: &str) -> Error {
    Error::new(
        Code::PhysicsDynamicTrimesh,
        path,
        format!(
            "dynamic body {} cannot have a trimesh collider; use convex_hull or box",
            quoted(entity)
        ),
    )
}

fn require_entity(scene: &Scene, path: &str, id: &str) -> Result<()> {
    if scene.entities.contains_key(id) {
        Ok(())
    } else {
        Err(entity_not_found(path, id))
    }
}

fn require_body(scene: &Scene, path: &str, id: &str) -> Result<()> {
    require_entity(scene, path, id)?;
    if scene.physics_bodies.contains_key(id) {
        Ok(())
    } else {
        Err(body_not_found(path, id))
    }
}

fn default_fps() -> f64 {
    DEFAULT_FPS
}

fn default_substeps() -> u32 {
    1
}

fn default_max_distance() -> f64 {
    1000.0
}

fn default_mask() -> u32 {
    DEFAULT_MASK
}

fn default_rotation() -> [f64; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

fn check_id(path: &str, id: &str) -> Result<()> {
    check_new_id(path, id).map_err(|e| invalid_value(path, e.message))
}

// ---- physics.body_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BodySet {
    /// Entity ID to attach, update or remove a rigid body on.
    entity: String,
    /// True removes the rigid body and its collider from the entity.
    #[serde(default)]
    remove: bool,
    /// Body kind: static, dynamic or kinematic. Required when adding a new body.
    kind: Option<PhysicsBodyKind>,
    /// Default collider density in kg/m^3 (1e-6 to 1e9, default 1000).
    density: Option<f64>,
    /// Optional explicit mass in kg overriding collider density (1e-6 to 1e9).
    mass: Option<f64>,
    /// Initial linear velocity in m/s (dynamic bodies only, default [0,0,0]).
    linear_velocity: Option<[f64; 3]>,
    /// Initial angular velocity in rad/s (dynamic bodies only, default [0,0,0]).
    angular_velocity: Option<[f64; 3]>,
    /// Enable continuous collision detection (default false).
    ccd: Option<bool>,
    /// Allow the body to sleep when at rest (default true).
    can_sleep: Option<bool>,
    /// Start the body asleep (default false).
    asleep: Option<bool>,
    /// Enable or disable the body (default true).
    enabled: Option<bool>,
}

fn body_set(cx: &mut EditContext, input: BodySet) -> Result<Target> {
    let scene = cx.scene_mut();
    require_entity(scene, "/entity", &input.entity)?;
    if input.remove {
        if let Some((jid, _)) = scene
            .physics_joints
            .iter()
            .find(|(_, j)| j.a == input.entity || j.b == input.entity)
        {
            return Err(Error::new(
                Code::PhysicsJointInvalid,
                "/entity",
                format!(
                    "joint {} references entity {}",
                    quoted(jid),
                    quoted(&input.entity)
                ),
            )
            .hint("remove the joint with physics.joint_set first"));
        }
        scene.physics_bodies.remove(&input.entity);
        scene.physics_colliders.remove(&input.entity);
        return Ok(Target { id: input.entity });
    }
    let mut body = match scene.physics_bodies.get(&input.entity).cloned() {
        Some(existing) => existing,
        None => {
            let kind = input.kind.ok_or_else(|| {
                invalid_value("/kind", "kind is required when creating a rigid body")
            })?;
            PhysicsBody::new(kind)
        }
    };
    if let Some(kind) = input.kind {
        body.kind = kind;
    }
    let (mut dyn_kin, mut statics) = (0usize, 0usize);
    for (id, existing) in &scene.physics_bodies {
        if id == &input.entity {
            continue;
        }
        match existing.kind {
            PhysicsBodyKind::Static => statics += 1,
            PhysicsBodyKind::Dynamic | PhysicsBodyKind::Kinematic => dyn_kin += 1,
        }
    }
    match body.kind {
        PhysicsBodyKind::Static if statics >= MAX_STATIC_BODIES => {
            return Err(Error::new(
                Code::PhysicsLimitExceeded,
                "/kind",
                format!("at most {MAX_STATIC_BODIES} static bodies are permitted"),
            ));
        }
        PhysicsBodyKind::Dynamic | PhysicsBodyKind::Kinematic
            if dyn_kin >= MAX_DYNAMIC_KINEMATIC_BODIES =>
        {
            return Err(Error::new(
                Code::PhysicsLimitExceeded,
                "/kind",
                format!(
                    "at most {MAX_DYNAMIC_KINEMATIC_BODIES} dynamic/kinematic bodies are permitted"
                ),
            ));
        }
        _ => {}
    }
    if let Some(density) = input.density {
        crate::check::positive(density, "/density")?;
        body.density = density;
    }
    if let Some(mass) = input.mass {
        crate::check::positive(mass, "/mass")?;
        body.mass = Some(mass);
    }
    if let Some(v) = input.linear_velocity {
        crate::check::vector(v, "/linear_velocity")?;
        body.linear_velocity = v;
    }
    if let Some(v) = input.angular_velocity {
        crate::check::vector(v, "/angular_velocity")?;
        body.angular_velocity = v;
    }
    if let Some(ccd) = input.ccd {
        body.ccd = ccd;
    }
    if let Some(can_sleep) = input.can_sleep {
        body.can_sleep = can_sleep;
    }
    if let Some(asleep) = input.asleep {
        body.asleep = asleep;
    }
    if let Some(enabled) = input.enabled {
        body.enabled = enabled;
    }
    if body.kind != PhysicsBodyKind::Dynamic
        && (body.linear_velocity != [0.0; 3] || body.angular_velocity != [0.0; 3])
    {
        return Err(invalid_value(
            "/linear_velocity",
            "only dynamic bodies may have nonzero velocity",
        ));
    }
    if body.kind != PhysicsBodyKind::Dynamic {
        for (jid, joint) in &scene.physics_joints {
            let other = if joint.a == input.entity {
                &joint.b
            } else if joint.b == input.entity {
                &joint.a
            } else {
                continue;
            };
            if scene
                .physics_bodies
                .get(other)
                .is_none_or(|b| b.kind != PhysicsBodyKind::Dynamic)
            {
                return Err(Error::new(
                    Code::PhysicsJointInvalid,
                    "/kind",
                    format!(
                        "changing {} to non-dynamic would leave joint {} without a dynamic body",
                        quoted(&input.entity),
                        quoted(jid)
                    ),
                )
                .hint(
                    "remove the joint with physics.joint_set or make the other body dynamic first",
                ));
            }
        }
    }
    if body.kind == PhysicsBodyKind::Dynamic
        && scene
            .physics_colliders
            .get(&input.entity)
            .is_some_and(|c| matches!(c.shape, PhysicsShape::Trimesh { .. }))
    {
        return Err(dynamic_trimesh("/kind", &input.entity));
    }
    scene.physics_bodies.insert(input.entity.clone(), body);
    Ok(Target { id: input.entity })
}

// ---- physics.collider_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ColliderSet {
    /// Entity ID whose rigid body receives or loses this collider.
    entity: String,
    /// True removes the collider from the entity.
    #[serde(default)]
    remove: bool,
    /// Collider shape in local space. Required when remove is false.
    shape: Option<PhysicsShape>,
    /// Local offset in metres (default [0,0,0]).
    position: Option<[f64; 3]>,
    /// Local unit quaternion [x,y,z,w] (default [0,0,0,1]).
    rotation: Option<[f64; 4]>,
    /// Surface friction coefficient, >= 0 (default 0.5).
    friction: Option<f64>,
    /// Restitution (bounciness), 0 to 1 (default 0.0).
    restitution: Option<f64>,
    /// Optional density override in kg/m^3 (1e-6 to 1e9).
    density: Option<f64>,
    /// Collision membership bitmask (default 1).
    layers: Option<u32>,
    /// Collision filter bitmask (default u32::MAX).
    mask: Option<u32>,
    /// True marks this collider as a non-solid sensor/trigger (default false).
    sensor: Option<bool>,
}

fn collider_set(cx: &mut EditContext, input: ColliderSet) -> Result<Target> {
    let scene = cx.scene_mut();
    require_body(scene, "/entity", &input.entity)?;
    if input.remove {
        scene.physics_colliders.remove(&input.entity);
        return Ok(Target { id: input.entity });
    }
    let shape = input
        .shape
        .ok_or_else(|| invalid_value("/shape", "shape is required unless remove is true"))?;
    let body_kind = scene.physics_bodies[&input.entity].kind;
    if body_kind == PhysicsBodyKind::Dynamic && matches!(shape, PhysicsShape::Trimesh { .. }) {
        return Err(dynamic_trimesh("/shape", &input.entity));
    }
    let prev = scene.physics_colliders.get(&input.entity).cloned();
    let position = input
        .position
        .or_else(|| prev.as_ref().map(|c| c.position))
        .unwrap_or([0.0; 3]);
    let rotation = input
        .rotation
        .or_else(|| prev.as_ref().map(|c| c.rotation))
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let friction = input
        .friction
        .or_else(|| prev.as_ref().map(|c| c.friction))
        .unwrap_or(DEFAULT_FRICTION);
    let restitution = input
        .restitution
        .or_else(|| prev.as_ref().map(|c| c.restitution))
        .unwrap_or(0.0);
    let density = input
        .density
        .or_else(|| prev.as_ref().and_then(|c| c.density));
    let layers = input
        .layers
        .or_else(|| prev.as_ref().map(|c| c.layers))
        .unwrap_or(DEFAULT_LAYERS);
    let mask = input
        .mask
        .or_else(|| prev.as_ref().map(|c| c.mask))
        .unwrap_or(DEFAULT_MASK);
    let sensor = input
        .sensor
        .or_else(|| prev.as_ref().map(|c| c.sensor))
        .unwrap_or(false);

    crate::check::vector(position, "/position")?;
    crate::check::rotation(rotation, "/rotation")?;
    crate::check::not_negative(friction, "/friction")?;
    if !(0.0..=1.0).contains(&restitution) {
        return Err(invalid_value(
            "/restitution",
            "restitution must be between 0 and 1",
        ));
    }
    if let Some(d) = density {
        crate::check::positive(d, "/density")?;
    }
    let built_shape = resolve_shape(scene, &input.entity, &shape, [1.0; 3])?;
    crate::check::shape(&built_shape, "/shape")?;

    scene.physics_colliders.insert(
        input.entity.clone(),
        PhysicsCollider {
            shape,
            position,
            rotation,
            friction,
            restitution,
            density,
            layers,
            mask,
            sensor,
        },
    );
    Ok(Target { id: input.entity })
}

// ---- physics.joint_set ----

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum JointType {
    Fixed,
    Point,
    Hinge,
    Slider,
    Spring,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct JointSet {
    /// Joint ID: 1 to 128 of A-Z a-z 0-9 _ -.
    id: String,
    /// True removes the joint.
    #[serde(default)]
    remove: bool,
    /// Joint type: fixed, point, hinge, slider or spring.
    #[serde(rename = "type")]
    kind: Option<JointType>,
    /// First entity ID (must have a rigid body).
    a: Option<String>,
    /// Second entity ID (must have a rigid body; at least one of a/b must be dynamic).
    b: Option<String>,
    /// Optional world-space anchor point in metres (defaults to b's position).
    anchor: Option<[f64; 3]>,
    /// Optional world-space anchor on body a in metres for spring joints.
    anchor_a: Option<[f64; 3]>,
    /// World-space direction axis for hinge or slider joints.
    axis: Option<[f64; 3]>,
    /// Hinge angle limits `[min, max]` in degrees within -180..=180, span <= 270.
    limits_degrees: Option<[f64; 2]>,
    /// Slider translation limits `[min, max]` in metres.
    limits: Option<[f64; 2]>,
    /// Spring rest length in metres (>= 0).
    rest_length: Option<f64>,
    /// Spring stiffness in N/m (>= 0).
    stiffness: Option<f64>,
    /// Spring damping in N*s/m (>= 0).
    damping: Option<f64>,
}

fn joint_set(cx: &mut EditContext, input: JointSet) -> Result<Target> {
    check_id("/id", &input.id)?;
    let scene = cx.scene_mut();
    if input.remove {
        if scene.physics_joints.remove(&input.id).is_none() {
            return Err(Error::new(
                Code::PhysicsJointNotFound,
                "/id",
                format!("joint {} does not exist", quoted(&input.id)),
            ));
        }
        return Ok(Target { id: input.id });
    }
    if !scene.physics_joints.contains_key(&input.id) && scene.physics_joints.len() >= MAX_JOINTS {
        return Err(Error::new(
            Code::PhysicsLimitExceeded,
            "/id",
            format!("at most {MAX_JOINTS} joints are permitted"),
        ));
    }
    let kind_tag = input
        .kind
        .ok_or_else(|| invalid_value("/type", "type is required unless remove is true"))?;
    let a = input
        .a
        .ok_or_else(|| invalid_value("/a", "a is required unless remove is true"))?;
    let b = input
        .b
        .ok_or_else(|| invalid_value("/b", "b is required unless remove is true"))?;
    require_body(scene, "/a", &a)?;
    require_body(scene, "/b", &b)?;
    if a == b {
        return Err(Error::new(
            Code::PhysicsJointInvalid,
            "/b",
            "a joint cannot connect an entity to itself",
        ));
    }
    let dyn_a = scene.physics_bodies[&a].kind == PhysicsBodyKind::Dynamic;
    let dyn_b = scene.physics_bodies[&b].kind == PhysicsBodyKind::Dynamic;
    if !dyn_a && !dyn_b {
        return Err(Error::new(
            Code::PhysicsJointInvalid,
            "/a",
            "at least one body of a joint must be dynamic",
        ));
    }
    if let Some(anchor) = input.anchor {
        crate::check::vector(anchor, "/anchor")?;
    }
    let kind = match kind_tag {
        JointType::Fixed => PhysicsJointKind::Fixed,
        JointType::Point => PhysicsJointKind::Point,
        JointType::Hinge => {
            let axis = input
                .axis
                .ok_or_else(|| invalid_value("/axis", "hinge joint requires axis"))?;
            crate::check::direction(axis, "/axis")?;
            if let Some([min, max]) = input.limits_degrees {
                if !min.is_finite()
                    || !max.is_finite()
                    || min > max
                    || min < -180.0
                    || max > 180.0
                    || max - min > 270.0
                {
                    return Err(invalid_value(
                        "/limits_degrees",
                        "limits_degrees must be [min, max] within -180..=180 and span at most 270",
                    ));
                }
            }
            PhysicsJointKind::Hinge {
                axis,
                limits_degrees: input.limits_degrees,
            }
        }
        JointType::Slider => {
            let axis = input
                .axis
                .ok_or_else(|| invalid_value("/axis", "slider joint requires axis"))?;
            crate::check::direction(axis, "/axis")?;
            if let Some([min, max]) = input.limits {
                crate::check::finite(min, "/limits")?;
                crate::check::finite(max, "/limits")?;
                if min > max {
                    return Err(invalid_value("/limits", "limits must satisfy min <= max"));
                }
            }
            PhysicsJointKind::Slider {
                axis,
                limits: input.limits,
            }
        }
        JointType::Spring => {
            if let Some(anchor_a) = input.anchor_a {
                crate::check::vector(anchor_a, "/anchor_a")?;
            }
            let rest_length = input.rest_length.ok_or_else(|| {
                invalid_value("/rest_length", "spring joint requires rest_length")
            })?;
            let stiffness = input
                .stiffness
                .ok_or_else(|| invalid_value("/stiffness", "spring joint requires stiffness"))?;
            let damping = input.damping.unwrap_or(0.0);
            crate::check::not_negative(rest_length, "/rest_length")?;
            crate::check::not_negative(stiffness, "/stiffness")?;
            crate::check::not_negative(damping, "/damping")?;
            PhysicsJointKind::Spring {
                anchor_a: input.anchor_a,
                rest_length,
                stiffness,
                damping,
            }
        }
    };
    scene.physics_joints.insert(
        input.id.clone(),
        PhysicsJoint {
            a,
            b,
            anchor: input.anchor,
            kind,
        },
    );
    Ok(Target { id: input.id })
}

// ---- physics.field_set ----

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum FieldType {
    Uniform,
    Point,
    Vortex,
    Turbulence,
    Drag,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FieldSet {
    /// Field ID: 1 to 128 of A-Z a-z 0-9 _ -.
    id: String,
    /// True removes the force field.
    #[serde(default)]
    remove: bool,
    /// Field type: uniform, point, vortex, turbulence or drag.
    #[serde(rename = "type")]
    kind: Option<FieldType>,
    /// Force vector in newtons for uniform fields.
    force: Option<[f64; 3]>,
    /// Origin in metres for point and vortex fields.
    position: Option<[f64; 3]>,
    /// Direction axis for vortex fields.
    axis: Option<[f64; 3]>,
    /// Strength in newtons for point, vortex and turbulence fields.
    strength: Option<f64>,
    /// Optional maximum effective distance in metres for point and vortex fields.
    radius: Option<f64>,
    /// Spatial scale in metres for turbulence fields (1e-6 to 1e9).
    size: Option<f64>,
    /// Temporal period in seconds for turbulence fields (1e-6 to 1e9).
    period: Option<f64>,
    /// Linear drag coefficient in N*s/m (>= 0) for drag fields.
    coefficient: Option<f64>,
}

fn field_set(cx: &mut EditContext, input: FieldSet) -> Result<Target> {
    check_id("/id", &input.id)?;
    let scene = cx.scene_mut();
    if input.remove {
        if scene.physics_fields.remove(&input.id).is_none() {
            return Err(Error::new(
                Code::PhysicsFieldNotFound,
                "/id",
                format!("force field {} does not exist", quoted(&input.id)),
            ));
        }
        return Ok(Target { id: input.id });
    }
    if !scene.physics_fields.contains_key(&input.id) && scene.physics_fields.len() >= MAX_FIELDS {
        return Err(Error::new(
            Code::PhysicsLimitExceeded,
            "/id",
            format!("at most {MAX_FIELDS} force fields are permitted"),
        ));
    }
    let kind_tag = input
        .kind
        .ok_or_else(|| invalid_value("/type", "type is required unless remove is true"))?;
    let kind = match kind_tag {
        FieldType::Uniform => PhysicsFieldKind::Uniform {
            force: input
                .force
                .ok_or_else(|| invalid_value("/force", "uniform field requires force"))?,
        },
        FieldType::Point => PhysicsFieldKind::Point {
            position: input
                .position
                .ok_or_else(|| invalid_value("/position", "point field requires position"))?,
            strength: input
                .strength
                .ok_or_else(|| invalid_value("/strength", "point field requires strength"))?,
            radius: input.radius,
        },
        FieldType::Vortex => PhysicsFieldKind::Vortex {
            position: input
                .position
                .ok_or_else(|| invalid_value("/position", "vortex field requires position"))?,
            axis: input
                .axis
                .ok_or_else(|| invalid_value("/axis", "vortex field requires axis"))?,
            strength: input
                .strength
                .ok_or_else(|| invalid_value("/strength", "vortex field requires strength"))?,
            radius: input.radius,
        },
        FieldType::Turbulence => PhysicsFieldKind::Turbulence {
            strength: input
                .strength
                .ok_or_else(|| invalid_value("/strength", "turbulence field requires strength"))?,
            size: input
                .size
                .ok_or_else(|| invalid_value("/size", "turbulence field requires size"))?,
            period: input
                .period
                .ok_or_else(|| invalid_value("/period", "turbulence field requires period"))?,
        },
        FieldType::Drag => PhysicsFieldKind::Drag {
            coefficient: input
                .coefficient
                .ok_or_else(|| invalid_value("/coefficient", "drag field requires coefficient"))?,
        },
    };
    let lib_field = Field {
        id: input.id.clone(),
        kind: to_field_kind(&kind),
    };
    crate::fields::check(&lib_field)?;
    scene
        .physics_fields
        .insert(input.id.clone(), PhysicsField { kind });
    Ok(Target { id: input.id })
}

// ---- physics.simulate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Simulate {
    /// Number of fixed frames to simulate (0 to 100000).
    frames: u64,
    /// Optional entity IDs to return. Defaults to all bodies sorted by ID.
    ids: Option<Vec<String>>,
    /// Deterministic RNG seed used by turbulence fields (default 0).
    #[serde(default)]
    seed: u64,
    /// Simulation frames per second (1 to 1000, default 60).
    #[serde(default = "default_fps")]
    fps: f64,
    /// Substeps per frame (1 to 32, default 1).
    #[serde(default = "default_substeps")]
    substeps: u32,
    /// Gravity vector in m/s^2 (default [0,0,-9.81]).
    gravity: Option<[f64; 3]>,
    /// Include contact points from the final simulated frame (default false).
    #[serde(default)]
    contacts: bool,
}

#[derive(Serialize, JsonSchema)]
struct BodyOutput {
    id: String,
    position: [f64; 3],
    rotation: [f64; 4],
    linear_velocity: [f64; 3],
    angular_velocity: [f64; 3],
    asleep: bool,
}

impl BodyOutput {
    fn from_state(id: String, state: BodyState) -> Self {
        Self {
            id,
            position: state.position,
            rotation: state.rotation,
            linear_velocity: state.linear_velocity,
            angular_velocity: state.angular_velocity,
            asleep: state.asleep,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct ContactOutput {
    a: String,
    b: String,
    point: [f64; 3],
    normal: [f64; 3],
}

impl From<Contact> for ContactOutput {
    fn from(c: Contact) -> Self {
        Self {
            a: c.a,
            b: c.b,
            point: c.point,
            normal: c.normal,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct SimulateOutput {
    frames: u64,
    time_seconds: f64,
    bodies: Vec<BodyOutput>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    contacts: Vec<ContactOutput>,
}

fn simulate(cx: &mut QueryContext, input: Simulate) -> Result<SimulateOutput> {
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
    let scene = cx.scene()?;
    let filter_ids: Option<BTreeSet<&str>> = if let Some(ids) = &input.ids {
        let mut set = BTreeSet::new();
        for (i, id) in ids.iter().enumerate() {
            require_body(scene, &format!("/ids/{i}"), id)?;
            set.insert(id.as_str());
        }
        Some(set)
    } else {
        None
    };
    let settings = Settings {
        gravity: input.gravity.unwrap_or(DEFAULT_GRAVITY),
        step_seconds: 1.0 / input.fps,
        substeps: input.substeps,
        seed: input.seed,
    };
    let evaluated = cx.registry().evaluate(scene)?;
    let desc = build_world_desc(scene, &evaluated, settings)?;
    let mut world = World::init(&desc)?;
    for _ in 0..input.frames {
        world.step_frame()?;
    }
    let bodies: Vec<BodyOutput> = world
        .output_states()
        .into_iter()
        .filter(|(id, _)| filter_ids.as_ref().is_none_or(|s| s.contains(id.as_str())))
        .map(|(id, st)| BodyOutput::from_state(id, st))
        .collect();
    let contacts = if input.contacts && input.frames > 0 {
        world
            .output_contacts()
            .into_iter()
            .map(ContactOutput::from)
            .collect()
    } else {
        Vec::new()
    };
    Ok(SimulateOutput {
        frames: input.frames,
        time_seconds: input.frames as f64 / input.fps,
        bodies,
        contacts,
    })
}

// ---- physics.raycast / shapecast / overlap ----

#[derive(Serialize, JsonSchema)]
struct HitOutput {
    id: String,
    distance: f64,
    point: [f64; 3],
    normal: [f64; 3],
}

impl From<Hit> for HitOutput {
    fn from(h: Hit) -> Self {
        Self {
            id: h.id,
            distance: h.distance,
            point: h.point,
            normal: h.normal,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct CastOutput {
    hit: Option<HitOutput>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Raycast {
    /// Ray origin in metres.
    origin: [f64; 3],
    /// Nonzero ray direction vector.
    direction: [f64; 3],
    /// Maximum ray distance in metres (1e-6 to 1e9, default 1000).
    #[serde(default = "default_max_distance")]
    max_distance: f64,
    /// Collision layer mask (default u32::MAX).
    #[serde(default = "default_mask")]
    mask: u32,
    /// Body IDs to ignore.
    #[serde(default)]
    exclude: Vec<String>,
    /// Include sensor colliders (default false).
    #[serde(default)]
    sensors: bool,
}

fn raycast(cx: &mut QueryContext, input: Raycast) -> Result<CastOutput> {
    let scene = cx.scene()?;
    let evaluated = cx.registry().evaluate(scene)?;
    let world = World::init(&build_world_desc(scene, &evaluated, Settings::default())?)?;
    let filter = Filter {
        mask: input.mask,
        exclude: input.exclude,
        sensors: input.sensors,
    };
    let hit = world.raycast(input.origin, input.direction, input.max_distance, &filter)?;
    Ok(CastOutput {
        hit: hit.map(HitOutput::from),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Shapecast {
    /// Query shape (trimesh is not supported for queries).
    shape: PhysicsShape,
    /// Start position in metres.
    from: [f64; 3],
    /// End position in metres.
    to: [f64; 3],
    /// Unit quaternion [x,y,z,w] (default [0,0,0,1]).
    #[serde(default = "default_rotation")]
    rotation: [f64; 4],
    /// Collision layer mask (default u32::MAX).
    #[serde(default = "default_mask")]
    mask: u32,
    /// Body IDs to ignore.
    #[serde(default)]
    exclude: Vec<String>,
    /// Include sensor colliders (default false).
    #[serde(default)]
    sensors: bool,
}

fn shapecast(cx: &mut QueryContext, input: Shapecast) -> Result<CastOutput> {
    let scene = cx.scene()?;
    let evaluated = cx.registry().evaluate(scene)?;
    let world = World::init(&build_world_desc(scene, &evaluated, Settings::default())?)?;
    let shape = to_query_shape(&input.shape)?;
    let filter = Filter {
        mask: input.mask,
        exclude: input.exclude,
        sensors: input.sensors,
    };
    let hit = world.shapecast(&shape, input.rotation, input.from, input.to, &filter)?;
    Ok(CastOutput {
        hit: hit.map(HitOutput::from),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Overlap {
    /// Query shape (trimesh is not supported for queries).
    shape: PhysicsShape,
    /// Query center position in metres.
    position: [f64; 3],
    /// Unit quaternion [x,y,z,w] (default [0,0,0,1]).
    #[serde(default = "default_rotation")]
    rotation: [f64; 4],
    /// Collision layer mask (default u32::MAX).
    #[serde(default = "default_mask")]
    mask: u32,
    /// Body IDs to ignore.
    #[serde(default)]
    exclude: Vec<String>,
    /// Include sensor colliders (default false).
    #[serde(default)]
    sensors: bool,
}

#[derive(Serialize, JsonSchema)]
struct OverlapOutput {
    ids: Vec<String>,
}

fn overlap(cx: &mut QueryContext, input: Overlap) -> Result<OverlapOutput> {
    let scene = cx.scene()?;
    let evaluated = cx.registry().evaluate(scene)?;
    let world = World::init(&build_world_desc(scene, &evaluated, Settings::default())?)?;
    let shape = to_query_shape(&input.shape)?;
    let filter = Filter {
        mask: input.mask,
        exclude: input.exclude,
        sensors: input.sensors,
    };
    let ids = world.overlap(&shape, input.position, input.rotation, &filter)?;
    Ok(OverlapOutput { ids })
}

// ---- conversion helpers ----

pub fn build_world_desc(
    scene: &Scene,
    evaluated: &EvaluatedScene,
    settings: Settings,
) -> Result<WorldDesc> {
    let mut bodies = Vec::with_capacity(scene.physics_bodies.len());
    for (id, pb) in &scene.physics_bodies {
        let element = &evaluated.elements[id];
        let like = DVec3::from_array(scene.entities[id].transform.scale);
        let (pos, rot, scale) = decompose(element.world_matrix(), like);
        let kind = match pb.kind {
            PhysicsBodyKind::Static => BodyKind::Static,
            PhysicsBodyKind::Dynamic => BodyKind::Dynamic,
            PhysicsBodyKind::Kinematic => BodyKind::Kinematic,
        };
        let mut body = Body::new(id.clone(), kind);
        body.position = pos.to_array();
        body.rotation = rot.to_array();
        body.linear_velocity = pb.linear_velocity;
        body.angular_velocity = pb.angular_velocity;
        body.mass = pb.mass;
        body.ccd = pb.ccd;
        body.can_sleep = pb.can_sleep;
        body.asleep = pb.asleep;
        body.enabled = pb.enabled;
        if let Some(pc) = scene.physics_colliders.get(id) {
            let shape = resolve_shape(scene, id, &pc.shape, scale.to_array())?;
            let mut collider = Collider::new(shape);
            collider.position = pc.position;
            collider.rotation = pc.rotation;
            collider.friction = pc.friction;
            collider.restitution = pc.restitution;
            collider.density = pc.density.unwrap_or(pb.density);
            collider.layers = pc.layers;
            collider.mask = pc.mask;
            collider.sensor = pc.sensor;
            body.colliders.push(collider);
        }
        bodies.push(body);
    }
    let joints = scene
        .physics_joints
        .iter()
        .map(|(id, pj)| Joint {
            id: id.clone(),
            a: pj.a.clone(),
            b: pj.b.clone(),
            anchor: pj.anchor,
            kind: to_joint_kind(&pj.kind),
        })
        .collect();
    let fields = scene
        .physics_fields
        .iter()
        .map(|(id, pf)| Field {
            id: id.clone(),
            kind: to_field_kind(&pf.kind),
        })
        .collect();
    Ok(WorldDesc {
        settings,
        bodies,
        joints,
        fields,
    })
}

fn to_joint_kind(kind: &PhysicsJointKind) -> JointKind {
    match *kind {
        PhysicsJointKind::Fixed => JointKind::Fixed,
        PhysicsJointKind::Point => JointKind::Point,
        PhysicsJointKind::Hinge {
            axis,
            limits_degrees,
        } => {
            const WIDEST_HINGE: f64 = 1.5 * std::f64::consts::PI;
            let limits = limits_degrees.map(|[a, b]| {
                let min = (a * DEG_TO_RAD).clamp(-std::f64::consts::PI, std::f64::consts::PI);
                let mut max = (b * DEG_TO_RAD).clamp(-std::f64::consts::PI, std::f64::consts::PI);
                if max - min > WIDEST_HINGE {
                    let excess = (max - min) - WIDEST_HINGE;
                    max = (max - excess).min(max);
                    if max - min > WIDEST_HINGE {
                        max = f64::from_bits(max.to_bits() - 1);
                    }
                }
                [min, max]
            });
            JointKind::Hinge { axis, limits }
        }
        PhysicsJointKind::Slider { axis, limits } => JointKind::Slider { axis, limits },
        PhysicsJointKind::Spring {
            anchor_a,
            rest_length,
            stiffness,
            damping,
        } => JointKind::Spring {
            anchor_a,
            rest_length,
            stiffness,
            damping,
        },
    }
}

fn to_field_kind(kind: &PhysicsFieldKind) -> FieldKind {
    match *kind {
        PhysicsFieldKind::Uniform { force } => FieldKind::Uniform { force },
        PhysicsFieldKind::Point {
            position,
            strength,
            radius,
        } => FieldKind::Point {
            position,
            strength,
            radius,
        },
        PhysicsFieldKind::Vortex {
            position,
            axis,
            strength,
            radius,
        } => FieldKind::Vortex {
            position,
            axis,
            strength,
            radius,
        },
        PhysicsFieldKind::Turbulence {
            strength,
            size,
            period,
        } => FieldKind::Turbulence {
            strength,
            size,
            period,
        },
        PhysicsFieldKind::Drag { coefficient } => FieldKind::Drag { coefficient },
    }
}

fn to_query_shape(shape: &PhysicsShape) -> Result<Shape> {
    match shape {
        PhysicsShape::Sphere { radius } => Ok(Shape::Sphere { radius: *radius }),
        PhysicsShape::Box { half_extents } => Ok(Shape::Box {
            half_extents: *half_extents,
        }),
        PhysicsShape::Capsule {
            radius,
            half_height,
        } => Ok(Shape::Capsule {
            radius: *radius,
            half_height: *half_height,
        }),
        PhysicsShape::Cylinder {
            radius,
            half_height,
        } => Ok(Shape::Cylinder {
            radius: *radius,
            half_height: *half_height,
        }),
        PhysicsShape::ConvexHull {
            points: Some(points),
        } => Ok(Shape::ConvexHull {
            points: points.clone(),
        }),
        PhysicsShape::ConvexHull { points: None } => Err(invalid_value(
            "/shape/points",
            "query convex_hull requires explicit points",
        )),
        PhysicsShape::Trimesh { .. } => Err(invalid_value(
            "/shape",
            "the shape of a query cannot be a trimesh",
        )),
    }
}

fn resolve_shape(
    scene: &Scene,
    entity_id: &str,
    shape: &PhysicsShape,
    scale: [f64; 3],
) -> Result<Shape> {
    match shape {
        PhysicsShape::ConvexHull { points: None } => {
            let (verts, _) = entity_geometry(scene, entity_id, scale)?;
            Ok(Shape::ConvexHull { points: verts })
        }
        PhysicsShape::Trimesh {
            vertices: None,
            triangles: None,
        } => {
            let (vertices, triangles) = entity_geometry(scene, entity_id, scale)?;
            Ok(Shape::Trimesh {
                vertices,
                triangles,
            })
        }
        PhysicsShape::Trimesh {
            vertices: Some(vertices),
            triangles: Some(triangles),
        } => Ok(Shape::Trimesh {
            vertices: vertices.clone(),
            triangles: triangles.clone(),
        }),
        PhysicsShape::Trimesh { .. } => Err(invalid_value(
            "/shape",
            "provide both vertices and triangles for a trimesh, or omit both to derive from geometry",
        )),
        other => to_query_shape(other),
    }
}

type MeshData = (Vec<[f64; 3]>, Vec<[u32; 3]>);

fn entity_geometry(scene: &Scene, entity_id: &str, scale: [f64; 3]) -> Result<MeshData> {
    let apply_scale = |p: [f64; 3]| [p[0] * scale[0], p[1] * scale[1], p[2] * scale[2]];
    let EntityKind::Mesh { geometry, .. } = &scene.entities[entity_id].content else {
        return Err(invalid_value(
            "/shape",
            format!(
                "entity {} has no mesh geometry to derive a shape from",
                quoted(entity_id)
            ),
        ));
    };
    match geometry {
        Geometry::Cube { .. } => {
            let verts = geometry.corners().into_iter().map(apply_scale).collect();
            let tris = vec![
                [0, 2, 3],
                [0, 3, 1],
                [4, 5, 7],
                [4, 7, 6],
                [0, 1, 5],
                [0, 5, 4],
                [2, 6, 7],
                [2, 7, 3],
                [0, 4, 6],
                [0, 6, 2],
                [1, 3, 7],
                [1, 7, 5],
            ];
            Ok((verts, tris))
        }
        Geometry::Plane { .. } => {
            let verts = geometry.corners().into_iter().map(apply_scale).collect();
            let tris = vec![[0, 1, 3], [0, 3, 2]];
            Ok((verts, tris))
        }
        Geometry::Asset { id } => {
            let asset = scene.mesh(id)?;
            let mut indices = BTreeMap::new();
            let mut verts = Vec::with_capacity(asset.vertices.len());
            for (vid, pos) in &asset.vertices {
                indices.insert(vid.as_str(), verts.len() as u32);
                verts.push(apply_scale(*pos));
            }
            let mut tris = Vec::with_capacity(asset.triangles.len());
            for tri in asset.triangles.values() {
                tris.push(tri.vertices.each_ref().map(|v| indices[v.as_str()]));
            }
            for poly_tri in tessellate_valid(asset).triangles {
                let poly = &asset.polygons[&poly_tri.polygon];
                tris.push(poly_tri.corners.map(|c| indices[poly.vertices[c].as_str()]));
            }
            Ok((verts, tris))
        }
    }
}
