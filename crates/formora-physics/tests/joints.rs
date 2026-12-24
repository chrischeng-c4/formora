//! `docs/physics.md`: joints and force fields.
mod common;
use common::*;
use formora_physics::*;

fn jointed(at: [f64; 3], anchor: [f64; 3], kind: JointKind) -> World {
    let mut arm = ball("arm", at, 0.1);
    arm.can_sleep = false;
    World::new(&WorldDesc {
        bodies: vec![Body::new("base", BodyKind::Static), arm],
        joints: vec![Joint {
            id: "joint".into(),
            a: "base".into(),
            b: "arm".into(),
            anchor: Some(anchor),
            kind,
        }],
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn a_fixed_joint_holds_the_pose_and_its_removal_lets_go() {
    let mut world = jointed([1.0, 0.0, 0.0], [0.0; 3], JointKind::Fixed);
    run(&mut world, 120);
    near3(state(&world, "arm").position, [1.0, 0.0, 0.0], 0.01);
    near(state(&world, "arm").rotation[3].abs(), 1.0, 1e-4);
    world.remove_joint("joint").unwrap();
    run(&mut world, 60);
    assert!(state(&world, "arm").position[2] < -4.0);
    assert_eq!(
        world.remove_joint("joint").unwrap_err().code,
        Code::JointNotFound
    );
}

#[test]
fn a_point_joint_keeps_the_distance_to_the_anchor() {
    let mut world = jointed([1.0, 0.0, 0.0], [0.0; 3], JointKind::Point);
    for _ in 0..120 {
        world.step().unwrap();
        near(length(state(&world, "arm").position), 1.0, 0.02);
    }
}

#[test]
fn a_hinge_stops_at_its_limit() {
    // A positive turn about +Y takes the arm from +X downwards.
    let mut world = jointed(
        [1.0, 0.0, 0.0],
        [0.0; 3],
        JointKind::Hinge {
            axis: [0.0, 2.0, 0.0],
            limits: Some([0.0, 0.5]),
        },
    );
    run(&mut world, 240);
    let (sin, cos) = 0.5f64.sin_cos();
    near3(state(&world, "arm").position, [cos, 0.0, -sin], 0.02);
}

#[test]
fn a_slider_moves_along_its_axis_only_and_stops_at_its_limit() {
    let slider = |axis, limits| {
        let mut world = jointed([0.0; 3], [0.0; 3], JointKind::Slider { axis, limits });
        run(&mut world, 120);
        state(&world, "arm").position
    };
    near3(
        slider([0.0, 0.0, 1.0], Some([-1.0, 0.0])),
        [0.0, 0.0, -1.0],
        0.01,
    );
    near3(slider([1.0, 0.0, 0.0], None), [0.0; 3], 0.01);
}

#[test]
fn a_spring_stretches_by_weight_over_stiffness() {
    let mut weight = ball("weight", [0.0, 0.0, -1.0], 0.1);
    weight.mass = Some(1.0);
    weight.can_sleep = false;
    let mut world = World::new(&WorldDesc {
        bodies: vec![Body::new("base", BodyKind::Static), weight],
        joints: vec![Joint {
            id: "spring".into(),
            a: "base".into(),
            b: "weight".into(),
            anchor: None,
            kind: JointKind::Spring {
                anchor_a: None,
                rest_length: 1.0,
                stiffness: 100.0,
                damping: 10.0,
            },
        }],
        ..Default::default()
    })
    .unwrap();
    run(&mut world, 600);
    near(
        state(&world, "weight").position[2],
        -(1.0 + 9.81 / 100.0),
        0.01,
    );
}

#[test]
fn jointed_bodies_do_not_collide_and_removal_removes_the_joint() {
    let mut world = weightless(vec![
        crate_at("a", [0.0; 3]),
        crate_at("b", [0.2, 0.0, 0.0]),
    ]);
    world
        .add_joint(&Joint {
            id: "j".into(),
            a: "a".into(),
            b: "b".into(),
            anchor: None,
            kind: JointKind::Fixed,
        })
        .unwrap();
    assert!(run(&mut world, 30).is_empty());
    near3(state(&world, "a").position, [0.0; 3], 1e-9);
    near3(state(&world, "b").position, [0.2, 0.0, 0.0], 1e-9);
    world.remove_body("b").unwrap();
    assert_eq!(
        world.remove_joint("j").unwrap_err().code,
        Code::JointNotFound
    );
}

/// The velocity of a ball of 2 kg after 1 s in a field, without gravity.
fn pushed(position: [f64; 3], velocity: [f64; 3], kind: FieldKind) -> [f64; 3] {
    let mut probe = ball("ball", position, 0.1);
    probe.mass = Some(2.0);
    probe.linear_velocity = velocity;
    let mut world = weightless(vec![probe]);
    world
        .set_field(&Field {
            id: "f".into(),
            kind,
        })
        .unwrap();
    world.step().unwrap();
    state(&world, "ball").linear_velocity
}

#[test]
fn a_field_pushes_with_a_force() {
    let step = 1.0 / 60.0 / 2.0;
    near3(
        pushed(
            [0.0; 3],
            [0.0; 3],
            FieldKind::Uniform {
                force: [3.0, 0.0, 0.0],
            },
        ),
        [3.0 * step, 0.0, 0.0],
        1e-9,
    );
    let away = |strength, radius| FieldKind::Point {
        position: [0.0; 3],
        strength,
        radius,
    };
    near3(
        pushed([0.0, 2.0, 0.0], [0.0; 3], away(4.0, None)),
        [0.0, 4.0 * step, 0.0],
        1e-9,
    );
    near3(
        pushed([0.0, 2.0, 0.0], [0.0; 3], away(-4.0, Some(3.0))),
        [0.0, -4.0 * step, 0.0],
        1e-9,
    );
    near3(
        pushed([0.0, 2.0, 0.0], [0.0; 3], away(4.0, Some(1.0))),
        [0.0; 3],
        0.0,
    );
    near3(pushed([0.0; 3], [0.0; 3], away(4.0, None)), [0.0; 3], 0.0);
    // Right-handed about +Z: a body on +X is pushed towards +Y.
    let vortex = FieldKind::Vortex {
        position: [0.0; 3],
        axis: [0.0, 0.0, 5.0],
        strength: 6.0,
        radius: None,
    };
    near3(
        pushed([2.0, 0.0, 1.0], [0.0; 3], vortex.clone()),
        [0.0, 6.0 * step, 0.0],
        1e-4,
    );
    near3(pushed([0.0, 0.0, 1.0], [0.0; 3], vortex), [0.0; 3], 0.0);
}

#[test]
fn drag_slows_a_body() {
    // v(t) = v0 exp(-c t / m) = 10 exp(-0.5) = 6.065 after 1 s.
    let mut probe = ball("ball", [0.0; 3], 0.1);
    probe.mass = Some(2.0);
    probe.linear_velocity = [10.0, 0.0, 0.0];
    let mut world = weightless(vec![probe]);
    world
        .set_field(&Field {
            id: "air".into(),
            kind: FieldKind::Drag { coefficient: 1.0 },
        })
        .unwrap();
    run(&mut world, 60);
    near(state(&world, "ball").linear_velocity[0], 6.065, 0.05);
}

#[test]
fn turbulence_is_bounded_and_follows_the_seed() {
    let drift = |seed| {
        let mut probe = ball("ball", [0.3, 0.7, 1.1], 0.1);
        probe.mass = Some(1.0);
        let mut desc = WorldDesc {
            bodies: vec![probe],
            fields: vec![Field {
                id: "wind".into(),
                kind: FieldKind::Turbulence {
                    strength: 5.0,
                    size: 1.0,
                    period: 1.0,
                },
            }],
            ..Default::default()
        };
        desc.settings.gravity = [0.0; 3];
        desc.settings.seed = seed;
        let mut world = World::new(&desc).unwrap();
        run(&mut world, 60);
        state(&world, "ball").linear_velocity
    };
    let first = drift(1);
    assert!(length(first) > 0.0 && first.iter().all(|v| v.abs() <= 5.0 + 1e-9));
    assert_eq!(drift(1), first);
    assert_ne!(drift(2), first);
}

#[test]
fn a_new_field_wakes_resting_bodies_and_can_be_removed() {
    let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 0.5])]);
    run(&mut world, 300);
    assert!(state(&world, "box").asleep);
    world
        .set_field(&Field {
            id: "wind".into(),
            kind: FieldKind::Uniform {
                force: [20_000.0, 0.0, 0.0],
            },
        })
        .unwrap();
    run(&mut world, 60);
    assert!(state(&world, "box").position[0] > 1.0);
    world.remove_field("wind").unwrap();
    assert_eq!(
        world.remove_field("wind").unwrap_err().code,
        Code::FieldNotFound
    );
}
