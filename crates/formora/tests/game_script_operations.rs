//! End-to-end CLI tests for #176: `state_machine.set`, `script.add`, `script.check`,
//! `play.events`, and all 7 acceptance criteria.
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_formora");
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-game-176-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ws = Self(dir);
        let init = ws.run(&["project", "init", "--project", "course.formora"]);
        assert_eq!(init.0, 0, "project init failed: {}", init.1);
        ws
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn write_file(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.path(rel), bytes).unwrap();
    }

    fn write_json(&self, rel: &str, value: &Value) {
        self.write_file(rel, serde_json::to_vec_pretty(value).unwrap());
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .output()
            .expect("run formora");
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
        let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json (exit {code}): {e}\nstdout: {stdout}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, json)
    }

    fn op(&self, name: &str, input: Value) -> Value {
        let s = input.to_string();
        let (code, value) = self.run(&[
            "ops",
            "run",
            name,
            "--project",
            "course.formora",
            "--input",
            &s,
        ]);
        assert_eq!(code, 0, "{name} failed: {value}");
        assert_eq!(value["ok"], true, "{name}: {value}");
        value
    }

    fn op_err(&self, name: &str, input: Value, expected_code: &str) -> Value {
        let s = input.to_string();
        let (code, value) = self.run(&[
            "ops",
            "run",
            name,
            "--project",
            "course.formora",
            "--input",
            &s,
        ]);
        assert_eq!(code, 1, "{name} expected exit 1, got {code}: {value}");
        assert_eq!(value["ok"], false, "{name}: {value}");
        assert_eq!(
            value["error"]["code"], expected_code,
            "{name} expected {expected_code}: {value}"
        );
        value
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_entity(ws: &Workspace, id: &str) {
    ws.op(
        "scene.create",
        json!({"id": id, "kind": "cube", "size": [1, 1, 1], "translation": [0, 0, 0]}),
    );
}

#[test]
fn state_machine_closed_closing_open_timer_29_vs_30_ticks() {
    let ws = Workspace::new();
    create_entity(&ws, "door");
    ws.write_json(
        "door_sm.json",
        &json!({
            "id": "door_sm",
            "entity": "door",
            "initial": "closed",
            "states": [
                {"name": "closed"},
                {"name": "closing", "on_enter_emit": "door.closing"},
                {"name": "open", "on_enter_emit": "door.opened"}
            ],
            "transitions": [
                {"from": "closed", "to": "closing", "event": "door.trigger"},
                {"from": "closing", "to": "open", "after_ticks": 30}
            ]
        }),
    );

    let (exit, set) = ws.run(&[
        "state-machine",
        "set",
        "--project",
        "course.formora",
        "--input",
        "door_sm.json",
    ]);
    assert_eq!(exit, 0, "{set}");
    assert_eq!(set["ok"], true, "{set}");

    ws.write_json(
        "inputs.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 0, "action": "emit_event", "entity": "door", "value": {"name": "door.trigger"}}
            ]
        }),
    );

    // Tick 0 enters `closing` (completed_tick=1, ticks_in_state=0).
    // After 29 elapsed ticks (completed_tick=30): still `closing`.
    let (exit29, s29) = ws.run(&[
        "play",
        "state",
        "--project",
        "course.formora",
        "--at-tick",
        "30",
        "--input-log",
        "inputs.json",
    ]);
    assert_eq!(exit29, 0, "{s29}");
    assert_eq!(
        s29["result"]["systems"]["state_machines"]["door"]["state"],
        "closing",
        "{s29}"
    );

    // After 30 elapsed ticks (completed_tick=31): transitions to `open`.
    let (exit30, s30) = ws.run(&[
        "play",
        "state",
        "--project",
        "course.formora",
        "--at-tick",
        "31",
        "--input-log",
        "inputs.json",
    ]);
    assert_eq!(exit30, 0, "{s30}");
    assert_eq!(
        s30["result"]["systems"]["state_machines"]["door"]["state"],
        "open",
        "{s30}"
    );

    // play.events filters `door.opened`.
    let (ev_exit, ev) = ws.run(&[
        "play",
        "events",
        "--project",
        "course.formora",
        "--ticks",
        "60",
        "--seed",
        "7",
        "--input-log",
        "inputs.json",
        "--name",
        "door.opened",
    ]);
    assert_eq!(ev_exit, 0, "{ev}");
    let list = ev["result"]["events"].as_array().expect("events array");
    assert_eq!(list.len(), 1, "{ev}");
    assert_eq!(list[0]["name"], "door.opened");
    assert_eq!(list[0]["entity"], "door");
}

