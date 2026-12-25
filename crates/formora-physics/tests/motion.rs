//! `docs/physics.md`: the numbers of the acceptance criteria, each against its analytical value.
mod common;
use common::*;
use formora_physics::*;

const G: f64 = 9.81;

fn fall(substeps: u32) -> f64 {
    let mut desc = WorldDesc {
        bodies: vec![ball("ball", [0.0, 0.0, 10.0], 0.5)],
        ..Default::default()
    };
    desc.settings.substeps = substeps;
    let mut world = World::new(&desc).unwrap();
    run(&mut world, 60);
    state(&world, "ball").position[2]
}

#[test]
fn a_ball_falls_as_far_as_gravity_says() {
    // 10 - g/2 = 5.095. Semi-implicit Euler at 60 Hz gives 5.013, 0.082 lower.
    near(fall(1), 10.0 - G / 2.0, 0.1);
}

#[test]
fn substeps_reduce_the_error_of_the_integrator() {
    // At most g t h / 2 = 0.0102 with h = 1/480.
    near(fall(8), 10.0 - G / 2.0, 0.011);
}

#[test]
fn a_box_comes_to_rest_on_the_floor() {
    let mut world = world(vec![floor(), crate_at("box", [0.0, 0.0, 2.0])]);
    run(&mut world, 300);
    let s = state(&world, "box");
    near(s.position[2], 0.5, 0.005);
    assert!(length(s.linear_velocity) < 0.01);
}

/// How far a box slides down a slope of 30 degrees in `steps` of 1/60 s.
fn slide(steps: usize, box_friction: f64, slope_friction: f64) -> f64 {
    let angle = 30f64.to_radians();
    // A turn about +Y takes +X downwards.
    let rotation = [0.0, (angle / 2.0).sin(), 0.0, (angle / 2.0).cos()];
    let normal = [angle.sin(), 0.0, angle.cos()];
    let mut slope = body(
        "slope",
        BodyKind::Static,
        normal.map(|n| -0.5 * n),
        cuboid(20.0, 5.0, 0.5),
    );
    slope.rotation = rotation;
    slope.colliders[0].friction = slope_friction;
    let start = normal.map(|n| 0.25 * n);
    let mut block = body("box", BodyKind::Dynamic, start, cuboid(0.25, 0.25, 0.25));
    block.rotation = rotation;
    block.colliders[0].friction = box_friction;
    let mut world = world(vec![slope, block]);
    run(&mut world, steps);
    let end = state(&world, "box").position;
    length([end[0] - start[0], end[1] - start[1], end[2] - start[2]])
}

#[test]
fn friction_above_the_tangent_holds_a_box_on_a_slope() {
    // tan 30 = 0.577 < 0.7.
    assert!(slide(120, 0.7, 0.7) < 0.01);
}

#[test]
fn friction_below_the_tangent_lets_a_box_slide() {
    // d = g (sin 30 - 0.3 cos 30) t^2 / 2 = 4.713 m.
    near(slide(120, 0.3, 0.3), 4.71, 4.71 * 0.05);
}

#[test]
fn the_friction_of_a_contact_is_the_average() {
    // (0.1 + 0.5) / 2 = 0.3. The smaller value or the product would slide much farther.
    near(slide(120, 0.1, 0.5), 4.71, 4.71 * 0.05);
    near(slide(120, 0.5, 0.1), 4.71, 4.71 * 0.05);
}

#[test]
fn a_box_that_barely_slides_goes_on_sliding() {
    // g (sin 30 - 0.56 cos 30) = 0.147 m/s^2, so 1.18 m in 4 s.
    near(slide(240, 0.56, 0.56), 1.18, 1.18 * 0.07);
}

#[test]
fn a_pendulum_has_its_period() {
    // 2 pi sqrt(L/g) = 2.0061 s; the amplitude of 5 degrees and the size of the bob add 0.001 s.
    let angle = 5f64.to_radians();
    let pivot = Body::new("pivot", BodyKind::Static);
    // With the default `can_sleep`: the bob is never as slow as a body at rest for long.
    let bob = ball("bob", [angle.sin(), 0.0, -angle.cos()], 0.05);
    let mut world = World::new(&WorldDesc {
        bodies: vec![pivot, bob],
        joints: vec![Joint {
            id: "hinge".into(),
            a: "pivot".into(),
            b: "bob".into(),
            anchor: Some([0.0; 3]),
            kind: JointKind::Hinge {
                axis: [0.0, 1.0, 0.0],
                limits: None,
            },
        }],
        ..Default::default()
    })
    .unwrap();
    let mut before = state(&world, "bob").position[0];
    let mut crossings = Vec::new();
    for step in 0..600 {
        world.step().unwrap();
        let x = state(&world, "bob").position[0];
        if before > 0.0 && x <= 0.0 {
            crossings.push((f64::from(step) + before / (before - x)) / 60.0);
        }
        before = x;
    }
    assert!(crossings.len() >= 4, "{crossings:?}");
    let periods = crossings.len() - 1;
    let period = (crossings[periods] - crossings[0]) / periods as f64;
    near(period, 2.006, 2.006 * 0.02);
}

