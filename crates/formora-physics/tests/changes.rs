//! `docs/physics.md`: changes of a running world, events, sleeping, layers and sensors.
mod common;
use common::*;
use formora_physics::*;

fn event(a: &str, b: &str, kind: EventKind) -> Event {
    Event {
        a: a.into(),
        b: b.into(),
        kind,
    }
}

#[test]
fn contacts_start_once_and_end_when_the_body_leaves() {
    let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 0.6])]);
    assert_eq!(
        run(&mut world, 60),
        [event("box", "floor", EventKind::ContactStarted)]
    );
    let contacts = world.contacts();
    assert!(!contacts.is_empty());
    for contact in &contacts {
        assert_eq!((contact.a.as_str(), contact.b.as_str()), ("box", "floor"));
        near3(contact.normal, [0.0, 0.0, -1.0], 1e-6);
        near(contact.point[2], 0.0, 0.01);
    }
    world.teleport("box", [0.0, 0.0, 5.0], UPRIGHT).unwrap();
    assert_eq!(
        run(&mut world, 1),
        [event("box", "floor", EventKind::ContactEnded)]
    );
    assert!(world.contacts().is_empty());
}

#[test]
fn the_events_of_a_step_are_sorted_by_id() {
    let mut bodies = vec![floor()];
    for (i, id) in ["m", "c", "x", "a", "h"].into_iter().enumerate() {
        bodies.push(ball(id, [i as f64 * 2.0, 0.0, 0.499], 0.5));
    }
    let mut world = world(bodies);
    let events = world.step().unwrap();
    let pairs: Vec<_> = events
        .iter()
        .map(|e| (e.a.as_str(), e.b.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("a", "floor"),
            ("c", "floor"),
            ("floor", "h"),
            ("floor", "m"),
            ("floor", "x")
        ]
    );
}

#[test]
fn contacts_are_sorted_and_point_from_the_first_body_to_the_second() {
    // `below` is added last and has the first ID, `above` has an ID after "floor".
    let mut world = world(vec![
        floor(),
        ball("m", [2.0, 0.0, 0.499], 0.5),
        ball("x", [4.0, 0.0, 0.499], 0.5),
    ]);
    run(&mut world, 1);
    world.add_body(&ball("a", [0.0, 0.0, 0.499], 0.5)).unwrap();
    run(&mut world, 1);
    let contacts = world.contacts();
    let normals: Vec<_> = contacts
        .iter()
        .map(|c| (c.a.as_str(), c.b.as_str(), c.normal[2].round()))
        .collect();
    assert_eq!(
        normals,
        [
            ("a", "floor", -1.0),
            ("floor", "m", 1.0),
            ("floor", "x", 1.0)
        ]
    );
    // Before the next step, a body that is off has no contacts.
    world.set_enabled("m", false).unwrap();
    assert_eq!(world.contacts().len(), 2);
}

#[test]
fn contacts_flip_the_normal_when_the_later_id_is_added_after_a_step() {
    // Stepping first puts `floor` in the broad phase; adding `"z"` afterwards makes the library
    // store the pair as `("z", "floor")`, so `contacts()` must swap the IDs and flip the normal.
    let mut world = world(vec![floor()]);
    run(&mut world, 1);
    world.add_body(&ball("z", [0.0, 0.0, 0.499], 0.5)).unwrap();
    run(&mut world, 1);
    let contacts = world.contacts();
    assert!(!contacts.is_empty());
    for contact in &contacts {
        assert_eq!((contact.a.as_str(), contact.b.as_str()), ("floor", "z"));
        near3(contact.normal, [0.0, 0.0, 1.0], 1e-6);
        near(contact.point[2], 0.0, 0.01);
    }
}

