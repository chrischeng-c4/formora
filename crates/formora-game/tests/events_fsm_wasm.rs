//! Unit and integration tests for events, state machines, and sandboxed WASM scripts (#176).
use formora_core::error::Code;
use formora_core::game::{
    MAX_SCRIPT_BYTES, StateMachine, StateMachineState, StateTransition, VariableCondition,
};
use formora_core::scene::Scene;
use formora_game::events::EventFsmScriptSystem;
use formora_game::replay::InputEvent;
use formora_game::rng::DeterministicRng;
use formora_game::runtime::Runtime;
use formora_game::script::{check_script_bytes, parse_and_validate_script};
use serde_json::json;
use std::collections::BTreeMap;

fn base_scene(entity_ids: &[&str]) -> Scene {
    let mut entities = serde_json::Map::new();
    for id in entity_ids {
        entities.insert(
            (*id).to_owned(),
            json!({
                "name": id,
                "parent": null,
                "transform": {
                    "translation": [0.0, 0.0, 0.0],
                    "rotation": [0.0, 0.0, 0.0, 1.0],
                    "scale": [1.0, 1.0, 1.0]
                },
                "content": {"kind": "empty"}
            }),
        );
    }
    let doc = json!({
        "schema_version": 2,
        "revision": 0,
        "time_seconds": 0.0,
        "entities": entities,
        "materials": {},
        "doors": {}
    });
    serde_json::from_value(doc).expect("valid base scene")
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
        scene
            .game
            .scripts
            .insert("s".into(), formora_core::game::ScriptAsset::new("0".repeat(64), wasm.len(), "wat"));
        scene.game.components.entry("bot".into()).or_default().script = Some("s".into());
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
    scene
        .game
        .scripts
        .insert("s".into(), formora_core::game::ScriptAsset::new("0".repeat(64), wasm.len(), "wat"));
    scene.game.components.entry("bot".into()).or_default().script = Some("s".into());
    let mut assets = BTreeMap::new();
    assets.insert("s".into(), wasm);

    let mut rt = Runtime::from_scene(&scene, 60, 7, 10).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&scene, &assets).unwrap();
    sys.run_ticks(&mut rt, 1, &[]).unwrap();
    let snap1 = sys.snapshot();
    let mem_hash1 = snap1["scripts"]["bot"]["memory_sha256"].as_str().unwrap().to_owned();
    let glob1 = snap1["scripts"]["bot"]["globals"]["counter"].as_i64().unwrap();
    assert_eq!(glob1, 1);

    sys.run_ticks(&mut rt, 1, &[]).unwrap();
    let snap2 = sys.snapshot();
    let mem_hash2 = snap2["scripts"]["bot"]["memory_sha256"].as_str().unwrap().to_owned();
    let glob2 = snap2["scripts"]["bot"]["globals"]["counter"].as_i64().unwrap();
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
    scene
        .game
        .scripts
        .insert("s".into(), formora_core::game::ScriptAsset::new("0".repeat(64), wasm.len(), "wat"));
    scene.game.components.entry("bot".into()).or_default().script = Some("s".into());
    let mut assets = BTreeMap::new();
    assets.insert("s".into(), wasm);

    let mut rt = Runtime::from_scene(&scene, 60, 7, 10).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(&scene, &assets).unwrap();
    sys.run_ticks(&mut rt, 2, &[]).unwrap();

    let state = rt.query_state(None, 0, 10);
    assert_eq!(state.variables["hits"], formora_core::game::GameValue::Int(2));
    assert_eq!(state.variables["ratio"], formora_core::game::GameValue::Float(1.0));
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
    assert!(check.problems.iter().any(|p| p.code == "script.invalid_module"));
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
    assert!(rejected >= 950, "expected most fuzz modules rejected, got {rejected}");

    // Also test input-log emit_event with payload > 4 KiB is rejected or handled cleanly.
    let mut scene = base_scene(&["e"]);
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
