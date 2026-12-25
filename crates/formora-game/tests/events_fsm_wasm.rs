//! Unit and integration tests for events, state machines, and sandboxed WASM scripts (#176).
use formora_core::error::Code;
use formora_core::game::{
    MAX_SCRIPT_BYTES, StateMachine, StateMachineState, StateTransition, VariableCondition,
};
use formora_core::scene::Scene;
use formora_game::events::EventFsmScriptSystem;
use formora_game::replay::InputEvent;
use formora_game::rng::DeterministicRng;
use formora_game::runtime::{Runtime, RuntimeSystem};
use formora_game::script::{check_script_bytes, parse_and_validate_script};
use serde_json::json;
use std::collections::BTreeMap;

fn base_scene(entity_ids: &[&str]) -> Scene {
    let mut scene = Scene::default();
    for id in entity_ids {
        scene.entities.insert(
            (*id).to_owned(),
            formora_core::scene::Entity {
                name: (*id).to_owned(),
                parent: None,
                transform: formora_core::scene::Transform::default(),
                content: formora_core::scene::EntityKind::Empty,
            },
        );
    }
    scene
}

#[test]
fn fsm_first_matching_transition_in_document_order_wins() {
    let mut scene = base_scene(&["switch"]);
    scene
        .game
        .rules
        .variables
        .insert("power".into(), formora_core::game::GameValue::Int(10));
    scene.game.state_machines.insert(
        "sm".into(),
        StateMachine {
            entity: Some("switch".into()),
            initial: "off".into(),
            states: vec![
                StateMachineState::named("off"),
                StateMachineState::named("first"),
                StateMachineState::named("second"),
            ],
            transitions: vec![
                StateTransition {
                    from: "off".into(),
                    to: "first".into(),
                    event: None,
                    after_ticks: None,
                    variable: Some(VariableCondition {
                        name: "power".into(),
                        op: ">=".into(),
                        value: formora_core::game::GameValue::Int(5),
                    }),
                    emit: None,
                    emit_payload: None,
                    set_variables: BTreeMap::new(),
                },
                StateTransition {
                    from: "off".into(),
                    to: "second".into(),
                    event: None,
                    after_ticks: None,
                    variable: Some(VariableCondition {
                        name: "power".into(),
                        op: "==".into(),
                        value: formora_core::game::GameValue::Int(10),
                    }),
                    emit: None,
                    emit_payload: None,
                    set_variables: BTreeMap::new(),
                },
            ],
        },
    );
    scene
        .game
        .components
        .entry("switch".into())
        .or_default()
        .state_machine = Some("sm".into());

    let mut rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&scene, &BTreeMap::new()).unwrap();
    assert_eq!(sys.name(), "events");
    sys.run_ticks(&mut rt, 1, &[]).unwrap();
    let snap = sys.snapshot();
    assert_eq!(snap["state_machines"]["switch"]["state"], "first");
}

#[test]
fn fsm_all_comparison_operators_work() {
    for (op, lhs, rhs, expect_match) in [
        ("==", 5, 5, true),
        ("==", 5, 6, false),
        ("!=", 5, 6, true),
        ("!=", 5, 5, false),
        ("<", 4, 5, true),
        ("<", 5, 5, false),
        ("<=", 5, 5, true),
        ("<=", 6, 5, false),
        (">", 6, 5, true),
        (">", 5, 5, false),
        (">=", 5, 5, true),
        (">=", 4, 5, false),
    ] {
        let mut scene = base_scene(&["e"]);
        scene
            .game
            .rules
            .variables
            .insert("v".into(), formora_core::game::GameValue::Int(lhs));
        scene.game.state_machines.insert(
            "sm".into(),
            StateMachine {
                entity: Some("e".into()),
                initial: "a".into(),
                states: vec![StateMachineState::named("a"), StateMachineState::named("b")],
                transitions: vec![StateTransition {
                    from: "a".into(),
                    to: "b".into(),
                    event: None,
                    after_ticks: None,
                    variable: Some(VariableCondition {
                        name: "v".into(),
                        op: op.into(),
                        value: formora_core::game::GameValue::Int(rhs),
                    }),
                    emit: None,
                    emit_payload: None,
                    set_variables: BTreeMap::new(),
                }],
            },
        );
        scene
            .game
            .components
            .entry("e".into())
            .or_default()
            .state_machine = Some("sm".into());
        let mut rt = Runtime::from_scene(&scene, 60, 1, 5).unwrap();
        let mut sys = EventFsmScriptSystem::from_scene(&scene, &BTreeMap::new()).unwrap();
        sys.run_ticks(&mut rt, 1, &[]).unwrap();
        let expected = if expect_match { "b" } else { "a" };
        assert_eq!(
            sys.snapshot()["state_machines"]["e"]["state"],
            expected,
            "op={op} lhs={lhs} rhs={rhs}"
        );
    }
}

