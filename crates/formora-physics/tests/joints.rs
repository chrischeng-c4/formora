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
    let around = |radius| FieldKind::Vortex {
        position: [0.0; 3],
        axis: [0.0, 0.0, 5.0],
        strength: 6.0,
        radius,
    };
    near3(
        pushed([2.0, 0.0, 1.0], [0.0; 3], around(Some(1.0))),
        [0.0; 3],
        0.0,
    );
    let vortex = around(None);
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

fn drag(id: &str, coefficient: f64) -> Field {
    Field {
        id: id.into(),
        kind: FieldKind::Drag { coefficient },
    }
}

#[test]
fn drag_lets_a_body_reach_the_speed_that_balances_the_other_forces() {
    for (mass, coefficient) in [(1000.0, 49_050.0), (1.0, 100.0), (1.0, 9.81)] {
        let mut falling = ball("ball", [0.0; 3], 0.1);
        falling.mass = Some(mass);
        let mut world = world(vec![falling]);
        world.set_field(&drag("air", coefficient)).unwrap();
        run(&mut world, 600);
        let speed = mass * 9.81 / coefficient;
        near(
            state(&world, "ball").linear_velocity[2],
            -speed,
            speed * 1e-6,
        );
    }
    // The same for the force of another field, and two drags add up.
    let mut probe = ball("ball", [0.0; 3], 0.1);
    probe.mass = Some(1.0);
    let mut world = weightless(vec![probe]);
    world
        .set_field(&Field {
            id: "wind".into(),
            kind: FieldKind::Uniform {
                force: [100.0, 0.0, 0.0],
            },
        })
        .unwrap();
    for id in ["a", "b"] {
        world.set_field(&drag(id, 50.0)).unwrap();
    }
    run(&mut world, 600);
    near(state(&world, "ball").linear_velocity[0], 1.0, 1e-6);
}

#[test]
fn several_strong_drags_never_turn_a_body_back() {
    for count in [2, 3] {
        let mut probe = ball("ball", [0.0; 3], 0.1);
        probe.mass = Some(1.0);
        probe.linear_velocity = [10.0, 0.0, 0.0];
        let mut world = weightless(vec![probe]);
        for i in 0..count {
            world.set_field(&drag(&format!("mud{i}"), 1e9)).unwrap();
        }
        for _ in 0..10 {
            world.step().unwrap();
            let speed = state(&world, "ball").linear_velocity[0];
            assert!((0.0..0.1).contains(&speed), "{count}: {speed}");
        }
    }
    // Under gravity too: 0.1 kg against 300 N s/m ends at 3.3 mm/s.
    let mut falling = ball("ball", [0.0; 3], 0.1);
    falling.mass = Some(0.1);
    falling.can_sleep = false;
    let mut world = world(vec![falling]);
    for id in ["a", "b", "c"] {
        world.set_field(&drag(id, 100.0)).unwrap();
    }
    for _ in 0..2000 {
        world.step().unwrap();
        let speed = state(&world, "ball").linear_velocity[2];
        assert!((-0.004..=0.0).contains(&speed), "{speed}");
    }
}

/// Spins an arm about +Z at `speed` and follows its angle over 5 s. Returns the least and the
/// greatest angle.
fn swung(limits: [f64; 2], speed: f64) -> [f64; 2] {
    let mut arm = body("arm", BodyKind::Dynamic, [0.0; 3], cuboid(0.5, 0.05, 0.05));
    arm.colliders[0].position = [0.5, 0.0, 0.0];
    arm.can_sleep = false;
    arm.angular_velocity = [0.0, 0.0, speed];
    // The velocity of the centre of mass that goes with the spin about the pivot.
    arm.linear_velocity = [0.0, 0.5 * speed, 0.0];
    let mut desc = WorldDesc {
        bodies: vec![Body::new("pivot", BodyKind::Static), arm],
        joints: vec![Joint {
            id: "hinge".into(),
            a: "pivot".into(),
            b: "arm".into(),
            anchor: Some([0.0; 3]),
            kind: JointKind::Hinge {
                axis: [0.0, 0.0, 1.0],
                limits: Some(limits),
            },
        }],
        ..Default::default()
    };
    desc.settings.gravity = [0.0; 3];
    let mut world = World::new(&desc).unwrap();
    let (mut angle, mut last, mut range) = (0.0f64, 0.0f64, [0.0f64; 2]);
    for _ in 0..300 {
        world.step().unwrap();
        let q = state(&world, "arm").rotation;
        let now = 2.0 * q[2].atan2(q[3]);
        let turned = now - last;
        angle += turned - (turned / std::f64::consts::TAU).round() * std::f64::consts::TAU;
        last = now;
        range = [range[0].min(angle), range[1].max(angle)];
    }
    range
}

#[test]
fn a_hinge_holds_its_widest_limits_at_speed() {
    use std::f64::consts::{FRAC_PI_2, PI};
    for (limits, speed) in [
        ([0.0, PI], 2.0),
        ([0.0, PI], 30.0),
        ([-PI, 0.0], -30.0),
        ([-FRAC_PI_2, PI], 20.0),
        ([-PI, FRAC_PI_2], -20.0),
        ([0.0, 3.1], 30.0),
        ([2.0, PI], 6.0),
    ] {
        let [least, greatest] = swung(limits, speed);
        // The limit is seen after the step that passes it, a quarter of a step at this speed.
        let over = f64::abs(speed) / 240.0 + 0.05;
        // The arm starts at angle 0, which may be outside its limits.
        assert!(
            least >= limits[0].min(0.0) - over && greatest <= limits[1].max(0.0) + over,
            "{limits:?} at {speed}: {least} to {greatest}"
        );
    }
}

