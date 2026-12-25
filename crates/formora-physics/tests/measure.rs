//! Times for the report of #166. They depend on the machine, so they assert only the results:
//! `cargo test --release -p formora-physics --test measure -- --ignored --nocapture`
mod common;
use common::*;
use formora_physics::*;
use std::time::Instant;

fn timed<T>(name: &str, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let result = work();
    println!("{name}: {:.3} ms", started.elapsed().as_secs_f64() * 1e3);
    result
}

/// Piles of ten boxes, `count` boxes in all.
fn piles(count: u32) -> World {
    let mut bodies = vec![body(
        "floor",
        BodyKind::Static,
        [150.0, 150.0, -0.5],
        cuboid(200.0, 200.0, 0.5),
    )];
    for i in 0..count {
        let pile = i / 10;
        let position = [
            f64::from(pile % 100) * 3.0,
            f64::from(pile / 100) * 3.0,
            0.5 + f64::from(i % 10),
        ];
        bodies.push(crate_at(&format!("box{i:05}"), position));
    }
    world(bodies)
}

#[test]
#[ignore = "a measurement, for a release build"]
fn one_step_of_1000_boxes_in_piles() {
    let mut world = piles(1_000);
    run(&mut world, 30);
    timed("60 steps of 1,000 awake boxes", || run(&mut world, 60));
}

#[test]
#[ignore = "a measurement, for a release build"]
fn where_a_budget_of_4_ms_ends() {
    for count in [250, 500, 1_000, 2_000, 4_000] {
        let mut world = piles(count);
        run(&mut world, 30);
        let started = Instant::now();
        run(&mut world, 30);
        let each = started.elapsed().as_secs_f64() * 1e3 / 30.0;
        println!("{count} awake boxes: {each:.3} ms for each step");
    }
}

#[test]
#[ignore = "a measurement, for a release build"]
fn one_step_and_one_change_with_10000_sleeping_bodies() {
    for count in [100, MAX_BODIES - 1] {
        let bodies = (0..count)
            .map(|i| {
                let position = [(i % 100) as f64 * 3.0, (i / 100) as f64 * 3.0, 0.5];
                let mut body = crate_at(&format!("box{i:05}"), position);
                body.asleep = true;
                body
            })
            .collect();
        let mut world = world(bodies);
        world.step().unwrap();
        timed(&format!("one step, {count} sleeping"), || {
            world.step().unwrap()
        });
        // The cost of a change must not grow with the world.
        timed(&format!("100 adds and removes among {count}"), || {
            for _ in 0..100 {
                world.add_body(&crate_at("new", [-5.0, 0.0, 0.5])).unwrap();
                world.remove_body("new").unwrap();
            }
        });
        assert_eq!(world.states().count(), count);
    }
}

#[test]
#[ignore = "a measurement, for a release build"]
fn rays_against_a_city_of_100000_triangles() {
    // 224 x 224 squares of 2 m with varied heights give 100,352 triangles.
    const SIDE: u32 = 224;
    let mut vertices = Vec::new();
    for y in 0..=SIDE {
        for x in 0..=SIDE {
            let height = f64::from((x * 7 + y * 13) % 11);
            vertices.push([f64::from(x) * 2.0, f64::from(y) * 2.0, height]);
        }
    }
    let mut triangles = Vec::new();
    for y in 0..SIDE {
        for x in 0..SIDE {
            let at = y * (SIDE + 1) + x;
            let above = at + SIDE + 1;
            triangles.extend([[at, at + 1, above + 1], [at, above + 1, above]]);
        }
    }
    let city = Shape::Trimesh {
        vertices,
        triangles,
    };
    let world = timed("build of the city", || {
        world(vec![body("city", BodyKind::Static, [0.0; 3], city)])
    });
    let filter = Filter::default();
    let hits = timed("10,000 raycasts", || {
        (0..10_000u32)
            .filter(|i| {
                let origin = [
                    f64::from(i % 100) * 4.4 + 1.0,
                    f64::from(i / 100) * 4.4 + 1.0,
                    50.0,
                ];
                let ray = world.raycast(origin, [0.1, 0.1, -1.0], 100.0, &filter);
                ray.unwrap().is_some()
            })
            .count()
    });
    assert_eq!(hits, 10_000);
}

#[test]
#[ignore = "a measurement, for a release build"]
fn long_shapecasts_among_10000_boxes() {
    let bodies = (0..10_000u32)
        .map(|i| {
            let position = [f64::from(i % 100) * 3.0, f64::from(i / 100) * 3.0, 0.5];
            body(
                &format!("box{i:05}"),
                BodyKind::Static,
                position,
                cuboid(0.5, 0.5, 0.5),
            )
        })
        .collect();
    let world = world(bodies);
    let filter = Filter::default();
    // Along the diagonal of the whole field, with a hit right at the start.
    let (from, to) = ([-1.0, -1.0, 0.5], [298.0, 298.0, 0.5]);
    timed("100 long shapecasts", || {
        for _ in 0..100 {
            let hit = world.shapecast(&sphere(0.2), UPRIGHT, from, to, &filter);
            assert_eq!(hit.unwrap().unwrap().id, "box00000");
        }
    });
}