#[test]
fn infinite_loop_script_returns_fuel_exhausted_under_5_seconds() {
    let ws = Workspace::new();
    create_entity(&ws, "robot");
    ws.write_file(
        "spin.wat",
        r#"(module
          (func (export "on_tick")
            (loop $l
              (br $l)))
          (func (export "on_event")))"#,
    );

    let (add_exit, add) = ws.run(&[
        "script",
        "add",
        "--project",
        "course.formora",
        "--id",
        "spin",
        "--file",
        "spin.wat",
        "--entity",
        "robot",
    ]);
    assert_eq!(add_exit, 0, "{add}");

    let start = Instant::now();
    let (run_exit, run) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "10",
        "--seed",
        "1",
    ]);
    let elapsed = start.elapsed();
    assert_eq!(run_exit, 1, "{run}");
    assert_eq!(run["ok"], false, "{run}");
    assert_eq!(run["error"]["code"], "script.fuel_exhausted", "{run}");
    assert_eq!(run["error"]["details"]["entity"], "robot", "{run}");
    assert_eq!(run["error"]["details"]["tick"], 0, "{run}");
    assert!(
        elapsed.as_secs() < 5,
        "fuel exhaustion took too long: {elapsed:?}"
    );
}

#[test]
fn forbidden_wasi_import_check_exit_2_and_add_exit_1() {
    let ws = Workspace::new();
    create_entity(&ws, "robot");
    ws.write_file(
        "wasi.wat",
        r#"(module
          (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
          (func (export "on_tick"))
          (func (export "on_event")))"#,
    );

    let (chk_exit, chk) = ws.run(&[
        "script",
        "check",
        "--project",
        "course.formora",
        "--file",
        "wasi.wat",
    ]);
    assert_eq!(chk_exit, 2, "{chk}");
    assert_eq!(chk["ok"], true, "{chk}");
    assert_eq!(chk["result"]["passed"], false, "{chk}");
    let problems = chk["result"]["problems"].as_array().expect("problems");
    assert!(
        problems.iter().any(|p| p["code"] == "script.forbidden_import"),
        "{chk}"
    );

    let (add_exit, add) = ws.run(&[
        "script",
        "add",
        "--project",
        "course.formora",
        "--id",
        "wasi",
        "--file",
        "wasi.wat",
        "--entity",
        "robot",
    ]);
    assert_eq!(add_exit, 1, "{add}");
    assert_eq!(add["ok"], false, "{add}");
    assert_eq!(add["error"]["code"], "script.forbidden_import", "{add}");
}

#[test]
fn growing_memory_to_17_mib_returns_memory_limit() {
    let ws = Workspace::new();
    create_entity(&ws, "robot");
    ws.write_file(
        "grow.wat",
        r#"(module
          (memory (export "memory") 1)
          (func (export "on_tick")
            (drop (memory.grow (i32.const 271))))
          (func (export "on_event")))"#,
    );

    let (add_exit, add) = ws.run(&[
        "script",
        "add",
        "--project",
        "course.formora",
        "--id",
        "grow",
        "--file",
        "grow.wat",
        "--entity",
        "robot",
    ]);
    assert_eq!(add_exit, 0, "{add}");

    let (run_exit, run) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "5",
        "--seed",
        "1",
    ]);
    assert_eq!(run_exit, 1, "{run}");
    assert_eq!(run["ok"], false, "{run}");
    assert_eq!(run["error"]["code"], "script.memory_limit", "{run}");
    assert_eq!(run["error"]["details"]["entity"], "robot", "{run}");
    assert_eq!(run["error"]["details"]["tick"], 0, "{run}");
}

#[test]
fn mutually_triggering_events_hit_cascade_limit_at_64() {
    let ws = Workspace::new();
    create_entity(&ws, "a");
    create_entity(&ws, "b");
    ws.op(
        "state_machine.set",
        json!({
            "id": "sm_a",
            "entity": "a",
            "initial": "idle",
            "states": [{"name": "idle"}, {"name": "pinged"}],
            "transitions": [
                {"from": "idle", "to": "pinged", "event": "ping", "emit": "pong"},
                {"from": "pinged", "to": "idle", "event": "ping", "emit": "pong"}
            ]
        }),
    );
    ws.op(
        "state_machine.set",
        json!({
            "id": "sm_b",
            "entity": "b",
            "initial": "idle",
            "states": [{"name": "idle"}, {"name": "ponged"}],
            "transitions": [
                {"from": "idle", "to": "ponged", "event": "pong", "emit": "ping"},
                {"from": "ponged", "to": "idle", "event": "pong", "emit": "ping"}
            ]
        }),
    );
    ws.write_json(
        "inputs.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 0, "action": "emit_event", "entity": "a", "value": {"name": "ping"}}
            ]
        }),
    );

    let (ev_exit, ev) = ws.run(&[
        "play",
        "events",
        "--project",
        "course.formora",
        "--ticks",
        "10",
        "--input-log",
        "inputs.json",
    ]);
    assert_eq!(ev_exit, 1, "{ev}");
    assert_eq!(ev["error"]["code"], "event.cascade_limit", "{ev}");
    assert_eq!(ev["error"]["details"]["processed"], 64, "{ev}");
}

