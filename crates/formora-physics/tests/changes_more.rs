//! `docs/physics.md`: the cases where a change meets a sleeping, jointed or disabled body, and
//! the shapes and limits that the other files do not reach.
mod common;
use common::*;
use formora_physics::*;

const DOWN: [f64; 3] = [0.0, 0.0, -1.0];

fn pairs(events: &[Event]) -> Vec<(&str, &str, EventKind)> {
    events
        .iter()
        .map(|e| (e.a.as_str(), e.b.as_str(), e.kind))
        .collect()
}

/// A box that fell asleep on the floor, and `other`.
fn resting(other: Body) -> World {
    let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 0.5]), other]);
    run(&mut world, 300);
    assert!(state(&world, "box").asleep);
    world
}

#[test]
fn a_static_body_that_comes_into_a_sleeping_body_wakes_it() {
    let mut block = body(
        "block",
        BodyKind::Static,
        [9.0, 0.0, 0.5],
        cuboid(0.5, 0.5, 0.5),
    );
    let mut moved = resting(block.clone());
    moved.teleport("block", [0.8, 0.0, 0.5], UPRIGHT).unwrap();
    assert!(!state(&moved, "box").asleep);
    run(&mut moved, 60);
    assert!(state(&moved, "box").position[0] < -0.1);

    let mut added = resting(Body::new("none", BodyKind::Static));
    block.position = [0.8, 0.0, 0.5];
    added.add_body(&block).unwrap();
    assert!(!state(&added, "box").asleep);
}

#[test]
fn fields_of_the_description_leave_a_sleeping_body_asleep() {
    let mut sleeper = ball("ball", [0.0, 0.0, 3.0], 0.5);
    sleeper.asleep = true;
    let mut world = World::new(&WorldDesc {
        bodies: vec![sleeper],
        fields: vec![Field {
            id: "wind".into(),
            kind: FieldKind::Uniform { force: [1e4; 3] },
        }],
        ..Default::default()
    })
    .unwrap();
    run(&mut world, 10);
    assert_eq!(state(&world, "ball").position, [0.0, 0.0, 3.0]);
}

#[test]
fn a_joint_added_to_touching_bodies_ends_their_contact() {
    let mut world = weightless(vec![
        ball("a", [0.0; 3], 0.5),
        ball("b", [0.999, 0.0, 0.0], 0.5),
    ]);
    assert_eq!(
        pairs(&run(&mut world, 1)),
        [("a", "b", EventKind::ContactStarted)]
    );
    world
        .add_joint(&Joint {
            id: "j".into(),
            a: "a".into(),
            b: "b".into(),
            anchor: None,
            kind: JointKind::Fixed,
        })
        .unwrap();
    assert_eq!(
        pairs(&run(&mut world, 1)),
        [("a", "b", EventKind::ContactEnded)]
    );
    assert!(world.contacts().is_empty());
}

#[test]
fn a_joint_of_the_description_leaves_its_bodies_asleep() {
    let mut a = ball("a", [0.0, 0.0, 3.0], 0.5);
    let mut b = ball("b", [2.0, 0.0, 3.0], 0.5);
    (a.asleep, b.asleep) = (true, true);
    let mut world = World::new(&WorldDesc {
        bodies: vec![a, b],
        joints: vec![Joint {
            id: "j".into(),
            a: "a".into(),
            b: "b".into(),
            anchor: None,
            kind: JointKind::Fixed,
        }],
        ..Default::default()
    })
    .unwrap();
    run(&mut world, 10);
    assert_eq!(state(&world, "a").position, [0.0, 0.0, 3.0]);
    assert!(state(&world, "a").asleep && state(&world, "b").asleep);
}

