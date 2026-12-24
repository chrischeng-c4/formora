//! `docs/physics.md`: limits and errors. Input is untrusted.
mod common;
use common::*;
use formora_physics::*;

#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, code: Code, path: &str) {
    let error = result.unwrap_err();
    assert_eq!(
        (error.code, error.path.as_str()),
        (code, path),
        "{}",
        error.message
    );
}

fn triangle() -> Shape {
    Shape::Trimesh {
        vertices: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        triangles: vec![[0, 1, 2]],
    }
}

/// Each bad body, and the path of the field that is wrong, from the body.
fn bad_bodies() -> Vec<(Body, Code, &'static str)> {
    let good = || ball("x", [0.0; 3], 0.5);
    let mut cases = Vec::new();
    let mut case = |path, change: &dyn Fn(&mut Body)| {
        let mut body = good();
        change(&mut body);
        cases.push((body, Code::InvalidValue, path));
    };
    case("/id", &|b| b.id.clear());
    case("/id", &|b| b.id = "x".repeat(MAX_ID + 1));
    case("/position", &|b| b.position[1] = f64::NAN);
    case("/position", &|b| b.position[0] = 2.0 * MAX_VALUE);
    case("/rotation", &|b| b.rotation = [0.0; 4]);
    case("/rotation", &|b| b.rotation[3] = f64::INFINITY);
    case("/linear_velocity", &|b| b.linear_velocity[2] = f64::NAN);
    case("/angular_velocity", &|b| b.angular_velocity[2] = f64::NAN);
    case("/linear_velocity", &|b| {
        b.kind = BodyKind::Static;
        b.linear_velocity = [1.0, 0.0, 0.0];
    });
    case("/mass", &|b| b.mass = Some(0.0));
    case("/mass", &|b| b.colliders.clear());
    case("/colliders/0/position", &|b| {
        b.colliders[0].position[0] = f64::NAN
    });
    case("/colliders/0/rotation", &|b| {
        b.colliders[0].rotation = [1.0, 1.0, 0.0, 0.0]
    });
    case("/colliders/0/friction", &|b| b.colliders[0].friction = -0.1);
    case("/colliders/0/restitution", &|b| {
        b.colliders[0].restitution = 1.1
    });
    case("/colliders/0/density", &|b| b.colliders[0].density = 0.0);
    case("/colliders/0/shape/radius", &|b| {
        b.colliders[0].shape = sphere(-1.0)
    });
    case("/colliders/0/shape/radius", &|b| {
        b.colliders[0].shape = sphere(f64::NAN)
    });
    case("/colliders/0/shape/half_extents", &|b| {
        b.colliders[0].shape = cuboid(1.0, 0.0, 1.0)
    });
    case("/colliders/0/shape/half_height", &|b| {
        b.colliders[0].shape = Shape::Capsule {
            radius: 1.0,
            half_height: -1.0,
        }
    });
    case("/colliders/0/shape/radius", &|b| {
        b.colliders[0].shape = Shape::Cylinder {
            radius: 0.0,
            half_height: 1.0,
        }
    });
    case("/colliders/0/shape/points", &|b| {
        b.colliders[0].shape = Shape::ConvexHull {
            points: vec![[0.0; 3]; 8],
        }
    });
    case("/colliders/0/shape/points/1", &|b| {
        b.colliders[0].shape = Shape::ConvexHull {
            points: vec![[0.0; 3], [f64::NAN, 0.0, 0.0], [1.0; 3], [2.0; 3]],
        }
    });
    for (path, vertices, triangles) in [
        ("/colliders/0/shape/triangles", vec![[0.0; 3]; 3], vec![]),
        (
            "/colliders/0/shape/triangles/0",
            vec![[0.0; 3]; 2],
            vec![[0, 1, 2]],
        ),
        (
            "/colliders/0/shape/vertices/0",
            vec![[f64::INFINITY; 3]; 3],
            vec![[0, 1, 2]],
        ),
    ] {
        case(path, &|b| {
            b.kind = BodyKind::Static;
            b.colliders[0].shape = Shape::Trimesh {
                vertices: vertices.clone(),
                triangles: triangles.clone(),
            };
        });
    }
    let mut body = good();
    body.colliders = vec![body.colliders[0].clone(); MAX_COLLIDERS + 1];
    cases.push((body, Code::LimitExceeded, "/colliders"));
    let mut body = good();
    body.colliders[0].shape = Shape::ConvexHull {
        points: vec![[0.0; 3]; MAX_HULL_POINTS + 1],
    };
    cases.push((body, Code::LimitExceeded, "/colliders/0/shape/points"));
    let mut body = good();
    body.kind = BodyKind::Static;
    body.colliders[0].shape = Shape::Trimesh {
        vertices: vec![[0.0; 3]; 3],
        triangles: vec![[0, 1, 2]; MAX_TRIANGLES + 1],
    };
    cases.push((body, Code::LimitExceeded, "/colliders/0/shape/triangles"));
    let mut body = good();
    body.colliders[0].shape = triangle();
    cases.push((body, Code::DynamicTrimesh, "/colliders/0/shape"));
    cases
}

