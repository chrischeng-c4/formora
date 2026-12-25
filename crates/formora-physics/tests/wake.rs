//! `docs/physics.md`: when a body falls asleep, and what wakes it.
mod common;
use common::*;
use formora_physics::*;

#[test]
fn a_slow_drift_and_a_slow_spin_go_on() {
    let mut drifting = ball("drift", [0.0; 3], 0.5);
    drifting.linear_velocity = [0.3, 0.0, 0.0];
    let mut turning = ball("turn", [0.0, 5.0, 0.0], 0.5);
    turning.angular_velocity = [0.0, 0.0, 0.4];
    let mut world = weightless(vec![drifting, turning]);
    run(&mut world, 600);
    near(state(&world, "drift").position[0], 3.0, 1e-6);
    // 0.4 rad/s for 10 s turns by 4 rad. The quaternion may have either sign.
    let turn = state(&world, "turn").rotation;
    let (sin, cos) = 2f64.sin_cos();
    near(turn[2].abs(), sin.abs(), 0.01);
    near(turn[3].abs(), cos.abs(), 0.01);
    near(state(&world, "turn").angular_velocity[2], 0.4, 1e-6);
}

#[test]
fn a_weak_force_keeps_pushing() {
    let mut world = weightless(vec![crate_at("box", [0.0; 3])]);
    world
        .set_field(&Field {
            id: "push".into(),
            kind: FieldKind::Uniform {
                force: [100.0, 0.0, 0.0],
            },
        })
        .unwrap();
    run(&mut world, 1200);
    // 100 N on 1000 kg for 20 s.
    near(state(&world, "box").position[0], 20.0, 0.1);
}

#[test]
fn resting_piles_fall_asleep() {
    let mut bodies = vec![floor()];
    for i in 0..40 {
        let position = [f64::from(i / 8) * 2.0, 0.0, 0.5 + f64::from(i % 8)];
        bodies.push(crate_at(&format!("box{i:02}"), position));
        bodies.push(ball(
            &format!("ball{i:02}"),
            [f64::from(i) * 2.0 - 40.0, 5.0, 0.5],
            0.5,
        ));
    }
    let mut world = world(bodies);
    run(&mut world, 600);
    let awake: Vec<_> = world
        .states()
        .filter(|(id, state)| *id != "floor" && !state.asleep)
        .collect();
    assert_eq!(awake, []);
}

/// A ball that fell asleep 1 m under a point joint at the origin.
fn hanging(anchor: BodyKind, others: Vec<Body>) -> World {
    let mut bodies = vec![
        Body::new("anchor", anchor),
        ball("ball", [0.0, 0.0, -1.0], 0.1),
    ];
    bodies.extend(others);
    let mut world = World::new(&WorldDesc {
        bodies,
        joints: vec![Joint {
            id: "rope".into(),
            a: "anchor".into(),
            b: "ball".into(),
            anchor: Some([0.0; 3]),
            kind: JointKind::Point,
        }],
        ..Default::default()
    })
    .unwrap();
    run(&mut world, 300);
    assert!(state(&world, "ball").asleep);
    world
}

fn distance_to(world: &World, point: [f64; 3]) -> f64 {
    let at = state(world, "ball").position;
    length([at[0] - point[0], at[1] - point[1], at[2] - point[2]])
}

#[test]
fn a_sleeping_body_follows_an_anchor_that_is_driven() {
    let mut world = hanging(BodyKind::Kinematic, vec![]);
    // A target where the anchor already is moves nothing.
    world
        .set_kinematic_target("anchor", [0.0; 3], UPRIGHT)
        .unwrap();
    assert!(state(&world, "ball").asleep);
    for step in 1..=120 {
        let x = f64::from(step) * 0.05;
        world
            .set_kinematic_target("anchor", [x, 0.0, 0.0], UPRIGHT)
            .unwrap();
        world.step().unwrap();
    }
    run(&mut world, 60);
    near(distance_to(&world, [6.0, 0.0, 0.0]), 1.0, 0.05);
}

#[test]
fn a_sleeping_body_follows_an_anchor_that_is_teleported() {
    for kind in [BodyKind::Static, BodyKind::Kinematic] {
        let mut world = hanging(kind, vec![]);
        world.teleport("anchor", [2.0, 0.0, 0.0], UPRIGHT).unwrap();
        assert!(!state(&world, "ball").asleep, "{kind:?}");
        run(&mut world, 300);
        near(distance_to(&world, [2.0, 0.0, 0.0]), 1.0, 0.05);
    }
}

#[test]
fn a_sleeping_body_falls_when_its_anchor_is_switched_off_and_is_pulled_back() {
    let ground = body(
        "floor",
        BodyKind::Static,
        [0.0, 0.0, -3.5],
        cuboid(5.0, 5.0, 0.5),
    );
    let mut world = hanging(BodyKind::Static, vec![ground]);
    world.set_enabled("anchor", false).unwrap();
    assert!(!state(&world, "ball").asleep);
    run(&mut world, 300);
    near(state(&world, "ball").position[2], -2.9, 0.01);
    assert!(state(&world, "ball").asleep);
    world.set_enabled("anchor", true).unwrap();
    assert!(!state(&world, "ball").asleep);
    run(&mut world, 300);
    near(distance_to(&world, [0.0; 3]), 1.0, 0.05);
}

#[test]
fn removing_a_joint_wakes_a_sleeping_body() {
    let mut world = hanging(BodyKind::Static, vec![]);
    world.remove_joint("rope").unwrap();
    assert!(!state(&world, "ball").asleep);
    run(&mut world, 60);
    assert!(state(&world, "ball").position[2] < -5.0);
}

#[test]
fn removing_a_field_ends_its_force() {
    let mut world = weightless(vec![crate_at("box", [0.0; 3])]);
    world
        .set_field(&Field {
            id: "push".into(),
            kind: FieldKind::Uniform {
                force: [1000.0, 0.0, 0.0],
            },
        })
        .unwrap();
    run(&mut world, 30);
    world.remove_field("push").unwrap();
    let speed = state(&world, "box").linear_velocity[0];
    near(speed, 0.5, 1e-9);
    run(&mut world, 30);
    near(state(&world, "box").linear_velocity[0], speed, 1e-9);
}

#[test]
fn setting_the_velocity_wakes_a_sleeping_body() {
    let mut sleeper = ball("ball", [0.0; 3], 0.5);
    sleeper.asleep = true;
    let mut world = weightless(vec![sleeper]);
    world
        .set_velocity("ball", [1.0, 0.0, 0.0], [0.0; 3])
        .unwrap();
    assert!(!state(&world, "ball").asleep);
    run(&mut world, 30);
    near(state(&world, "ball").position[0], 0.5, 1e-9);
}

#[test]
fn only_an_awake_body_that_appears_wakes_its_neighbours() {
    let mut block = body(
        "block",
        BodyKind::Static,
        [0.8, 0.0, 0.5],
        cuboid(0.5, 0.5, 0.5),
    );
    block.enabled = false;
    let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 0.5]), block]);
    run(&mut world, 300);
    assert!(state(&world, "box").asleep);
    let mut sleeper = crate_at("sleeper", [-0.8, 0.0, 0.5]);
    sleeper.asleep = true;
    world.add_body(&sleeper).unwrap();
    assert!(state(&world, "box").asleep);
    world.set_enabled("block", true).unwrap();
    assert!(!state(&world, "box").asleep);
    run(&mut world, 60);
    assert!(state(&world, "box").position[0] < -0.1);
}
