//! Focused unit and operation tests covering #177 spatial adapter, replay input log I/O,
//! validation error paths, doors, sphere triggers, melee misses, and sight queries.
use formora_core::error::Code;
use formora_core::game::{
    CameraMode, CameraRigComponent, CharacterComponent, EntityGameComponents, InputBindingCodes,
    InputMap, MAX_INPUT_BINDINGS, MAX_INPUT_CODES_PER_DEVICE, MeleeComponent, TriggerComponent,
    TriggerShape,
};
use formora_core::mesh::{MeshAsset, Triangle};
use formora_core::operation::{Project, Registry};
use formora_core::scene::{Door, Entity, EntityKind, Geometry, Scene, Transform};
use formora_game::replay::{InputEvent, InputLog, write_input_log};
use formora_game::runtime::Runtime;
use formora_game::spatial::{
    input_event_scalar, look_at_quat, normalize_angle_deg, normalize_angle_rad,
    validate_input_events,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "formora-game-spatial-{label}-{}-{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn game_registry() -> Registry {
    let mut r = Registry::new();
    formora_core::operations::register(&mut r).unwrap();
    formora_game::operations::register(&mut r).unwrap();
    r
}

fn cube(name: &str, size: [f64; 3], translation: [f64; 3]) -> Entity {
    Entity {
        name: name.into(),
        parent: None,
        transform: Transform {
            translation,
            ..Transform::default()
        },
        content: EntityKind::Mesh {
            geometry: Geometry::Cube { size },
            material: None,
        },
    }
}

fn cam_entity(name: &str) -> Entity {
    Entity {
        name: name.into(),
        parent: None,
        transform: Transform::default(),
        content: EntityKind::Camera {
            vertical_fov_degrees: 50.0,
            near: 0.1,
            far: 100.0,
        },
    }
}

fn run_err(r: &Registry, scene: &Scene, op: &str, input: Value) -> Code {
    r.run(op, input, Some(Project::of(scene)))
        .err()
        .unwrap_or_else(|| panic!("expected error from {op}"))
        .code
}

#[test]
fn spatial_math_helpers_and_input_validation_edge_cases() {
    assert!((normalize_angle_rad(3.0 * std::f64::consts::PI) - std::f64::consts::PI).abs() < 1e-12);
    assert!(
        (normalize_angle_rad(-3.0 * std::f64::consts::PI) - std::f64::consts::PI).abs() < 1e-12
    );
    assert!((normalize_angle_deg(540.0) - 180.0).abs() < 1e-12);
    assert!((normalize_angle_deg(-540.0) - 180.0).abs() < 1e-12);
    assert_eq!(
        look_at_quat([1.0, 2.0, 3.0], [1.0, 2.0, 3.0]),
        [0.0, 0.0, 0.0, 1.0]
    );

    let ev_none = InputEvent {
        tick: 0,
        action: "a".into(),
        entity: None,
        value: None,
    };
    let ev_true = InputEvent {
        value: Some(json!(true)),
        ..ev_none.clone()
    };
    let ev_false = InputEvent {
        value: Some(json!(false)),
        ..ev_none.clone()
    };
    let ev_num = InputEvent {
        value: Some(json!(0.5)),
        ..ev_none.clone()
    };
    let ev_str = InputEvent {
        value: Some(json!("bad")),
        ..ev_none.clone()
    };
    assert_eq!(input_event_scalar(&ev_none), 1.0);
    assert_eq!(input_event_scalar(&ev_true), 1.0);
    assert_eq!(input_event_scalar(&ev_false), 0.0);
    assert_eq!(input_event_scalar(&ev_num), 0.5);
    assert_eq!(input_event_scalar(&ev_str), 0.0);

    let map = InputMap {
        actions: BTreeMap::from([("a".into(), InputBindingCodes::default())]),
        axes: BTreeMap::new(),
    };
    assert_eq!(
        validate_input_events(Some(&map), &[ev_str], "/input_log")
            .err()
            .unwrap()
            .code,
        Code::InputValueOutOfRange
    );
    assert!(validate_input_events(Some(&map), &[ev_true, ev_false], "/input_log").is_ok());
}