#[test]
fn script_with_rng_and_memory_is_deterministic_over_600_ticks() {
    let ws = Workspace::new();
    create_entity(&ws, "robot");
    ws.write_file(
        "mover.wat",
        r#"(module
          (import "formora" "rng_next_f64" (func $rng (result f64)))
          (import "formora" "get_position" (func $get_pos (param i32) (result f64)))
          (import "formora" "set_position" (func $set_pos (param i32 f64)))
          (import "formora" "emit_event" (func $emit (param i32 i32 i32 i32)))
          (import "formora" "get_tick" (func $tick (result i64)))
          (memory (export "memory") 1)
          (data (i32.const 0) "step.tick")
          (global $count (mut i32) (i32.const 0))
          (func (export "on_tick")
            (local $r f64)
            (local.set $r (call $rng))
            (call $set_pos (i32.const 0) (f64.add (call $get_pos (i32.const 0)) (f64.mul (local.get $r) (f64.const 0.01))))
            (global.set $count (i32.add (global.get $count) (i32.const 1)))
            (i32.store (i32.const 64) (global.get $count))
            (if (i64.eqz (i64.rem_u (call $tick) (i64.const 100)))
              (then (call $emit (i32.const 0) (i32.const 9) (i32.const 0) (i32.const 0)))))
          (func (export "on_event")))"#,
    );

    let (add_exit, add) = ws.run(&[
        "script",
        "add",
        "--project",
        "course.formora",
        "--id",
        "mover",
        "--file",
        "mover.wat",
        "--entity",
        "robot",
    ]);
    assert_eq!(add_exit, 0, "{add}");

    let (chk_exit, chk) = ws.run(&[
        "script",
        "check",
        "--project",
        "course.formora",
        "--id",
        "mover",
    ]);
    assert_eq!(chk_exit, 0, "{chk}");
    assert_eq!(chk["result"]["passed"], true, "{chk}");

    let (e1, ev1) = ws.run(&[
        "play",
        "events",
        "--project",
        "course.formora",
        "--ticks",
        "600",
        "--seed",
        "7",
    ]);
    let (e2, ev2) = ws.run(&[
        "play",
        "events",
        "--project",
        "course.formora",
        "--ticks",
        "600",
        "--seed",
        "7",
    ]);
    let (e3, ev3) = ws.run(&[
        "play",
        "events",
        "--project",
        "course.formora",
        "--ticks",
        "600",
        "--seed",
        "8",
    ]);
    assert_eq!(e1, 0, "{ev1}");
    assert_eq!(e2, 0, "{ev2}");
    assert_eq!(e3, 0, "{ev3}");
    assert_eq!(ev1["result"]["state_sha256"], ev2["result"]["state_sha256"]);
    assert_eq!(ev1["result"]["events"], ev2["result"]["events"]);
    assert_ne!(ev1["result"]["state_sha256"], ev3["result"]["state_sha256"]);
    assert_eq!(ev1["result"]["total_events"], 6);
}

#[test]
fn state_machine_references_and_validation_errors() {
    let ws = Workspace::new();
    create_entity(&ws, "door");
    ws.op_err(
        "state_machine.set",
        json!({
            "id": "bad_state",
            "entity": "door",
            "initial": "nope",
            "states": [{"name": "closed"}],
            "transitions": []
        }),
        "state_machine.unknown_state",
    );
    ws.op_err(
        "state_machine.set",
        json!({
            "id": "bad_cond",
            "entity": "door",
            "initial": "closed",
            "states": [{"name": "closed"}, {"name": "open"}],
            "transitions": [
                {"from": "closed", "to": "open", "variable": {"name": "x", "op": "~=", "value": 1}}
            ]
        }),
        "state_machine.invalid_condition",
    );

    ws.op(
        "state_machine.set",
        json!({
            "id": "door_sm",
            "entity": "door",
            "initial": "closed",
            "states": [{"name": "closed"}, {"name": "open"}],
            "transitions": [{"from": "closed", "to": "open", "event": "go"}]
        }),
    );

    // Deleting referenced entity fails with scene.in_use.
    ws.op_err("scene.delete", json!({"id": "door"}), "scene.in_use");

    // Renaming updates both components and state_machine reference.
    ws.op("scene.rename", json!({"id": "door", "new_id": "gate"}));
    ws.op("scene.duplicate", json!({"id": "gate", "new_id": "gate2"}));
    let state = ws.op("play.state", json!({"at_tick": 1}));
    assert_eq!(
        state["result"]["systems"]["state_machines"]["gate"]["state"],
        "closed"
    );
    assert_eq!(
        state["result"]["systems"]["state_machines"]["gate2"]["state"],
        "closed"
    );
}
