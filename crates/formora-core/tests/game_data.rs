//! Validation tests for `formora_core::game`.
use formora_core::game::{
    Axis, CompareOp, EndCondition, EntityGameComponents, GameValue, MAX_END_CONDITIONS,
    MAX_GAME_VARIABLES, MAX_TICKS, MAX_VALUE, RandomComponent, VelocityComponent, normalize_f64,
};
use formora_core::scene::{Entity, EntityKind, Geometry, Scene, Transform};
use serde_json::json;

fn scene_with_cube(id: &str) -> Scene {
    let mut s = Scene::default();
    s.entities.insert(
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
    s
}

#[test]
fn game_value_and_helpers() {
    assert_eq!(normalize_f64(-0.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(normalize_f64(2.5), 2.5);

    assert!(GameValue::from_json(&json!(true)).unwrap().is_valid());
    assert_eq!(GameValue::from_json(&json!(3)).unwrap().as_f64(), Some(3.0));
    assert_eq!(
        GameValue::from_json(&json!(-0.0))
            .unwrap()
            .to_canonical_json(),
        json!(0.0)
    );
    assert_eq!(GameValue::from_json(&json!("hi")).unwrap().as_f64(), None);
    assert_eq!(GameValue::Bool(false).as_f64(), None);
    assert!(GameValue::from_json(&json!([])).is_err());
    assert!(GameValue::from_json(&json!(1e12)).is_err());
    assert!(!GameValue::Float(f64::NAN).is_valid());
    assert_eq!(GameValue::Float(-0.0).normalized(), GameValue::Float(0.0));

    assert!(CompareOp::Eq.evaluate(1.0, 1.0 + 1e-13));
    assert!(CompareOp::Gt.evaluate(2.0, 1.0));
    assert!(CompareOp::Gte.evaluate(1.0, 1.0));
    assert!(CompareOp::Lt.evaluate(1.0, 2.0));
    assert!(CompareOp::Lte.evaluate(2.0, 2.0));
    assert_eq!(
        (Axis::X.index(), Axis::Y.index(), Axis::Z.index()),
        (0, 1, 2)
    );
}

#[test]
fn validates_rules_and_components() {
    let mut s = scene_with_cube("crate");
    for i in 0..=MAX_GAME_VARIABLES {
        s.game
            .rules
            .variables
            .insert(format!("v{i}"), GameValue::Int(i as i64));
    }
    assert!(s.validate().is_err());
    s.game.rules.variables.clear();
    s.game
        .rules
        .variables
        .insert("bad id".into(), GameValue::Int(1));
    assert!(s.validate().is_err());
    s.game.rules.variables.clear();

    for i in 0..=MAX_END_CONDITIONS {
        s.game.rules.end_conditions.insert(
            format!("c{i}"),
            EndCondition::MaxTicks {
                ticks: 10,
                outcome: "done".into(),
            },
        );
    }
    assert!(s.validate().is_err());
    s.game.rules.end_conditions.clear();

    for (id, cond) in [
        (
            "bad id",
            EndCondition::MaxTicks {
                ticks: 1,
                outcome: "ok".into(),
            },
        ),
        (
            "c",
            EndCondition::MaxTicks {
                ticks: MAX_TICKS + 1,
                outcome: "ok".into(),
            },
        ),
        (
            "c",
            EndCondition::VariableEquals {
                variable: "bad id".into(),
                value: GameValue::Int(1),
                outcome: "ok".into(),
            },
        ),
        (
            "c",
            EndCondition::VariableCompare {
                variable: "v".into(),
                op: CompareOp::Gt,
                value: MAX_VALUE * 2.0,
                outcome: "ok".into(),
            },
        ),
        (
            "c",
            EndCondition::EntityPosition {
                entity: "ghost".into(),
                axis: Axis::X,
                op: CompareOp::Gt,
                value: 1.0,
                outcome: "ok".into(),
            },
        ),
    ] {
        s.game.rules.end_conditions.clear();
        s.game.rules.end_conditions.insert(id.into(), cond);
        assert!(s.validate().is_err(), "{id}");
    }
    s.game.rules.end_conditions.clear();

    // Missing entity in components.
    s.game
        .components
        .insert("ghost".into(), EntityGameComponents::default());
    assert!(s.validate().is_err());
    s.game.components.clear();

    // Invalid velocity, random, and entity variables.
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            velocity: Some(VelocityComponent {
                linear: [f64::INFINITY, 0.0, 0.0],
                angular: [0.0; 3],
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            random: Some(RandomComponent {
                stream_id: "s".into(),
                min: 5.0,
                max: 1.0,
                variable: None,
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    let mut vars = std::collections::BTreeMap::new();
    for i in 0..=MAX_GAME_VARIABLES {
        vars.insert(format!("v{i}"), GameValue::Int(0));
    }
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            variables: vars,
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            variables: std::collections::BTreeMap::from([("bad id".into(), GameValue::Int(0))]),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());
}

#[test]
fn validates_state_machines_and_scripts() {
    use formora_core::game::{
        MAX_EVENT_PAYLOAD_BYTES, MAX_SCRIPT_BYTES, MAX_TICKS, ScriptAsset, StateMachine,
        StateMachineState, StateTransition, VariableCondition,
    };
    use std::collections::BTreeMap;

    let mut s = scene_with_cube("crate");
    // VariableCondition evaluation edge cases.
    let ne = VariableCondition {
        name: "x".into(),
        op: "!=".into(),
        value: GameValue::Bool(true),
    };
    assert!(ne.evaluate(None));
    assert!(!ne.evaluate(Some(&GameValue::Bool(true))));
    let eq = VariableCondition {
        name: "x".into(),
        op: "==".into(),
        value: GameValue::Text("a".into()),
    };
    assert!(!eq.evaluate(None));
    assert!(eq.evaluate(Some(&GameValue::Text("a".into()))));
    let lt = VariableCondition {
        name: "x".into(),
        op: "<".into(),
        value: GameValue::Int(5),
    };
    assert!(!lt.evaluate(Some(&GameValue::Bool(true))));
    let bad_op = VariableCondition {
        name: "x".into(),
        op: "??".into(),
        value: GameValue::Int(1),
    };
    assert!(!bad_op.evaluate(Some(&GameValue::Int(1))));

    // Missing SM / script component references.
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            state_machine: Some("missing_sm".into()),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            script: Some("missing_script".into()),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());
    s.game.components.clear();

    let valid_sm = || StateMachine {
        entity: Some("crate".into()),
        initial: "a".into(),
        states: vec![StateMachineState::named("a"), StateMachineState::named("b")],
        transitions: vec![StateTransition {
            from: "a".into(),
            to: "b".into(),
            event: Some("go".into()),
            after_ticks: None,
            variable: None,
            emit: None,
            emit_payload: None,
            set_variables: BTreeMap::new(),
        }],
    };
    let check_bad_sm = |s: &mut Scene, id: &str, sm: StateMachine| {
        s.game.state_machines.clear();
        s.game.state_machines.insert(id.into(), sm);
        assert!(s.validate().is_err(), "expected error for {id}");
    };

    check_bad_sm(&mut s, "bad id", valid_sm());
    let mut sm = valid_sm();
    sm.entity = Some("ghost".into());
    check_bad_sm(&mut s, "ghost_ent", sm);
    let mut sm = valid_sm();
    sm.states.clear();
    check_bad_sm(&mut s, "no_states", sm);
    let mut sm = valid_sm();
    sm.states[0].name = " ".into();
    check_bad_sm(&mut s, "empty_state", sm);
    let mut sm = valid_sm();
    sm.states[1].name = "a".into();
    check_bad_sm(&mut s, "dup_state", sm);
    let mut sm = valid_sm();
    sm.states[0].on_enter_emit = Some(" ".into());
    check_bad_sm(&mut s, "empty_enter_emit", sm);
    let mut sm = valid_sm();
    sm.states[0].on_enter_payload = Some(json!("x".repeat(MAX_EVENT_PAYLOAD_BYTES + 1)));
    check_bad_sm(&mut s, "big_enter_payload", sm);
    let mut sm = valid_sm();
    sm.initial = "nope".into();
    check_bad_sm(&mut s, "bad_initial", sm);
    let mut sm = valid_sm();
    sm.transitions[0].to = "nope".into();
    check_bad_sm(&mut s, "bad_to", sm);
    let mut sm = valid_sm();
    sm.transitions[0].event = None;
    check_bad_sm(&mut s, "no_cond", sm);
    let mut sm = valid_sm();
    sm.transitions[0].event = Some("".into());
    check_bad_sm(&mut s, "empty_event", sm);
    let mut sm = valid_sm();
    sm.transitions[0].after_ticks = Some(MAX_TICKS + 1);
    check_bad_sm(&mut s, "big_after", sm);
    let mut sm = valid_sm();
    sm.transitions[0].variable = Some(VariableCondition {
        name: "x".into(),
        op: "~=".into(),
        value: GameValue::Int(1),
    });
    check_bad_sm(&mut s, "bad_var_op", sm);
    let mut sm = valid_sm();
    sm.transitions[0].variable = Some(VariableCondition {
        name: "x".into(),
        op: "<".into(),
        value: GameValue::Text("abc".into()),
    });
    check_bad_sm(&mut s, "ordered_text", sm);
    let mut sm = valid_sm();
    sm.transitions[0].emit_payload = Some(json!("x".repeat(MAX_EVENT_PAYLOAD_BYTES + 1)));
    check_bad_sm(&mut s, "big_emit_payload", sm);
    let mut sm = valid_sm();
    sm.states[0].on_enter_set_variables = BTreeMap::from([("bad id".into(), GameValue::Int(1))]);
    check_bad_sm(&mut s, "bad_enter_var_id", sm);
    let mut sm = valid_sm();
    sm.states[0].on_enter_set_variables =
        BTreeMap::from([("x".into(), GameValue::Float(f64::INFINITY))]);
    check_bad_sm(&mut s, "bad_enter_var_val", sm);
    let mut sm = valid_sm();
    sm.transitions[0].emit = Some("   ".into());
    check_bad_sm(&mut s, "empty_tr_emit", sm);
    let mut sm = valid_sm();
    sm.transitions[0].set_variables = BTreeMap::from([("bad id".into(), GameValue::Int(1))]);
    check_bad_sm(&mut s, "bad_tr_var_id", sm);
    let mut sm = valid_sm();
    sm.transitions[0].set_variables = BTreeMap::from([("x".into(), GameValue::Float(f64::NAN))]);
    check_bad_sm(&mut s, "bad_tr_var_val", sm);
    let mut too_many_vars = BTreeMap::new();
    for i in 0..=MAX_GAME_VARIABLES {
        too_many_vars.insert(format!("v{i}"), GameValue::Int(0));
    }
    let mut sm = valid_sm();
    sm.states[0].on_enter_set_variables = too_many_vars.clone();
    check_bad_sm(&mut s, "too_many_enter_vars", sm);
    let mut sm = valid_sm();
    sm.transitions[0].set_variables = too_many_vars;
    check_bad_sm(&mut s, "too_many_tr_vars", sm);
    s.game.state_machines.clear();

    // Script validation edge cases.
    s.game
        .scripts
        .insert("s".into(), ScriptAsset::new("not-a-sha", 10, "wat"));
    assert!(s.validate().is_err());
    s.game.scripts.insert(
        "s".into(),
        ScriptAsset::new("0".repeat(64), MAX_SCRIPT_BYTES + 1, "wasm"),
    );
    assert!(s.validate().is_err());
    s.game
        .scripts
        .insert("s".into(), ScriptAsset::new("0".repeat(64), 10, "js"));
    assert!(s.validate().is_err());
    let mut bad_fuel = ScriptAsset::new("0".repeat(64), 10, "wasm");
    bad_fuel.fuel_limit = 0;
    s.game.scripts.insert("s".into(), bad_fuel);
    assert!(s.validate().is_err());
    s.game.scripts.clear();

    // Limit checks: MAX_STATE_MACHINES, MAX_FSM_TRANSITIONS, MAX_SCRIPTS.
    for i in 0..=formora_core::game::MAX_STATE_MACHINES {
        s.game.state_machines.insert(format!("sm{i}"), valid_sm());
    }
    assert!(s.validate().is_err());
    s.game.state_machines.clear();

    let mut many_tr = valid_sm();
    many_tr.transitions =
        vec![many_tr.transitions[0].clone(); formora_core::game::MAX_FSM_TRANSITIONS + 1];
    s.game.state_machines.insert("many".into(), many_tr);
    assert!(s.validate().is_err());
    s.game.state_machines.clear();

    for i in 0..=formora_core::game::MAX_SCRIPTS {
        s.game.scripts.insert(
            format!("sc{i}"),
            ScriptAsset::new("0".repeat(64), 10, "wasm"),
        );
    }
    assert!(s.validate().is_err());
}

#[test]
fn validates_spatial_components_input_map_and_camera_rig_references() {
    use formora_core::game::{
        CameraMode, CameraRigComponent, CharacterComponent, InputBindingCodes, InputMap,
        MAX_INPUT_BINDINGS, MAX_INPUT_CODES_PER_DEVICE, MeleeComponent, TriggerComponent,
        TriggerShape,
    };
    use formora_core::operation::{Project, Registry};
    use std::collections::BTreeMap;

    // Exercise serde defaults on CameraRigComponent, CharacterComponent, MeleeComponent.
    let rig: CameraRigComponent = serde_json::from_value(json!({"target": "crate"})).unwrap();
    assert_eq!(rig.mode, CameraMode::Follow);
    assert_eq!(rig.distance, 4.0);
    assert_eq!(rig.height, 2.0);
    assert_eq!(rig.smoothing, 0.15);
    assert_eq!(rig.clip_radius, 0.2);
    assert_eq!(rig.eye_height, 1.6);
    assert_eq!(rig.pitch_min_degrees, -89.0);
    assert_eq!(rig.pitch_max_degrees, 89.0);
    assert_eq!(rig.pitch_speed_degrees, 90.0);
    assert_eq!(rig.yaw_speed_degrees, 90.0);

    let ch: CharacterComponent =
        serde_json::from_value(json!({"radius": 0.3, "height": 1.8})).unwrap();
    assert_eq!(ch.speed, 2.0);
    let melee: MeleeComponent =
        serde_json::from_value(json!({"reach": 1.0, "half_angle_degrees": 45.0})).unwrap();
    assert_eq!(melee.height, 1.0);

    // Character validation errors.
    let mut s = scene_with_cube("crate");
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            character: Some(CharacterComponent {
                radius: 0.0,
                height: 1.8,
                speed: 2.0,
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    // Melee validation errors.
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            melee: Some(MeleeComponent {
                reach: 1.0,
                half_angle_degrees: 190.0,
                height: 1.0,
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    // Trigger validation (valid sphere + invalid box + empty on_exit).
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            trigger: Some(TriggerComponent {
                shape: TriggerShape::Sphere { radius: 1.5 },
                on_enter: "t.enter".into(),
                on_exit: Some("t.exit".into()),
                emit: None,
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_ok());

    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            trigger: Some(TriggerComponent {
                shape: TriggerShape::Box {
                    size: [0.0, 1.0, 1.0],
                },
                on_enter: "t.enter".into(),
                on_exit: None,
                emit: None,
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            trigger: Some(TriggerComponent {
                shape: TriggerShape::Sphere { radius: 1.0 },
                on_enter: "t.enter".into(),
                on_exit: Some(" ".into()),
                emit: None,
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    // CameraRig validation (valid + bad target + bad smoothing + bad pitch bounds).
    s.entities.insert(
        "cam".into(),
        Entity {
            name: "cam".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Camera {
                vertical_fov_degrees: 50.0,
                near: 0.1,
                far: 100.0,
            },
        },
    );
    s.game.components.clear();
    let mut valid_rig = rig.clone();
    valid_rig.target = "crate".into();
    s.game.components.insert(
        "cam".into(),
        EntityGameComponents {
            camera_rig: Some(valid_rig.clone()),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_ok());

    // Query referenced_by camera_rig/cam and invalid camera_rig/ghost.
    let mut reg = Registry::new();
    formora_core::operations::register(&mut reg).unwrap();
    let q = reg
        .run(
            "scene.query",
            json!({"of": "entities", "where": {"referenced_by": "camera_rig/cam"}}),
            Some(Project::of(&s)),
        )
        .unwrap();
    assert_eq!(q.result["items"][0]["id"], "crate");
    assert!(
        reg.run(
            "scene.query",
            json!({"of": "entities", "where": {"referenced_by": "camera_rig/ghost"}}),
            Some(Project::of(&s)),
        )
        .is_err()
    );

    // Invalid camera rigs.
    let mut bad_rig = valid_rig.clone();
    bad_rig.target = "ghost".into();
    s.game.components.get_mut("cam").unwrap().camera_rig = Some(bad_rig);
    assert!(s.validate().is_err());

    let mut bad_rig = valid_rig.clone();
    bad_rig.smoothing = 0.0;
    s.game.components.get_mut("cam").unwrap().camera_rig = Some(bad_rig);
    assert!(s.validate().is_err());

    let mut bad_rig = valid_rig;
    bad_rig.pitch_min_degrees = 10.0;
    bad_rig.pitch_max_degrees = 5.0;
    s.game.components.get_mut("cam").unwrap().camera_rig = Some(bad_rig);
    assert!(s.validate().is_err());

    // InputMap validation (empty, valid, too many bindings, bad name, too many codes, blank code).
    let empty_map = InputMap::default();
    assert!(empty_map.is_empty());
    s.game.components.clear();
    s.game.input_map = Some(InputMap {
        actions: BTreeMap::from([(
            "attack".into(),
            InputBindingCodes {
                keyboard: vec!["KeyJ".into()],
                mouse: vec![],
                gamepad: vec![],
            },
        )]),
        axes: BTreeMap::new(),
    });
    assert!(!s.game.input_map.as_ref().unwrap().is_empty());
    assert!(s.validate().is_ok());

    let mut too_many = BTreeMap::new();
    for i in 0..=MAX_INPUT_BINDINGS {
        too_many.insert(format!("a{i}"), InputBindingCodes::default());
    }
    s.game.input_map = Some(InputMap {
        actions: too_many,
        axes: BTreeMap::new(),
    });
    assert!(s.validate().is_err());

    s.game.input_map = Some(InputMap {
        actions: BTreeMap::from([("bad id".into(), InputBindingCodes::default())]),
        axes: BTreeMap::new(),
    });
    assert!(s.validate().is_err());

    s.game.input_map = Some(InputMap {
        actions: BTreeMap::from([(
            "a".into(),
            InputBindingCodes {
                keyboard: vec!["k".into(); MAX_INPUT_CODES_PER_DEVICE + 1],
                mouse: vec![],
                gamepad: vec![],
            },
        )]),
        axes: BTreeMap::new(),
    });
    assert!(s.validate().is_err());

    s.game.input_map = Some(InputMap {
        actions: BTreeMap::from([(
            "a".into(),
            InputBindingCodes {
                keyboard: vec![" ".into()],
                mouse: vec![],
                gamepad: vec![],
            },
        )]),
        axes: BTreeMap::new(),
    });
    assert!(s.validate().is_err());
}
