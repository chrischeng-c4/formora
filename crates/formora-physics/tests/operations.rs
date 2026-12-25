//! Direct in-process coverage tests for `formora_physics::operations`.
use formora_core::error::Code;
use formora_core::operation::{Project, Registry};
use formora_core::scene::Scene;
use serde_json::{Value, json};

fn reg() -> Registry {
    let mut r = Registry::new();
    formora_core::operations::register(&mut r).unwrap();
    formora_mesh::operations::register(&mut r).unwrap();
    formora_physics::operations::register(&mut r).unwrap();
    r
}

fn run(r: &Registry, scene: &Scene, op: &str, input: Value) -> (Scene, Value) {
    let out = r.run(op, input, Some(Project::of(scene))).unwrap();
    let next = out.scene.unwrap_or_else(|| scene.clone());
    (next, out.result)
}

fn err(r: &Registry, scene: &Scene, op: &str, input: Value, code: Code) {
    let got = r.run(op, input, Some(Project::of(scene))).unwrap_err();
    assert_eq!(got.code, code, "{op}: {got:?}");
}

#[test]
fn covers_all_shapes_derived_and_explicit() {
    let r = reg();
    let mut s = Scene::default();
    for (id, kind) in [("cube", "cube"), ("plane", "plane"), ("empty", "empty")] {
        (s, _) = run(&r, &s, "scene.create", json!({"id": id, "kind": kind}));
        (s, _) = run(
            &r,
            &s,
            "physics.body_set",
            json!({"entity": id, "kind": "static"}),
        );
    }
    // Create mesh asset with a triangle and a polygon.
    (s, _) = run(
        &r,
        &s,
        "mesh.set_asset",
        json!({
            "mesh": "m",
            "asset": {
                "vertices": {
                    "a": [0, 0, 0], "b": [1, 0, 0], "c": [0, 1, 0],
                    "d": [0, 0, 1], "e": [1, 1, 0]
                },
                "triangles": {
                    "t0": {"vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": null, "material_slot": null}
                },
                "edges": {
                    "e0": ["b", "e"], "e1": ["e", "c"], "e2": ["c", "d"], "e3": ["d", "b"]
                },
                "polygons": {
                    "p0": {"vertices": ["b", "e", "c", "d"], "uv_layers": {}, "corner_normals": null, "normal": null, "smooth": false, "material_slot": null}
                },
                "material_slots": []
            }
        }),
    );
    (s, _) = run(
        &r,
        &s,
        "scene.create",
        json!({"id": "mesh_e", "kind": "mesh", "mesh": "m"}),
    );
    (s, _) = run(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "mesh_e", "kind": "static"}),
    );

    // Derived cube, plane, mesh trimesh & convex_hull.
    for (entity, shape) in [
        ("cube", json!({"type": "trimesh"})),
        ("cube", json!({"type": "convex_hull"})),
        ("plane", json!({"type": "trimesh"})),
        ("mesh_e", json!({"type": "trimesh"})),
        (
            "cube",
            json!({"type": "capsule", "radius": 0.2, "half_height": 0.5}),
        ),
        (
            "cube",
            json!({"type": "cylinder", "radius": 0.2, "half_height": 0.5}),
        ),
        (
            "cube",
            json!({
                "type": "convex_hull",
                "points": [[0, 0, 0], [1, 0, 0], [0, 1, 0], [0, 0, 1]]
            }),
        ),
    ] {
        (s, _) = run(
            &r,
            &s,
            "physics.collider_set",
            json!({"entity": entity, "shape": shape}),
        );
    }

    // Raycast/shapecast/overlap exercise build_world_desc on all derived shapes.
    let (_, ray) = run(
        &r,
        &s,
        "physics.raycast",
        json!({"origin": [0.2, 0.2, 5.0], "direction": [0, 0, -1], "max_distance": 20.0}),
    );
    assert!(ray["hit"].is_object());
    let _ = run(
        &r,
        &s,
        "physics.shapecast",
        json!({
            "shape": {"type": "capsule", "radius": 0.1, "half_height": 0.2},
            "from": [0, 0, 5],
            "to": [0, 0, -5]
        }),
    );
    let _ = run(
        &r,
        &s,
        "physics.overlap",
        json!({
            "shape": {"type": "cylinder", "radius": 0.5, "half_height": 0.5},
            "position": [0, 0, 0]
        }),
    );
    let _ = run(
        &r,
        &s,
        "physics.overlap",
        json!({
            "shape": {"type": "convex_hull", "points": [[0, 0, 0], [1, 0, 0], [0, 1, 0], [0, 0, 1]]},
            "position": [0, 0, 0]
        }),
    );

    // Errors: empty derived, partial trimesh, query trimesh, query convex_hull without points.
    err(
        &r,
        &s,
        "physics.collider_set",
        json!({"entity": "empty", "shape": {"type": "trimesh"}}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.collider_set",
        json!({"entity": "cube", "shape": {"type": "trimesh", "vertices": [[0, 0, 0]]}}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.overlap",
        json!({"shape": {"type": "trimesh"}, "position": [0, 0, 0]}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.overlap",
        json!({"shape": {"type": "convex_hull"}, "position": [0, 0, 0]}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.collider_set",
        json!({"entity": "cube"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.collider_set",
        json!({"entity": "cube", "shape": {"type": "sphere", "radius": 0.5}, "restitution": 2.0}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.collider_set",
        json!({"entity": "cube", "shape": {"type": "sphere", "radius": 0.5}, "density": 0.0}),
        Code::PhysicsInvalidValue,
    );
    // Remove collider.
    (s, _) = run(
        &r,
        &s,
        "physics.collider_set",
        json!({"entity": "cube", "remove": true}),
    );
    assert!(!s.physics_colliders.contains_key("cube"));
}

#[test]
fn covers_body_joint_field_and_simulate_paths() {
    let r = reg();
    let mut s = Scene::default();
    for (id, z) in [("a", 0.0), ("b", 2.0)] {
        (s, _) = run(
            &r,
            &s,
            "scene.create",
            json!({"id": id, "kind": "cube", "translation": [0, 0, z]}),
        );
    }
    err(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "a"}),
        Code::PhysicsInvalidValue,
    );
    (s, _) = run(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "a", "kind": "static"}),
    );
    (s, _) = run(
        &r,
        &s,
        "physics.body_set",
        json!({
            "entity": "b",
            "kind": "dynamic",
            "density": 500.0,
            "mass": 2.0,
            "linear_velocity": [1, 0, 0],
            "angular_velocity": [0, 1, 0],
            "ccd": true,
            "can_sleep": false,
            "asleep": false,
            "enabled": true
        }),
    );
    // Nonzero velocity on static fails.
    err(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "a", "kind": "static", "linear_velocity": [1, 0, 0]}),
        Code::PhysicsInvalidValue,
    );
    // Update existing body without kind.
    (s, _) = run(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "b", "ccd": false}),
    );
    (s, _) = run(
        &r,
        &s,
        "physics.collider_set",
        json!({"entity": "b", "shape": {"type": "box", "half_extents": [0.5, 0.5, 0.5]}}),
    );

    // All joint types.
    for (id, input) in [
        (
            "jf",
            json!({"id": "jf", "type": "fixed", "a": "a", "b": "b", "anchor": [0, 0, 1]}),
        ),
        (
            "jp",
            json!({"id": "jp", "type": "point", "a": "a", "b": "b"}),
        ),
        (
            "jh",
            json!({"id": "jh", "type": "hinge", "a": "a", "b": "b", "axis": [0, 0, 1], "limits_degrees": [-45, 45]}),
        ),
        (
            "js",
            json!({"id": "js", "type": "slider", "a": "a", "b": "b", "axis": [1, 0, 0], "limits": [-1, 1]}),
        ),
        (
            "jk",
            json!({"id": "jk", "type": "spring", "a": "a", "b": "b", "anchor_a": [0, 0, 0], "rest_length": 1.0, "stiffness": 20.0, "damping": 1.0}),
        ),
    ] {
        (s, _) = run(&r, &s, "physics.joint_set", input);
        assert!(s.physics_joints.contains_key(id));
    }
    // Removing a body referenced by a joint fails.
    err(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "b", "remove": true}),
        Code::PhysicsJointInvalid,
    );
    // Joint errors.
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "fixed"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "fixed", "a": "a"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "fixed", "a": "a", "b": "a"}),
        Code::PhysicsJointInvalid,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "hinge", "a": "a", "b": "b"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "hinge", "a": "a", "b": "b", "axis": [0, 0, 1], "limits_degrees": [-180, 180]}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "slider", "a": "a", "b": "b"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "slider", "a": "a", "b": "b", "axis": [1, 0, 0], "limits": [2, 1]}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "spring", "a": "a", "b": "b"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "bad", "type": "spring", "a": "a", "b": "b", "rest_length": 1.0}),
        Code::PhysicsInvalidValue,
    );
    // Static-static joint fails.
    (s, _) = run(&r, &s, "scene.create", json!({"id": "c", "kind": "empty"}));
    (s, _) = run(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "c", "kind": "static"}),
    );
    err(
        &r,
        &s,
        "physics.joint_set",
        json!({"id": "ss", "type": "fixed", "a": "a", "b": "c"}),
        Code::PhysicsJointInvalid,
    );

    // All field types.
    for (id, input) in [
        (
            "fu",
            json!({"id": "fu", "type": "uniform", "force": [1, 0, 0]}),
        ),
        (
            "fp",
            json!({"id": "fp", "type": "point", "position": [0, 0, 0], "strength": 5.0, "radius": 10.0}),
        ),
        (
            "fv",
            json!({"id": "fv", "type": "vortex", "position": [0, 0, 0], "axis": [0, 0, 1], "strength": 2.0}),
        ),
        (
            "ft",
            json!({"id": "ft", "type": "turbulence", "strength": 1.0, "size": 1.0, "period": 1.0}),
        ),
        (
            "fd",
            json!({"id": "fd", "type": "drag", "coefficient": 0.5}),
        ),
    ] {
        (s, _) = run(&r, &s, "physics.field_set", input);
        assert!(s.physics_fields.contains_key(id));
    }
    err(
        &r,
        &s,
        "physics.field_set",
        json!({"id": "bad"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.field_set",
        json!({"id": "bad", "type": "uniform"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.field_set",
        json!({"id": "bad", "type": "point"}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.field_set",
        json!({"id": "bad", "type": "vortex", "position": [0, 0, 0]}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.field_set",
        json!({"id": "bad", "type": "turbulence", "strength": 1.0}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.field_set",
        json!({"id": "bad", "type": "drag"}),
        Code::PhysicsInvalidValue,
    );

    // Simulate exercises joints + all fields, frames=0, invalid fps/substeps, missing id.
    let _ = run(
        &r,
        &s,
        "physics.simulate",
        json!({"frames": 5, "seed": 7, "contacts": false}),
    );
    let _ = run(
        &r,
        &s,
        "physics.simulate",
        json!({"frames": 0, "contacts": true}),
    );
    err(
        &r,
        &s,
        "physics.simulate",
        json!({"frames": 1, "fps": 0.5}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.simulate",
        json!({"frames": 1, "substeps": 0}),
        Code::PhysicsInvalidValue,
    );
    err(
        &r,
        &s,
        "physics.simulate",
        json!({"frames": 1, "ids": ["ghost"]}),
        Code::PhysicsEntityNotFound,
    );

    // Remove joints and body cleanly.
    for id in ["jf", "jp", "jh", "js", "jk"] {
        (s, _) = run(
            &r,
            &s,
            "physics.joint_set",
            json!({"id": id, "remove": true}),
        );
    }
    (s, _) = run(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "b", "remove": true}),
    );
    assert!(!s.physics_bodies.contains_key("b"));
    assert!(!s.physics_colliders.contains_key("b"));

    // Query missing physics_joint returns physics.joint_not_found.
    err(
        &r,
        &s,
        "scene.query",
        json!({"where": {"referenced_by": "physics_joint/missing"}}),
        Code::PhysicsJointNotFound,
    );
}

#[test]
fn review_regressions_joint_kind_change_limits_and_hinge_rounding() {
    use formora_core::physics::{MAX_DYNAMIC_KINEMATIC_BODIES, PhysicsBody, PhysicsBodyKind};
    use formora_core::scene::{Entity, EntityKind, Transform};

    let r = reg();
    let mut s = Scene::default();
    for (id, z) in [("a", 0.0), ("b", 2.0)] {
        (s, _) = run(
            &r,
            &s,
            "scene.create",
            json!({"id": id, "kind": "cube", "translation": [0, 0, z]}),
        );
    }
    (s, _) = run(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "a", "kind": "static"}),
    );
    (s, _) = run(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "b", "kind": "dynamic"}),
    );
    (s, _) = run(
        &r,
        &s,
        "physics.collider_set",
        json!({"entity": "b", "shape": {"type": "box", "half_extents": [0.5, 0.5, 0.5]}}),
    );
    // 3. Hinge limits_degrees at IEEE-754 boundary [-111.7, 158.3] must simulate cleanly.
    for limits in [[-111.7, 158.3], [-180.0, 90.0], [-90.0, 180.0]] {
        (s, _) = run(
            &r,
            &s,
            "physics.joint_set",
            json!({
                "id": "j1",
                "type": "hinge",
                "a": "a",
                "b": "b",
                "axis": [0, 0, 1],
                "limits_degrees": limits
            }),
        );
        let _ = run(&r, &s, "physics.simulate", json!({"frames": 1}));
    }

    // 1. Switching b (the only dynamic body of j1) to static/kinematic returns physics.joint_invalid.
    err(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "b", "kind": "static"}),
        Code::PhysicsJointInvalid,
    );
    err(
        &r,
        &s,
        "physics.body_set",
        json!({"entity": "b", "kind": "kinematic"}),
        Code::PhysicsJointInvalid,
    );

    // 2. Per-kind body limit returns physics.limit_exceeded on both insert and static->dynamic change.
    let mut full = Scene::default();
    for i in 0..MAX_DYNAMIC_KINEMATIC_BODIES {
        let id = format!("d{i}");
        full.entities.insert(
            id.clone(),
            Entity {
                name: id.clone(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        full.physics_bodies
            .insert(id, PhysicsBody::new(PhysicsBodyKind::Dynamic));
    }
    for id in ["extra", "stat"] {
        full.entities.insert(
            id.into(),
            Entity {
                name: id.into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
    }
    full.physics_bodies
        .insert("stat".into(), PhysicsBody::new(PhysicsBodyKind::Static));
    err(
        &r,
        &full,
        "physics.body_set",
        json!({"entity": "extra", "kind": "dynamic"}),
        Code::PhysicsLimitExceeded,
    );
    err(
        &r,
        &full,
        "physics.body_set",
        json!({"entity": "stat", "kind": "dynamic"}),
        Code::PhysicsLimitExceeded,
    );
}