#[test]
fn a_bad_body_is_refused_with_its_field_and_changes_nothing() {
    let mut running = world(vec![floor()]);
    for (body, code, path) in bad_bodies() {
        refused(running.add_body(&body), code, path);
        assert_eq!(running.states().count(), 1, "{path}");
        let desc = WorldDesc {
            bodies: vec![floor(), body],
            ..Default::default()
        };
        refused(World::new(&desc), code, &format!("/bodies/1{path}"));
    }
}

#[test]
fn bad_settings_are_refused() {
    type Change = fn(&mut Settings);
    let cases: [(&str, Change); 6] = [
        ("/settings/gravity", |s| s.gravity[2] = f64::NAN),
        ("/settings/step_seconds", |s| s.step_seconds = 0.0),
        ("/settings/step_seconds", |s| s.step_seconds = 2.0),
        ("/settings/step_seconds", |s| s.step_seconds = f64::NAN),
        ("/settings/substeps", |s| s.substeps = 0),
        ("/settings/substeps", |s| s.substeps = MAX_SUBSTEPS + 1),
    ];
    for (path, change) in cases {
        let mut desc = WorldDesc::default();
        change(&mut desc.settings);
        refused(World::new(&desc), Code::InvalidValue, path);
    }
}

#[test]
fn ids_have_one_owner() {
    let desc = WorldDesc {
        bodies: vec![floor(), floor()],
        ..Default::default()
    };
    refused(World::new(&desc), Code::BodyExists, "/bodies/1/id");
    let mut world = world(vec![floor()]);
    refused(world.add_body(&floor()), Code::BodyExists, "/id");
}

#[test]
fn the_number_of_bodies_is_limited() {
    let bodies = (0..=MAX_BODIES)
        .map(|i| {
            let mut body = ball(&format!("b{i:05}"), [i as f64, 0.0, 0.0], 0.1);
            body.asleep = true;
            body
        })
        .collect();
    let desc = WorldDesc {
        bodies,
        ..Default::default()
    };
    refused(World::new(&desc), Code::LimitExceeded, "/bodies");
}

#[test]
fn a_bad_joint_is_refused() {
    let joint = |a: &str, b: &str, kind| Joint {
        id: "j".into(),
        a: a.into(),
        b: b.into(),
        anchor: None,
        kind,
    };
    let mut world = world(vec![
        floor(),
        Body::new("post", BodyKind::Static),
        crate_at("box", [0.0, 0.0, 3.0]),
    ]);
    let hinge = |axis, limits| JointKind::Hinge { axis, limits };
    let spring = |rest_length, stiffness, damping| JointKind::Spring {
        anchor_a: None,
        rest_length,
        stiffness,
        damping,
    };
    let invalid = Code::JointInvalid;
    let value = Code::InvalidValue;
    for (bad, code, path) in [
        (joint("gone", "box", JointKind::Fixed), invalid, "/a"),
        (joint("box", "gone", JointKind::Fixed), invalid, "/b"),
        (joint("box", "box", JointKind::Fixed), invalid, "/b"),
        (joint("floor", "post", JointKind::Fixed), invalid, "/b"),
        (joint("floor", "box", hinge([0.0; 3], None)), value, "/axis"),
        (
            joint("floor", "box", hinge([0.0, 0.0, 1.0], Some([1.0, -1.0]))),
            value,
            "/limits",
        ),
        (
            joint("floor", "box", spring(-1.0, 1.0, 1.0)),
            value,
            "/rest_length",
        ),
        (
            joint("floor", "box", spring(1.0, -1.0, 1.0)),
            value,
            "/stiffness",
        ),
        (
            joint("floor", "box", spring(1.0, 1.0, f64::NAN)),
            value,
            "/damping",
        ),
    ] {
        refused(world.add_joint(&bad), code, path);
    }
    let fixed = joint("floor", "box", JointKind::Fixed);
    world.add_joint(&fixed).unwrap();
    refused(world.add_joint(&fixed), invalid, "/id");
}

