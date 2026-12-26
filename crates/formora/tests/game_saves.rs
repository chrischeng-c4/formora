//! End-to-end tests for game saves (`save.write`, `save.inspect`, `play.run --from-save`).
//! Covers all 6 acceptance criteria in issue #181 and Epic #7 Step 5.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

const HEADER_LEN: usize = 52;

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-game-saves-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }

    fn json_ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "command {:?} failed (exit {:?}):\nstdout: {text}\nstderr: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(val["ok"], true, "{val}");
        val
    }

    fn json_err(&self, args: &[&str], expected_code: &str) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected exit 1 for {:?}, got {:?}:\nstdout: {text}\nstderr: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(val["ok"], false, "{val}");
        assert_eq!(val["error"]["code"], expected_code, "{val}");
        val
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let project = self.path(name);
        self.json_ok(&["project", "init", "--project", project.to_str().unwrap()]);
        project
    }

    fn write_file(&self, name: &str, content: &[u8]) -> PathBuf {
        let p = self.path(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
        p
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

/// Deterministic xorshift64 helper for fixed-seed mutation testing (AC 3).
struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn recompute_frame_checksum(bytes: &mut [u8]) {
    let payload_len = u64::from_le_bytes(bytes[12..20].try_into().unwrap()) as usize;
    assert_eq!(bytes.len(), HEADER_LEN + payload_len);
    let mut hasher = Sha256::new();
    hasher.update(&bytes[0..20]);
    hasher.update(&bytes[HEADER_LEN..]);
    let digest = hasher.finalize();
    bytes[20..52].copy_from_slice(&digest);
}

fn build_fsm_wasm_rng_project(ws: &Workspace, name: &str) -> (PathBuf, PathBuf) {
    let proj = ws.init_project(name);
    let p = proj.to_str().unwrap();

    // Moving cube + random component.
    ws.json_ok(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "actor",
        "--kind",
        "cube",
        "--translation",
        "0,0,1",
    ]);
    ws.json_ok(&[
        "game",
        "set-component",
        "--project",
        p,
        "--entity",
        "actor",
        "--component",
        "velocity",
        "--value",
        r#"{"linear":[0.5,0.25,0.0]}"#,
    ]);
    ws.json_ok(&[
        "game",
        "set-component",
        "--project",
        p,
        "--entity",
        "actor",
        "--component",
        "random",
        "--value",
        r#"{"stream_id":"rng1","min":1.0,"max":10.0,"variable":"last_rng"}"#,
    ]);

    // State machine with timed transition.
    let sm_json = json!({
        "id": "phase_sm",
        "entity": "actor",
        "initial": "idle",
        "states": [
            {"name": "idle"},
            {"name": "active", "on_enter_emit": "phase.active", "on_enter_set_variables": {"phase": 1}},
            {"name": "done", "on_enter_emit": "phase.done", "on_enter_set_variables": {"phase": 2}}
        ],
        "transitions": [
            {"from": "idle", "to": "active", "event": "phase.start"},
            {"from": "active", "to": "done", "after_ticks": 150}
        ]
    });
    ws.json_ok(&[
        "ops",
        "run",
        "state_machine.set",
        "--project",
        p,
        "--input",
        &sm_json.to_string(),
    ]);

    // WASM script with mutable global, linear memory accumulator, and host RNG call.
    let wat = r#"
    (module
      (import "formora" "rng_next_u64" (func $rng_u64 (result i64)))
      (import "formora" "set_var_i64" (func $set_var_i64 (param i32 i32 i64)))
      (memory (export "memory") 1)
      (data (i32.const 0) "mem_acc")
      (global $counter (export "counter") (mut i64) (i64.const 0))
      (func (export "on_tick")
        (local $r i64)
        (local $prev i64)
        (local.set $r (call $rng_u64))
        (global.set $counter (i64.add (global.get $counter) (i64.const 1)))
        (local.set $prev (i64.load (i32.const 64)))
        (local.set $prev (i64.add (local.get $prev) (i64.and (local.get $r) (i64.const 255))))
        (i64.store (i32.const 64) (local.get $prev))
        (call $set_var_i64 (i32.const 0) (i32.const 7) (local.get $prev))
      )
      (func (export "on_event"))
    )
    "#;
    let wat_path = ws.write_file(&format!("{name}.wat"), wat.as_bytes());
    ws.json_ok(&[
        "script",
        "add",
        "--project",
        p,
        "--id",
        "acc",
        "--file",
        wat_path.to_str().unwrap(),
        "--entity",
        "actor",
    ]);

    // Input log with events both BEFORE tick 300 (skipped on resume) and AFTER tick 300.
    let input_log = json!({
        "schema_version": 1,
        "events": [
            {"tick": 200, "action": "emit_event", "entity": "actor", "value": {"name": "phase.start"}},
            {"tick": 320, "action": "set_variable", "value": {"name": "after_save_flag", "value": true}},
            {"tick": 400, "action": "add_velocity", "entity": "actor", "value": [0.25, 0.0, 0.0]}
        ]
    });
    let log_path = ws.write_file(
        &format!("{name}.inputs.json"),
        serde_json::to_string_pretty(&input_log).unwrap().as_bytes(),
    );
    (proj, log_path)
}

#[test]
fn ac1_save_at_300_then_resume_300_matches_straight_600() {
    let ws = Workspace::new();
    let proj = ws.init_project("basic.formora");
    let p = proj.to_str().unwrap();

    ws.json_ok(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "crate",
        "--kind",
        "cube",
    ]);
    ws.json_ok(&[
        "game",
        "set-component",
        "--project",
        p,
        "--entity",
        "crate",
        "--component",
        "velocity",
        "--value",
        r#"{"linear":[1.5,-0.5,0.0]}"#,
    ]);
    let input_log = json!({
        "schema_version": 1,
        "events": [
            {"tick": 10, "action": "set_variable", "value": {"name": "stage", "value": 1}},
            {"tick": 350, "action": "set_variable", "value": {"name": "stage", "value": 2}}
        ]
    });
    let log_path = ws.write_file("inputs.json", input_log.to_string().as_bytes());
    let log = log_path.to_str().unwrap();
    let save_path = ws.path("slot1.fsave");
    let save = save_path.to_str().unwrap();

    let straight = ws.json_ok(&[
        "play",
        "run",
        "--project",
        p,
        "--ticks",
        "600",
        "--seed",
        "7",
        "--input-log",
        log,
    ]);
    let written = ws.json_ok(&[
        "save",
        "write",
        "--project",
        p,
        "--at-tick",
        "300",
        "--seed",
        "7",
        "--input-log",
        log,
        "--output",
        save,
    ]);
    assert_eq!(written["result"]["save_schema_version"], 1);
    assert_eq!(written["result"]["tick"], 300);
    assert!(save_path.exists());

    // Overwriting without --overwrite true fails with save.exists.
    ws.json_err(
        &[
            "save",
            "write",
            "--project",
            p,
            "--at-tick",
            "300",
            "--seed",
            "7",
            "--output",
            save,
        ],
        "save.exists",
    );

    // Overwriting with --overwrite true succeeds.
    ws.json_ok(&[
        "save",
        "write",
        "--project",
        p,
        "--at-tick",
        "300",
        "--seed",
        "7",
        "--input-log",
        log,
        "--output",
        save,
        "--overwrite",
        "true",
    ]);

    let info = ws.json_ok(&["save", "inspect", "--file", save]);
    assert_eq!(info["result"]["save_schema_version"], 1);
    assert_eq!(info["result"]["tick"], 300);
    assert_eq!(info["result"]["seed"], 7);
    assert_eq!(info["result"]["variables"]["stage"], 1);

    let resumed = ws.json_ok(&[
        "play",
        "run",
        "--project",
        p,
        "--from-save",
        save,
        "--ticks",
        "300",
        "--input-log",
        log,
    ]);
    assert_eq!(
        resumed["result"]["completed_ticks"],
        straight["result"]["completed_ticks"]
    );
    assert_eq!(
        resumed["result"]["final_state_sha256"],
        straight["result"]["final_state_sha256"]
    );
}

