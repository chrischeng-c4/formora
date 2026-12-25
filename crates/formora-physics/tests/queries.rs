//! `docs/physics.md`: raycasts, shapecasts, overlaps and closest points, without a step.
mod common;
use common::*;
use formora_physics::*;

const DOWN: [f64; 3] = [0.0, 0.0, -1.0];

fn unit_box(id: &str, position: [f64; 3]) -> Body {
    body(id, BodyKind::Static, position, cuboid(0.5, 0.5, 0.5))
}

fn cast(world: &World, filter: &Filter) -> Option<Hit> {
    world.raycast([0.0, 0.0, 5.0], DOWN, 100.0, filter).unwrap()
}

fn hit_id(world: &World, filter: &Filter) -> Option<String> {
    cast(world, filter).map(|hit| hit.id)
}

#[test]
fn a_ray_hits_the_top_of_a_box() {
    let world = world(vec![unit_box("box", [0.0; 3])]);
    let hit = cast(&world, &Filter::default()).unwrap();
    assert_eq!(hit.id, "box");
    near(hit.distance, 4.5, 1e-9);
    near3(hit.point, [0.0, 0.0, 0.5], 1e-9);
    near3(hit.normal, [0.0, 0.0, 1.0], 1e-9);
    // The length of the direction does not change the distance.
    let long = world
        .raycast(
            [0.0, 0.0, 5.0],
            [0.0, 0.0, -20.0],
            100.0,
            &Filter::default(),
        )
        .unwrap()
        .unwrap();
    near(long.distance, 4.5, 1e-9);
    let short = world.raycast([0.0, 0.0, 5.0], DOWN, 4.4, &Filter::default());
    assert_eq!(short.unwrap(), None);
}

#[test]
fn all_hits_are_in_the_order_of_distance_then_id() {
    let world = world(vec![
        unit_box("low", [0.0, 0.0, -3.0]),
        unit_box("b", [0.0; 3]),
        unit_box("a", [0.0; 3]),
    ]);
    let hits = world
        .raycast_all([0.0, 0.0, 5.0], DOWN, 100.0, &Filter::default())
        .unwrap();
    let ids: Vec<_> = hits.iter().map(|hit| hit.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "low"]);
    near(hits[2].distance, 7.5, 1e-9);
    assert_eq!(hit_id(&world, &Filter::default()).as_deref(), Some("a"));
}

#[test]
fn a_filter_selects_by_layer_id_and_sensor() {
    let mut top = unit_box("top", [0.0, 0.0, 2.0]);
    top.colliders[0].layers = 2;
    let mut zone = unit_box("zone", [0.0, 0.0, 3.5]);
    zone.colliders[0].sensor = true;
    let world = world(vec![top, zone, unit_box("box", [0.0; 3])]);
    let mut filter = Filter::default();
    assert_eq!(hit_id(&world, &filter).as_deref(), Some("top"));
    filter.sensors = true;
    assert_eq!(hit_id(&world, &filter).as_deref(), Some("zone"));
    filter.sensors = false;
    filter.mask = 1;
    assert_eq!(hit_id(&world, &filter).as_deref(), Some("box"));
    filter.exclude = vec!["box".into()];
    assert_eq!(hit_id(&world, &filter), None);
}

#[test]
fn a_ray_from_inside_a_solid_reports_distance_zero() {
    let world = world(vec![unit_box("box", [0.0; 3])]);
    let hit = world
        .raycast([0.0; 3], DOWN, 10.0, &Filter::default())
        .unwrap()
        .unwrap();
    near(hit.distance, 0.0, 0.0);
    near3(hit.normal, [0.0, 0.0, 1.0], 1e-9);
}

#[test]
fn a_triangle_is_hit_from_both_sides() {
    let sheet = Shape::Trimesh {
        vertices: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]],
        triangles: vec![[0, 1, 2]],
    };
    let world = world(vec![body("sheet", BodyKind::Static, [0.0; 3], sheet)]);
    for side in [1.0, -1.0] {
        let hit = world
            .raycast(
                [0.0, 0.0, 2.0 * side],
                [0.0, 0.0, -side],
                10.0,
                &Filter::default(),
            )
            .unwrap()
            .unwrap();
        near(hit.distance, 2.0, 1e-9);
        near3(hit.normal, [0.0, 0.0, side], 1e-9);
    }
}