#[test]
fn a_body_that_passes_through_a_sensor_within_one_step_has_both_events() {
    let mut zone = body("zone", BodyKind::Static, [0.0; 3], cuboid(0.05, 1.0, 1.0));
    zone.colliders[0].sensor = true;
    let mut shot = ball("shot", [-2.0, 0.0, 0.0], 0.1);
    shot.linear_velocity = [300.0, 0.0, 0.0];
    let mut desc = WorldDesc {
        bodies: vec![zone, shot],
        ..Default::default()
    };
    desc.settings.gravity = [0.0; 3];
    desc.settings.substeps = 32;
    let mut world = World::new(&desc).unwrap();
    assert_eq!(
        world.step().unwrap(),
        [
            event("zone", "shot", EventKind::SensorEntered),
            event("zone", "shot", EventKind::SensorExited),
        ]
    );
}

#[test]
fn a_kinematic_sensor_sees_a_kinematic_body() {
    let mut zone = body("zone", BodyKind::Kinematic, [0.0; 3], sphere(0.5));
    zone.colliders[0].sensor = true;
    let hero = body("hero", BodyKind::Kinematic, [0.5, 0.0, 0.0], sphere(0.25));
    let mut world = world(vec![zone, hero]);
    assert_eq!(
        world.step().unwrap(),
        [event("zone", "hero", EventKind::SensorEntered)]
    );
}

#[test]
fn a_teleport_keeps_the_velocity_and_forgets_the_target() {
    let mut moving = ball("ball", [0.0; 3], 0.5);
    moving.linear_velocity = [1.0, 0.0, 0.0];
    let hand = body("hand", BodyKind::Kinematic, [0.0, 5.0, 0.0], sphere(0.5));
    let mut world = weightless(vec![moving, hand.clone()]);
    world.teleport("ball", [0.0, 0.0, 3.0], UPRIGHT).unwrap();
    near3(state(&world, "ball").linear_velocity, [1.0, 0.0, 0.0], 0.0);
    world
        .set_kinematic_target("hand", [1.0, 5.0, 0.0], UPRIGHT)
        .unwrap();
    world.teleport("hand", [2.0, 5.0, 0.0], UPRIGHT).unwrap();
    world.step().unwrap();
    near3(state(&world, "hand").position, [2.0, 5.0, 0.0], 0.0);
    // A new body does not move to the target of one that had its ID.
    world
        .set_kinematic_target("hand", [1.0, 5.0, 0.0], UPRIGHT)
        .unwrap();
    world.remove_body("hand").unwrap();
    world.add_body(&hand).unwrap();
    world.step().unwrap();
    near3(state(&world, "hand").position, [0.0, 5.0, 0.0], 0.0);
}

#[test]
fn a_sensor_adds_no_mass() {
    let mut aura = Collider::new(sphere(5.0));
    aura.sensor = true;
    let mut crate_with_aura = crate_at("box", [0.0; 3]);
    crate_with_aura.colliders.push(aura);
    let mut world = weightless(vec![crate_with_aura]);
    world
        .apply_impulse("box", [1000.0, 0.0, 0.0], None)
        .unwrap();
    near(state(&world, "box").linear_velocity[0], 1.0, 1e-9);
}

#[test]
fn a_removed_or_disabled_body_ends_its_contacts() {
    for remove in [true, false] {
        let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 0.5])]);
        run(&mut world, 5);
        if remove {
            world.remove_body("box").unwrap();
        } else {
            world.set_enabled("box", false).unwrap();
        }
        assert_eq!(
            run(&mut world, 1),
            [event("box", "floor", EventKind::ContactEnded)]
        );
    }
}