#[test]
fn a_joint_waits_until_both_of_its_bodies_are_enabled() {
    let mut off = ball("b", [2.0, 0.0, 0.0], 0.5);
    off.enabled = false;
    let mut world = weightless(vec![ball("a", [0.0; 3], 0.5), off]);
    world
        .add_joint(&Joint {
            id: "j".into(),
            a: "a".into(),
            b: "b".into(),
            anchor: None,
            kind: JointKind::Fixed,
        })
        .unwrap();
    let push = |world: &mut World| {
        world.set_velocity("a", [-1.0, 0.0, 0.0], [0.0; 3]).unwrap();
        run(world, 30);
    };
    push(&mut world);
    // Both off, then one of the two back.
    world.set_enabled("a", false).unwrap();
    run(&mut world, 1);
    world.set_enabled("a", true).unwrap();
    push(&mut world);
    near(state(&world, "b").position[0], 2.0, 0.0);
    world.set_enabled("b", true).unwrap();
    let apart = |world: &World| state(world, "b").position[0] - state(world, "a").position[0];
    push(&mut world);
    // The joint holds the pose of the time when it was added.
    near(apart(&world), 2.0, 0.01);
}

#[test]
fn two_bodies_that_move_together_fast_keep_their_contact() {
    let mut a = ball("a", [0.0; 3], 0.5);
    let mut b = ball("b", [0.999, 0.0, 0.0], 0.5);
    for body in [&mut a, &mut b] {
        body.linear_velocity = [0.0, 300.0, 0.0];
    }
    let mut world = weightless(vec![a, b]);
    assert_eq!(
        pairs(&run(&mut world, 30)),
        [("a", "b", EventKind::ContactStarted)]
    );
}

#[test]
fn a_body_of_several_colliders_reports_one_contact() {
    let mut table = crate_at("table", [0.0, 0.0, 0.5]);
    table.colliders = [-1.0, 1.0]
        .map(|x| {
            let mut leg = Collider::new(cuboid(0.25, 0.25, 0.5));
            leg.position = [x, 0.0, 0.0];
            leg
        })
        .to_vec();
    let mut world = world(vec![floor(), table]);
    assert_eq!(
        pairs(&run(&mut world, 30)),
        [("floor", "table", EventKind::ContactStarted)]
    );
    world.remove_body("table").unwrap();
    assert_eq!(
        pairs(&run(&mut world, 1)),
        [("floor", "table", EventKind::ContactEnded)]
    );
}

#[test]
fn a_body_that_is_enabled_again_touches_again() {
    let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 0.5])]);
    run(&mut world, 5);
    world.set_enabled("box", false).unwrap();
    run(&mut world, 1);
    world.set_enabled("box", true).unwrap();
    assert_eq!(
        pairs(&run(&mut world, 30)),
        [("box", "floor", EventKind::ContactStarted)]
    );
    near(state(&world, "box").position[2], 0.5, 0.005);
    // Off and on between two steps changes nothing.
    world.set_enabled("box", false).unwrap();
    world.set_enabled("box", true).unwrap();
    assert!(run(&mut world, 30).is_empty());
    world.teleport("box", [0.0, 0.0, 5.0], UPRIGHT).unwrap();
    assert_eq!(
        pairs(&run(&mut world, 1)),
        [("box", "floor", EventKind::ContactEnded)]
    );
}

#[test]
fn a_snapshot_between_changes_and_their_step_continues_bit_for_bit() {
    let mut off = crate_at("off", [4.0, 0.0, 0.5]);
    off.enabled = false;
    let mut original = world(vec![
        floor(),
        crate_at("low", [0.0, 0.0, 0.5]),
        crate_at("top", [0.0, 0.0, 1.5]),
        body("hand", BodyKind::Kinematic, [3.0, 0.0, 0.5], sphere(0.5)),
        off,
    ]);
    run(&mut original, 20);
    original.remove_body("low").unwrap();
    original
        .add_body(&crate_at("new", [0.2, 0.0, 0.5]))
        .unwrap();
    original.set_enabled("top", false).unwrap();
    original
        .set_kinematic_target("hand", [1.0, 0.0, 0.5], UPRIGHT)
        .unwrap();
    let mut copy = World::restore(&original.snapshot().unwrap()).unwrap();
    for step in 0..60 {
        if step == 5 {
            for world in [&mut original, &mut copy] {
                world.set_enabled("top", true).unwrap();
                world.set_enabled("off", true).unwrap();
            }
        }
        assert_eq!(copy.step().unwrap(), original.step().unwrap(), "{step}");
        assert_eq!(bits(&copy), bits(&original), "{step}");
    }
}

