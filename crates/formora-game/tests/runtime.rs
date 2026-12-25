//! Comprehensive unit & integration tests for `formora-game` runtime, RNG, replay, and operations.
use formora_core::call::Options;
use formora_core::error::Code;
use formora_core::game::{
    Axis, CompareOp, EndCondition, EntityGameComponents, GameValue, MAX_ENTITIES, MAX_INPUT_EVENTS,
    MAX_TICKS, RandomComponent, VelocityComponent,
};
use formora_core::operation::{Project, Registry};
use formora_core::scene::{Entity, EntityKind, Geometry, Scene, Transform};
use formora_game::replay::{
    InputEvent, InputLog, Replay, ReplayCheckpoint, load_input_log, load_replay,
    validate_input_order, write_replay,
};
use formora_game::rng::{DeterministicRng, stream_hash};
use formora_game::runtime::{
    Runtime, RuntimeSystem, TickContext, canonical_state_sha256, verify_replay,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "formora-game-unit-{label}-{}-{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn scene_with_cube(id: &str) -> Scene {
    let mut scene = Scene::default();
    scene.entities.insert(
        id.into(),
        Entity {
            name: id.into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Cube {
                    size: [1.0, 1.0, 1.0],
                },
                material: None,
            },
        },
    );
    scene
}

fn game_registry() -> Registry {
    let mut r = Registry::new();
    formora_core::operations::register(&mut r).unwrap();
    formora_game::operations::register(&mut r).unwrap();
    r
}

struct CounterSystem {
    count: u64,
    ticks_seen: u64,
}

impl RuntimeSystem for CounterSystem {
    fn name(&self) -> &str {
        "counter"
    }

    fn tick(&mut self, ctx: &mut TickContext<'_>) {
        self.count += 1 + ctx.inputs.len() as u64;
        self.ticks_seen = ctx.tick + 1;
    }

    fn snapshot(&self) -> Value {
        json!({"count": self.count, "ticks_seen": self.ticks_seen})
    }

    fn restore(&mut self, state: &Value) -> formora_core::operation::Result<()> {
        self.count = state["count"].as_u64().unwrap_or(0);
        self.ticks_seen = state["ticks_seen"].as_u64().unwrap_or(0);
        Ok(())
    }
}

#[test]
fn rng_is_deterministic_and_stream_separated() {
    let mut a = DeterministicRng::from_stream(7, "stream_a");
    let mut b = DeterministicRng::from_stream(7, "stream_a");
    let mut c = DeterministicRng::from_stream(7, "stream_b");
    let mut d = DeterministicRng::from_stream(8, "stream_a");
    assert_eq!(a.next_u64(), b.next_u64());
    assert_ne!(stream_hash("stream_a"), stream_hash("stream_b"));
    assert_ne!(a.next_u64(), c.next_u64());
    assert_ne!(
        DeterministicRng::from_stream(7, "stream_a").next_u64(),
        d.next_u64()
    );

    let mut r = DeterministicRng::for_tick(42, "wind", "crate", 10);
    for _ in 0..100 {
        let u = r.next_unit_f64();
        assert!((0.0..1.0).contains(&u));
        let v = r.next_range_f64(-2.0, 3.0);
        assert!((-2.0..=3.0).contains(&v));
    }
    let mut zero = DeterministicRng::new(0);
    assert_eq!(zero.next_range_f64(-0.0, -0.0), 0.0);
    assert!(!zero.next_range_f64(-0.0, -0.0).is_sign_negative());
}

