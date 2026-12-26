//! The evaluated scene and its evaluators, as docs/evaluated-scene.md describes them.
use formora_core::error::{Code, Error};
use formora_core::evaluated::{Evaluator, MAX_INSTANCED_ELEMENTS, Particles, Stage, Volume};
use formora_core::operation::{Project, RegistrationError, Registry, Result};
use formora_core::project::call;
use formora_core::scene::Scene;
use serde_json::{Value, json};
use std::fs;
use std::time::{Duration, Instant};

fn registry() -> Registry {
    let mut registry = Registry::new();
    formora_core::operations::register(&mut registry).unwrap();
    registry
}

fn apply(registry: &Registry, scene: &mut Scene, name: &str, input: Value) {
    let outcome = registry
        .run(name, input, Some(Project::of(scene)))
        .unwrap_or_else(|error| panic!("{name}: {error} at {}", error.path));
    *scene = outcome.scene.unwrap();
}

fn batch(registry: &Registry, scene: &mut Scene, steps: Vec<Value>) {
    apply(registry, scene, "batch.run", json!({ "operations": steps }));
}

fn step(operation: &str, input: Value) -> Value {
    json!({"operation": operation, "input": input})
}

fn create(id: &str, kind: &str, extra: Value) -> Value {
    let mut input = json!({"id": id, "kind": kind});
    input
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    step("scene.create", input)
}

fn instance(id: &str, collection: &str) -> Value {
    create(id, "instance", json!({ "collection": collection }))
}

fn collection(id: &str, members: &[String]) -> [Value; 2] {
    [
        step("collection.create", json!({ "id": id })),
        step("collection.link", json!({"id": id, "add": members})),
    ]
}

/// A chair in the collection `room`, an instance `copy` of it in `house`, and an instance of that.
fn nested(registry: &Registry) -> Scene {
    let mut scene = Scene::default();
    let mut steps = vec![create("chair", "cube", json!({"translation": [1, 0, 0]}))];
    steps.extend(collection("room", &["chair".into()]));
    steps.push(create(
        "copy",
        "instance",
        json!({"collection": "room", "translation": [0, 2, 0]}),
    ));
    steps.extend(collection("house", &["copy".into()]));
    steps.push(create(
        "house1",
        "instance",
        json!({"collection": "house", "translation": [0, 0, 3]}),
    ));
    batch(registry, &mut scene, steps);
    scene
}

#[test]
fn copies_have_path_ids_and_compose_their_placements() {
    let registry = registry();
    let evaluated = registry.evaluate(&nested(&registry)).unwrap();
    let ids: Vec<_> = evaluated.elements.keys().map(String::as_str).collect();
    assert_eq!(
        ids,
        [
            "chair",
            "copy",
            "copy/chair",
            "house1",
            "house1/copy",
            "house1/copy/chair"
        ]
    );
    let deep = &evaluated.elements["house1/copy/chair"];
    assert_eq!(deep.entity, "chair");
    assert_eq!(deep.parent.as_deref(), Some("house1/copy"));
    // (1,0,0) of the chair, (0,2,0) of `copy` and (0,0,3) of `house1`.
    let column = |rows: &[[f64; 4]; 4]| [rows[0][3], rows[1][3], rows[2][3]];
    assert_eq!(column(&deep.world), [1.0, 2.0, 3.0]);
    assert_eq!(column(&deep.local), [1.0, 0.0, 0.0]);
    assert!(deep.visible && deep.previous_world.is_none());
}

#[test]
fn hidden_entities_stay_and_their_copies_show() {
    let registry = registry();
    let mut scene = nested(&registry);
    apply(
        &registry,
        &mut scene,
        "collection.set_visible",
        json!({"id": "room", "visible": false}),
    );
    let evaluated = registry.evaluate(&scene).unwrap();
    assert!(!evaluated.elements["chair"].visible);
    assert!(evaluated.elements["copy/chair"].visible);
    apply(
        &registry,
        &mut scene,
        "collection.set_visible",
        json!({"id": "house", "visible": false}),
    );
    // `copy` is hidden as an authored entity, but not as a copy inside `house1`.
    let evaluated = registry.evaluate(&scene).unwrap();
    assert!(!evaluated.elements["copy"].visible);
    assert!(!evaluated.elements["copy/chair"].visible);
    assert!(evaluated.elements["house1/copy/chair"].visible);
}