#[test]
fn write_input_log_creates_dirs_refuses_overwrite_and_overwrites_when_asked() {
    let dir = temp_dir("input-log");
    let nested = dir.join("sub").join("inputs.json");
    let log = InputLog {
        schema_version: 1,
        events: vec![InputEvent {
            tick: 0,
            action: "attack".into(),
            entity: None,
            value: Some(json!(1.0)),
        }],
    };
    write_input_log(&nested, &log, false).unwrap();
    assert!(nested.is_file());
    // Refuses overwrite when false.
    assert_eq!(
        write_input_log(&nested, &log, false).err().unwrap().code,
        Code::InputInvalid
    );
    // Allows overwrite when true.
    write_input_log(&nested, &log, true).unwrap();
    // Directory path without filename or file used as parent directory fails cleanly.
    assert_eq!(
        write_input_log(&dir, &log, true).err().unwrap().code,
        Code::InputInvalid
    );
    assert_eq!(
        write_input_log(&dir.join(".."), &log, true)
            .err()
            .unwrap()
            .code,
        Code::InputInvalid
    );
    let blocker = dir.join("file_not_dir");
    fs::write(&blocker, b"x").unwrap();
    assert_eq!(
        write_input_log(&blocker.join("nested").join("inputs.json"), &log, true)
            .err()
            .unwrap()
            .code,
        Code::InputInvalid
    );
    assert_eq!(
        write_input_log(&blocker.join("inputs.json"), &log, true)
            .err()
            .unwrap()
            .code,
        Code::InputInvalid
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn doors_plane_asset_obstacles_sphere_trigger_melee_miss_and_step_tick_events() {
    let mut scene = Scene::default();
    // X-longer door (sx > sy) with duration 0 and antipodal open quaternion.
    scene.entities.insert(
        "door".into(),
        cube("Door", [1.2, 0.12, 2.2], [5.0, 0.0, 1.1]),
    );
    scene.doors.insert(
        "d1".into(),
        Door {
            entity: "door".into(),
            closed_rotation: [0.0, 0.0, 0.0, 1.0],
            open_rotation: [
                0.0,
                0.0,
                -libm::sin(std::f64::consts::FRAC_PI_4),
                -libm::cos(std::f64::consts::FRAC_PI_4),
            ],
            duration_seconds: 0.0,
            progress: 0.0,
            target_open: false,
            trigger_revision: 0,
        },
    );
    // Plane obstacle (floor-like).
    scene.entities.insert(
        "ground".into(),
        Entity {
            name: "Ground".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Plane { size: [10.0, 10.0] },
                material: None,
            },
        },
    );
    // Asset mesh obstacle (triangle box far to the side).
    let mut asset = MeshAsset::default();
    asset.vertices.insert("v0".into(), [10.0, -0.5, 0.0]);
    asset.vertices.insert("v1".into(), [10.0, 0.5, 0.0]);
    asset.vertices.insert("v2".into(), [10.0, 0.0, 2.0]);
    asset.triangles.insert(
        "t0".into(),
        Triangle {
            vertices: ["v0".into(), "v1".into(), "v2".into()],
            uv_layers: BTreeMap::new(),
            corner_normals: None,
            corner_colors: None,
            material_slot: None,
        },
    );
    scene.mesh_assets.insert(
        "wall_mesh".into(),
        formora_core::mesh::MeshHandle::from(asset),
    );
    scene.entities.insert(
        "mesh_wall".into(),
        Entity {
            name: "MeshWall".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Asset {
                    id: "wall_mesh".into(),
                },
                material: None,
            },
        },
    );
    // Character + melee.
    scene.entities.insert(
        "hero".into(),
        cube("Hero", [0.4, 0.4, 1.6], [0.0, 0.0, 0.0]),
    );
    scene.game.components.insert(
        "hero".into(),
        EntityGameComponents {
            character: Some(CharacterComponent {
                radius: 0.3,
                height: 1.6,
                speed: 2.0,
            }),
            melee: Some(MeleeComponent {
                reach: 1.0,
                half_angle_degrees: 45.0,
                height: 1.0,
            }),
            ..EntityGameComponents::default()
        },
    );
    // Non-character dynamic entity (velocity) for branch coverage in integrate_all_entities.
    scene.entities.insert(
        "crate".into(),
        cube("Crate", [0.5, 0.5, 0.5], [0.0, 4.0, 0.25]),
    );
    scene.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            velocity: Some(formora_core::game::VelocityComponent {
                linear: [1.0, 0.0, 0.0],
                angular: [0.0, 0.0, 0.5],
            }),
            ..EntityGameComponents::default()
        },
    );
    // Sphere trigger at hero origin (starts inside, tests initial occupancy).
    scene.entities.insert(
        "zone".into(),
        Entity {
            name: "Zone".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Empty,
        },
    );
    scene.game.components.insert(
        "zone".into(),
        EntityGameComponents {
            trigger: Some(TriggerComponent {
                shape: TriggerShape::Sphere { radius: 0.5 },
                on_enter: "zone.enter".into(),
                on_exit: Some("zone.exit".into()),
                emit: None,
            }),
            ..EntityGameComponents::default()
        },
    );
    // Camera with first_person rig.
    scene.entities.insert("cam".into(), cam_entity("Cam"));
    scene.game.components.insert(
        "cam".into(),
        EntityGameComponents {
            camera_rig: Some(CameraRigComponent {
                target: "hero".into(),
                mode: CameraMode::FirstPerson,
                distance: 4.0,
                height: 2.0,
                smoothing: 0.15,
                clip_radius: 0.2,
                eye_height: 1.6,
                pitch_degrees: 0.0,
                pitch_min_degrees: -89.0,
                pitch_max_degrees: 89.0,
                yaw_degrees: 0.0,
                pitch_speed_degrees: 90.0,
                yaw_speed_degrees: 90.0,
            }),
            ..EntityGameComponents::default()
        },
    );
    scene.game.input_map = Some(InputMap {
        actions: BTreeMap::from([("attack".into(), InputBindingCodes::default())]),
        axes: BTreeMap::from([
            ("move_right".into(), InputBindingCodes::default()),
            ("move_y".into(), InputBindingCodes::default()),
            ("move_x".into(), InputBindingCodes::default()),
        ]),
    });

    let mut rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
    // Tick 0: emit door.open + attack (misses!) + move_right.
    rt.step_tick(&[
        InputEvent {
            tick: 0,
            action: "emit_event".into(),
            entity: Some("door".into()),
            value: Some(json!({"name": "door.open"})),
        },
        InputEvent {
            tick: 0,
            action: "attack".into(),
            entity: Some("hero".into()),
            value: Some(json!(1.0)),
        },
        InputEvent {
            tick: 0,
            action: "move_right".into(),
            entity: Some("hero".into()),
            value: Some(json!(1.0)),
        },
    ]);
    assert_eq!(rt.spatial().doors["d1"].openness, 1.0);
    // Tick 1: emit door.close + move_y + move_x = 0.
    rt.step_tick(&[
        InputEvent {
            tick: 1,
            action: "emit_event".into(),
            entity: Some("door".into()),
            value: Some(json!({"name": "door.close"})),
        },
        InputEvent {
            tick: 1,
            action: "move_y".into(),
            entity: Some("hero".into()),
            value: Some(json!(0.5)),
        },
        InputEvent {
            tick: 1,
            action: "move_x".into(),
            entity: Some("hero".into()),
            value: Some(json!(0.0)),
        },
    ]);
    assert_eq!(rt.spatial().doors["d1"].openness, 0.0);
    // Snapshot includes cameras, doors, input.
    let snaps = rt.extension_snapshots();
    assert!(snaps.contains_key("cameras"));
    assert!(snaps.contains_key("doors"));
    assert!(snaps.contains_key("input"));
    assert!(rt.entities()["crate"].position[0] > 0.0);
    assert!(rt.entities()["hero"].position[1] != 0.0);

    // Check build_occluders with mesh_wall and door.
    let occ = rt
        .spatial()
        .build_occluders(&scene, rt.entities(), "hero", "crate")
        .unwrap();
    assert!(!occ.blocks([0.0, 0.0, 1.0], [0.0, 4.0, 1.0]));
    assert!(occ.blocks([9.0, 0.0, 0.5], [11.0, 0.0, 0.5]));
}