#[test]
fn a_sensor_reports_who_passes_and_pushes_nothing() {
    let mut trigger = body(
        "trigger",
        BodyKind::Static,
        [0.0, 0.0, 2.0],
        cuboid(1.0, 1.0, 0.5),
    );
    trigger.colliders[0].sensor = true;
    let falling = ball("ball", [0.0, 0.0, 4.0], 0.25);
    let mut with = world(vec![trigger, falling.clone()]);
    let mut without = world(vec![falling]);
    assert_eq!(
        run(&mut with, 60),
        [
            event("trigger", "ball", EventKind::SensorEntered),
            event("trigger", "ball", EventKind::SensorExited),
        ]
    );
    run(&mut without, 60);
    near3(
        state(&with, "ball").position,
        state(&without, "ball").position,
        1e-9,
    );
    assert!(with.contacts().is_empty());
}

#[test]
fn a_sensor_sees_a_kinematic_character() {
    let mut trigger = body("trigger", BodyKind::Static, [2.0, 0.0, 0.0], sphere(0.5));
    trigger.colliders[0].sensor = true;
    let hero = body("hero", BodyKind::Kinematic, [0.0; 3], sphere(0.25));
    let mut world = world(vec![trigger, hero]);
    let mut events = Vec::new();
    for step in 1..=40 {
        let x = f64::from(step) * 0.1;
        world
            .set_kinematic_target("hero", [x, 0.0, 0.0], UPRIGHT)
            .unwrap();
        events.extend(world.step().unwrap());
    }
    assert_eq!(
        events,
        [
            event("trigger", "hero", EventKind::SensorEntered),
            event("trigger", "hero", EventKind::SensorExited),
        ]
    );
}

#[test]
fn a_kinematic_body_reaches_its_target_and_carries_others() {
    let platform = body(
        "platform",
        BodyKind::Kinematic,
        [0.0, 0.0, -0.25],
        cuboid(2.0, 2.0, 0.25),
    );
    let mut world = world(vec![platform, crate_at("box", [0.0, 0.0, 0.5])]);
    run(&mut world, 10);
    for step in 1..=120 {
        let x = f64::from(step) * 0.01;
        world
            .set_kinematic_target("platform", [x, 0.0, -0.25], UPRIGHT)
            .unwrap();
        world.step().unwrap();
        near(state(&world, "platform").position[0], x, 1e-9);
    }
    near(state(&world, "platform").linear_velocity[0], 0.6, 1e-6);
    assert!(state(&world, "box").position[0] > 0.9);
    world.step().unwrap();
    near(state(&world, "platform").position[0], 1.2, 1e-9);
    near3(state(&world, "platform").linear_velocity, [0.0; 3], 1e-9);
}

#[test]
fn an_impulse_changes_the_velocity_by_the_mass_of_the_density() {
    let mut heavy = crate_at("heavy", [0.0; 3]);
    heavy.colliders[0].density = 2000.0;
    let mut set = crate_at("set", [5.0, 0.0, 0.0]);
    set.mass = Some(2.0);
    let mut world = weightless(vec![heavy, crate_at("plain", [10.0, 0.0, 0.0]), set]);
    for id in ["heavy", "plain", "set"] {
        world.apply_impulse(id, [1000.0, 0.0, 0.0], None).unwrap();
    }
    near(state(&world, "heavy").linear_velocity[0], 0.5, 1e-9);
    near(state(&world, "plain").linear_velocity[0], 1.0, 1e-9);
    near(state(&world, "set").linear_velocity[0], 500.0, 1e-6);
}

#[test]
fn an_impulse_beside_the_centre_turns_the_body() {
    // I = m / 6 for a cube of 1 m, and r x J = 0.5 * 100 = 50, so the turn is 0.3 rad/s.
    let mut world = weightless(vec![crate_at("box", [0.0; 3])]);
    world
        .apply_impulse("box", [0.0, 100.0, 0.0], Some([0.5, 0.0, 0.0]))
        .unwrap();
    near3(state(&world, "box").linear_velocity, [0.0, 0.1, 0.0], 1e-9);
    near3(state(&world, "box").angular_velocity, [0.0, 0.0, 0.3], 1e-9);
}