#[test]
fn script_writing_nan_position_or_velocity_traps_with_entity_and_tick() {
    for wat_src in [
        r#"(module
          (import "formora" "set_position" (func $set_pos (param i32 f64)))
          (func (export "on_tick")
            (call $set_pos (i32.const 0) (f64.const nan)))
          (func (export "on_event")))"#,
        r#"(module
          (import "formora" "set_velocity" (func $set_vel (param i32 f64)))
          (func (export "on_tick")
            (call $set_vel (i32.const 1) (f64.const inf)))
          (func (export "on_event")))"#,
        r#"(module
          (import "formora" "set_position" (func $set_pos (param i32 f64)))
          (func (export "on_tick")
            (call $set_pos (i32.const 2) (f64.const 1e12)))
          (func (export "on_event")))"#,
    ] {
        let wasm = parse_and_validate_script(wat_src.as_bytes(), "wat")
            .unwrap()
            .wasm_bytes;
        let mut scene = base_scene(&["bot"]);
        scene.game.scripts.insert(
            "s".into(),
            formora_core::game::ScriptAsset::new("0".repeat(64), wasm.len(), "wat"),
        );
        scene
            .game
            .components
            .entry("bot".into())
            .or_default()
            .script = Some("s".into());
        let mut assets = BTreeMap::new();
        assets.insert("s".into(), wasm);
        let mut rt = Runtime::from_scene(&scene, 60, 1, 5).unwrap();
        let mut sys = EventFsmScriptSystem::from_scene(&scene, &assets).unwrap();
        let err = sys.run_ticks(&mut rt, 1, &[]).expect_err("must trap");
        assert_eq!(err.code, Code::ScriptTrap, "{err}");
        let details = err.details.expect("error details");
        assert_eq!(details["entity"], "bot");
        assert_eq!(details["tick"], 0);
    }
}

#[test]
fn script_memory_and_globals_participate_in_state_sha256() {
    let wat_src = r#"(module
      (memory (export "memory") 1)
      (global $g (export "counter") (mut i32) (i32.const 0))
      (func (export "on_tick")
        (global.set $g (i32.add (global.get $g) (i32.const 1)))
        (i32.store (i32.const 0) (global.get $g)))
      (func (export "on_event")))"#;
    let wasm = parse_and_validate_script(wat_src.as_bytes(), "wat")
        .unwrap()
        .wasm_bytes;
    let mut scene = base_scene(&["bot"]);
    scene.game.scripts.insert(
        "s".into(),
        formora_core::game::ScriptAsset::new("0".repeat(64), wasm.len(), "wat"),
    );
    scene
        .game
        .components
        .entry("bot".into())
        .or_default()
        .script = Some("s".into());
    let mut assets = BTreeMap::new();
    assets.insert("s".into(), wasm);

    let mut rt = Runtime::from_scene(&scene, 60, 7, 10).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&scene, &assets).unwrap();
    sys.run_ticks(&mut rt, 1, &[]).unwrap();
    let snap1 = sys.snapshot();
    let mem_hash1 = snap1["scripts"]["bot"]["memory_sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let glob1 = snap1["scripts"]["bot"]["globals"]["counter"]
        .as_i64()
        .unwrap();
    assert_eq!(glob1, 1);

    sys.run_ticks(&mut rt, 1, &[]).unwrap();
    let snap2 = sys.snapshot();
    let mem_hash2 = snap2["scripts"]["bot"]["memory_sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let glob2 = snap2["scripts"]["bot"]["globals"]["counter"]
        .as_i64()
        .unwrap();
    assert_eq!(glob2, 2);
    assert_ne!(mem_hash1, mem_hash2);
}

#[test]
fn script_host_abi_variables_events_and_log() {
    let wat_src = r#"(module
      (import "formora" "get_var_i64" (func $get_i64 (param i32 i32) (result i64)))
      (import "formora" "set_var_i64" (func $set_i64 (param i32 i32 i64)))
      (import "formora" "get_var_f64" (func $get_f64 (param i32 i32) (result f64)))
      (import "formora" "set_var_f64" (func $set_f64 (param i32 i32 f64)))
      (import "formora" "get_velocity" (func $get_vel (param i32) (result f64)))
      (import "formora" "set_velocity" (func $set_vel (param i32 f64)))
      (import "formora" "emit_event" (func $emit (param i32 i32 i32 i32)))
      (import "formora" "event_name_len" (func $ev_name_len (result i32)))
      (import "formora" "event_name_copy" (func $ev_name_copy (param i32 i32) (result i32)))
      (import "formora" "event_payload_len" (func $ev_pl_len (result i32)))
      (import "formora" "event_payload_copy" (func $ev_pl_copy (param i32 i32) (result i32)))
      (import "formora" "rng_next_u64" (func $rng_u64 (result i64)))
      (import "formora" "log" (func $log (param i32 i32)))
      (memory (export "memory") 1)
      (data (i32.const 0) "hits")
      (data (i32.const 16) "ratio")
      (data (i32.const 32) "hello")
      (data (i32.const 48) "ticked")
      (data (i32.const 64) "{\"ok\":true}")
      (func (export "on_tick")
        (call $set_i64 (i32.const 0) (i32.const 4) (i64.add (call $get_i64 (i32.const 0) (i32.const 4)) (i64.const 1)))
        (call $set_f64 (i32.const 16) (i32.const 5) (f64.add (call $get_f64 (i32.const 16) (i32.const 5)) (f64.const 0.5)))
        (call $set_vel (i32.const 0) (f64.add (call $get_vel (i32.const 0)) (f64.const 1.0)))
        (drop (call $rng_u64))
        (call $log (i32.const 32) (i32.const 5))
        (call $emit (i32.const 48) (i32.const 6) (i32.const 64) (i32.const 11)))
      (func (export "on_event")
        (drop (call $ev_name_copy (i32.const 256) (call $ev_name_len)))
        (drop (call $ev_pl_copy (i32.const 512) (call $ev_pl_len)))))"#;
    let wasm = parse_and_validate_script(wat_src.as_bytes(), "wat")
        .unwrap()
        .wasm_bytes;
    let mut scene = base_scene(&["bot"]);
    scene.game.scripts.insert(
        "s".into(),
        formora_core::game::ScriptAsset::new("0".repeat(64), wasm.len(), "wat"),
    );
    scene
        .game
        .components
        .entry("bot".into())
        .or_default()
        .script = Some("s".into());
    let mut assets = BTreeMap::new();
    assets.insert("s".into(), wasm);

    let mut rt = Runtime::from_scene(&scene, 60, 7, 10).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&scene, &assets).unwrap();
    sys.run_ticks(&mut rt, 2, &[]).unwrap();

    let state = rt.query_state(None, 0, 10);
    assert_eq!(
        state.variables["hits"],
        formora_core::game::GameValue::Int(2)
    );
    assert_eq!(
        state.variables["ratio"],
        formora_core::game::GameValue::Float(1.0)
    );
    assert_eq!(sys.events().len(), 2);
    assert_eq!(sys.events()[0].name, "ticked");
    assert_eq!(sys.events()[0].payload, json!({"ok": true}));
    assert_eq!(sys.logs().len(), 2);
    assert_eq!(sys.logs()[0].message, "hello");
}