#[test]
fn runtime_limits_and_error_codes() {
    let scene = scene_with_cube("crate");
    assert_eq!(
        Runtime::from_scene(&scene, 0, 1, 10).err().unwrap().code,
        Code::PlayInvalidTickRate
    );
    assert_eq!(
        Runtime::from_scene(&scene, 241, 1, 10).err().unwrap().code,
        Code::PlayInvalidTickRate
    );
    assert_eq!(
        Runtime::from_scene(&scene, 60, 1, MAX_TICKS + 1)
            .err()
            .unwrap()
            .code,
        Code::PlayTickLimit
    );

    let mut rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
    assert_eq!(
        rt.run(MAX_TICKS + 1, &[]).err().unwrap().code,
        Code::PlayTickLimit
    );

    let mut huge = Scene::default();
    for i in 0..=MAX_ENTITIES {
        huge.entities.insert(
            format!("e{i}"),
            Entity {
                name: "e".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
    }
    assert_eq!(
        Runtime::from_scene(&huge, 60, 1, 1).err().unwrap().code,
        Code::PlayEntityLimit
    );
}

#[test]
fn runtime_motion_angular_inputs_random_and_extension_system() {
    let mut scene = scene_with_cube("crate");
    scene.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            velocity: Some(VelocityComponent {
                linear: [1.5, 0.0, 0.0],
                angular: [0.0, 0.0, std::f64::consts::PI],
            }),
            random: Some(RandomComponent {
                stream_id: "rng".into(),
                min: 1.0,
                max: 2.0,
                variable: Some("last_rng".into()),
            }),
            variables: BTreeMap::from([("hp".into(), GameValue::Int(100))]),
            ..EntityGameComponents::default()
        },
    );

    let mut rt = Runtime::from_scene(&scene, 60, 7, 120).unwrap();
    rt.register_system(Box::new(CounterSystem {
        count: 0,
        ticks_seen: 0,
    }));

    let events = vec![
        InputEvent {
            tick: 10,
            action: "add_velocity".into(),
            entity: Some("crate".into()),
            value: Some(json!([0.5, 0.0, 0.0])),
        },
        InputEvent {
            tick: 20,
            action: "set_velocity".into(),
            entity: Some("crate".into()),
            value: Some(json!({"linear": [0.0, 2.0, 0.0], "angular": [0.0, 0.0, 0.0]})),
        },
        InputEvent {
            tick: 25,
            action: "set_velocity".into(),
            entity: Some("crate".into()),
            value: Some(json!([1.0, 0.0, 0.0])),
        },
        InputEvent {
            tick: 30,
            action: "set_variable".into(),
            entity: None,
            value: Some(json!({"name": "score", "value": 10})),
        },
        InputEvent {
            tick: 30,
            action: "set_variable".into(),
            entity: Some("crate".into()),
            value: Some(json!({"name": "tag", "value": "hero"})),
        },
        InputEvent {
            tick: 31,
            action: "add_variable".into(),
            entity: None,
            value: Some(json!({"name": "score", "delta": 2.5})),
        },
        InputEvent {
            tick: 32,
            action: "add_variable".into(),
            entity: Some("crate".into()),
            value: Some(json!({"name": "hp", "delta": -15})),
        },
        InputEvent {
            tick: 33,
            action: "custom_action".into(),
            entity: None,
            value: Some(json!({"x": -0.0})),
        },
    ];
    let cps = rt.run(60, &events).unwrap();
    assert_eq!(cps.len(), 1);
    assert_eq!(rt.completed_ticks(), 60);
    let q = rt.query_state(Some("crate"), 0, 10);
    assert_eq!(q.total_entities, 1);
    assert_eq!(q.variables["score"], GameValue::Float(12.5));
    assert!(q.variables.contains_key("last_rng"));
    assert_eq!(q.entities["crate"].variables["hp"], GameValue::Float(85.0));
    assert_eq!(
        q.entities["crate"].variables["tag"],
        GameValue::Text("hero".into())
    );
    assert_eq!(q.systems["counter"]["ticks_seen"], 60);
    assert_eq!(q.systems["counter"]["count"], 68);

    // Restore extension state and verify hash reacts to extension snapshot.
    let before_hash = rt.state_sha256();
    let mut snap = rt.extension_snapshots();
    snap.insert("counter".into(), json!({"count": 999, "ticks_seen": 60}));
    rt.restore_extensions(&snap).unwrap();
    assert_ne!(rt.state_sha256(), before_hash);

    // Negative zero normalization produces identical canonical state hash.
    let h_pos = canonical_state_sha256(&json!({"a": 0.0, "b": 1}));
    let h_neg = canonical_state_sha256(&json!({"b": 1, "a": -0.0}));
    assert_eq!(h_pos, h_neg);

    // Pagination beyond end returns empty map while preserving total_entities.
    let empty_page = rt.query_state(None, 5, 10);
    assert_eq!(empty_page.total_entities, 1);
    assert!(empty_page.entities.is_empty());
}