#[test]
fn the_velocity_can_be_set() {
    let mut world = weightless(vec![ball("ball", [0.0; 3], 0.5)]);
    world
        .set_velocity("ball", [3.0, 0.0, 0.0], [0.0; 3])
        .unwrap();
    run(&mut world, 60);
    near(state(&world, "ball").position[0], 3.0, 1e-9);
}

#[test]
fn bodies_are_added_and_removed_while_the_world_runs() {
    let mut world = world(vec![floor()]);
    run(&mut world, 3);
    world.add_body(&crate_at("late", [0.0, 0.0, 2.0])).unwrap();
    run(&mut world, 200);
    near(state(&world, "late").position[2], 0.5, 0.005);
    assert_eq!(world.states().count(), 2);
    world.remove_body("late").unwrap();
    assert_eq!(world.state("late").unwrap_err().code, Code::BodyNotFound);
    assert_eq!(world.states().count(), 1);
}

#[test]
fn states_are_in_the_order_of_the_ids() {
    let mut world = world(vec![
        ball("b", [0.0; 3], 0.1),
        ball("c", [1.0, 0.0, 0.0], 0.1),
    ]);
    world.add_body(&ball("a", [2.0, 0.0, 0.0], 0.1)).unwrap();
    let ids: Vec<_> = world.states().map(|(id, _)| id).collect();
    assert_eq!(ids, ["a", "b", "c"]);
}

#[test]
fn a_disabled_body_stays_where_it_is() {
    let mut falling = ball("ball", [0.0, 0.0, 3.0], 0.5);
    falling.enabled = false;
    let mut world = world(vec![falling]);
    run(&mut world, 30);
    assert_eq!(state(&world, "ball").position, [0.0, 0.0, 3.0]);
    world.set_enabled("ball", true).unwrap();
    run(&mut world, 30);
    assert!(state(&world, "ball").position[2] < 2.0);
}

#[test]
fn removing_a_body_wakes_the_bodies_that_rest_on_it() {
    let mut world = world(vec![
        floor(),
        crate_at("low", [0.0, 0.0, 0.5]),
        crate_at("top", [0.0, 0.0, 1.5]),
    ]);
    run(&mut world, 300);
    assert!(state(&world, "low").asleep && state(&world, "top").asleep);
    world.remove_body("low").unwrap();
    assert!(!state(&world, "top").asleep);
    run(&mut world, 120);
    near(state(&world, "top").position[2], 0.5, 0.005);
}

#[test]
fn a_body_that_starts_asleep_waits_for_a_touch() {
    let mut hanging = ball("ball", [0.0, 0.0, 3.0], 0.5);
    hanging.asleep = true;
    let mut world = world(vec![hanging]);
    run(&mut world, 30);
    assert_eq!(state(&world, "ball").position, [0.0, 0.0, 3.0]);
    assert!(state(&world, "ball").asleep);
    world
        .apply_impulse("ball", [100.0, 0.0, 0.0], None)
        .unwrap();
    run(&mut world, 30);
    assert!(state(&world, "ball").position[2] < 2.0);
}

#[test]
fn layers_and_masks_decide_what_collides() {
    // Both sides have to accept the other.
    for (ball_layers, ball_mask, floor_mask, lands) in [
        (1, u32::MAX, u32::MAX, true),
        (2, u32::MAX, 2, true),
        (2, u32::MAX, 1, false),
        (1, 2, u32::MAX, false),
    ] {
        let mut ground = floor();
        ground.colliders[0].mask = floor_mask;
        let mut falling = ball("ball", [0.0, 0.0, 1.0], 0.5);
        falling.colliders[0].layers = ball_layers;
        falling.colliders[0].mask = ball_mask;
        let mut world = world(vec![ground, falling]);
        run(&mut world, 120);
        let z = state(&world, "ball").position[2];
        assert_eq!(
            z > 0.4,
            lands,
            "{ball_layers} {ball_mask} {floor_mask}: {z}"
        );
    }
}