#[test]
fn ac2_fsm_wasm_memory_and_rng_resume_matches_straight_600() {
    let ws = Workspace::new();
    let (proj, log_path) = build_fsm_wasm_rng_project(&ws, "rich.formora");
    let p = proj.to_str().unwrap();
    let log = log_path.to_str().unwrap();
    let save_path = ws.path("rich.fsave");
    let save = save_path.to_str().unwrap();

    let straight = ws.json_ok(&[
        "play",
        "run",
        "--project",
        p,
        "--ticks",
        "600",
        "--seed",
        "42",
        "--input-log",
        log,
    ]);
    ws.json_ok(&[
        "save",
        "write",
        "--project",
        p,
        "--at-tick",
        "300",
        "--seed",
        "42",
        "--input-log",
        log,
        "--output",
        save,
    ]);
    let resumed = ws.json_ok(&[
        "play",
        "run",
        "--project",
        p,
        "--from-save",
        save,
        "--ticks",
        "300",
        "--input-log",
        log,
    ]);
    assert_eq!(resumed["result"]["completed_ticks"], 600);
    assert_eq!(
        resumed["result"]["final_state_sha256"],
        straight["result"]["final_state_sha256"]
    );
}

#[test]
fn ac3_single_byte_corruption_at_200_seeded_positions() {
    let ws = Workspace::new();
    let proj = ws.init_project("corrupt.formora");
    let p = proj.to_str().unwrap();
    ws.json_ok(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "box",
        "--kind",
        "cube",
    ]);
    let save_path = ws.path("orig.fsave");
    let save = save_path.to_str().unwrap();
    ws.json_ok(&[
        "save",
        "write",
        "--project",
        p,
        "--at-tick",
        "10",
        "--seed",
        "7",
        "--output",
        save,
    ]);
    let original = fs::read(&save_path).unwrap();
    assert!(original.len() > HEADER_LEN + 20);

    let mut rng = XorShift64(0x181_c0de_f00d_beef);
    let bad_path = ws.path("bad.fsave");
    let bad = bad_path.to_str().unwrap();

    for i in 0..200 {
        let pos = (rng.next() as usize) % original.len();
        let mut mutated = original.clone();
        mutated[pos] ^= 0x5A;
        fs::write(&bad_path, &mutated).unwrap();
        let out = ws.run(&["save", "inspect", "--file", bad]);
        let val: Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
        assert_eq!(out.status.code(), Some(1), "iter {i} pos {pos}: {val}");
        let code = val["error"]["code"].as_str().unwrap_or("");
        assert!(
            code == "save.checksum_mismatch" || code == "save.truncated",
            "iter {i} pos {pos}: unexpected error code {code} ({val})"
        );
    }

    // Truncated header specifically returns save.truncated.
    fs::write(&bad_path, &original[..16]).unwrap();
    ws.json_err(&["save", "inspect", "--file", bad], "save.truncated");
}