#[test]
fn end_conditions_trigger_and_stop_ticks() {
    let mut scene = scene_with_cube("crate");
    scene.game.rules.end_conditions.insert(
        "cap".into(),
        EndCondition::MaxTicks {
            ticks: 5,
            outcome: "timeout".into(),
        },
    );
    let mut rt = Runtime::from_scene(&scene, 60, 0, 20).unwrap();
    let _ = rt.run(20, &[]).unwrap();
    assert_eq!(rt.completed_ticks(), 5);
    assert_eq!(rt.ended().unwrap().outcome, "timeout");
    // Extra step_tick after ended is a no-op.
    rt.step_tick(&[]);
    assert_eq!(rt.completed_ticks(), 5);

    let mut s2 = scene_with_cube("crate");
    s2.game
        .rules
        .variables
        .insert("flag".into(), GameValue::Bool(true));
    s2.game.rules.end_conditions.insert(
        "eq".into(),
        EndCondition::VariableEquals {
            variable: "flag".into(),
            value: GameValue::Bool(true),
            outcome: "ok".into(),
        },
    );
    let mut rt2 = Runtime::from_scene(&s2, 60, 0, 10).unwrap();
    let _ = rt2.run(10, &[]).unwrap();
    assert_eq!(rt2.completed_ticks(), 1);

    let mut s3 = scene_with_cube("crate");
    s3.game
        .rules
        .variables
        .insert("n".into(), GameValue::Int(10));
    s3.game.rules.end_conditions.insert(
        "cmp".into(),
        EndCondition::VariableCompare {
            variable: "n".into(),
            op: CompareOp::Gt,
            value: 5.0,
            outcome: "high".into(),
        },
    );
    let mut rt3 = Runtime::from_scene(&s3, 60, 0, 10).unwrap();
    let _ = rt3.run(10, &[]).unwrap();
    assert_eq!(rt3.completed_ticks(), 1);

    let mut s4 = scene_with_cube("crate");
    s4.game.rules.end_conditions.insert(
        "pos".into(),
        EndCondition::EntityPosition {
            entity: "crate".into(),
            axis: Axis::Y,
            op: CompareOp::Eq,
            value: 0.0,
            outcome: "at_zero".into(),
        },
    );
    let mut rt4 = Runtime::from_scene(&s4, 60, 0, 10).unwrap();
    let _ = rt4.run(10, &[]).unwrap();
    assert_eq!(rt4.completed_ticks(), 1);
}

