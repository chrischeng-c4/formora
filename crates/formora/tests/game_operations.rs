//! End-to-end CLI tests for `game.set_component`, `play.run`, `play.state`, `play.replay`,
//! and all acceptance criteria of #175.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-game-ops-{}-{}",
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

    fn project_sha256(&self) -> String {
        let bytes = fs::read(self.path("course.formora/project.json")).unwrap();
        format!("{:x}", Sha256::digest(bytes))
    }

    fn write_json(&self, rel: &str, value: &Value) {
        fs::write(
            self.path(rel),
            serde_json::to_vec_pretty(value).unwrap(),
        )
        .unwrap();
    }

    fn read_json(&self, rel: &str) -> Value {
        let bytes = fs::read(self.path(rel)).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_crate(ws: &Workspace, id: &str) {
    ws.op(
        "scene.create",
        json!({"id": id, "kind": "cube", "size": [1, 1, 1], "translation": [0, 0, 0]}),
    );
}

#[test]
fn velocity_displacement_1_5_mps_at_60hz_for_600_ticks_is_15_metres() {
    let ws = Workspace::new();
    create_crate(&ws, "crate");
    let (exit, set) = ws.run(&[
        "game",
        "set-component",
        "--project",
        "course.formora",
        "--entity",
        "crate",
        "--component",
        "velocity",
        "--value",
        r#"{"linear":[1.5,0,0]}"#,
    ]);
    assert_eq!(exit, 0, "{set}");
    assert_eq!(set["ok"], true, "{set}");

    let (exit, state) = ws.run(&[
        "play",
        "state",
        "--project",
        "course.formora",
        "--at-tick",
        "600",
        "--seed",
        "7",
        "--entity",
        "crate",
    ]);
    assert_eq!(exit, 0, "{state}");
    let x = state["result"]["entities"]["crate"]["position"][0]
        .as_f64()
        .expect("crate position x");
    assert!(
        (x - 15.0).abs() <= 1e-9,
        "expected x = 15.0 +- 1e-9, got {x}"
    );
    assert_eq!(state["result"]["tick"], 600);
    assert!((state["result"]["time_seconds"].as_f64().unwrap() - 10.0).abs() <= 1e-9);
}

#[test]
fn deterministic_across_processes_and_seed_changes_hash_with_random_component() {
    let ws = Workspace::new();
    create_crate(&ws, "crate");
    ws.op(
        "game.set_component",
        json!({
            "entity": "crate",
            "component": "velocity",
            "value": {"linear": [1.5, 0.0, 0.0]}
        }),
    );
    ws.op(
        "game.set_component",
        json!({
            "entity": "crate",
            "component": "random",
            "value": {"stream_id": "wind", "min": -1.0, "max": 1.0}
        }),
    );
    ws.write_json(
        "inputs.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 60, "action": "set_variable", "value": {"name": "boost", "value": 1}}
            ]
        }),
    );

    let (exit1, run1) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "600",
        "--seed",
        "7",
        "--input-log",
        "inputs.json",
    ]);
    let (exit2, run2) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "600",
        "--seed",
        "7",
        "--input-log",
        "inputs.json",
    ]);
    let (exit3, run3) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "600",
        "--seed",
        "8",
        "--input-log",
        "inputs.json",
    ]);
    assert_eq!(exit1, 0, "{run1}");
    assert_eq!(exit2, 0, "{run2}");
    assert_eq!(exit3, 0, "{run3}");
    let h1 = run1["result"]["final_state_sha256"].as_str().unwrap();
    let h2 = run2["result"]["final_state_sha256"].as_str().unwrap();
    let h3 = run3["result"]["final_state_sha256"].as_str().unwrap();
    assert_eq!(h1.len(), 64);
    assert_eq!(h1, h2, "identical runs must match hash");
    assert_ne!(h1, h3, "seed 7 vs seed 8 with random component must differ");
}

#[test]
fn replay_600_ticks_has_10_checkpoints_and_passes_exit_0() {
    let ws = Workspace::new();
    create_crate(&ws, "crate");
    ws.op(
        "game.set_component",
        json!({
            "entity": "crate",
            "component": "velocity",
            "value": {"linear": [1.5, 0.0, 0.0]}
        }),
    );
    ws.write_json(
        "inputs.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 300, "action": "set_variable", "value": {"name": "flag", "value": "on"}}
            ]
        }),
    );

    let before_sha = ws.project_sha256();
    let (exit, run) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "600",
        "--seed",
        "7",
        "--input-log",
        "inputs.json",
        "--record",
        "run.replay.json",
    ]);
    let after_sha = ws.project_sha256();
    assert_eq!(exit, 0, "{run}");
    assert_eq!(before_sha, after_sha, "play.run must not modify project.json");

    let replay = ws.read_json("run.replay.json");
    assert_eq!(replay["schema_version"], 1);
    assert_eq!(replay["seed"], 7);
    assert_eq!(replay["tick_rate"], 60);
    assert_eq!(replay["ticks"], 600);
    assert_eq!(replay["checkpoints"].as_array().unwrap().len(), 10);

    let (rep_exit, rep) = ws.run(&[
        "play",
        "replay",
        "--project",
        "course.formora",
        "--replay",
        "run.replay.json",
    ]);
    assert_eq!(rep_exit, 0, "{rep}");
    assert_eq!(rep["ok"], true, "{rep}");
    assert_eq!(rep["result"]["passed"], true, "{rep}");
    assert_eq!(rep["result"]["checkpoints_checked"], 10, "{rep}");
}