/// 100 empties, 100 instances of them and `more` instances of those:
/// 100 * 100 copies for the first instances and 100 + 100 * 100 for each further one.
fn crowd(registry: &Registry, more: usize, single: usize) -> Scene {
    let mut scene = Scene::default();
    let empties: Vec<_> = (0..100).map(|i| format!("e{i:02}")).collect();
    let mut steps: Vec<_> = empties
        .iter()
        .map(|id| create(id, "empty", json!({})))
        .collect();
    steps.extend(collection("block", &empties));
    let blocks: Vec<_> = (0..100).map(|i| format!("b{i:02}")).collect();
    steps.extend(blocks.iter().map(|id| instance(id, "block")));
    steps.extend(collection("district", &blocks));
    steps.extend((0..more).map(|i| instance(&format!("d{i:02}"), "district")));
    steps.extend((0..single).map(|i| instance(&format!("s{i:02}"), "block")));
    batch(registry, &mut scene, steps);
    scene
}

#[test]
fn the_limit_counts_copies_before_it_makes_them() {
    let registry = registry();
    assert_eq!(MAX_INSTANCED_ELEMENTS, 100_000);
    // 10000 + 8 * 10100 + 92 * 100 copies are the limit.
    let evaluated = registry.evaluate(&crowd(&registry, 8, 92)).unwrap();
    let copies = evaluated.elements.keys().filter(|id| id.contains('/'));
    assert_eq!(copies.count(), 100_000);
    // One instance more makes 100 copies too many.
    let scene = crowd(&registry, 8, 93);
    let started = Instant::now();
    let error = registry.evaluate(&scene).unwrap_err();
    assert_eq!(error.code, Code::LimitExceeded, "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// Five instances of the level below on each of 31 levels: more than 5^31 copies, which 64 bits
/// do not hold.
#[test]
fn a_count_that_does_not_fit_64_bits_is_still_over_the_limit() {
    let registry = registry();
    let mut scene = Scene::default();
    let mut steps = vec![create("seed", "empty", json!({}))];
    steps.extend(collection("c00", &["seed".into()]));
    for level in 1..32 {
        let below = format!("c{:02}", level - 1);
        let ids: Vec<_> = (0..5).map(|i| format!("i{level:02}_{i}")).collect();
        steps.extend(ids.iter().map(|id| instance(id, &below)));
        steps.extend(collection(&format!("c{level:02}"), &ids));
    }
    steps.push(instance("top", "c31"));
    batch(&registry, &mut scene, steps);
    let started = Instant::now();
    let error = registry.evaluate(&scene).unwrap_err();
    assert_eq!(error.code, Code::LimitExceeded, "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_broken_scene_is_refused_and_not_followed() {
    let registry = registry();
    let mut document = serde_json::to_value(nested(&registry)).unwrap();
    // `house` gets the instance of itself.
    document["collections"]["house"]["entities"] = json!(["copy", "house1"]);
    let broken: Scene = serde_json::from_value(document).unwrap();
    let error = registry.evaluate(&broken).unwrap_err();
    assert_eq!(error.code, Code::SceneInvalid, "{error}");
}

#[test]
fn without_an_evaluator_the_evaluated_scene_shares_the_authored_data() {
    let registry = registry();
    let mut scene = Scene::default();
    let asset = json!({"mesh": "seat", "asset": {"vertices": {"a": [0, 0, 0]}, "triangles": {},
        "material_slots": []}});
    batch(
        &registry,
        &mut scene,
        vec![
            create("eye", "camera", json!({})),
            step("scene.set_active_camera", json!({"id": "eye"})),
        ],
    );
    // mesh.set_asset belongs to another crate, so the scene command makes the mesh.
    let command = serde_json::from_value::<formora_core::scene::Command>(json!(
        {"operation": "set_mesh_asset", "id": "seat", "asset": asset["asset"]}
    ))
    .unwrap();
    command.apply(&mut scene).unwrap();
    let evaluated = registry.evaluate(&scene).unwrap();
    assert!(
        evaluated.meshes["seat"]
            .mesh
            .is_same(&scene.mesh_assets["seat"])
    );
    assert!(evaluated.meshes["seat"].previous_positions.is_none());
    assert_eq!(evaluated.active_camera.as_deref(), Some("eye"));
    assert_eq!(
        evaluated.elements["eye"].content,
        scene.entities["eye"].content
    );
    assert!(
        evaluated.volumes.is_empty()
            && evaluated.particles.is_empty()
            && evaluated.strokes.is_empty()
    );
}

// ---- evaluators ----

/// Adds its letter to a list, so that the order of the calls can be read.
fn mark(evaluated: &mut formora_core::evaluated::EvaluatedScene, letter: u8) {
    let log: &mut Particles = evaluated.particles.entry("log".into()).or_default();
    log.positions.push([f64::from(letter), 0.0, 0.0]);
}

fn first(_: &Scene, evaluated: &mut formora_core::evaluated::EvaluatedScene) -> Result<()> {
    mark(evaluated, 1);
    Ok(())
}

fn second(_: &Scene, evaluated: &mut formora_core::evaluated::EvaluatedScene) -> Result<()> {
    mark(evaluated, 2);
    Ok(())
}

fn failing(_: &Scene, _: &mut formora_core::evaluated::EvaluatedScene) -> Result<()> {
    Err(Error::new(Code::SceneInvalid, "", "told to fail"))
}

fn evaluator(
    stage: Stage,
    name: &'static str,
    run: fn(&Scene, &mut formora_core::evaluated::EvaluatedScene) -> Result<()>,
) -> Evaluator {
    Evaluator { stage, name, run }
}

#[test]
fn the_order_of_registration_does_not_change_a_byte() {
    for pair in [
        // By stage, although the names sort the other way.
        [
            evaluator(Stage::Modifier, "zz", first),
            evaluator(Stage::Streaming, "aa", second),
        ],
        // By name within a stage.
        [
            evaluator(Stage::Skinning, "aa", first),
            evaluator(Stage::Skinning, "bb", second),
        ],
    ] {
        let mut bytes = Vec::new();
        for order in [[0, 1], [1, 0]] {
            let mut registry = registry();
            for index in order {
                registry.add_evaluator(pair[index]).unwrap();
            }
            let evaluated = registry.evaluate(&nested(&registry)).unwrap();
            let marks: Vec<_> = evaluated.particles["log"]
                .positions
                .iter()
                .map(|p| p[0])
                .collect();
            assert_eq!(marks, [1.0, 2.0]);
            bytes.push(serde_json::to_vec(&evaluated).unwrap());
        }
        assert!(bytes[0] == bytes[1]);
    }
}

fn third(_: &Scene, evaluated: &mut formora_core::evaluated::EvaluatedScene) -> Result<()> {
    mark(evaluated, 3);
    Ok(())
}

fn fourth(_: &Scene, evaluated: &mut formora_core::evaluated::EvaluatedScene) -> Result<()> {
    mark(evaluated, 4);
    Ok(())
}

fn fifth(_: &Scene, evaluated: &mut formora_core::evaluated::EvaluatedScene) -> Result<()> {
    mark(evaluated, 5);
    Ok(())
}

fn sixth(_: &Scene, evaluated: &mut formora_core::evaluated::EvaluatedScene) -> Result<()> {
    mark(evaluated, 6);
    Ok(())
}

#[test]
fn the_five_stages_run_in_their_order() {
    type Run = fn(&Scene, &mut formora_core::evaluated::EvaluatedScene) -> Result<()>;
    let last_first: [(Stage, Run); 6] = [
        (Stage::Streaming, sixth),
        (Stage::SimulationCache, fifth),
        (Stage::Skinning, fourth),
        (Stage::ShapeKey, third),
        (Stage::Constraint, second),
        (Stage::Modifier, first),
    ];
    let mut registry = registry();
    for (stage, run) in last_first {
        registry.add_evaluator(evaluator(stage, "a", run)).unwrap();
    }
    let evaluated = registry.evaluate(&Scene::default()).unwrap();
    let marks: Vec<_> = evaluated.particles["log"]
        .positions
        .iter()
        .map(|p| p[0])
        .collect();
    assert_eq!(marks, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
}

#[test]
fn a_stage_and_a_name_register_once_and_an_error_arrives() {
    let mut registry = registry();
    registry
        .add_evaluator(evaluator(Stage::ShapeKey, "a", first))
        .unwrap();
    registry
        .add_evaluator(evaluator(Stage::Skinning, "a", second))
        .unwrap();
    assert_eq!(
        registry.add_evaluator(evaluator(Stage::ShapeKey, "a", second)),
        Err(RegistrationError::DuplicateName("a".into()))
    );
    registry
        .add_evaluator(evaluator(Stage::SimulationCache, "b", failing))
        .unwrap();
    let error = registry.evaluate(&nested(&registry)).unwrap_err();
    assert_eq!(error.message, "told to fail");
}

#[test]
fn evaluation_does_not_change_the_project() {
    let mut registry = registry();
    registry
        .add_evaluator(evaluator(Stage::Modifier, "a", first))
        .unwrap();
    let folder = std::env::temp_dir().join(format!("formora-evaluated-{}", std::process::id()));
    fs::create_dir(&folder).unwrap();
    let project = folder.join("p.formora");
    let run = |name: &str, input: Value| {
        call(&registry, name, input, Some(&project), Default::default())
            .unwrap_or_else(|error| panic!("{name}: {error}"))
    };
    run("project.init", json!({}));
    let mut steps = vec![create("box", "cube", json!({}))];
    steps.extend(collection("set", &["box".into()]));
    steps.push(instance("copy", "set"));
    let made = run("batch.run", json!({ "operations": steps }));
    let scene = made.scene.expect("an edit");
    let before = fs::read(project.join("project.json")).unwrap();
    let authored = scene.clone();
    registry.evaluate(&scene).unwrap();
    run("scene.query", json!({"fields": ["world_bounds"]}));
    assert!(scene == authored);
    assert!(fs::read(project.join("project.json")).unwrap() == before);
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn copies_share_their_entity_name() {
    let registry = registry();
    let mut scene = nested(&registry);
    apply(
        &registry,
        &mut scene,
        "scene.rename",
        json!({"id": "chair", "name": "A very long dining chair name"}),
    );
    let evaluated = registry.evaluate(&scene).unwrap();
    let own = &evaluated.elements["chair"].name;
    let copy = &evaluated.elements["copy/chair"].name;
    let deep = &evaluated.elements["house1/copy/chair"].name;
    assert_eq!(&**own, "A very long dining chair name");
    assert_eq!(own.as_ptr(), copy.as_ptr());
    assert_eq!(own.as_ptr(), deep.as_ptr());
}

#[test]
fn world_bounds_refuses_non_finite_coordinates() {
    let registry = registry();
    let mut scene = Scene::default();
    batch(
        &registry,
        &mut scene,
        vec![create(
            "huge",
            "cube",
            json!({"size": [1e308, 1.0, 1.0], "translation": [1.5e308, 0.0, 0.0]}),
        )],
    );
    let evaluated = registry.evaluate(&scene).unwrap();
    let error = evaluated.world_bounds("huge").unwrap_err();
    assert_eq!(error.code, Code::SceneInvalid, "{error}");

    let mut mesh_scene = Scene::default();
    let asset = json!({
        "vertices": {"a": [1e200, 0.0, 0.0], "b": [0.0, 1.0, 0.0], "c": [0.0, 0.0, 1.0]},
        "triangles": {"t0": {"vertices": ["a", "b", "c"], "uv_layers": {}}},
        "material_slots": []
    });
    let command = serde_json::from_value::<formora_core::scene::Command>(json!(
        {"operation": "set_mesh_asset", "id": "far", "asset": asset}
    ))
    .unwrap();
    command.apply(&mut mesh_scene).unwrap();
    apply(
        &registry,
        &mut mesh_scene,
        "scene.create",
        json!({"id": "part", "kind": "mesh", "mesh": "far", "scale": [1e200, 1.0, 1.0]}),
    );
    let evaluated = registry.evaluate(&mesh_scene).unwrap();
    let error = evaluated.world_bounds("part").unwrap_err();
    assert_eq!(error.code, Code::SceneInvalid, "{error}");
}

#[test]
fn volume_holds_previous_world_placement() {
    let identity = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let volume = Volume {
        world: identity,
        previous_world: Some(identity),
        data: None,
    };
    assert_eq!(volume.previous_world, Some(identity));
}

#[test]
fn hidden_parent_keeps_visible_child_and_hidden_outer_instance_hides_nested_copies() {
    let registry = registry();
    let mut scene = nested(&registry);
    batch(
        &registry,
        &mut scene,
        vec![
            create(
                "parent_box",
                "cube",
                json!({"translation": [2.0, 0.0, 0.0]}),
            ),
            create(
                "child_box",
                "cube",
                json!({"parent": "parent_box", "translation": [0.0, 1.0, 0.0]}),
            ),
            step("collection.create", json!({"id": "off", "visible": false})),
            step(
                "collection.link",
                json!({"id": "off", "add": ["parent_box", "house1"]}),
            ),
        ],
    );
    let evaluated = registry.evaluate(&scene).unwrap();
    assert!(!evaluated.elements["parent_box"].visible);
    assert!(evaluated.elements["child_box"].visible);
    assert!(!evaluated.elements["house1"].visible);
    assert!(!evaluated.elements["house1/copy"].visible);
    assert!(!evaluated.elements["house1/copy/chair"].visible);
    assert!(evaluated.elements["chair"].visible);
    assert!(evaluated.elements["copy/chair"].visible);
}

#[test]
fn copy_with_non_finite_placement_is_invalid() {
    let registry = registry();
    let mut scene = Scene::default();
    let mut steps = vec![create(
        "chair",
        "cube",
        json!({"translation": [1e308, 0.0, 0.0]}),
    )];
    steps.extend(collection("set", &["chair".into()]));
    steps.push(create(
        "copy",
        "instance",
        json!({"collection": "set", "translation": [1e308, 0.0, 0.0]}),
    ));
    batch(&registry, &mut scene, steps);
    let error = registry.evaluate(&scene).unwrap_err();
    assert_eq!(error.code, Code::SceneInvalid, "{error}");
}