#[test]
fn ac4_future_schema_version_with_valid_checksum_returns_version_unsupported() {
    let ws = Workspace::new();
    let proj = ws.init_project("ver.formora");
    let p = proj.to_str().unwrap();
    let save_path = ws.path("v1.fsave");
    let save = save_path.to_str().unwrap();
    ws.json_ok(&[
        "save",
        "write",
        "--project",
        p,
        "--at-tick",
        "5",
        "--seed",
        "1",
        "--output",
        save,
    ]);
    let mut raw = fs::read(&save_path).unwrap();
    let mut body: Value = serde_json::from_slice(&raw[HEADER_LEN..]).unwrap();
    body["save_schema_version"] = json!(2);
    let new_body = serde_json::to_vec(&body).unwrap();
    raw.truncate(HEADER_LEN);
    raw[12..20].copy_from_slice(&(new_body.len() as u64).to_le_bytes());
    raw.extend_from_slice(&new_body);
    recompute_frame_checksum(&mut raw);

    let future_path = ws.path("v2.fsave");
    let future = future_path.to_str().unwrap();
    fs::write(&future_path, &raw).unwrap();

    ws.json_err(
        &["save", "inspect", "--file", future],
        "save.version_unsupported",
    );
    ws.json_err(
        &[
            "play",
            "run",
            "--project",
            p,
            "--from-save",
            future,
            "--ticks",
            "5",
        ],
        "save.version_unsupported",
    );
}