#[test]
fn replay_and_input_log_io_and_validation_errors() {
    let dir = temp_dir("io");
    let missing = dir.join("missing.json");
    assert_eq!(
        load_input_log(&missing).err().unwrap().code,
        Code::InputInvalid
    );
    assert_eq!(load_input_log(&dir).err().unwrap().code, Code::InputInvalid);

    let bad_json = dir.join("bad.json");
    fs::write(&bad_json, b"{nope").unwrap();
    assert_eq!(
        load_input_log(&bad_json).err().unwrap().code,
        Code::InputInvalid
    );

    let bad_ver = dir.join("bad_ver.json");
    fs::write(
        &bad_ver,
        serde_json::to_vec(&json!({"schema_version": 99, "events": []})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        load_input_log(&bad_ver).err().unwrap().code,
        Code::InputInvalid
    );

    let bad_schema = dir.join("bad_schema.json");
    fs::write(&bad_schema, serde_json::to_vec(&json!({"x": 1})).unwrap()).unwrap();
    assert_eq!(
        load_input_log(&bad_schema).err().unwrap().code,
        Code::InputInvalid
    );

    let good_log = dir.join("good.json");
    let log = InputLog {
        schema_version: 1,
        events: vec![InputEvent {
            tick: 1,
            action: "noop".into(),
            entity: None,
            value: None,
        }],
    };
    fs::write(&good_log, serde_json::to_vec(&log).unwrap()).unwrap();
    assert_eq!(load_input_log(&good_log).unwrap().len(), 1);

    let too_many = vec![
        InputEvent {
            tick: 0,
            action: "a".into(),
            entity: None,
            value: None,
        };
        MAX_INPUT_EVENTS + 1
    ];
    assert_eq!(
        validate_input_order(&too_many, "/input_log")
            .err()
            .unwrap()
            .code,
        Code::LimitExceeded
    );

    // Replay write/overwrite/load/mismatch paths.
    let nested = dir.join("sub/run.replay.json");
    let replay = Replay {
        schema_version: 1,
        project_revision: 0,
        tick_rate: 60,
        ticks: 70,
        seed: 7,
        inputs: Vec::new(),
        checkpoints: vec![ReplayCheckpoint {
            tick: 60,
            state_sha256: "00".repeat(32),
        }],
        final_state_sha256: "11".repeat(32),
    };
    write_replay(&nested, &replay, false).unwrap();
    assert_eq!(
        write_replay(&nested, &replay, false).err().unwrap().code,
        Code::InputInvalid
    );
    write_replay(&nested, &replay, true).unwrap();
    assert_eq!(load_replay(&nested).unwrap().ticks, 70);

    // Invalid replay versions and checkpoints.
    let mut bad_cp = replay.clone();
    bad_cp.checkpoints[0].tick = 0;
    let bad_cp_path = dir.join("bad_cp.json");
    fs::write(&bad_cp_path, serde_json::to_vec(&bad_cp).unwrap()).unwrap();
    assert_eq!(
        load_replay(&bad_cp_path).err().unwrap().code,
        Code::InputInvalid
    );

    let mut bad_rver = replay.clone();
    bad_rver.schema_version = 2;
    let bad_rver_path = dir.join("bad_rver.json");
    fs::write(&bad_rver_path, serde_json::to_vec(&bad_rver).unwrap()).unwrap();
    assert_eq!(
        load_replay(&bad_rver_path).err().unwrap().code,
        Code::InputInvalid
    );

    let bad_rjson = dir.join("bad_rjson.json");
    fs::write(&bad_rjson, b"{").unwrap();
    assert_eq!(
        load_replay(&bad_rjson).err().unwrap().code,
        Code::InputInvalid
    );

    let bad_rstruct = dir.join("bad_rstruct.json");
    fs::write(&bad_rstruct, b"{}").unwrap();
    assert_eq!(
        load_replay(&bad_rstruct).err().unwrap().code,
        Code::InputInvalid
    );

    // verify_replay: final hash mismatch when checkpoints pass, and missing checkpoint.
    let scene = scene_with_cube("crate");
    let mut rt = Runtime::from_scene(&scene, 60, 7, 70).unwrap();
    let cps = rt.run(70, &[]).unwrap();
    let mut good_replay = rt.to_replay(scene.revision, Vec::new(), cps);
    assert!(verify_replay(&scene, &good_replay).unwrap().passed);

    good_replay.final_state_sha256 = "ff".repeat(32);
    let final_miss = verify_replay(&scene, &good_replay).unwrap();
    assert!(!final_miss.passed);
    assert_eq!(final_miss.code.as_deref(), Some("play.replay_mismatch"));
    assert_eq!(final_miss.tick, Some(70));

    let mut s_early = scene_with_cube("crate");
    s_early.game.rules.end_conditions.insert(
        "stop".into(),
        EndCondition::MaxTicks {
            ticks: 10,
            outcome: "done".into(),
        },
    );
    let mut early_replay = good_replay.clone();
    early_replay.final_state_sha256 = "00".repeat(32);
    let early_miss = verify_replay(&s_early, &early_replay).unwrap();
    assert!(!early_miss.passed);
    assert_eq!(early_miss.tick, Some(60));

    // Oversized input log / replay (sparse file) hits LimitExceeded cleanly.
    let huge_log = dir.join("huge.json");
    let f = fs::File::create(&huge_log).unwrap();
    f.set_len(formora_core::game::MAX_INPUT_LOG_BYTES + 1)
        .unwrap();
    drop(f);
    assert_eq!(
        load_input_log(&huge_log).err().unwrap().code,
        Code::LimitExceeded
    );

    // write_replay error branches: parent is a file, path has no filename, overwrite a directory.
    let blocker = dir.join("blocker");
    fs::write(&blocker, b"x").unwrap();
    assert_eq!(
        write_replay(&blocker.join("nested/child.replay.json"), &replay, true)
            .err()
            .unwrap()
            .code,
        Code::InputInvalid
    );
    assert_eq!(
        write_replay(std::path::Path::new("."), &replay, true)
            .err()
            .unwrap()
            .code,
        Code::InputInvalid
    );
    let target_dir = dir.join("target_dir");
    fs::create_dir_all(&target_dir).unwrap();
    assert_eq!(
        write_replay(&target_dir, &replay, true).err().unwrap().code,
        Code::InputInvalid
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let unreadable = dir.join("unreadable.json");
        fs::write(&unreadable, b"{}").unwrap();
        let mut perms = fs::metadata(&unreadable).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(&unreadable, perms).unwrap();
        let res = load_input_log(&unreadable);
        let mut restore = fs::metadata(&unreadable).unwrap().permissions();
        restore.set_mode(0o644);
        fs::set_permissions(&unreadable, restore).unwrap();
        assert_eq!(res.err().unwrap().code, Code::InputInvalid);

        let ro_dir = dir.join("ro_dir");
        fs::create_dir_all(&ro_dir).unwrap();
        let mut perms = fs::metadata(&ro_dir).unwrap().permissions();
        perms.set_mode(0o555);
        fs::set_permissions(&ro_dir, perms).unwrap();
        let res = write_replay(&ro_dir.join("out.replay.json"), &replay, true);
        let mut restore = fs::metadata(&ro_dir).unwrap().permissions();
        restore.set_mode(0o755);
        fs::set_permissions(&ro_dir, restore).unwrap();
        assert_eq!(res.err().unwrap().code, Code::InputInvalid);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn set_component_covers_all_branches_and_removals() {
    let reg = game_registry();
    let mut scene = scene_with_cube("crate");

    let run_edit = |s: &mut Scene, input: Value| {
        let out = reg
            .call(
                "game.set_component",
                input,
                Some(Project::of(s)),
                Options::default(),
            )
            .unwrap();
        *s = out.scene.unwrap();
    };
    let run_err = |s: &Scene, input: Value, code: Code| {
        let err = reg
            .call(
                "game.set_component",
                input,
                Some(Project::of(s)),
                Options::default(),
            )
            .err()
            .unwrap();
        assert_eq!(err.code, code, "{err:?}");
    };

    // Velocity errors & removal.
    run_err(
        &scene,
        json!({"component": "velocity", "value": {"linear": [1,0,0]}}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"entity": "ghost", "component": "velocity", "value": {"linear": [1,0,0]}}),
        Code::EntityNotFound,
    );
    run_err(
        &scene,
        json!({"entity": "crate", "component": "velocity", "value": {"bad": 1}}),
        Code::InputInvalid,
    );
    run_edit(
        &mut scene,
        json!({"entity": "crate", "component": "velocity", "value": {"linear": [1,0,0]}}),
    );
    run_edit(
        &mut scene,
        json!({"entity": "crate", "component": "velocity", "remove": true}),
    );
    assert!(!scene.game.components.contains_key("crate"));

    // Random errors & set/remove.
    run_err(
        &scene,
        json!({"entity": "crate", "component": "random", "value": {"stream_id": "s", "min": 2, "max": 1}}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"entity": "crate", "component": "random", "value": {"bad": 1}}),
        Code::InputInvalid,
    );
    run_edit(
        &mut scene,
        json!({"entity": "crate", "component": "random", "value": {"stream_id": "s"}}),
    );
    run_edit(
        &mut scene,
        json!({"entity": "crate", "component": "random", "value": null}),
    );
    assert!(!scene.game.components.contains_key("crate"));

    // Variable global and entity set/remove/errors.
    run_err(
        &scene,
        json!({"component": "variable", "remove": true}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"component": "variable", "value": 5}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"component": "variable", "value": {"value": 5}}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"component": "variable", "value": {"name": "x"}}),
        Code::InputInvalid,
    );
    run_edit(
        &mut scene,
        json!({"component": "variable", "value": {"name": "score", "value": 5}}),
    );
    run_edit(
        &mut scene,
        json!({"entity": "crate", "component": "variable", "name": "hp", "value": 90}),
    );
    run_edit(
        &mut scene,
        json!({"entity": "crate", "component": "variable", "name": "hp", "remove": true}),
    );
    run_edit(
        &mut scene,
        json!({"component": "variable", "name": "score", "remove": true}),
    );
    assert!(scene.game.is_empty());

    // End condition set/remove/errors.
    run_err(
        &scene,
        json!({"entity": "crate", "component": "end_condition", "name": "c", "value": {"kind": "max_ticks", "ticks": 5}}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"component": "end_condition", "remove": true}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"component": "end_condition", "value": "bad"}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"component": "end_condition", "value": {"kind": "max_ticks", "ticks": 5}}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"component": "end_condition", "name": "c", "value": {"kind": "bad"}}),
        Code::InputInvalid,
    );
    run_err(
        &scene,
        json!({"component": "end_condition", "name": "c", "value": {"kind": "entity_position", "entity": "ghost", "axis": "x", "op": "gt", "value": 1.0}}),
        Code::EntityNotFound,
    );
    run_edit(
        &mut scene,
        json!({"component": "end_condition", "value": {"id": "cap", "kind": "max_ticks", "ticks": 10}}),
    );
    run_edit(
        &mut scene,
        json!({"component": "end_condition", "name": "cap", "remove": true}),
    );
    assert!(scene.game.is_empty());

    // Unknown component.
    run_err(
        &scene,
        json!({"component": "nope", "value": {}}),
        Code::GameComponentUnknown,
    );
}