#[test]
fn script_size_limit_and_missing_exports() {
    let too_big = vec![0u8; MAX_SCRIPT_BYTES + 1];
    let err = parse_and_validate_script(&too_big, "wasm").expect_err("too big");
    assert_eq!(err.code, Code::ScriptTooLarge);

    let missing_exports = b"(module (func (export \"on_tick\")))";
    let err = parse_and_validate_script(missing_exports, "wat").expect_err("missing on_event");
    assert_eq!(err.code, Code::ScriptInvalidModule);

    let check = check_script_bytes(missing_exports, "wat");
    assert!(!check.passed);
    assert!(
        check
            .problems
            .iter()
            .any(|p| p.code == "script.invalid_module")
    );
}

#[test]
fn fuzz_1000_random_and_truncated_modules_never_panic() {
    let valid_wat = br#"(module
      (import "formora" "get_tick" (func $tick (result i64)))
      (memory (export "memory") 1)
      (func (export "on_tick") (drop (call $tick)))
      (func (export "on_event")))"#;
    let valid_wasm = parse_and_validate_script(valid_wat, "wat")
        .unwrap()
        .wasm_bytes;

    let mut rng = DeterministicRng::for_tick(0xF022_1760, "fuzz", "wasm", 0);
    let mut rejected = 0usize;
    for i in 0..1000_u64 {
        let bytes = match i % 4 {
            0 => {
                // Truncated valid WASM binary.
                let len = (rng.next_u64() as usize) % valid_wasm.len();
                valid_wasm[..len].to_vec()
            }
            1 => {
                // Mutated valid WASM binary.
                let mut mutated = valid_wasm.clone();
                let flips = 1 + ((rng.next_u64() as usize) % 6);
                for _ in 0..flips {
                    let idx = (rng.next_u64() as usize) % mutated.len();
                    mutated[idx] ^= 1u8.wrapping_add((rng.next_u64() as u8) % 255);
                }
                mutated
            }
            2 => {
                // Pure random bytes (sometimes prefixed with \0asm).
                let len = (rng.next_u64() as usize) % 128;
                let mut buf = Vec::with_capacity(len);
                if i % 8 == 2 {
                    buf.extend_from_slice(b"\0asm");
                }
                while buf.len() < len {
                    buf.push(rng.next_u64() as u8);
                }
                buf
            }
            _ => {
                // Random WAT-ish text.
                let len = (rng.next_u64() as usize) % 96;
                let alphabet = b"()abcdefghijklmnopqrstuvwxyz0123456789 \n\";_$";
                let mut buf = Vec::with_capacity(len);
                for _ in 0..len {
                    buf.push(alphabet[(rng.next_u64() as usize) % alphabet.len()]);
                }
                buf
            }
        };

        let check = check_script_bytes(&bytes, if i % 4 == 3 { "wat" } else { "wasm" });
        if !check.passed {
            assert!(
                !check.problems.is_empty(),
                "failed check {i} must report at least one problem code"
            );
            for p in &check.problems {
                assert!(
                    Code::from_name(&p.code).is_some(),
                    "unknown error code {} in fuzz case {i}",
                    p.code
                );
            }
            rejected += 1;
        }
    }
    assert!(
        rejected >= 950,
        "expected most fuzz modules rejected, got {rejected}"
    );

    // Also test input-log emit_event with payload > 4 KiB is rejected or handled cleanly.
    let scene = base_scene(&["e"]);
    let mut rt = Runtime::from_scene(&scene, 60, 1, 5).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&scene, &BTreeMap::new()).unwrap();
    let huge = "x".repeat(5000);
    let err = sys
        .run_ticks(
            &mut rt,
            1,
            &[InputEvent {
                tick: 0,
                action: "emit_event".into(),
                entity: Some("e".into()),
                value: Some(json!({"name": "big", "payload": huge})),
            }],
        )
        .expect_err("payload > 4 KiB must fail");
    assert_eq!(err.code, Code::LimitExceeded);
}