#[test]
fn a_bad_field_is_refused() {
    let mut world = world(vec![]);
    let mut field = |kind| {
        world.set_field(&Field {
            id: "f".into(),
            kind,
        })
    };
    let nan = [f64::NAN, 0.0, 0.0];
    refused(
        field(FieldKind::Uniform { force: nan }),
        Code::InvalidValue,
        "/force",
    );
    refused(
        field(FieldKind::Vortex {
            position: [0.0; 3],
            axis: [0.0; 3],
            strength: 1.0,
            radius: None,
        }),
        Code::InvalidValue,
        "/axis",
    );
    refused(
        field(FieldKind::Point {
            position: [0.0; 3],
            strength: 1.0,
            radius: Some(0.0),
        }),
        Code::InvalidValue,
        "/radius",
    );
    refused(
        field(FieldKind::Turbulence {
            strength: 1.0,
            size: 0.0,
            period: 1.0,
        }),
        Code::InvalidValue,
        "/size",
    );
    refused(
        field(FieldKind::Drag { coefficient: -1.0 }),
        Code::InvalidValue,
        "/coefficient",
    );
    for i in 0..MAX_FIELDS {
        let id = format!("f{i}");
        let kind = FieldKind::Drag { coefficient: 1.0 };
        world.set_field(&Field { id, kind }).unwrap();
    }
    let one_more = Field {
        id: "more".into(),
        kind: FieldKind::Drag { coefficient: 1.0 },
    };
    refused(world.set_field(&one_more), Code::LimitExceeded, "");
}

#[test]
fn a_bad_change_is_refused() {
    let mut world = world(vec![floor(), ball("ball", [0.0, 0.0, 1.0], 0.5)]);
    let nan = [f64::NAN, 0.0, 0.0];
    let zero = [0.0; 3];
    let value = Code::InvalidValue;
    refused(world.teleport("ball", nan, UPRIGHT), value, "/position");
    refused(world.teleport("ball", zero, [0.0; 4]), value, "/rotation");
    refused(world.set_velocity("ball", nan, zero), value, "/linear");
    refused(world.set_velocity("ball", zero, nan), value, "/angular");
    refused(world.apply_impulse("ball", nan, None), value, "/impulse");
    refused(
        world.apply_impulse("ball", zero, Some(nan)),
        value,
        "/point",
    );
    let kind = Code::WrongKind;
    refused(world.set_velocity("floor", zero, zero), kind, "/id");
    refused(world.apply_impulse("floor", zero, None), kind, "/id");
    refused(
        world.set_kinematic_target("ball", zero, UPRIGHT),
        kind,
        "/id",
    );
    let gone = Code::BodyNotFound;
    refused(world.teleport("gone", zero, UPRIGHT), gone, "/id");
    refused(world.remove_body("gone"), gone, "/id");
    refused(world.set_enabled("gone", true), gone, "/id");
    refused(world.state("gone"), gone, "/id");
    assert_eq!(state(&world, "ball").position, [0.0, 0.0, 1.0]);
}

#[test]
fn a_bad_query_is_refused() {
    let world = world(vec![floor()]);
    let all = Filter::default();
    let value = Code::InvalidValue;
    let nan = [f64::NAN, 0.0, 0.0];
    let zero = [0.0; 3];
    let down = [0.0, 0.0, -1.0];
    refused(world.raycast(nan, down, 1.0, &all), value, "/origin");
    refused(world.raycast(zero, zero, 1.0, &all), value, "/direction");
    for max in [0.0, -1.0, f64::INFINITY] {
        refused(
            world.raycast_all(zero, down, max, &all),
            value,
            "/max_distance",
        );
        refused(world.closest_point(zero, max, &all), value, "/max_distance");
    }
    refused(world.closest_point(nan, 1.0, &all), value, "/point");
    refused(
        world.shapecast(&sphere(-1.0), UPRIGHT, zero, zero, &all),
        value,
        "/shape/radius",
    );
    refused(
        world.shapecast(&sphere(1.0), UPRIGHT, nan, zero, &all),
        value,
        "/from",
    );
    refused(
        world.shapecast(&sphere(1.0), UPRIGHT, zero, nan, &all),
        value,
        "/to",
    );
    refused(
        world.overlap(&triangle(), zero, UPRIGHT, &all),
        value,
        "/shape",
    );
    refused(
        world.overlap(&sphere(1.0), zero, [0.0; 4], &all),
        value,
        "/rotation",
    );
}

#[test]
fn codes_have_their_final_names() {
    assert_eq!(Code::DynamicTrimesh.as_str(), "physics.dynamic_trimesh");
    assert_eq!(Code::LimitExceeded.as_str(), "physics.limit_exceeded");
    assert_eq!(Code::InvalidValue.as_str(), "physics.invalid_value");
    assert_eq!(Code::BodyNotFound.as_str(), "physics.body_not_found");
    assert_eq!(Code::JointInvalid.as_str(), "physics.joint_invalid");
}