#[test]
fn review_regressions_hierarchy_overflow_validation_resume_and_checkpoints() {
    // 1. Parent hierarchy and transform.delta must be applied in Runtime::from_scene.
    let mut hier = Scene::default();
    hier.entities.insert(
        "parent".into(),
        Entity {
            name: "parent".into(),
            parent: None,
            transform: Transform {
                translation: [10.0, 0.0, 0.0],
                ..Transform::default()
            },
            content: EntityKind::Empty,
        },
    );
    let mut child_tf = Transform {
        translation: [1.0, 0.0, 0.0],
        ..Transform::default()
    };
    child_tf.delta.translation = [0.5, 0.0, 0.0];
    hier.entities.insert(
        "child".into(),
        Entity {
            name: "child".into(),
            parent: Some("parent".into()),
            transform: child_tf,
            content: EntityKind::Empty,
        },
    );
    hier.game.rules.end_conditions.insert(
        "at_world_x".into(),
        EndCondition::EntityPosition {
            entity: "child".into(),
            axis: Axis::X,
            op: CompareOp::Gte,
            value: 11.4,
            outcome: "reached".into(),
        },
    );
    let mut hrt = Runtime::from_scene(&hier, 60, 1, 10).unwrap();
    let _ = hrt.run(1, &[]).unwrap();
    let hq = hrt.query_state(Some("child"), 0, 10);
    assert!(
        (hq.entities["child"].position[0] - 11.5).abs() <= 1e-9,
        "expected world x = 11.5, got {}",
        hq.entities["child"].position[0]
    );
    assert_eq!(hq.ended.unwrap().outcome, "reached");

    // 2. Untrusted input payloads must never overflow velocity/variables/position to non-finite.
    let mut ov_scene = scene_with_cube("crate");
    ov_scene
        .game
        .rules
        .variables
        .insert("score".into(), GameValue::Float(9e8));
    let mut ort = Runtime::from_scene(&ov_scene, 60, 1, 10).unwrap();
    let bad_inputs = vec![
        InputEvent {
            tick: 0,
            action: "set_velocity".into(),
            entity: Some("crate".into()),
            value: Some(json!([1e308, 0.0, 0.0])),
        },
        InputEvent {
            tick: 1,
            action: "set_velocity".into(),
            entity: Some("crate".into()),
            value: Some(json!([9e8, 0.0, 0.0])),
        },
        InputEvent {
            tick: 2,
            action: "add_velocity".into(),
            entity: Some("crate".into()),
            value: Some(json!([9e8, 0.0, 0.0])),
        },
        InputEvent {
            tick: 3,
            action: "add_variable".into(),
            entity: None,
            value: Some(json!({"name": "score", "delta": 9e8})),
        },
    ];
    let _ = ort.run(5, &bad_inputs).unwrap();
    let oq = ort.query_state(Some("crate"), 0, 10);
    let vel = oq.entities["crate"].linear_velocity;
    assert!(vel.iter().all(|v| v.is_finite() && v.abs() <= 1e9));
    assert!(
        (vel[0] - 9e8).abs() <= 1e-6,
        "add_velocity overflowed: {vel:?}"
    );
    let score = oq.variables["score"].as_f64().unwrap();
    assert!(score.is_finite() && score.abs() <= 1e9);
    assert!(
        (score - 9e8).abs() <= 1e-6,
        "add_variable overflowed: {score}"
    );

    // 3. set_component validates bounds & limits directly (input.invalid / limit.exceeded, never scene.invalid).
    let reg = game_registry();
    let mut s = scene_with_cube("crate");
    let run_err = |sc: &Scene, input: Value, code: Code| {
        let err = reg
            .call(
                "game.set_component",
                input,
                Some(Project::of(sc)),
                Options::default(),
            )
            .err()
            .unwrap();
        assert_eq!(err.code, code, "{err:?}");
    };
    run_err(
        &s,
        json!({"entity": "crate", "component": "velocity", "value": {"linear": [1e20, 0, 0]}}),
        Code::InputInvalid,
    );
    run_err(
        &s,
        json!({"entity": "crate", "component": "velocity", "value": {"linear": [0, 0, 0], "angular": [1e20, 0, 0]}}),
        Code::InputInvalid,
    );
    run_err(
        &s,
        json!({"entity": "crate", "component": "random", "value": {"stream_id": "s", "min": -1e20, "max": 1.0}}),
        Code::InputInvalid,
    );
    run_err(
        &s,
        json!({"entity": "crate", "component": "random", "value": {"stream_id": "s", "variable": "bad id"}}),
        Code::InputInvalid,
    );
    run_err(
        &s,
        json!({"component": "end_condition", "name": "c", "value": {"kind": "max_ticks", "ticks": MAX_TICKS + 1}}),
        Code::InputInvalid,
    );
    run_err(
        &s,
        json!({"component": "end_condition", "name": "c", "value": {"kind": "max_ticks", "ticks": 5, "outcome": "   "}}),
        Code::InputInvalid,
    );
    run_err(
        &s,
        json!({"component": "end_condition", "name": "c", "value": {"kind": "variable_equals", "variable": "bad id", "value": 1}}),
        Code::InputInvalid,
    );
    run_err(
        &s,
        json!({"component": "end_condition", "name": "c", "value": {"kind": "variable_compare", "variable": "v", "op": "gt", "value": 1e20}}),
        Code::InputInvalid,
    );
    run_err(
        &s,
        json!({"component": "end_condition", "name": "c", "value": {"kind": "entity_position", "entity": "crate", "axis": "x", "op": "gt", "value": 1e20}}),
        Code::InputInvalid,
    );
    for i in 0..formora_core::game::MAX_GAME_VARIABLES {
        s.game
            .rules
            .variables
            .insert(format!("v{i}"), GameValue::Int(i as i64));
    }
    run_err(
        &s,
        json!({"component": "variable", "name": "overflow", "value": 1}),
        Code::LimitExceeded,
    );
    // Updating an existing variable at the limit still succeeds.
    assert!(
        reg.call(
            "game.set_component",
            json!({"component": "variable", "name": "v0", "value": 99}),
            Some(Project::of(&s)),
            Options::default()
        )
        .is_ok()
    );
    for i in 0..formora_core::game::MAX_END_CONDITIONS {
        s.game.rules.end_conditions.insert(
            format!("c{i}"),
            EndCondition::MaxTicks {
                ticks: 10,
                outcome: "done".into(),
            },
        );
    }
    run_err(
        &s,
        json!({"component": "end_condition", "name": "overflow", "value": {"kind": "max_ticks", "ticks": 10}}),
        Code::LimitExceeded,
    );

    // 4a. Runtime::run resumed in two chunks matches a single contiguous run.
    let rs = scene_with_cube("crate");
    let resume_inputs = vec![
        InputEvent {
            tick: 5,
            action: "set_variable".into(),
            entity: None,
            value: Some(json!({"name": "a", "value": 1})),
        },
        InputEvent {
            tick: 35,
            action: "set_variable".into(),
            entity: None,
            value: Some(json!({"name": "b", "value": 2})),
        },
    ];
    let mut single = Runtime::from_scene(&rs, 60, 7, 60).unwrap();
    let _ = single.run(60, &resume_inputs).unwrap();
    let mut split = Runtime::from_scene(&rs, 60, 7, 60).unwrap();
    let _ = split.run(30, &resume_inputs).unwrap();
    let _ = split.run(30, &resume_inputs).unwrap();
    assert_eq!(split.state_sha256(), single.state_sha256());

    // 4b. load_replay rejects deleted or shifted 60-tick checkpoints.
    let dir = temp_dir("cp_schedule");
    let deleted = Replay {
        schema_version: 1,
        project_revision: 0,
        tick_rate: 60,
        ticks: 600,
        seed: 7,
        inputs: Vec::new(),
        checkpoints: Vec::new(),
        final_state_sha256: "00".repeat(32),
    };
    let deleted_path = dir.join("deleted.replay.json");
    fs::write(&deleted_path, serde_json::to_vec(&deleted).unwrap()).unwrap();
    assert_eq!(
        load_replay(&deleted_path).err().unwrap().code,
        Code::InputInvalid
    );
    let shifted = Replay {
        schema_version: 1,
        project_revision: 0,
        tick_rate: 60,
        ticks: 60,
        seed: 7,
        inputs: Vec::new(),
        checkpoints: vec![ReplayCheckpoint {
            tick: 59,
            state_sha256: "00".repeat(32),
        }],
        final_state_sha256: "00".repeat(32),
    };
    let shifted_path = dir.join("shifted.replay.json");
    fs::write(&shifted_path, serde_json::to_vec(&shifted).unwrap()).unwrap();
    assert_eq!(
        load_replay(&shifted_path).err().unwrap().code,
        Code::InputInvalid
    );
    let _ = fs::remove_dir_all(&dir);
}
