//! Validation tests for `formora_core::physics`.
use formora_core::physics::{
    MAX_FIELDS, MAX_JOINTS, PhysicsBody, PhysicsBodyKind, PhysicsCollider, PhysicsField,
    PhysicsFieldKind, PhysicsJoint, PhysicsJointKind, PhysicsShape,
};
use formora_core::scene::{Entity, EntityKind, Geometry, Scene, Transform};

fn scene_with(ids: &[&str]) -> Scene {
    let mut s = Scene::default();
    for id in ids {
        s.entities.insert(
            (*id).into(),
            Entity {
                name: (*id).into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube {
                        size: [1.0, 1.0, 1.0],
                    },
                    material: None,
                },
            },
        );
    }
    s
}

fn col(shape: PhysicsShape) -> PhysicsCollider {
    PhysicsCollider {
        shape,
        position: [0.0; 3],
        rotation: [0.0, 0.0, 0.0, 1.0],
        friction: 0.5,
        restitution: 0.0,
        density: None,
        layers: 1,
        mask: u32::MAX,
        sensor: false,
    }
}

#[test]
fn validates_physics_bodies() {
    let mut s = scene_with(&["a"]);
    s.physics_bodies
        .insert("ghost".into(), PhysicsBody::new(PhysicsBodyKind::Dynamic));
    assert!(s.validate().is_err());

    let mut s = scene_with(&["a"]);
    let mut b = PhysicsBody::new(PhysicsBodyKind::Dynamic);
    b.density = -1.0;
    s.physics_bodies.insert("a".into(), b);
    assert!(s.validate().is_err());

    let mut s = scene_with(&["a"]);
    let mut b = PhysicsBody::new(PhysicsBodyKind::Dynamic);
    b.mass = Some(0.0);
    s.physics_bodies.insert("a".into(), b);
    assert!(s.validate().is_err());

    let mut s = scene_with(&["a"]);
    let mut b = PhysicsBody::new(PhysicsBodyKind::Static);
    b.linear_velocity = [1.0, 0.0, 0.0];
    s.physics_bodies.insert("a".into(), b);
    assert!(s.validate().is_err());

    let mut s = scene_with(&["a"]);
    s.physics_bodies
        .insert("a".into(), PhysicsBody::new(PhysicsBodyKind::Kinematic));
    assert!(s.validate().is_ok());

    let mut s = scene_with(&["a"]);
    s.physics_bodies
        .insert("a".into(), PhysicsBody::new(PhysicsBodyKind::Dynamic));
    assert!(s.validate().is_ok());
}

#[test]
fn validates_physics_colliders_and_shapes() {
    let mut s = scene_with(&["a"]);
    s.physics_colliders
        .insert("a".into(), col(PhysicsShape::Sphere { radius: 0.5 }));
    assert!(s.validate().is_err()); // missing body

    s.physics_bodies
        .insert("a".into(), PhysicsBody::new(PhysicsBodyKind::Static));
    for shape in [
        PhysicsShape::Sphere { radius: 0.5 },
        PhysicsShape::Box {
            half_extents: [0.5, 0.5, 0.5],
        },
        PhysicsShape::Capsule {
            radius: 0.2,
            half_height: 0.5,
        },
        PhysicsShape::Cylinder {
            radius: 0.2,
            half_height: 0.5,
        },
        PhysicsShape::ConvexHull { points: None },
        PhysicsShape::ConvexHull {
            points: Some(vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ]),
        },
        PhysicsShape::Trimesh {
            vertices: None,
            triangles: None,
        },
        PhysicsShape::Trimesh {
            vertices: Some(vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]),
            triangles: Some(vec![[0, 1, 2]]),
        },
    ] {
        s.physics_colliders.insert("a".into(), col(shape));
        assert!(s.validate().is_ok());
    }

    for bad_shape in [
        PhysicsShape::Sphere { radius: 0.0 },
        PhysicsShape::Box {
            half_extents: [1.0, -1.0, 1.0],
        },
        PhysicsShape::Capsule {
            radius: 0.0,
            half_height: 1.0,
        },
        PhysicsShape::Cylinder {
            radius: 1.0,
            half_height: -1.0,
        },
        PhysicsShape::ConvexHull {
            points: Some(vec![[f64::NAN, 0.0, 0.0]]),
        },
        PhysicsShape::ConvexHull {
            points: Some(vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]),
        },
        PhysicsShape::ConvexHull {
            points: Some(vec![[0.0, 0.0, 0.0]; 4_097]),
        },
        PhysicsShape::Trimesh {
            vertices: Some(vec![]),
            triangles: None,
        },
        PhysicsShape::Trimesh {
            vertices: Some(vec![[0.0; 3]]),
            triangles: Some(vec![]),
        },
        PhysicsShape::Trimesh {
            vertices: Some(vec![]),
            triangles: Some(vec![[0, 0, 0]]),
        },
        PhysicsShape::Trimesh {
            vertices: Some(vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]),
            triangles: Some(vec![[0, 1, 3]]),
        },
        PhysicsShape::Trimesh {
            vertices: Some(vec![[0.0; 3]; 1_000_001]),
            triangles: Some(vec![[0, 0, 0]]),
        },
        PhysicsShape::Trimesh {
            vertices: Some(vec![[0.0; 3]; 3]),
            triangles: Some(vec![[0, 1, 2]; 1_000_001]),
        },
    ] {
        s.physics_colliders.insert("a".into(), col(bad_shape));
        assert!(s.validate().is_err());
    }

    let mut c = col(PhysicsShape::Sphere { radius: 0.5 });
    c.restitution = 1.5;
    s.physics_colliders.insert("a".into(), c);
    assert!(s.validate().is_err());

    let mut c = col(PhysicsShape::Sphere { radius: 0.5 });
    c.friction = -0.1;
    s.physics_colliders.insert("a".into(), c);
    assert!(s.validate().is_err());

    let mut c = col(PhysicsShape::Sphere { radius: 0.5 });
    c.density = Some(-1.0);
    s.physics_colliders.insert("a".into(), c);
    assert!(s.validate().is_err());

    // Dynamic + trimesh rejected.
    s.physics_bodies
        .insert("a".into(), PhysicsBody::new(PhysicsBodyKind::Dynamic));
    s.physics_colliders.insert(
        "a".into(),
        col(PhysicsShape::Trimesh {
            vertices: None,
            triangles: None,
        }),
    );
    assert!(s.validate().is_err());
}

