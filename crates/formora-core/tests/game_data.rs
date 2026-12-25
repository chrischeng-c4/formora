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