#[test]
fn queries_see_each_change_without_a_step() {
    let mut world = world(vec![unit_box("box", [0.0; 3])]);
    let all = Filter::default();
    world.teleport("box", [3.0, 0.0, 0.0], UPRIGHT).unwrap();
    assert_eq!(hit_id(&world, &all), None);
    world.teleport("box", [0.0, 0.0, 1.0], UPRIGHT).unwrap();
    near(cast(&world, &all).unwrap().distance, 3.5, 1e-9);
    world.add_body(&unit_box("top", [0.0, 0.0, 3.0])).unwrap();
    assert_eq!(hit_id(&world, &all).as_deref(), Some("top"));
    world.set_enabled("top", false).unwrap();
    assert_eq!(hit_id(&world, &all).as_deref(), Some("box"));
    world.set_enabled("top", true).unwrap();
    world.remove_body("top").unwrap();
    assert_eq!(hit_id(&world, &all).as_deref(), Some("box"));
}

#[test]
fn a_shapecast_stops_at_the_first_touch() {
    let world = world(vec![unit_box("box", [0.0; 3])]);
    let cast = |from, to| {
        world
            .shapecast(&sphere(0.2), UPRIGHT, from, to, &Filter::default())
            .unwrap()
    };
    let hit = cast([0.0, 0.0, 5.0], [0.0, 0.0, -5.0]).unwrap();
    assert_eq!(hit.id, "box");
    near(hit.distance, 4.3, 1e-6);
    near3(hit.point, [0.0, 0.0, 0.5], 1e-6);
    near3(hit.normal, [0.0, 0.0, 1.0], 1e-6);
    assert_eq!(cast([2.0, 0.0, 5.0], [2.0, 0.0, -5.0]), None);
    assert_eq!(cast([0.0, 0.0, 5.0], [0.0, 0.0, 1.0]), None);
    let inside = cast([0.0, 0.0, 0.6], [0.0, 0.0, -5.0]).unwrap();
    near(inside.distance, 0.0, 0.0);
    assert_eq!(cast([0.0, 0.0, 5.0], [0.0, 0.0, 5.0]), None);
}

#[test]
fn a_shapecast_reports_the_point_and_normal_in_the_world() {
    // A quarter turn about X swaps the Y and Z sizes of the box.
    let half = std::f64::consts::FRAC_1_SQRT_2;
    let mut slab = body(
        "slab",
        BodyKind::Static,
        [10.0, 3.0, 1.0],
        cuboid(0.5, 1.0, 0.25),
    );
    slab.rotation = [half, 0.0, 0.0, half];
    let world = world(vec![slab]);
    let hit = world
        .shapecast(
            &sphere(0.2),
            UPRIGHT,
            [10.0, 3.0, 6.0],
            [10.0, 3.0, 0.0],
            &Filter::default(),
        )
        .unwrap()
        .unwrap();
    near(hit.distance, 3.8, 1e-6);
    near3(hit.point, [10.0, 3.0, 2.0], 1e-6);
    near3(hit.normal, [0.0, 0.0, 1.0], 1e-6);
}

#[test]
fn a_shapecast_of_a_long_shape_hits_with_its_end() {
    let world = world(vec![unit_box("box", [5.0, 0.0, 0.0])]);
    // A rod along X, whose centre passes 5 m beside the box.
    let half = std::f64::consts::FRAC_1_SQRT_2;
    let rod = Shape::Capsule {
        radius: 0.1,
        half_height: 5.0,
    };
    let hit = world
        .shapecast(
            &rod,
            [0.0, half, 0.0, half],
            [0.0, 0.0, 4.0],
            [0.0, 0.0, -4.0],
            &Filter::default(),
        )
        .unwrap()
        .unwrap();
    near(hit.distance, 3.4, 1e-3);
}