#[test]
fn ac5_wrong_project_or_revision_returns_project_mismatch() {
    let ws = Workspace::new();
    let proj_a = ws.init_project("proj_a.formora");
    let proj_b = ws.init_project("proj_b.formora");
    let pa = proj_a.to_str().unwrap();
    let pb = proj_b.to_str().unwrap();

    ws.json_ok(&[
        "scene",
        "create",
        "--project",
        pa,
        "--id",
        "cube_a",
        "--kind",
        "cube",
    ]);
    ws.json_ok(&[
        "scene",
        "create",
        "--project",
        pb,
        "--id",
        "cube_b",
        "--kind",
        "cube",
    ]);

    let save_path = ws.path("a.fsave");
    let save = save_path.to_str().unwrap();
    ws.json_ok(&[
        "save",
        "write",
        "--project",
        pa,
        "--at-tick",
        "10",
        "--seed",
        "7",
        "--output",
        save,
    ]);

    // Different project ID.
    ws.json_err(
        &[
            "play",
            "run",
            "--project",
            pb,
            "--from-save",
            save,
            "--ticks",
            "10",
        ],
        "save.project_mismatch",
    );

    // Same project, bumped revision.
    ws.json_ok(&[
        "scene",
        "create",
        "--project",
        pa,
        "--id",
        "extra",
        "--kind",
        "empty",
    ]);
    ws.json_err(
        &[
            "play",
            "run",
            "--project",
            pa,
            "--from-save",
            save,
            "--ticks",
            "10",
        ],
        "save.project_mismatch",
    );
}

#[test]
fn ac6_load_v1_minimal_fixture_matches_expected_tick_and_variables() {
    let ws = Workspace::new();
    let fixture = fixtures_dir().join("saves/v1_minimal.fsave");
    assert!(fixture.exists(), "missing fixture {}", fixture.display());
    let info = ws.json_ok(&["save", "inspect", "--file", fixture.to_str().unwrap()]);
    assert_eq!(info["result"]["save_schema_version"], 1);
    assert_eq!(info["result"]["tick"], 12);
    assert_eq!(info["result"]["seed"], 7);
    assert_eq!(info["result"]["variables"]["score"], 42);
    assert_eq!(info["result"]["variables"]["stage"], "fixture");
}

#[test]
fn epic7_step5_robot_course_save_at_300_resumes_to_identical_win_hash() {
    let ws = Workspace::new();
    let proj = ws.path("course.formora");
    let p = proj.to_str().unwrap();

    ws.json_ok(&["game", "template", "--name", "robot_course", "--project", p]);
    ws.json_ok(&[
        "nav",
        "build",
        "--project",
        p,
        "--agent-radius",
        "0.3",
        "--agent-height",
        "1.8",
    ]);

    let save_path = ws.path("course_300.fsave");
    let save = save_path.to_str().unwrap();

    let straight = ws.json_ok(&[
        "play",
        "run",
        "--project",
        p,
        "--ticks",
        "3600",
        "--seed",
        "7",
    ]);
    assert_eq!(straight["result"]["ended"]["outcome"], "win");

    ws.json_ok(&[
        "save",
        "write",
        "--project",
        p,
        "--at-tick",
        "300",
        "--seed",
        "7",
        "--output",
        save,
    ]);
    let resumed = ws.json_ok(&[
        "play",
        "run",
        "--project",
        p,
        "--from-save",
        save,
        "--ticks",
        "3300",
    ]);
    assert_eq!(resumed["result"]["ended"]["outcome"], "win");
    assert_eq!(
        resumed["result"]["completed_ticks"],
        straight["result"]["completed_ticks"]
    );
    assert_eq!(
        resumed["result"]["final_state_sha256"],
        straight["result"]["final_state_sha256"]
    );
}