#[test]
fn validates_physics_joints() {
    let mut s = scene_with(&["a", "b", "c"]);
    s.physics_bodies
        .insert("a".into(), PhysicsBody::new(PhysicsBodyKind::Static));
    s.physics_bodies
        .insert("b".into(), PhysicsBody::new(PhysicsBodyKind::Dynamic));
    s.physics_bodies
        .insert("c".into(), PhysicsBody::new(PhysicsBodyKind::Static));

    // Self joint invalid.
    s.physics_joints.insert(
        "j".into(),
        PhysicsJoint {
            a: "b".into(),
            b: "b".into(),
            anchor: None,
            kind: PhysicsJointKind::Fixed,
        },
    );
    assert!(s.validate().is_err());

    // Missing bodies in physics_bodies.
    s.physics_joints.insert(
        "j".into(),
        PhysicsJoint {
            a: "a".into(),
            b: "ghost".into(),
            anchor: None,
            kind: PhysicsJointKind::Fixed,
        },
    );
    assert!(s.validate().is_err());

    // Two static bodies invalid.
    s.physics_joints.insert(
        "j".into(),
        PhysicsJoint {
            a: "a".into(),
            b: "c".into(),
            anchor: None,
            kind: PhysicsJointKind::Point,
        },
    );
    assert!(s.validate().is_err());

    // Good variants.
    for kind in [
        PhysicsJointKind::Fixed,
        PhysicsJointKind::Point,
        PhysicsJointKind::Hinge {
            axis: [0.0, 0.0, 1.0],
            limits_degrees: Some([-90.0, 90.0]),
        },
        PhysicsJointKind::Slider {
            axis: [1.0, 0.0, 0.0],
            limits: Some([-1.0, 2.0]),
        },
        PhysicsJointKind::Spring {
            anchor_a: Some([0.0, 0.0, 0.0]),
            rest_length: 1.0,
            stiffness: 10.0,
            damping: 1.0,
        },
    ] {
        s.physics_joints.insert(
            "j".into(),
            PhysicsJoint {
                a: "a".into(),
                b: "b".into(),
                anchor: Some([0.0, 0.0, 0.0]),
                kind,
            },
        );
        assert!(s.validate().is_ok());
    }

    // Bad variants.
    for (anchor, kind) in [
        (Some([f64::INFINITY, 0.0, 0.0]), PhysicsJointKind::Fixed),
        (
            None,
            PhysicsJointKind::Hinge {
                axis: [0.0, 0.0, 0.0],
                limits_degrees: None,
            },
        ),
        (
            None,
            PhysicsJointKind::Hinge {
                axis: [0.0, 0.0, 1.0],
                limits_degrees: Some([-180.0, 180.0]),
            },
        ),
        (
            None,
            PhysicsJointKind::Slider {
                axis: [1.0, 0.0, 0.0],
                limits: Some([2.0, 1.0]),
            },
        ),
        (
            None,
            PhysicsJointKind::Spring {
                anchor_a: Some([f64::NAN, 0.0, 0.0]),
                rest_length: 1.0,
                stiffness: 1.0,
                damping: 0.0,
            },
        ),
    ] {
        s.physics_joints.insert(
            "j".into(),
            PhysicsJoint {
                a: "a".into(),
                b: "b".into(),
                anchor,
                kind,
            },
        );
        assert!(s.validate().is_err());
    }

    // Exceed max joints.
    s.physics_joints.clear();
    for i in 0..=MAX_JOINTS {
        s.physics_joints.insert(
            format!("j{i}"),
            PhysicsJoint {
                a: "a".into(),
                b: "b".into(),
                anchor: None,
                kind: PhysicsJointKind::Fixed,
            },
        );
    }
    assert!(s.validate().is_err());
}