#[test]
fn a_kinematic_body_moves_evenly_through_the_substeps() {
    let mut desc = WorldDesc {
        bodies: vec![body("hand", BodyKind::Kinematic, [0.0; 3], sphere(0.5))],
        ..Default::default()
    };
    desc.settings.substeps = 4;
    let mut world = World::new(&desc).unwrap();
    let half = std::f64::consts::FRAC_1_SQRT_2;
    // A quarter turn about +Z, written with the other sign.
    let turned = [0.0, 0.0, -half, -half];
    world
        .set_kinematic_target("hand", [0.1, 0.0, 0.0], turned)
        .unwrap();
    world.step().unwrap();
    let hand = state(&world, "hand");
    near(hand.position[0], 0.1, 1e-12);
    near(hand.rotation[2].abs(), half, 1e-12);
    // 6 m/s in every substep, not 24 in the first.
    near(hand.linear_velocity[0], 6.0, 1e-9);
    // The short way round, which is forwards.
    assert!(hand.angular_velocity[2] > 80.0);
}

#[test]
fn strong_drag_stops_a_body_and_never_turns_it_back() {
    let mut probe = ball("ball", [0.0; 3], 0.1);
    probe.linear_velocity = [10.0, 0.0, 0.0];
    let mut world = weightless(vec![probe]);
    world
        .set_field(&Field {
            id: "mud".into(),
            kind: FieldKind::Drag { coefficient: 1e9 },
        })
        .unwrap();
    for _ in 0..10 {
        world.step().unwrap();
        let speed = state(&world, "ball").linear_velocity[0];
        assert!((0.0..0.1).contains(&speed), "{speed}");
    }
}

#[test]
fn a_body_with_a_mass_and_no_solid_collider_falls_and_does_not_turn() {
    let mut point = Body::new("point", BodyKind::Dynamic);
    point.mass = Some(2.0);
    let mut ghost = ball("ghost", [5.0, 0.0, 0.0], 0.5);
    ghost.colliders[0].sensor = true;
    ghost.mass = Some(2.0);
    let mut world = world(vec![point, ghost]);
    for id in ["point", "ghost"] {
        world
            .apply_impulse(id, [2.0, 0.0, 0.0], Some([9.0, 9.0, 9.0]))
            .unwrap();
        near3(state(&world, id).linear_velocity, [1.0, 0.0, 0.0], 1e-9);
        near3(state(&world, id).angular_velocity, [0.0; 3], 0.0);
    }
    run(&mut world, 60);
    assert!(state(&world, "point").position[2] < -4.0);
    assert!(state(&world, "ghost").position[2] < -4.0);
}

#[test]
fn cylinders_stand_along_z_and_hulls_rest_on_their_faces() {
    let can = Shape::Cylinder {
        radius: 0.25,
        half_height: 1.0,
    };
    let points = (0..8)
        .map(|i| {
            let side = |bit: u32| if i & bit == 0 { -0.5 } else { 0.5 };
            [side(1), side(2), side(4)]
        })
        .collect();
    let mut world = world(vec![
        floor(),
        body("can", BodyKind::Dynamic, [0.0, 0.0, 1.2], can.clone()),
        body(
            "hull",
            BodyKind::Dynamic,
            [3.0, 0.0, 0.7],
            Shape::ConvexHull { points },
        ),
    ]);
    let top = world
        .raycast([0.0, 0.0, 5.0], DOWN, 10.0, &Filter::default())
        .unwrap()
        .unwrap();
    near(top.distance, 2.8, 1e-6);
    run(&mut world, 200);
    near(state(&world, "can").position[2], 1.0, 0.005);
    near(state(&world, "hull").position[2], 0.5, 0.005);
    // A cylinder as the shape of a query also stands along Z.
    let hit = world
        .shapecast(
            &can,
            UPRIGHT,
            [-3.0, 0.0, 5.0],
            [-3.0, 0.0, 0.0],
            &Filter::default(),
        )
        .unwrap()
        .unwrap();
    near(hit.distance, 4.0, 1e-6);
}