#[test]
fn fsm_variables_restore_and_event_error_branches() {
    let mut scene = base_scene(&["e"]);
    scene
        .game
        .rules
        .variables
        .insert("ready".into(), formora_core::game::GameValue::Bool(false));
    scene.game.state_machines.insert(
        "sm".into(),
        StateMachine {
            entity: Some("e".into()),
            initial: "a".into(),
            states: vec![
                StateMachineState::named("a"),
                StateMachineState {
                    name: "b".into(),
                    on_enter_emit: Some("entered".into()),
                    on_enter_payload: None,
                    on_enter_set_variables: BTreeMap::from([(
                        "entered_flag".into(),
                        formora_core::game::GameValue::Int(1),
                    )]),
                },
            ],
            transitions: vec![StateTransition {
                from: "a".into(),
                to: "b".into(),
                event: None,
                after_ticks: Some(2),
                variable: Some(VariableCondition {
                    name: "ready".into(),
                    op: "==".into(),
                    value: formora_core::game::GameValue::Bool(true),
                }),
                emit: None,
                emit_payload: None,
                set_variables: BTreeMap::from([(
                    "trans_flag".into(),
                    formora_core::game::GameValue::Int(2),
                )]),
            }],
        },
    );
    scene
        .game
        .components
        .entry("e".into())
        .or_default()
        .state_machine = Some("sm".into());

    let mut rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&scene, &BTreeMap::new()).unwrap();
    assert_eq!(sys.name(), "events");
    // Tick 0: after_ticks not yet met.
    sys.run_ticks(&mut rt, 1, &[]).unwrap();
    assert_eq!(sys.snapshot()["state_machines"]["e"]["state"], "a");
    // Tick 1: after_ticks met, variable still false.
    sys.run_ticks(&mut rt, 1, &[]).unwrap();
    assert_eq!(sys.snapshot()["state_machines"]["e"]["state"], "a");
    // Set ready=true via input log; tick 2 transitions and writes both variable maps.
    sys.run_ticks(
        &mut rt,
        1,
        &[InputEvent {
            tick: 2,
            action: "set_variable".into(),
            entity: None,
            value: Some(json!({"name": "ready", "value": true})),
        }],
    )
    .unwrap();
    assert_eq!(sys.snapshot()["state_machines"]["e"]["state"], "b");
    let st = rt.query_state(None, 0, 10);
    assert_eq!(
        st.variables["trans_flag"],
        formora_core::game::GameValue::Int(2)
    );
    assert_eq!(
        st.variables["entered_flag"],
        formora_core::game::GameValue::Int(1)
    );

    // restore() restores FSM state and ticks_in_state.
    sys.restore(&json!({"state_machines": {"e": {"state": "a", "ticks_in_state": 9}}}))
        .unwrap();
    assert_eq!(sys.snapshot()["state_machines"]["e"]["state"], "a");
    assert_eq!(sys.snapshot()["state_machines"]["e"]["ticks_in_state"], 9);

    // run_ticks rejects > MAX_TICKS.
    assert_eq!(
        sys.run_ticks(&mut rt, formora_core::game::MAX_TICKS + 1, &[])
            .unwrap_err()
            .code,
        Code::PlayTickLimit
    );

    // emit_event input validation errors.
    for bad_val in [
        None,
        Some(json!(123)),
        Some(json!({})),
        Some(json!({"name": " "})),
    ] {
        let mut rt2 = Runtime::from_scene(&scene, 60, 1, 5).unwrap();
        let mut sys2 = EventFsmScriptSystem::from_scene(&scene, &BTreeMap::new()).unwrap();
        let err = sys2
            .run_ticks(
                &mut rt2,
                1,
                &[InputEvent {
                    tick: 0,
                    action: "emit_event".into(),
                    entity: Some("e".into()),
                    value: bad_val,
                }],
            )
            .expect_err("bad emit_event");
        assert_eq!(err.code, Code::InputInvalid);
    }

    // Past-tick input skipped & ended stops run_ticks.
    scene.game.rules.end_conditions.insert(
        "stop".into(),
        formora_core::game::EndCondition::MaxTicks {
            ticks: 1,
            outcome: "done".into(),
        },
    );
    let mut rt3 = Runtime::from_scene(&scene, 60, 1, 5).unwrap();
    let mut sys3 = EventFsmScriptSystem::from_scene(&scene, &BTreeMap::new()).unwrap();
    sys3.run_ticks(
        &mut rt3,
        5,
        &[InputEvent {
            tick: 0,
            action: "noop".into(),
            entity: None,
            value: None,
        }],
    )
    .unwrap();
    assert_eq!(rt3.completed_ticks(), 1);
    let mut rt4 = Runtime::from_scene(&scene, 60, 1, 5).unwrap();
    sys3.run_ticks(
        &mut rt4,
        1,
        &[InputEvent {
            tick: 0,
            action: "noop".into(),
            entity: None,
            value: None,
        }],
    )
    .unwrap();

    // Missing SM / script / bytes in from_scene.
    let mut bad_sm_scene = base_scene(&["e"]);
    bad_sm_scene
        .game
        .components
        .entry("e".into())
        .or_default()
        .state_machine = Some("missing".into());
    assert!(EventFsmScriptSystem::from_scene(&bad_sm_scene, &BTreeMap::new()).is_err());

    let mut bad_sc_scene = base_scene(&["e"]);
    bad_sc_scene
        .game
        .components
        .entry("e".into())
        .or_default()
        .script = Some("missing".into());
    assert!(EventFsmScriptSystem::from_scene(&bad_sc_scene, &BTreeMap::new()).is_err());

    bad_sc_scene.game.scripts.insert(
        "missing".into(),
        formora_core::game::ScriptAsset::new("0".repeat(64), 10, "wasm"),
    );
    assert!(EventFsmScriptSystem::from_scene(&bad_sc_scene, &BTreeMap::new()).is_err());

    // Event transition combined with after_ticks / variable conditions, plus past-tick skip
    // and oversized FSM emit_payload hitting record_event LimitExceeded.
    let mut comb = base_scene(&["e"]);
    comb.game.state_machines.insert(
        "sm".into(),
        StateMachine {
            entity: Some("e".into()),
            initial: "a".into(),
            states: vec![StateMachineState::named("a"), StateMachineState::named("b")],
            transitions: vec![
                StateTransition {
                    from: "a".into(),
                    to: "b".into(),
                    event: Some("go".into()),
                    after_ticks: Some(5),
                    variable: None,
                    emit: None,
                    emit_payload: None,
                    set_variables: BTreeMap::new(),
                },
                StateTransition {
                    from: "a".into(),
                    to: "b".into(),
                    event: Some("go2".into()),
                    after_ticks: None,
                    variable: Some(VariableCondition {
                        name: "flag".into(),
                        op: "==".into(),
                        value: formora_core::game::GameValue::Bool(true),
                    }),
                    emit: None,
                    emit_payload: None,
                    set_variables: BTreeMap::new(),
                },
                StateTransition {
                    from: "a".into(),
                    to: "b".into(),
                    event: Some("big".into()),
                    after_ticks: None,
                    variable: None,
                    emit: Some("out".into()),
                    emit_payload: Some(json!("x".repeat(5000))),
                    set_variables: BTreeMap::new(),
                },
            ],
        },
    );
    comb.game
        .components
        .entry("e".into())
        .or_default()
        .state_machine = Some("sm".into());
    let mut crt = Runtime::from_scene(&comb, 60, 1, 10).unwrap();
    let mut csys = EventFsmScriptSystem::from_scene(&comb, &BTreeMap::new()).unwrap();
    csys.run_ticks(
        &mut crt,
        1,
        &[InputEvent {
            tick: 0,
            action: "emit_event".into(),
            entity: Some("e".into()),
            value: Some(json!({"name": "go"})),
        }],
    )
    .unwrap();
    assert_eq!(csys.snapshot()["state_machines"]["e"]["state"], "a");
    // Pass a stale tick 0 event while crt is at tick 1 to cover cursor skip.
    csys.run_ticks(
        &mut crt,
        1,
        &[
            InputEvent {
                tick: 0,
                action: "noop".into(),
                entity: None,
                value: None,
            },
            InputEvent {
                tick: 1,
                action: "emit_event".into(),
                entity: Some("e".into()),
                value: Some(json!({"name": "go2"})),
            },
        ],
    )
    .unwrap();
    assert_eq!(csys.snapshot()["state_machines"]["e"]["state"], "a");
    let err = csys
        .run_ticks(
            &mut crt,
            1,
            &[InputEvent {
                tick: 2,
                action: "emit_event".into(),
                entity: Some("e".into()),
                value: Some(json!({"name": "big"})),
            }],
        )
        .expect_err("oversized FSM emit_payload");
    assert_eq!(err.code, Code::LimitExceeded);
}