#[test]
fn validates_physics_fields() {
    let mut s = Scene::default();
    for kind in [
        PhysicsFieldKind::Uniform {
            force: [1.0, 0.0, 0.0],
        },
        PhysicsFieldKind::Point {
            position: [0.0; 3],
            strength: 5.0,
            radius: Some(10.0),
        },
        PhysicsFieldKind::Vortex {
            position: [0.0; 3],
            axis: [0.0, 0.0, 1.0],
            strength: 2.0,
            radius: None,
        },
        PhysicsFieldKind::Turbulence {
            strength: 1.0,
            size: 1.0,
            period: 1.0,
        },
        PhysicsFieldKind::Drag { coefficient: 0.5 },
    ] {
        s.physics_fields.insert("f".into(), PhysicsField { kind });
        assert!(s.validate().is_ok());
    }

    // Bad field ID.
    s.physics_fields.clear();
    s.physics_fields.insert(
        "bad id!".into(),
        PhysicsField {
            kind: PhysicsFieldKind::Drag { coefficient: 0.5 },
        },
    );
    assert!(s.validate().is_err());

    // Bad values for each kind.
    for kind in [
        PhysicsFieldKind::Uniform {
            force: [f64::NAN, 0.0, 0.0],
        },
        PhysicsFieldKind::Point {
            position: [0.0; 3],
            strength: 1.0,
            radius: Some(-1.0),
        },
        PhysicsFieldKind::Vortex {
            position: [0.0; 3],
            axis: [0.0; 3],
            strength: 1.0,
            radius: None,
        },
        PhysicsFieldKind::Vortex {
            position: [0.0; 3],
            axis: [0.0, 0.0, 1.0],
            strength: 1.0,
            radius: Some(0.0),
        },
        PhysicsFieldKind::Turbulence {
            strength: 1.0,
            size: 0.0,
            period: 1.0,
        },
        PhysicsFieldKind::Drag { coefficient: -1.0 },
    ] {
        s.physics_fields.clear();
        s.physics_fields.insert("f".into(), PhysicsField { kind });
        assert!(s.validate().is_err());
    }

    // Exceed max fields.
    s.physics_fields.clear();
    for i in 0..=MAX_FIELDS {
        s.physics_fields.insert(
            format!("f{i}"),
            PhysicsField {
                kind: PhysicsFieldKind::Drag { coefficient: 0.1 },
            },
        );
    }
    assert!(s.validate().is_err());
}

#[test]
fn serde_defaults_and_limits_round_trip() {
    let mut s = scene_with(&["a", "b"]);
    let raw_body = serde_json::json!({"kind": "dynamic"});
    let body: PhysicsBody = serde_json::from_value(raw_body).unwrap();
    let body_json = serde_json::to_string(&body).unwrap();
    assert!(!body_json.contains("linear_velocity"));
    s.physics_bodies.insert("a".into(), body);
    s.physics_bodies
        .insert("b".into(), PhysicsBody::new(PhysicsBodyKind::Static));

    let raw_col = serde_json::json!({"shape": {"type": "sphere", "radius": 0.5}});
    let c: PhysicsCollider = serde_json::from_value(raw_col).unwrap();
    let c_json = serde_json::to_string(&c).unwrap();
    assert!(!c_json.contains("sensor"));
    s.physics_colliders.insert("a".into(), c);
    assert!(s.validate().is_ok());

    // Missing joint `a` body.
    s.physics_joints.insert(
        "j".into(),
        PhysicsJoint {
            a: "ghost".into(),
            b: "a".into(),
            anchor: None,
            kind: PhysicsJointKind::Fixed,
        },
    );
    assert!(s.validate().is_err());

    // Exceed MAX_DYNAMIC_KINEMATIC_BODIES.
    s.physics_joints.clear();
    s.physics_bodies.clear();
    s.physics_colliders.clear();
    for i in 0..=formora_core::physics::MAX_DYNAMIC_KINEMATIC_BODIES {
        let id = format!("e{i}");
        s.entities.insert(
            id.clone(),
            Entity {
                name: id.clone(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        s.physics_bodies
            .insert(id, PhysicsBody::new(PhysicsBodyKind::Dynamic));
    }
    assert!(s.validate().is_err());
}