#[test]
fn regression_multibyte_project_id_does_not_panic() {
    let ws = Workspace::new();
    let proj = ws.init_project("utf8_id.formora");
    let p = proj.to_str().unwrap();
    let save_path = ws.path("base.fsave");
    let save = save_path.to_str().unwrap();
    ws.json_ok(&[
        "save",
        "write",
        "--project",
        p,
        "--at-tick",
        "5",
        "--seed",
        "1",
        "--output",
        save,
    ]);

    let mut raw = fs::read(&save_path).unwrap();
    let mut body: Value = serde_json::from_slice(&raw[HEADER_LEN..]).unwrap();
    // 11 ASCII bytes + 2-byte UTF-8 char straddling byte index 12.
    body["project_id"] = json!("aaaaaaaaaaaébbb");
    let new_body = serde_json::to_vec(&body).unwrap();
    raw.truncate(HEADER_LEN);
    raw[12..20].copy_from_slice(&(new_body.len() as u64).to_le_bytes());
    raw.extend_from_slice(&new_body);
    recompute_frame_checksum(&mut raw);

    let crafted_path = ws.path("utf8_id.fsave");
    let crafted = crafted_path.to_str().unwrap();
    fs::write(&crafted_path, &raw).unwrap();

    ws.json_err(
        &[
            "play",
            "run",
            "--project",
            p,
            "--from-save",
            crafted,
            "--ticks",
            "1",
        ],
        "save.project_mismatch",
    );
}

#[test]
fn regression_base_tick_after_save_tick_does_not_underflow() {
    let ws = Workspace::new();
    let proj = ws.init_project("base_tick.formora");
    let p = proj.to_str().unwrap();
    ws.json_ok(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "crate",
        "--kind",
        "cube",
    ]);
    ws.json_ok(&[
        "game",
        "set-component",
        "--project",
        p,
        "--entity",
        "crate",
        "--component",
        "velocity",
        "--value",
        r#"{"linear":[1.0,0.0,0.0]}"#,
    ]);
    let save_path = ws.path("base.fsave");
    let save = save_path.to_str().unwrap();
    ws.json_ok(&[
        "save",
        "write",
        "--project",
        p,
        "--at-tick",
        "5",
        "--seed",
        "1",
        "--output",
        save,
    ]);

    let mut raw = fs::read(&save_path).unwrap();
    let mut body: Value = serde_json::from_slice(&raw[HEADER_LEN..]).unwrap();
    body["runtime"]["entities"]["crate"]["base_tick"] = json!(999);
    let new_body = serde_json::to_vec(&body).unwrap();
    raw.truncate(HEADER_LEN);
    raw[12..20].copy_from_slice(&(new_body.len() as u64).to_le_bytes());
    raw.extend_from_slice(&new_body);
    recompute_frame_checksum(&mut raw);

    let crafted_path = ws.path("bad_base_tick.fsave");
    let crafted = crafted_path.to_str().unwrap();
    fs::write(&crafted_path, &raw).unwrap();

    ws.json_err(
        &[
            "play",
            "run",
            "--project",
            p,
            "--from-save",
            crafted,
            "--ticks",
            "5",
        ],
        "save.checksum_mismatch",
    );
}