#[test]
fn operations_validation_and_remove_paths_for_177() {
    let r = game_registry();
    let mut s = Scene::default();
    s.entities.insert(
        "hero".into(),
        cube("Hero", [0.4, 0.4, 1.6], [0.0, 0.0, 0.0]),
    );
    s.entities.insert("cam".into(), cam_entity("Cam"));
    s.entities.insert(
        "goal".into(),
        cube("Goal", [1.0, 1.0, 1.0], [4.0, 0.0, 0.0]),
    );

    // character & melee validation + remove.
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_component",
            json!({"entity": "hero", "component": "character", "value": {"radius": -1.0, "height": 1.6}})
        ),
        Code::InputInvalid
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_component",
            json!({"entity": "hero", "component": "character", "value": "bad"})
        ),
        Code::InputInvalid
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_component",
            json!({"entity": "hero", "component": "melee", "value": {"reach": 0.0, "half_angle_degrees": 45.0}})
        ),
        Code::InputInvalid
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_component",
            json!({"entity": "hero", "component": "melee", "value": "bad"})
        ),
        Code::InputInvalid
    );
    let s = r
        .run(
            "game.set_component",
            json!({"entity": "hero", "component": "character", "value": {"radius": 0.3, "height": 1.6}}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    let s = r
        .run(
            "game.set_component",
            json!({"entity": "hero", "component": "character", "remove": true}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    let s = r
        .run(
            "game.set_component",
            json!({"entity": "hero", "component": "melee", "value": {"reach": 1.0, "half_angle_degrees": 45.0}}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    let s = r
        .run(
            "game.set_component",
            json!({"entity": "hero", "component": "melee", "remove": true}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();

    // input.set_map validation + remove.
    let mut too_many = BTreeMap::new();
    for i in 0..=MAX_INPUT_BINDINGS {
        too_many.insert(format!("a{i}"), json!({}));
    }
    assert_eq!(
        run_err(&r, &s, "input.set_map", json!({"actions": too_many})),
        Code::LimitExceeded
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "input.set_map",
            json!({"actions": {"a": {"keyboard": vec!["k"; MAX_INPUT_CODES_PER_DEVICE + 1]}}})
        ),
        Code::LimitExceeded
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "input.set_map",
            json!({"actions": {"a": {"keyboard": [" "]}}})
        ),
        Code::InputInvalid
    );
    let s = r
        .run(
            "input.set_map",
            json!({"actions": {"a": {"keyboard": ["KeyA"]}}}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    let s = r
        .run(
            "input.set_map",
            json!({"remove": true}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    assert!(s.game.input_map.is_none());

    // game.set_camera validation + remove.
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_camera",
            json!({"camera": "ghost", "target": "hero"})
        ),
        Code::EntityNotFound
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_camera",
            json!({"camera": "hero", "target": "hero"})
        ),
        Code::InputInvalid
    );
    assert_eq!(
        run_err(&r, &s, "game.set_camera", json!({"camera": "cam"})),
        Code::InputInvalid
    );
    for bad in [
        json!({"camera": "cam", "target": "hero", "distance": 0.0}),
        json!({"camera": "cam", "target": "hero", "height": 5000.0}),
        json!({"camera": "cam", "target": "hero", "smoothing": 1.5}),
        json!({"camera": "cam", "target": "hero", "clip_radius": -0.1}),
        json!({"camera": "cam", "target": "hero", "eye_height": -1.0}),
        json!({"camera": "cam", "target": "hero", "pitch_min_degrees": 20.0, "pitch_max_degrees": 10.0}),
        json!({"camera": "cam", "target": "hero", "yaw_degrees": 1e12}),
        json!({"camera": "cam", "target": "hero", "pitch_speed_degrees": 9999.0}),
    ] {
        assert_eq!(run_err(&r, &s, "game.set_camera", bad), Code::InputInvalid);
    }
    let s = r
        .run(
            "game.set_camera",
            json!({"camera": "cam", "target": "hero"}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    let s = r
        .run(
            "game.set_camera",
            json!({"camera": "cam", "remove": true}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    assert!(s.game.components.is_empty());

    // game.set_trigger validation + sphere + explicit on_enter/on_exit + remove.
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_trigger",
            json!({"entity": "ghost", "shape": "box", "size": [1,1,1], "emit": "g"})
        ),
        Code::EntityNotFound
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_trigger",
            json!({"entity": "goal", "shape": "box", "emit": "g"})
        ),
        Code::TriggerInvalidShape
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_trigger",
            json!({"entity": "goal", "shape": "box", "size": [0,1,1], "emit": "g"})
        ),
        Code::TriggerInvalidShape
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_trigger",
            json!({"entity": "goal", "shape": "sphere", "emit": "g"})
        ),
        Code::TriggerInvalidShape
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_trigger",
            json!({"entity": "goal", "shape": "sphere", "radius": -1.0, "emit": "g"})
        ),
        Code::TriggerInvalidShape
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_trigger",
            json!({"entity": "goal", "shape": "box", "size": [1,1,1]})
        ),
        Code::InputInvalid
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "game.set_trigger",
            json!({"entity": "goal", "shape": "box", "size": [1,1,1], "emit": " "})
        ),
        Code::InputInvalid
    );
    let s = r
        .run(
            "game.set_trigger",
            json!({"entity": "goal", "shape": "sphere", "radius": 1.0, "on_enter": "in", "on_exit": "out"}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    let s = r
        .run(
            "game.set_trigger",
            json!({"entity": "goal", "remove": true}),
            Some(Project::of(&s)),
        )
        .unwrap()
        .scene
        .unwrap();
    assert!(s.game.components.is_empty());

    // play.query_sight validation + at_tick > 0.
    assert_eq!(
        run_err(
            &r,
            &s,
            "play.query_sight",
            json!({"from": "hero", "to": "goal", "eye_height": 999.0})
        ),
        Code::InputInvalid
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "play.query_sight",
            json!({"from": "ghost", "to": "goal"})
        ),
        Code::EntityNotFound
    );
    assert_eq!(
        run_err(
            &r,
            &s,
            "play.query_sight",
            json!({"from": "hero", "to": "ghost"})
        ),
        Code::EntityNotFound
    );
    let sight = r
        .run(
            "play.query_sight",
            json!({"from": "hero", "to": "goal", "at_tick": 2}),
            Some(Project::of(&s)),
        )
        .unwrap();
    assert_eq!(sight.result["visible"], true);
    assert_eq!(sight.result["at_tick"], 2);
}

#[test]
fn review_167_mirrored_negative_scale_wall_and_door_still_block() {
    let mut scene = Scene::default();
    // Mirrored wall (negative X scale): front face at x = 2.0 (center 2.1, size 0.2, scale -1.0).
    let mut wall = cube("Wall", [0.2, 6.0, 2.5], [2.1, 0.0, 1.25]);
    wall.transform.scale = [-1.0, 1.0, 1.0];
    scene.entities.insert("wall".into(), wall);
    // Mirrored plane ground.
    let mut ground = Entity {
        name: "Ground".into(),
        parent: None,
        transform: Transform::default(),
        content: EntityKind::Mesh {
            geometry: Geometry::Plane { size: [10.0, 10.0] },
            material: None,
        },
    };
    ground.transform.scale = [-1.0, -1.0, 1.0];
    scene.entities.insert("ground".into(), ground);
    // Mirrored door.
    let mut door_ent = cube("Door", [0.12, 1.2, 2.2], [5.0, 0.0, 1.1]);
    door_ent.transform.scale = [-1.0, -1.0, -1.0];
    scene.entities.insert("door".into(), door_ent);
    scene.doors.insert(
        "d_mirror".into(),
        Door {
            entity: "door".into(),
            closed_rotation: [0.0, 0.0, 0.0, 1.0],
            open_rotation: [
                0.0,
                0.0,
                libm::sin(std::f64::consts::FRAC_PI_4),
                libm::cos(std::f64::consts::FRAC_PI_4),
            ],
            duration_seconds: 0.5,
            progress: 0.0,
            target_open: false,
            trigger_revision: 0,
        },
    );
    scene.entities.insert(
        "hero".into(),
        cube("Hero", [0.4, 0.4, 1.6], [0.0, 0.0, 0.0]),
    );
    scene.game.components.insert(
        "hero".into(),
        EntityGameComponents {
            character: Some(CharacterComponent {
                radius: 0.3,
                height: 1.6,
                speed: 2.0,
            }),
            velocity: Some(formora_core::game::VelocityComponent {
                linear: [300.0, 0.0, 0.0],
                angular: [0.0, 0.0, 0.0],
            }),
            ..EntityGameComponents::default()
        },
    );
    let mut rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
    let door_panel = rt.spatial().doors["d_mirror"].panel();
    assert!(door_panel.half[0] > 0.0 && door_panel.half[1] > 0.0 && door_panel.height > 0.0);
    rt.step_tick(&[]);
    let x = rt.entities()["hero"].position[0];
    assert!(
        x <= 2.0 - 0.3 + 1e-6,
        "hero tunneled through mirrored wall: x={x}"
    );
}
