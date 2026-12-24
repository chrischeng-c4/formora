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