#[test]
fn tampered_input_at_tick_300_returns_exit_2_mismatch_between_301_and_360() {
    let ws = Workspace::new();
    create_crate(&ws, "crate");
    ws.op(
        "game.set_component",
        json!({
            "entity": "crate",
            "component": "velocity",
            "value": {"linear": [1.0, 0.0, 0.0]}
        }),
    );
    ws.write_json(
        "inputs.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 300, "action": "set_variable", "value": {"name": "flag", "value": "alpha"}}
            ]
        }),
    );
    let (exit, run) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "600",
        "--seed",
        "7",
        "--input-log",
        "inputs.json",
        "--record",
        "run.replay.json",
    ]);
    assert_eq!(exit, 0, "{run}");

    let mut replay = ws.read_json("run.replay.json");
    replay["inputs"][0]["value"]["value"] = json!("beta");
    ws.write_json("tampered.replay.json", &replay);

    let (rep_exit, rep) = ws.run(&[
        "play",
        "replay",
        "--project",
        "course.formora",
        "--replay",
        "tampered.replay.json",
    ]);
    assert_eq!(rep_exit, 2, "{rep}");
    assert_eq!(rep["ok"], true, "{rep}");
    assert_eq!(rep["result"]["passed"], false, "{rep}");
    assert_eq!(rep["result"]["code"], "play.replay_mismatch", "{rep}");
    let mismatch_tick = rep["result"]["tick"].as_u64().expect("mismatch tick");
    assert!(
        mismatch_tick > 300 && mismatch_tick <= 360,
        "expected 300 < tick <= 360, got {mismatch_tick}"
    );
}

#[test]
fn invalid_tick_rate_and_tick_limit_and_unknown_component_and_unordered_inputs() {
    let ws = Workspace::new();
    create_crate(&ws, "crate");

    ws.op_err(
        "play.run",
        json!({"ticks": 60, "tick_rate": 0}),
        "play.invalid_tick_rate",
    );
    ws.op_err(
        "play.run",
        json!({"ticks": 60, "tick_rate": 241}),
        "play.invalid_tick_rate",
    );
    ws.op_err(
        "play.run",
        json!({"ticks": 1_000_001}),
        "play.tick_limit",
    );
    ws.op_err(
        "play.state",
        json!({"at_tick": 1_000_001}),
        "play.tick_limit",
    );
    ws.op_err(
        "game.set_component",
        json!({"entity": "crate", "component": "teleport", "value": {}}),
        "game.component_unknown",
    );

    ws.write_json(
        "unordered.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 20, "action": "noop"},
                {"tick": 10, "action": "noop"}
            ]
        }),
    );
    ws.op_err(
        "play.run",
        json!({"ticks": 60, "input_log": "unordered.json"}),
        "play.input_unordered",
    );
}

#[test]
fn replay_revision_mismatch_and_record_inside_project_refused() {
    let ws = Workspace::new();
    create_crate(&ws, "crate");
    let (exit, run) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "60",
        "--seed",
        "7",
        "--record",
        "run.replay.json",
    ]);
    assert_eq!(exit, 0, "{run}");

    ws.op_err(
        "play.run",
        json!({"ticks": 60, "record": "course.formora/run.replay.json"}),
        "input.invalid",
    );

    // Mutate project revision.
    ws.op("scene.create", json!({"id": "extra", "kind": "empty"}));
    ws.op_err(
        "play.replay",
        json!({"replay": "run.replay.json"}),
        "play.revision_mismatch",
    );
}

#[test]
fn end_conditions_variables_and_references_and_old_project_compat() {
    let ws = Workspace::new();
    create_crate(&ws, "crate");
    ws.op(
        "game.set_component",
        json!({
            "entity": "crate",
            "component": "velocity",
            "value": {"linear": [1.0, 0.0, 0.0]}
        }),
    );
    ws.op(
        "game.set_component",
        json!({
            "component": "variable",
            "name": "score",
            "value": 42
        }),
    );
    ws.op(
        "game.set_component",
        json!({
            "component": "end_condition",
            "name": "finish",
            "value": {
                "kind": "entity_position",
                "entity": "crate",
                "axis": "x",
                "op": "gte",
                "value": 1.0,
                "outcome": "win"
            }
        }),
    );

    let (exit, run) = ws.run(&[
        "play",
        "run",
        "--project",
        "course.formora",
        "--ticks",
        "120",
        "--seed",
        "1",
    ]);
    assert_eq!(exit, 0, "{run}");
    assert_eq!(run["result"]["ended"]["outcome"], "win", "{run}");
    assert_eq!(run["result"]["ended"]["condition"], "finish", "{run}");
    assert_eq!(run["result"]["completed_ticks"], 60, "{run}");

    // Cannot delete an entity referenced by an end condition.
    ws.op_err("scene.delete", json!({"id": "crate"}), "scene.in_use");

    // Rename follows references and game components.
    ws.op(
        "scene.rename",
        json!({"id": "crate", "new_id": "runner"}),
    );
    let state = ws.op(
        "play.state",
        json!({"at_tick": 60, "entity": "runner"}),
    );
    assert_eq!(state["result"]["ended"]["outcome"], "win", "{state}");
    assert_eq!(state["result"]["variables"]["score"], 42, "{state}");

    // Duplicate copies game components.
    ws.op(
        "scene.duplicate",
        json!({"id": "runner", "new_id": "runner2"}),
    );
    let doc = ws.read_json("course.formora/project.json");
    assert!(doc["game"]["components"]["runner2"]["velocity"].is_object());

    // Old v2 project without `game` field loads and plays normally.
    let old_ws = Workspace::new();
    let mut old_doc = old_ws.read_json("course.formora/project.json");
    old_doc.as_object_mut().unwrap().remove("game");
    old_ws.write_json("course.formora/project.json", &old_doc);
    let old_run = old_ws.op("play.run", json!({"ticks": 60}));
    assert_eq!(old_run["result"]["completed_ticks"], 60);
}