#[test]
fn script_validation_and_host_abi_error_branches() {
    use formora_game::script::{ScriptInstance, make_engine};

    // Wrong import signature, non-func import, wrong export signatures, memory min > 256 pages.
    for (wat, expected_code) in [
        (
            r#"(module (import "formora" "get_position" (func (result i32))) (func (export "on_tick")) (func (export "on_event")))"#,
            "script.forbidden_import",
        ),
        (
            r#"(module (import "formora" "unknown_fn" (func)) (func (export "on_tick")) (func (export "on_event")))"#,
            "script.forbidden_import",
        ),
        (
            r#"(module (import "formora" "get_position" (memory 1)) (func (export "on_tick")) (func (export "on_event")))"#,
            "script.forbidden_import",
        ),
        (
            r#"(module (func (export "on_tick") (param i32)) (func (export "on_event")))"#,
            "script.invalid_module",
        ),
        (
            r#"(module (func (export "on_tick")) (func (export "on_event") (result i32) (i32.const 0)))"#,
            "script.invalid_module",
        ),
        (
            r#"(module (memory (export "memory") 272) (func (export "on_tick")) (func (export "on_event")))"#,
            "script.memory_limit",
        ),
    ] {
        let chk = check_script_bytes(wat.as_bytes(), "wat");
        assert!(!chk.passed, "{wat}");
        assert!(
            chk.problems.iter().any(|p| p.code == expected_code),
            "expected {expected_code}, got {:?}",
            chk.problems
        );
    }

    // fuel_limit == 0 fails instantiate.
    let noop = parse_and_validate_script(
        br#"(module (func (export "on_tick")) (func (export "on_event")))"#,
        "wat",
    )
    .unwrap()
    .wasm_bytes;
    let engine = make_engine();
    assert!(ScriptInstance::instantiate(&engine, "e".into(), &noop, 0).is_err());

    // Start section trapping during instantiation attributes entity & tick 0.
    let bad_start = parse_and_validate_script(
        br#"(module (func $init (unreachable)) (start $init) (func (export "on_tick")) (func (export "on_event")))"#,
        "wat",
    )
    .unwrap()
    .wasm_bytes;
    let start_err = ScriptInstance::instantiate(&engine, "bot".into(), &bad_start, 1000)
        .err()
        .expect("start trap");
    assert_eq!(start_err.code, Code::ScriptTrap);
    assert_eq!(start_err.details.unwrap()["entity"], "bot");

    // Start section instantiating memory > 16 MiB fails with ScriptMemoryLimit.
    let bad_mem_start = parse_and_validate_script(
        br#"(module (memory 272) (func (export "on_tick")) (func (export "on_event")))"#,
        "wat",
    )
    .unwrap()
    .wasm_bytes;
    let mem_err = ScriptInstance::instantiate(&engine, "bot".into(), &bad_mem_start, 1000)
        .err()
        .expect("unexported memory > 16 MiB");
    assert_eq!(mem_err.code, Code::ScriptMemoryLimit);

    // Host ABI trap cases.
    for wat in [
        r#"(module (import "formora" "log" (func $log (param i32 i32))) (memory (export "memory") 1) (func (export "on_tick") (call $log (i32.const -1) (i32.const 1))) (func (export "on_event")))"#,
        r#"(module (import "formora" "log" (func $log (param i32 i32))) (memory (export "memory") 1) (func (export "on_tick") (call $log (i32.const 0) (i32.const 9999))) (func (export "on_event")))"#,
        r#"(module (import "formora" "log" (func $log (param i32 i32))) (func (export "on_tick") (call $log (i32.const 0) (i32.const 1))) (func (export "on_event")))"#,
        r#"(module (import "formora" "log" (func $log (param i32 i32))) (memory (export "memory") 1) (func (export "on_tick") (call $log (i32.const 2147483647) (i32.const 10))) (func (export "on_event")))"#,
        r#"(module (import "formora" "log" (func $log (param i32 i32))) (memory (export "memory") 1) (func (export "on_tick") (call $log (i32.const 65534) (i32.const 10))) (func (export "on_event")))"#,
        r#"(module (import "formora" "event_name_copy" (func $c (param i32 i32) (result i32))) (memory (export "memory") 1) (func (export "on_tick") (drop (call $c (i32.const -1) (i32.const 1)))) (func (export "on_event")))"#,
        r#"(module (import "formora" "event_name_copy" (func $c (param i32 i32) (result i32))) (func (export "on_tick")) (func (export "on_event") (drop (call $c (i32.const 0) (i32.const 1)))))"#,
        r#"(module (import "formora" "event_name_copy" (func $c (param i32 i32) (result i32))) (memory (export "memory") 1) (func (export "on_tick")) (func (export "on_event") (drop (call $c (i32.const 65535) (i32.const 10)))))"#,
        r#"(module (import "formora" "get_position" (func $gp (param i32) (result f64))) (func (export "on_tick") (drop (call $gp (i32.const 9)))) (func (export "on_event")))"#,
        r#"(module (import "formora" "set_var_f64" (func $sv (param i32 i32 f64))) (memory (export "memory") 1) (data (i32.const 0) "bad name") (func (export "on_tick") (call $sv (i32.const 0) (i32.const 8) (f64.const 1.0))) (func (export "on_event")))"#,
        r#"(module (import "formora" "set_var_i64" (func $sv (param i32 i32 i64))) (memory (export "memory") 1) (data (i32.const 0) "bad name") (func (export "on_tick") (call $sv (i32.const 0) (i32.const 8) (i64.const 1))) (func (export "on_event")))"#,
        r#"(module (import "formora" "emit_event" (func $em (param i32 i32 i32 i32))) (memory (export "memory") 1) (func (export "on_tick") (call $em (i32.const 0) (i32.const 0) (i32.const 0) (i32.const 0))) (func (export "on_event")))"#,
        r#"(module (import "formora" "emit_event" (func $em (param i32 i32 i32 i32))) (memory (export "memory") 1) (data (i32.const 0) "ev") (data (i32.const 16) "{bad") (func (export "on_tick") (call $em (i32.const 0) (i32.const 2) (i32.const 16) (i32.const 4))) (func (export "on_event")))"#,
        r#"(module (table 1 funcref) (func (export "on_tick") (drop (table.grow (ref.null func) (i32.const 20000)))) (func (export "on_event")))"#,
    ] {
        let wasm = parse_and_validate_script(wat.as_bytes(), "wat")
            .unwrap()
            .wasm_bytes;
        let mut scene = base_scene(&["bot"]);
        scene.game.scripts.insert(
            "s".into(),
            formora_core::game::ScriptAsset::new("0".repeat(64), wasm.len(), "wat"),
        );
        scene
            .game
            .components
            .entry("bot".into())
            .or_default()
            .script = Some("s".into());
        let assets = BTreeMap::from([("s".into(), wasm)]);
        let mut rt = Runtime::from_scene(&scene, 60, 1, 5).unwrap();
        let mut sys = EventFsmScriptSystem::from_scene(&scene, &assets).unwrap();
        let err = sys
            .run_ticks(
                &mut rt,
                1,
                &[InputEvent {
                    tick: 0,
                    action: "emit_event".into(),
                    entity: Some("bot".into()),
                    value: Some(json!({"name": "ping"})),
                }],
            )
            .expect_err(wat);
        assert_eq!(err.code, Code::ScriptTrap, "wat={wat} err={err}");
    }

    // Exported globals of i64, f32 (finite + NaN), f64 (finite + NaN), plus get_var_i64 on Bool/Float.
    let wat = r#"(module
      (import "formora" "get_var_i64" (func $get_i64 (param i32 i32) (result i64)))
      (import "formora" "event_name_copy" (func $c (param i32 i32) (result i32)))
      (memory (export "memory") 1)
      (data (i32.const 0) "b")
      (data (i32.const 4) "f")
      (global (export "gi64") (mut i64) (i64.const 7))
      (global (export "gf32") (mut f32) (f32.const 1.5))
      (global (export "gf32_nan") f32 (f32.const nan))
      (global (export "gf64") (mut f64) (f64.const 2.5))
      (global (export "gf64_nan") f64 (f64.const nan))
      (global (export "gref") funcref (ref.null func))
      (func (export "on_tick")
        (drop (call $get_i64 (i32.const 0) (i32.const 1)))
        (drop (call $get_i64 (i32.const 4) (i32.const 1)))
        (drop (call $c (i32.const 16) (i32.const 0))))
      (func (export "on_event") (unreachable)))"#;
    let wasm = parse_and_validate_script(wat.as_bytes(), "wat")
        .unwrap()
        .wasm_bytes;
    let mut scene = base_scene(&["bot"]);
    scene
        .game
        .rules
        .variables
        .insert("b".into(), formora_core::game::GameValue::Bool(true));
    scene
        .game
        .rules
        .variables
        .insert("f".into(), formora_core::game::GameValue::Float(3.9));
    scene.game.scripts.insert(
        "s".into(),
        formora_core::game::ScriptAsset::new("0".repeat(64), wasm.len(), "wat"),
    );
    scene
        .game
        .components
        .entry("bot".into())
        .or_default()
        .script = Some("s".into());
    let assets = BTreeMap::from([("s".into(), wasm)]);
    let mut rt = Runtime::from_scene(&scene, 60, 1, 5).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&scene, &assets).unwrap();
    sys.run_ticks(&mut rt, 1, &[]).unwrap();
    let snap = sys.snapshot();
    assert_eq!(snap["scripts"]["bot"]["globals"]["gi64"], 7);
    assert_eq!(snap["scripts"]["bot"]["globals"]["gf32"], 1.5);
    assert_eq!(snap["scripts"]["bot"]["globals"]["gf64"], 2.5);
    assert!(
        snap["scripts"]["bot"]["globals"]["gf32_nan"]
            .as_str()
            .unwrap()
            .starts_with("f32:0x")
    );
    assert!(
        snap["scripts"]["bot"]["globals"]["gf64_nan"]
            .as_str()
            .unwrap()
            .starts_with("f64:0x")
    );
    assert_eq!(
        snap["scripts"]["bot"]["globals"]["gref"],
        serde_json::Value::Null
    );

    // Hit MAX_GAME_VARIABLES limit via set_var_f64 and set_var_i64.
    for wat in [
        r#"(module (import "formora" "set_var_f64" (func $sv (param i32 i32 f64))) (memory (export "memory") 1) (data (i32.const 0) "overflow") (func (export "on_tick") (call $sv (i32.const 0) (i32.const 8) (f64.const 1.0))) (func (export "on_event")))"#,
        r#"(module (import "formora" "set_var_i64" (func $sv (param i32 i32 i64))) (memory (export "memory") 1) (data (i32.const 0) "overflow") (func (export "on_tick") (call $sv (i32.const 0) (i32.const 8) (i64.const 1))) (func (export "on_event")))"#,
    ] {
        let w = parse_and_validate_script(wat.as_bytes(), "wat")
            .unwrap()
            .wasm_bytes;
        let mut sc = base_scene(&["bot"]);
        for i in 0..formora_core::game::MAX_GAME_VARIABLES {
            sc.game
                .rules
                .variables
                .insert(format!("v{i}"), formora_core::game::GameValue::Int(0));
        }
        sc.game.scripts.insert(
            "s".into(),
            formora_core::game::ScriptAsset::new("0".repeat(64), w.len(), "wat"),
        );
        sc.game.components.entry("bot".into()).or_default().script = Some("s".into());
        let assets = BTreeMap::from([("s".into(), w)]);
        let mut rt_v = Runtime::from_scene(&sc, 60, 1, 5).unwrap();
        let mut sys_v = EventFsmScriptSystem::from_scene(&sc, &assets).unwrap();
        assert_eq!(
            sys_v.run_ticks(&mut rt_v, 1, &[]).unwrap_err().code,
            Code::ScriptTrap
        );
    }
    // Trigger unreachable in on_event.
    let err = sys
        .run_ticks(
            &mut rt,
            1,
            &[InputEvent {
                tick: 1,
                action: "emit_event".into(),
                entity: Some("bot".into()),
                value: Some(json!({"name": "boom"})),
            }],
        )
        .expect_err("on_event unreachable");
    assert_eq!(err.code, Code::ScriptTrap);
}

