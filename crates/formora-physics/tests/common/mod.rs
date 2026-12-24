#![allow(dead_code)]
use formora_physics::*;

pub const UPRIGHT: [f64; 4] = [0.0, 0.0, 0.0, 1.0];

pub fn body(id: &str, kind: BodyKind, position: [f64; 3], shape: Shape) -> Body {
    let mut body = Body::new(id, kind);
    body.position = position;
    body.colliders = vec![Collider::new(shape)];
    body
}

pub fn sphere(radius: f64) -> Shape {
    Shape::Sphere { radius }
}

pub fn cuboid(x: f64, y: f64, z: f64) -> Shape {
    Shape::Box {
        half_extents: [x, y, z],
    }
}

/// A static floor whose top is at z = 0.
pub fn floor() -> Body {
    body(
        "floor",
        BodyKind::Static,
        [0.0, 0.0, -0.5],
        cuboid(50.0, 50.0, 0.5),
    )
}

/// A dynamic box of 1 m.
pub fn crate_at(id: &str, position: [f64; 3]) -> Body {
    body(id, BodyKind::Dynamic, position, cuboid(0.5, 0.5, 0.5))
}

pub fn ball(id: &str, position: [f64; 3], radius: f64) -> Body {
    body(id, BodyKind::Dynamic, position, sphere(radius))
}

pub fn world(bodies: Vec<Body>) -> World {
    World::new(&WorldDesc {
        bodies,
        ..Default::default()
    })
    .unwrap()
}

pub fn weightless(bodies: Vec<Body>) -> World {
    let mut desc = WorldDesc {
        bodies,
        ..Default::default()
    };
    desc.settings.gravity = [0.0; 3];
    World::new(&desc).unwrap()
}

pub fn run(world: &mut World, steps: usize) -> Vec<Event> {
    (0..steps).flat_map(|_| world.step().unwrap()).collect()
}

pub fn state(world: &World, id: &str) -> BodyState {
    world.state(id).unwrap()
}

pub fn length(v: [f64; 3]) -> f64 {
    v.iter().map(|x| x * x).sum::<f64>().sqrt()
}

#[track_caller]
pub fn near(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual} is not within {tolerance} of {expected}"
    );
}

#[track_caller]
pub fn near3(actual: [f64; 3], expected: [f64; 3], tolerance: f64) {
    for (a, e) in actual.into_iter().zip(expected) {
        near(a, e, tolerance);
    }
}

/// Every bit of every state, in the order of the IDs.
pub fn bits(world: &World) -> Vec<(String, [u64; 13], bool)> {
    world
        .states()
        .map(|(id, s)| {
            let mut numbers = [0; 13];
            let values = s
                .position
                .into_iter()
                .chain(s.rotation)
                .chain(s.linear_velocity)
                .chain(s.angular_velocity);
            for (number, value) in numbers.iter_mut().zip(values) {
                *number = value.to_bits();
            }
            (id.to_owned(), numbers, s.asleep)
        })
        .collect()
}