#[test]
fn queries_against_a_trimesh_and_a_turned_shape() {
    let sheet = Shape::Trimesh {
        vertices: vec![[-5.0, -5.0, 0.0], [5.0, -5.0, 0.0], [0.0, 5.0, 0.0]],
        triangles: vec![[0, 1, 2]],
    };
    let world = world(vec![body("sheet", BodyKind::Static, [0.0; 3], sheet)]);
    let all = Filter::default();
    for side in [1.0, -1.0] {
        let hit = world
            .shapecast(
                &sphere(0.5),
                UPRIGHT,
                [0.0, 0.0, 3.0 * side],
                [0.0, 0.0, -3.0 * side],
                &all,
            )
            .unwrap()
            .unwrap();
        near(hit.distance, 2.5, 1e-6);
        near3(hit.normal, [0.0, 0.0, side], 1e-6);
        // The iteration that finds the touching point stops at about this error.
        near3(hit.point, [0.0; 3], 1e-5);
    }
    let below = world.closest_point([0.0, 0.0, -2.0], 5.0, &all);
    near(below.unwrap().unwrap().distance, 2.0, 1e-9);
    // A rod along Z reaches the sheet from 1.5 m, and along X it does not.
    let rod = Shape::Capsule {
        radius: 0.1,
        half_height: 2.0,
    };
    let half = std::f64::consts::FRAC_1_SQRT_2;
    let above = [0.0, 0.0, 1.5];
    assert_eq!(
        world.overlap(&rod, above, UPRIGHT, &all).unwrap(),
        ["sheet"]
    );
    let lying = [0.0, half, 0.0, half];
    assert!(world.overlap(&rod, above, lying, &all).unwrap().is_empty());
}

#[test]
fn the_limits_of_static_bodies_and_fields_and_the_direction_of_an_axis() {
    let desc = WorldDesc {
        bodies: (0..=MAX_STATIC_BODIES)
            .map(|i| Body::new(format!("s{i}"), BodyKind::Static))
            .collect(),
        ..Default::default()
    };
    let error = World::new(&desc).unwrap_err();
    assert_eq!(
        (error.code, error.path.as_str()),
        (Code::LimitExceeded, "/bodies")
    );

    let mut jointed = WorldDesc {
        bodies: vec![floor(), crate_at("box", [0.0, 0.0, 3.0])],
        joints: vec![Joint {
            id: "j".into(),
            a: "floor".into(),
            b: "box".into(),
            anchor: None,
            kind: JointKind::Hinge {
                axis: [0.0, 1.0, 0.0],
                limits: Some([0.0, 4.0]),
            },
        }],
        ..Default::default()
    };
    let error = World::new(&jointed).unwrap_err();
    assert_eq!(
        (error.code, error.path.as_str()),
        (Code::InvalidValue, "/joints/0/limits")
    );
    // There is no one shortest turn from +X to an axis along -X.
    jointed.joints[0].kind = JointKind::Slider {
        axis: [-1.0, 0.0, 0.0],
        limits: None,
    };
    jointed.settings.gravity = [-9.81, 0.0, 0.0];
    let mut world = World::new(&jointed).unwrap();
    run(&mut world, 60);
    let at = state(&world, "box").position;
    assert!(at[0] < -4.0, "{at:?}");
    near(at[2], 3.0, 0.01);

    let field = Field {
        id: "f".into(),
        kind: FieldKind::Drag { coefficient: 1.0 },
    };
    let twice = WorldDesc {
        fields: vec![field.clone(), field.clone()],
        ..Default::default()
    };
    let error = World::new(&twice).unwrap_err();
    assert_eq!(
        (error.code, error.path.as_str()),
        (Code::InvalidValue, "/fields/1/id")
    );
    let many = WorldDesc {
        fields: vec![field; MAX_FIELDS + 1],
        ..Default::default()
    };
    let error = World::new(&many).unwrap_err();
    assert_eq!(
        (error.code, error.path.as_str()),
        (Code::LimitExceeded, "/fields")
    );
}

#[test]
fn a_contact_that_exists_before_and_after_a_step_is_not_reported() {
    let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 0.5])]);
    run(&mut world, 5);
    // A consumer that reads the sorted list would take an end after a start as the last word.
    world.remove_body("box").unwrap();
    world.add_body(&crate_at("box", [0.0, 0.0, 0.5])).unwrap();
    assert!(run(&mut world, 1).is_empty());
    assert!(!world.contacts().is_empty());
}