#[test]
fn a_hinge_that_could_not_hold_its_limits_is_refused() {
    use std::f64::consts::PI;
    let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 3.0])]);
    for limits in [[-PI, PI], [-3.0, 2.0]] {
        let error = world
            .add_joint(&Joint {
                id: "j".into(),
                a: "floor".into(),
                b: "box".into(),
                anchor: None,
                kind: JointKind::Hinge {
                    axis: [0.0, 0.0, 1.0],
                    limits: Some(limits),
                },
            })
            .unwrap_err();
        assert_eq!(
            (error.code, error.path.as_str()),
            (Code::InvalidValue, "/limits")
        );
    }
}

#[test]
fn the_order_of_the_joints_does_not_matter() {
    let mut desc = WorldDesc {
        bodies: vec![Body::new("base", BodyKind::Static)],
        ..Default::default()
    };
    let mut last = "base".to_owned();
    for i in 0..4 {
        let id = format!("link{i}");
        desc.bodies
            .push(ball(&id, [f64::from(i + 1) * 0.5, 0.0, 0.0], 0.1));
        desc.joints.push(Joint {
            id: format!("joint{i}"),
            a: std::mem::replace(&mut last, id.clone()),
            b: id,
            anchor: None,
            kind: JointKind::Point,
        });
    }
    let mut first = World::new(&desc).unwrap();
    desc.joints.reverse();
    let mut second = World::new(&desc).unwrap();
    run(&mut first, 90);
    run(&mut second, 90);
    assert_eq!(bits(&first), bits(&second));
}

#[test]
fn a_spring_pulls_between_the_anchors_that_it_names() {
    let mut weight = ball("weight", [5.0, 0.0, -1.1], 0.1);
    weight.mass = Some(1.0);
    let mut world = World::new(&WorldDesc {
        bodies: vec![Body::new("base", BodyKind::Static), weight],
        joints: vec![Joint {
            id: "spring".into(),
            a: "base".into(),
            b: "weight".into(),
            // The top of the ball.
            anchor: Some([5.0, 0.0, -1.0]),
            kind: JointKind::Spring {
                anchor_a: Some([5.0, 0.0, 0.0]),
                rest_length: 1.0,
                stiffness: 100.0,
                damping: 10.0,
            },
        }],
        ..Default::default()
    })
    .unwrap();
    run(&mut world, 600);
    near3(
        state(&world, "weight").position,
        [5.0, 0.0, -(1.0 + 9.81 / 100.0) - 0.1],
        0.01,
    );
}

#[test]
fn bodies_on_a_spring_do_not_collide() {
    let mut world = weightless(vec![
        ball("a", [0.0; 3], 0.5),
        ball("b", [0.5, 0.0, 0.0], 0.5),
    ]);
    world
        .add_joint(&Joint {
            id: "j".into(),
            a: "a".into(),
            b: "b".into(),
            anchor: None,
            kind: JointKind::Spring {
                anchor_a: None,
                rest_length: 0.5,
                stiffness: 0.0,
                damping: 0.0,
            },
        })
        .unwrap();
    assert!(run(&mut world, 30).is_empty());
    near3(state(&world, "b").position, [0.5, 0.0, 0.0], 0.0);
}

#[test]
fn a_spring_without_damping_loses_amplitude_to_the_integrator() {
    // The greatest distance from rest over the last 2 s of 10 s: the figures of the page.
    let swing = |substeps| {
        let mut weight = ball("weight", [1.1, 0.0, 0.0], 0.01);
        weight.mass = Some(2.0);
        weight.can_sleep = false;
        let mut desc = WorldDesc {
            bodies: vec![Body::new("base", BodyKind::Static), weight],
            joints: vec![Joint {
                id: "spring".into(),
                a: "base".into(),
                b: "weight".into(),
                anchor: None,
                kind: JointKind::Spring {
                    anchor_a: None,
                    rest_length: 1.0,
                    stiffness: 200.0,
                    damping: 0.0,
                },
            }],
            ..Default::default()
        };
        desc.settings.gravity = [0.0; 3];
        desc.settings.substeps = substeps;
        let mut world = World::new(&desc).unwrap();
        run(&mut world, 480);
        (0..120).fold(0.0f64, |most, _| {
            world.step().unwrap();
            most.max((state(&world, "weight").position[0] - 1.0).abs())
        })
    };
    near(swing(1), 0.018, 0.002);
    near(swing(8), 0.081, 0.002);
}

#[test]
fn turbulence_changes_with_time_and_place() {
    // Heavy, so that the bodies stay where they are.
    let heavy = |id: &str, position| {
        let mut body = ball(id, position, 0.1);
        body.mass = Some(1e6);
        body
    };
    let mut world = weightless(vec![
        heavy("here", [0.3, 0.7, 1.1]),
        heavy("there", [7.4, 2.2, 5.9]),
    ]);
    world
        .set_field(&Field {
            id: "wind".into(),
            kind: FieldKind::Turbulence {
                strength: 1e6,
                size: 1.0,
                period: 1.0,
            },
        })
        .unwrap();
    let mut change = |id: &str| {
        let before = state(&world, id).linear_velocity;
        world.step().unwrap();
        let after = state(&world, id).linear_velocity;
        std::array::from_fn::<_, 3, _>(|i| after[i] - before[i])
    };
    let first = change("here");
    for _ in 0..29 {
        change("here");
    }
    let later = change("here");
    let elsewhere = change("there");
    let differ = |a: [f64; 3], b: [f64; 3]| length([a[0] - b[0], a[1] - b[1], a[2] - b[2]]) > 1e-3;
    assert!(differ(first, later), "{first:?} {later:?}");
    assert!(differ(later, elsewhere), "{later:?} {elsewhere:?}");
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