#[test]
fn review_137_unexported_memory_event_flood_and_tick0_snapshot() {
    // 1. Unexported oversized (memory 272) must fail check_script_bytes AND parse_and_validate_script.
    let priv_mem = br#"(module (memory 272) (func (export "on_tick")) (func (export "on_event")))"#;
    let chk = check_script_bytes(priv_mem, "wat");
    assert!(!chk.passed, "unexported 272-page memory must fail check");
    assert!(
        chk.problems.iter().any(|p| p.code == "script.memory_limit"),
        "{:?}",
        chk.problems
    );
    let err = parse_and_validate_script(priv_mem, "wat").unwrap_err();
    assert_eq!(err.code, Code::ScriptMemoryLimit);

    // 2. Malicious script emitting 1,000 events in one on_tick stays bounded and returns
    //    event.cascade_limit with processed == 64.
    let flood_wat = br#"(module
      (import "formora" "emit_event" (func $emit (param i32 i32 i32 i32)))
      (memory (export "memory") 1)
      (data (i32.const 0) "flood")
      (func (export "on_tick")
        (local $i i32)
        (loop $l
          (call $emit (i32.const 0) (i32.const 5) (i32.const 0) (i32.const 0))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $l (i32.lt_u (local.get $i) (i32.const 1000)))))
      (func (export "on_event")))"#;
    let flood_wasm = parse_and_validate_script(flood_wat, "wat")
        .unwrap()
        .wasm_bytes;
    let mut sc = base_scene(&["bot"]);
    sc.game.scripts.insert(
        "flood".into(),
        formora_core::game::ScriptAsset::new("0".repeat(64), flood_wasm.len(), "wat"),
    );
    sc.game.components.entry("bot".into()).or_default().script = Some("flood".into());
    let assets = BTreeMap::from([("flood".into(), flood_wasm)]);
    let mut rt = Runtime::from_scene(&sc, 60, 1, 5).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&sc, &assets).unwrap();
    let flood_err = sys.run_ticks(&mut rt, 1, &[]).expect_err("must hit cascade limit");
    assert_eq!(flood_err.code, Code::EventCascadeLimit);
    assert_eq!(flood_err.details.unwrap()["processed"], 64);

    // 3. Zero-tick run_ticks still populates initial state_machines & scripts snapshots.
    let mut sc0 = base_scene(&["door", "bot"]);
    sc0.game.state_machines.insert(
        "sm".into(),
        StateMachine {
            entity: Some("door".into()),
            initial: "closed".into(),
            states: vec![StateMachineState::named("closed")],
            transitions: vec![],
        },
    );
    sc0.game
        .components
        .entry("door".into())
        .or_default()
        .state_machine = Some("sm".into());
    let noop_wasm = parse_and_validate_script(
        br#"(module (memory (export "memory") 1) (global (export "g") (mut i32) (i32.const 42)) (func (export "on_tick")) (func (export "on_event")))"#,
        "wat",
    )
    .unwrap()
    .wasm_bytes;
    sc0.game.scripts.insert(
        "s".into(),
        formora_core::game::ScriptAsset::new("0".repeat(64), noop_wasm.len(), "wat"),
    );
    sc0.game.components.entry("bot".into()).or_default().script = Some("s".into());
    let assets0 = BTreeMap::from([("s".into(), noop_wasm)]);
    let mut rt0 = Runtime::from_scene(&sc0, 60, 7, 0).unwrap();
    let mut sys0 = EventFsmScriptSystem::from_scene(&sc0, &assets0).unwrap();
    sys0.run_ticks(&mut rt0, 0, &[]).unwrap();
    let st0 = rt0.query_state(None, 0, 10);
    assert_eq!(st0.systems["state_machines"]["door"]["state"], "closed");
    assert_eq!(st0.systems["scripts"]["bot"]["globals"]["g"], 42);
}