#[test]
fn a_shapecast_among_many_bodies_finds_the_first_of_them() {
    // Spheres, so that the answer is a formula.
    let mut random = 1u64;
    let mut next = move || {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        (random >> 32) as f64 / f64::from(u32::MAX) * 40.0 - 20.0
    };
    let centres: Vec<[f64; 3]> = (0..300).map(|_| [next(), next(), next()]).collect();
    let world = world(
        centres
            .iter()
            .enumerate()
            .map(|(i, &c)| body(&format!("s{i:03}"), BodyKind::Static, c, sphere(0.8)))
            .collect(),
    );
    let mut hits = 0;
    for _ in 0..200 {
        let (from, to) = ([next(), next(), next()], [next(), next(), next()]);
        let way: [f64; 3] = std::array::from_fn(|i| to[i] - from[i]);
        let direction: [f64; 3] = std::array::from_fn(|i| way[i] / length(way));
        let first = centres
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let to_centre: [f64; 3] = std::array::from_fn(|k| c[k] - from[k]);
                let along: f64 = (0..3).map(|k| to_centre[k] * direction[k]).sum();
                let off = length(to_centre).powi(2) - along * along;
                let reach = 1.0f64.powi(2) - off;
                let distance = if length(to_centre) <= 1.0 {
                    0.0
                } else if reach >= 0.0 && along > 0.0 {
                    along - reach.sqrt()
                } else {
                    return None;
                };
                (distance <= length(way)).then_some((distance, i))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let found = world
            .shapecast(&sphere(0.2), UPRIGHT, from, to, &Filter::default())
            .unwrap();
        match first {
            Some((distance, i)) => {
                let found = found.expect("a sphere is on the way");
                near(found.distance, distance, 1e-4);
                assert_eq!(found.id, format!("s{i:03}"));
                hits += 1;
            }
            None => assert_eq!(found, None),
        }
    }
    assert!(hits > 50, "{hits}");
}

#[test]
fn a_ray_reports_the_nearest_collider_of_each_body() {
    let mut stack = unit_box("stack", [0.0; 3]);
    let mut low = stack.colliders[0].clone();
    low.position = [0.0, 0.0, -2.0];
    // The farther one first and last, so that the order of the walk does not matter.
    stack.colliders = vec![low.clone(), stack.colliders[0].clone(), low];
    let world = world(vec![stack]);
    let hits = world
        .raycast_all([0.0, 0.0, 5.0], DOWN, 100.0, &Filter::default())
        .unwrap();
    assert_eq!(hits.len(), 1);
    near(hits[0].distance, 4.5, 1e-9);
}

#[test]
fn a_cylinder_of_a_query_stands_along_z() {
    let world = world(vec![unit_box("box", [0.0; 3])]);
    let can = Shape::Cylinder {
        radius: 0.25,
        half_height: 1.6,
    };
    let ids = world
        .overlap(&can, [0.0, 0.0, 2.0], UPRIGHT, &Filter::default())
        .unwrap();
    assert_eq!(ids, ["box"]);
}

#[test]
fn a_triangle_without_area_does_not_break_the_floor() {
    // Vertex 4 is on the diagonal, as a T-junction leaves it. The second offset rounds away.
    for offset in [0.0, 1e-17] {
        let sheet = Shape::Trimesh {
            vertices: vec![
                [-5.0, -5.0, 0.0],
                [5.0, -5.0, 0.0],
                [5.0, 5.0, 0.0],
                [-5.0, 5.0, 0.0],
                [0.0, offset, 0.0],
            ],
            triangles: vec![[0, 1, 2], [0, 2, 3], [0, 4, 2]],
        };
        let mut bodies = vec![body("floor", BodyKind::Static, [0.0; 3], sheet)];
        for i in 0..9 {
            let x = f64::from(i) - 4.0;
            bodies.push(ball(&format!("ball{i}"), [x, 3.05 - 0.01 * x, 1.0], 0.3));
        }
        let mut world = world(bodies);
        run(&mut world, 90);
        for i in 0..9 {
            near(state(&world, &format!("ball{i}")).position[2], 0.3, 0.005);
        }
    }
}

#[test]
fn an_overlap_lists_the_ids_in_order() {
    let world = world(vec![
        unit_box("near", [1.4, 0.0, 0.0]),
        unit_box("far", [3.0, 0.0, 0.0]),
        unit_box("here", [0.0; 3]),
    ]);
    let ids = world
        .overlap(
            &cuboid(1.0, 1.0, 1.0),
            [0.0; 3],
            UPRIGHT,
            &Filter::default(),
        )
        .unwrap();
    assert_eq!(ids, ["here", "near"]);
}

#[test]
fn the_closest_point_is_on_the_surface_or_is_the_point_inside() {
    let world = world(vec![unit_box("box", [0.0; 3])]);
    let closest = |point, max| world.closest_point(point, max, &Filter::default()).unwrap();
    let hit = closest([0.0, 0.0, 3.0], 10.0).unwrap();
    assert_eq!(hit.id, "box");
    near3(hit.point, [0.0, 0.0, 0.5], 1e-9);
    near(hit.distance, 2.5, 1e-9);
    assert_eq!(closest([0.0, 0.0, 3.0], 2.0), None);
    let inside = closest([0.1, 0.0, 0.0], 10.0).unwrap();
    near3(inside.point, [0.1, 0.0, 0.0], 0.0);
    near(inside.distance, 0.0, 0.0);
}