/// The highest point of the bottom of a ball after it drops from 1 m and bounces once.
fn bounce(ball_restitution: f64, floor_restitution: f64) -> f64 {
    let mut ground = floor();
    ground.colliders[0].restitution = floor_restitution;
    let mut falling = ball("ball", [0.0, 0.0, 1.1], 0.1);
    falling.colliders[0].restitution = ball_restitution;
    let mut world = world(vec![ground, falling]);
    let (mut rising, mut peak) = (false, 0f64);
    for _ in 0..180 {
        world.step().unwrap();
        let s = state(&world, "ball");
        rising |= s.linear_velocity[2] > 0.0;
        if rising {
            peak = peak.max(s.position[2] - 0.1);
            if s.linear_velocity[2] < 0.0 {
                break;
            }
        }
    }
    peak
}

#[test]
fn a_ball_bounces_to_the_square_of_its_restitution() {
    // h = e^2 h0 = 0.64 m.
    near(bounce(0.8, 0.8), 0.64, 0.08);
}

#[test]
fn the_restitution_of_a_contact_is_the_average() {
    // (1.0 + 0.6) / 2 = 0.8. The larger value gives 1 m and the smaller 0.36 m.
    near(bounce(1.0, 0.6), 0.64, 0.08);
}

fn shoot(ccd: bool, wall: Shape) -> f64 {
    let mut bullet = ball("bullet", [0.0, 0.1, 0.2], 0.02);
    bullet.linear_velocity = [400.0, 0.0, 0.0];
    bullet.ccd = ccd;
    let wall = body("wall", BodyKind::Static, [5.0, 0.0, 0.0], wall);
    let mut world = weightless(vec![bullet, wall]);
    run(&mut world, 30);
    state(&world, "bullet").position[0]
}

#[test]
fn a_fast_body_with_continuous_collision_does_not_pass_a_thin_wall() {
    let sheet = Shape::Trimesh {
        vertices: vec![
            [0.0, -2.0, -2.0],
            [0.0, 2.0, -2.0],
            [0.0, 2.0, 2.0],
            [0.0, -2.0, 2.0],
        ],
        triangles: vec![[0, 1, 2], [0, 2, 3]],
    };
    for wall in [cuboid(0.01, 2.0, 2.0), sheet] {
        assert!(shoot(true, wall) < 5.0);
    }
}

/// Slides a body at 10 m/s without friction over a floor with edges every metre.
fn glide(floor: Vec<Body>, shape: Shape, height: f64) {
    let mut bodies = floor;
    let mut slider = body("slider", BodyKind::Dynamic, [0.0, 0.0, height], shape);
    slider.linear_velocity = [10.0, 0.0, 0.0];
    for body in bodies.iter_mut().chain([&mut slider]) {
        for collider in &mut body.colliders {
            collider.friction = 0.0;
        }
    }
    bodies.push(slider);
    let mut world = world(bodies);
    for _ in 0..180 {
        world.step().unwrap();
        let s = state(&world, "slider");
        near(s.position[2], height, 0.005);
        near(s.linear_velocity[0], 10.0, 0.05);
    }
}

#[test]
fn a_box_and_a_capsule_do_not_catch_on_inner_edges() {
    let tiles: Vec<Body> = (0..40)
        .map(|i| {
            body(
                &format!("tile{i:02}"),
                BodyKind::Static,
                [f64::from(i), 0.0, -0.5],
                cuboid(0.5, 2.0, 0.5),
            )
        })
        .collect();
    let (mut vertices, mut triangles) = (Vec::new(), Vec::new());
    for i in 0..40u32 {
        let x = f64::from(i) - 0.5;
        vertices.extend([
            [x, -2.0, 0.0],
            [x + 1.0, -2.0, 0.0],
            [x + 1.0, 2.0, 0.0],
            [x, 2.0, 0.0],
        ]);
        let k = 4 * i;
        triangles.extend([[k, k + 1, k + 2], [k, k + 2, k + 3]]);
    }
    let mesh = vec![body(
        "mesh",
        BodyKind::Static,
        [0.0; 3],
        Shape::Trimesh {
            vertices,
            triangles,
        },
    )];
    let capsule = Shape::Capsule {
        radius: 0.25,
        half_height: 0.25,
    };
    for floor in [tiles, mesh] {
        glide(floor.clone(), cuboid(0.25, 0.25, 0.25), 0.25);
        glide(floor, capsule.clone(), 0.5);
    }
}
