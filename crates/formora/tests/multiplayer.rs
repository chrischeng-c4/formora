//! Integration tests for #182 (`0.6-08`): authoritative server, delta replication,
//! client prediction & reconciliation, interpolation, speed clamping, packet fuzzing,
//! and loopback UDP (`net.configure`, `net.simulate`, `net.serve`, `net.join`).
//! See `docs/multiplayer.md`.
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "formora-multiplayer-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write_json(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn formora_bin() -> &'static str {
    env!("CARGO_BIN_EXE_formora")
}

fn run_cli(args: &[&str]) -> (i32, Value) {
    let output: Output = Command::new(formora_bin())
        .args(args)
        .output()
        .expect("run formora CLI");
    let code = output.status.code().unwrap_or(-1);
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON stdout for {args:?} (exit {code}): {e}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (code, body)
}

fn ops_run(op: &str, project: &Path, input: &Value) -> (i32, Value) {
    let input_str = input.to_string();
    let proj = project.to_str().unwrap();
    run_cli(&["ops", "run", op, "--project", proj, "--input", &input_str])
}

fn init_two_player_project(dir: &TempDir, name: &str) -> PathBuf {
    let proj = dir.path(name);
    let proj_str = proj.to_str().unwrap();
    let (code, body) = run_cli(&["project", "init", "--project", proj_str]);
    assert_eq!(code, 0, "project init failed: {body}");
    assert_eq!(body["ok"], true);

    for (id, pos) in [("p0", [0.0, 0.0, 0.0]), ("p1", [0.0, 2.0, 0.0])] {
        let (c, b) = ops_run(
            "scene.create",
            &proj,
            &json!({"id": id, "kind": "cube", "translation": pos}),
        );
        assert_eq!(c, 0, "scene.create {id}: {b}");
        let (c, b) = ops_run(
            "game.set_component",
            &proj,
            &json!({
                "entity": id,
                "component": "character",
                "value": {"radius": 0.3, "height": 1.6, "speed": 4.0}
            }),
        );
        assert_eq!(c, 0, "character {id}: {b}");
    }
    let (c, b) = ops_run(
        "game.set_component",
        &proj,
        &json!({
            "component": "variable",
            "name": "score",
            "value": 0
        }),
    );
    assert_eq!(c, 0, "score var: {b}");
    let (c, b) = ops_run(
        "game.set_component",
        &proj,
        &json!({
            "component": "variable",
            "name": "local_only",
            "value": 1
        }),
    );
    assert_eq!(c, 0, "local_only var: {b}");
    proj
}

fn two_player_inputs() -> Value {
    json!({
        "schema_version": 1,
        "events": [
            {"tick": 0, "client": 0, "action": "set_velocity", "entity": "p0", "value": {"linear": [2.0, 0.0, 0.0]}},
            {"tick": 10, "client": 1, "action": "set_velocity", "entity": "p1", "value": {"linear": [1.5, -0.5, 0.0]}},
            {"tick": 120, "client": 0, "action": "set_velocity", "entity": "p0", "value": {"linear": [0.0, 1.0, 0.0]}},
            {"tick": 240, "client": 1, "action": "set_velocity", "entity": "p1", "value": {"linear": [-1.0, 0.5, 0.0]}},
            {"tick": 400, "client": 0, "action": "set_velocity", "entity": "p0", "value": {"linear": [0.5, -0.5, 0.0]}},
            {"tick": 600, "client": 1, "action": "set_velocity", "entity": "p1", "value": {"linear": [0.0, 0.0, 0.0]}}
        ]
    })
}

fn udp_loopback_send_permitted() -> std::result::Result<(), ErrorKind> {
    let sender = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.kind())?;
    let receiver = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.kind())?;
    let target = receiver.local_addr().map_err(|e| e.kind())?;
    sender
        .send_to(b"p", target)
        .map(|_| ())
        .map_err(|e| e.kind())
}

#[test]
fn net_configure_persists_and_validates_bounds() {
    let dir = TempDir::new("configure");
    let proj = init_two_player_project(&dir, "cfg.formora");

    let (code, body) = run_cli(&[
        "net",
        "configure",
        "--project",
        proj.to_str().unwrap(),
        "--snapshot-rate",
        "20",
        "--interpolation-ms",
        "100",
    ]);
    assert_eq!(code, 0, "net configure failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["snapshot_rate"], 20);
    assert_eq!(body["result"]["interpolation_ms"], 100);
    assert_eq!(body["result"]["max_clients"], 16);

    // Invalid snapshot_rate (0 or > 240)
    let (code, body) = ops_run("net.configure", &proj, &json!({"snapshot_rate": 0}));
    assert_eq!(code, 1, "expected failure for snapshot_rate=0: {body}");
    assert_eq!(body["error"]["code"], "input.invalid");

    // Invalid max_clients (> 16)
    let (code, body) = ops_run("net.configure", &proj, &json!({"max_clients": 17}));
    assert_eq!(code, 1, "expected failure for max_clients=17: {body}");
    assert_eq!(body["error"]["code"], "net.server_full");

    // Invalid replicated component
    let (code, body) = ops_run(
        "net.configure",
        &proj,
        &json!({"replicated_components": ["bogus_component"]}),
    );
    assert_eq!(code, 1, "expected failure for bogus component: {body}");
    assert_eq!(body["error"]["code"], "input.invalid");
}

#[test]
fn ac1_simulated_lossy_network_converges_on_identical_replicated_hash() {
    let dir = TempDir::new("ac1");
    let proj = init_two_player_project(&dir, "ac1.formora");
    let log_path = dir.write_json("net_inputs.json", &two_player_inputs());

    let (code, cfg) = ops_run(
        "net.configure",
        &proj,
        &json!({"snapshot_rate": 20, "interpolation_ms": 100}),
    );
    assert_eq!(code, 0, "{cfg}");

    let (code, body) = run_cli(&[
        "net",
        "simulate",
        "--project",
        proj.to_str().unwrap(),
        "--clients",
        "2",
        "--ticks",
        "1200",
        "--latency-ms",
        "100",
        "--jitter-ms",
        "20",
        "--loss",
        "0.05",
        "--seed",
        "7",
        "--input-log",
        log_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "net simulate AC1 failed: {body}");
    assert_eq!(body["ok"], true);
    let r = &body["result"];
    assert_eq!(r["passed"], true, "{r}");
    let server_hash = r["server_state_sha256"].as_str().expect("server hash");
    assert_eq!(server_hash.len(), 64);
    let client_hashes = r["client_state_sha256"].as_array().expect("client hashes");
    assert_eq!(client_hashes.len(), 2);
    assert_eq!(client_hashes[0].as_str(), Some(server_hash));
    assert_eq!(client_hashes[1].as_str(), Some(server_hash));
    assert!(r["packets_sent"].as_u64().unwrap() > 0);
    assert!(r["packets_dropped"].as_u64().unwrap() > 0);
}

#[test]
fn ac2_same_seed_produces_identical_packets_corrections_and_hashes() {
    let dir = TempDir::new("ac2");
    let proj = init_two_player_project(&dir, "ac2.formora");
    let log_path = dir.write_json("net_inputs.json", &two_player_inputs());

    let input = json!({
        "clients": 2,
        "ticks": 600,
        "latency_ms": 80,
        "jitter_ms": 15,
        "loss": 0.05,
        "seed": 42,
        "input_log": log_path.to_str().unwrap()
    });
    let (c1, r1) = ops_run("net.simulate", &proj, &input);
    let (c2, r2) = ops_run("net.simulate", &proj, &input);
    assert_eq!(c1, 0, "{r1}");
    assert_eq!(c2, 0, "{r2}");
    let a = &r1["result"];
    let b = &r2["result"];
    assert_eq!(a["packets_sent"], b["packets_sent"]);
    assert_eq!(a["packets_received"], b["packets_received"]);
    assert_eq!(a["packets_dropped"], b["packets_dropped"]);
    assert_eq!(a["fragments_sent"], b["fragments_sent"]);
    assert_eq!(a["bytes_sent"], b["bytes_sent"]);
    assert_eq!(a["corrections"], b["corrections"]);
    assert_eq!(a["total_corrections"], b["total_corrections"]);
    assert_eq!(a["server_state_sha256"], b["server_state_sha256"]);
    assert_eq!(a["client_state_sha256"], b["client_state_sha256"]);
}

#[test]
fn ac3_zero_latency_zero_loss_has_zero_corrections() {
    let dir = TempDir::new("ac3");
    let proj = init_two_player_project(&dir, "ac3.formora");
    let log_path = dir.write_json("net_inputs.json", &two_player_inputs());

    let (code, body) = ops_run(
        "net.simulate",
        &proj,
        &json!({
            "clients": 2,
            "ticks": 300,
            "latency_ms": 0,
            "jitter_ms": 0,
            "loss": 0.0,
            "seed": 1,
            "input_log": log_path.to_str().unwrap()
        }),
    );
    assert_eq!(code, 0, "{body}");
    let r = &body["result"];
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(r["total_corrections"], 0, "expected 0 corrections: {r}");
    assert_eq!(r["corrections"], json!([0, 0]));
    assert!(r["max_client_position_error"].as_f64().unwrap() < 1e-6);
}

#[test]
fn ac4_server_teleport_converges_within_rtt_plus_two_snapshot_intervals() {
    let dir = TempDir::new("ac4");
    let proj = init_two_player_project(&dir, "ac4.formora");
    let (c, b) = ops_run(
        "net.configure",
        &proj,
        &json!({"snapshot_rate": 20, "interpolation_ms": 100}),
    );
    assert_eq!(c, 0, "{b}");

    // At 60 Hz tick rate: snapshot_rate 20 -> interval 3 ticks; latency 50 ms -> one-way 3 ticks, RTT 6 ticks.
    // Bound: RTT (6) + 2 * snapshot_interval (6) = 12 ticks.
    let (code, body) = ops_run(
        "net.simulate",
        &proj,
        &json!({
            "clients": 2,
            "ticks": 180,
            "tick_rate": 60,
            "snapshot_rate": 20,
            "latency_ms": 50,
            "jitter_ms": 0,
            "loss": 0.0,
            "seed": 3,
            "server_events": [
                {"tick": 60, "action": "teleport", "entity": "p0", "value": [1.0, 0.0, 0.0]}
            ]
        }),
    );
    assert_eq!(code, 0, "{body}");
    let r = &body["result"];
    assert_eq!(r["passed"], true, "{r}");
    let conv = r["teleport_convergence"]
        .as_array()
        .expect("teleport_convergence");
    assert_eq!(conv.len(), 1, "{r}");
    let ticks_to_converge = conv[0]["ticks_to_converge"]
        .as_u64()
        .expect("ticks_to_converge");
    assert!(
        ticks_to_converge <= 12,
        "expected convergence <= 12 ticks (RTT 6 + 2*3), got {ticks_to_converge}: {conv:?}"
    );
    let err = conv[0]["position_error"].as_f64().expect("position_error");
    assert!(err < 0.001, "expected error < 0.001 m, got {err}");
    assert!(
        r["corrections"][0].as_u64().unwrap() >= 1,
        "owned client must apply at least 1 correction after server teleport: {r}"
    );
}

#[test]
fn ac5_server_clamps_overspeed_inputs() {
    let dir = TempDir::new("ac5");
    let proj = init_two_player_project(&dir, "ac5.formora");
    let (c, b) = ops_run(
        "net.configure",
        &proj,
        &json!({"snapshot_rate": 20, "interpolation_ms": 100, "max_input_speed": 3.0}),
    );
    assert_eq!(c, 0, "{b}");

    let log_path = dir.write_json(
        "overspeed.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 0, "client": 0, "action": "set_velocity", "entity": "p0", "value": {"linear": [100.0, 0.0, 0.0]}},
                {"tick": 10, "client": 0, "action": "move_forward", "entity": "p0", "value": 50.0}
            ]
        }),
    );

    let (code, body) = ops_run(
        "net.simulate",
        &proj,
        &json!({
            "clients": 1,
            "ticks": 60,
            "tick_rate": 60,
            "latency_ms": 0,
            "jitter_ms": 0,
            "loss": 0.0,
            "seed": 5,
            "input_log": log_path.to_str().unwrap()
        }),
    );
    assert_eq!(code, 0, "{body}");
    let r = &body["result"];
    assert_eq!(r["passed"], true, "{r}");
    assert!(r["clamped_inputs"].as_u64().unwrap() >= 1, "{r}");
    let max_step = r["max_server_tick_displacement"]
        .as_f64()
        .expect("max_server_tick_displacement");
    let limit = 3.0 / 60.0 + 1e-6;
    assert!(
        max_step <= limit,
        "server displacement {max_step} exceeded clamped limit {limit}"
    );
    let px = r["server_entity_positions"]["p0"][0].as_f64().unwrap();
    assert!(px <= 3.0 + 1e-4, "p0 moved too far: {px}");
}

#[test]
fn ac6_fuzz_10000_seeded_random_packets_drops_all_without_panic() {
    let dir = TempDir::new("ac6");
    let proj = init_two_player_project(&dir, "ac6.formora");

    let (code, body) = ops_run(
        "net.simulate",
        &proj,
        &json!({
            "clients": 2,
            "ticks": 60,
            "latency_ms": 0,
            "jitter_ms": 0,
            "loss": 0.0,
            "seed": 1337,
            "fuzz_packets": 10000
        }),
    );
    assert_eq!(code, 0, "{body}");
    let r = &body["result"];
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(r["fuzz_dropped_packets"], 10_000, "{r}");
    assert_eq!(r["packets_dropped"], 10_000, "{r}");
}

#[test]
fn net_simulate_desync_exits_with_code_2_and_server_full_rejects_17_clients() {
    let dir = TempDir::new("errors");
    let proj = init_two_player_project(&dir, "err.formora");

    // > 16 clients -> net.server_full (exit 1)
    let (code, body) = ops_run(
        "net.simulate",
        &proj,
        &json!({"clients": 17, "ticks": 10, "seed": 1}),
    );
    assert_eq!(code, 1, "{body}");
    assert_eq!(body["error"]["code"], "net.server_full");

    // 100% loss prevents final reliable snapshot convergence after authoritative state change -> net.desync (exit 2)
    let log_path = dir.write_json("net_inputs.json", &two_player_inputs());
    let (code, body) = ops_run(
        "net.simulate",
        &proj,
        &json!({
            "clients": 2,
            "ticks": 60,
            "latency_ms": 50,
            "loss": 1.0,
            "seed": 9,
            "input_log": log_path.to_str().unwrap(),
            "server_events": [
                {"tick": 10, "action": "teleport", "entity": "p0", "value": [3.0, 0.0, 0.0]}
            ]
        }),
    );
    assert_eq!(code, 2, "expected exit 2 on net.desync: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["passed"], false);
    assert_eq!(body["result"]["code"], "net.desync");
}

#[test]
fn replicated_hash_excludes_non_replicated_variables_and_large_snapshots_fragment() {
    let dir = TempDir::new("replicated");
    let proj = init_two_player_project(&dir, "rep.formora");

    // Add 60 extra entities clear of p0/p1 so full snapshot exceeds 1200 bytes and must fragment.
    for i in 0..60 {
        let (c, b) = ops_run(
            "scene.create",
            &proj,
            &json!({"id": format!("prop_{i:02}"), "kind": "cube", "translation": [i as f64 + 10.0, 10.0, 0.0]}),
        );
        assert_eq!(c, 0, "{b}");
    }
    let (c, b) = ops_run(
        "net.configure",
        &proj,
        &json!({
            "snapshot_rate": 20,
            "interpolation_ms": 100,
            "replicated_components": ["position", "rotation", "linear_velocity"],
            "replicated_variables": ["score"]
        }),
    );
    assert_eq!(c, 0, "{b}");

    let (code, r1) = ops_run(
        "net.simulate",
        &proj,
        &json!({"clients": 2, "ticks": 60, "seed": 7}),
    );
    assert_eq!(code, 0, "{r1}");
    assert_eq!(r1["result"]["passed"], true);
    assert!(
        r1["result"]["fragments_sent"].as_u64().unwrap() > 1,
        "large snapshot must fragment: {r1}"
    );
    assert!(
        r1["result"]["max_datagram_bytes"].as_u64().unwrap() <= 1200,
        "UDP payload exceeded 1200 bytes: {r1}"
    );
    let h1 = r1["result"]["server_state_sha256"]
        .as_str()
        .unwrap()
        .to_owned();

    // Mutate non-replicated variable `local_only` -> hash must stay identical.
    let (c, b) = ops_run(
        "game.set_component",
        &proj,
        &json!({"component": "variable", "name": "local_only", "value": 999}),
    );
    assert_eq!(c, 0, "{b}");
    let (code, r2) = ops_run(
        "net.simulate",
        &proj,
        &json!({"clients": 2, "ticks": 60, "seed": 7}),
    );
    assert_eq!(code, 0, "{r2}");
    assert_eq!(
        r2["result"]["server_state_sha256"].as_str(),
        Some(h1.as_str())
    );

    // Mutate replicated variable `score` -> hash must change.
    let (c, b) = ops_run(
        "game.set_component",
        &proj,
        &json!({"component": "variable", "name": "score", "value": 42}),
    );
    assert_eq!(c, 0, "{b}");
    let (code, r3) = ops_run(
        "net.simulate",
        &proj,
        &json!({"clients": 2, "ticks": 60, "seed": 7}),
    );
    assert_eq!(code, 0, "{r3}");
    assert_ne!(
        r3["result"]["server_state_sha256"].as_str(),
        Some(h1.as_str())
    );
}

#[test]
fn epic_06_robot_course_net_simulate_converges() {
    let dir = TempDir::new("robot_course");
    let proj = dir.path("course.formora");
    let log_path = dir.path("course_inputs.json");
    let (code, body) = run_cli(&[
        "game",
        "template",
        "--name",
        "robot_course",
        "--project",
        proj.to_str().unwrap(),
        "--input-log",
        log_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{body}");

    let (code, body) = run_cli(&[
        "net",
        "simulate",
        "--project",
        proj.to_str().unwrap(),
        "--clients",
        "2",
        "--ticks",
        "1200",
        "--latency-ms",
        "100",
        "--jitter-ms",
        "20",
        "--loss",
        "0.05",
        "--seed",
        "7",
        "--input-log",
        log_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "robot_course net simulate failed: {body}");
    let r = &body["result"];
    assert_eq!(r["passed"], true, "{r}");
    let sh = r["server_state_sha256"].as_str().unwrap();
    assert_eq!(r["client_state_sha256"][0].as_str(), Some(sh));
    assert_eq!(r["client_state_sha256"][1].as_str(), Some(sh));
}

#[test]
fn ac7_udp_loopback_serve_and_two_joins_and_project_mismatch() {
    if let Err(kind) = udp_loopback_send_permitted() {
        if std::env::var_os("CI").is_none() && kind == ErrorKind::PermissionDenied {
            eprintln!(
                "SKIPPING AC7 raw OS UDP loopback subprocess test: sandbox denied UdpSocket::send_to ({kind:?})"
            );
            return;
        }
        panic!("UDP loopback probe failed unexpectedly: {kind:?}");
    }

    let dir = TempDir::new("ac7_udp");
    let proj = init_two_player_project(&dir, "server.formora");
    let proj_alt = init_two_player_project(&dir, "different.formora");
    let (c, b) = ops_run(
        "scene.create",
        &proj_alt,
        &json!({"id": "extra_prop", "kind": "cube", "translation": [9.0, 9.0, 0.0]}),
    );
    assert_eq!(c, 0, "{b}");

    let ready_path = dir.path("ready.json");
    let log0 = dir.write_json(
        "c0.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 0, "action": "set_velocity", "entity": "p0", "value": {"linear": [1.0, 0.0, 0.0]}}
            ]
        }),
    );
    let log1 = dir.write_json(
        "c1.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 5, "action": "set_velocity", "entity": "p1", "value": {"linear": [0.0, 1.0, 0.0]}}
            ]
        }),
    );

    // 1. Mismatch test: client with different project content gets net.project_mismatch.
    let ready_mismatch = dir.path("ready_mismatch.json");
    let srv_mm = Command::new(formora_bin())
        .args([
            "net",
            "serve",
            "--project",
            proj.to_str().unwrap(),
            "--bind",
            "127.0.0.1:0",
            "--ready-file",
            ready_mismatch.to_str().unwrap(),
            "--ticks",
            "30",
            "--expect-clients",
            "1",
            "--timeout-ms",
            "2000",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn serve for mismatch");

    let addr_mm = wait_for_ready_addr(&ready_mismatch, Duration::from_secs(5));
    let (mm_code, mm_body) = run_cli(&[
        "net",
        "join",
        "--project",
        proj_alt.to_str().unwrap(),
        "--server",
        &addr_mm,
        "--timeout-ms",
        "2000",
    ]);
    assert_eq!(mm_code, 1, "expected project mismatch exit 1: {mm_body}");
    assert_eq!(mm_body["error"]["code"], "net.project_mismatch");
    let _ = srv_mm.wait_with_output();

    // 2. Happy path: 1 serve + 2 joins on 127.0.0.1 loopback, all exit 0 with identical hashes.
    let srv = Command::new(formora_bin())
        .args([
            "net",
            "serve",
            "--project",
            proj.to_str().unwrap(),
            "--bind",
            "127.0.0.1:0",
            "--ready-file",
            ready_path.to_str().unwrap(),
            "--ticks",
            "60",
            "--expect-clients",
            "2",
            "--timeout-ms",
            "5000",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn net serve");

    let addr = wait_for_ready_addr(&ready_path, Duration::from_secs(5));
    let j0 = Command::new(formora_bin())
        .args([
            "net",
            "join",
            "--project",
            proj.to_str().unwrap(),
            "--server",
            &addr,
            "--input-log",
            log0.to_str().unwrap(),
            "--timeout-ms",
            "5000",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn join 0");
    let j1 = Command::new(formora_bin())
        .args([
            "net",
            "join",
            "--project",
            proj.to_str().unwrap(),
            "--server",
            &addr,
            "--input-log",
            log1.to_str().unwrap(),
            "--timeout-ms",
            "5000",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn join 1");

    let out_s = srv.wait_with_output().expect("wait serve");
    let out_0 = j0.wait_with_output().expect("wait join 0");
    let out_1 = j1.wait_with_output().expect("wait join 1");
    assert_eq!(
        out_s.status.code(),
        Some(0),
        "serve failed: {}",
        String::from_utf8_lossy(&out_s.stdout)
    );
    assert_eq!(
        out_0.status.code(),
        Some(0),
        "join0 failed: {}",
        String::from_utf8_lossy(&out_0.stdout)
    );
    assert_eq!(
        out_1.status.code(),
        Some(0),
        "join1 failed: {}",
        String::from_utf8_lossy(&out_1.stdout)
    );

    let js: Value = serde_json::from_slice(&out_s.stdout).unwrap();
    let j0v: Value = serde_json::from_slice(&out_0.stdout).unwrap();
    let j1v: Value = serde_json::from_slice(&out_1.stdout).unwrap();
    let h_s = js["result"]["state_sha256"].as_str().unwrap();
    assert_eq!(j0v["result"]["state_sha256"].as_str(), Some(h_s));
    assert_eq!(j1v["result"]["state_sha256"].as_str(), Some(h_s));
}

fn wait_for_ready_addr(path: &Path, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(bytes) = fs::read(path) {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(addr) = v["addr"].as_str() {
                    return addr.to_owned();
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for ready file {}", path.display());
}

#[test]
fn replicated_entity_delete_is_blocked_and_rename_updates_net_config() {
    let dir = TempDir::new("refs");
    let proj = init_two_player_project(&dir, "refs.formora");
    let (code, body) = ops_run(
        "net.configure",
        &proj,
        &json!({"replicated_entities": ["p0", "p1"]}),
    );
    assert_eq!(code, 0, "{body}");

    // Deleting a referenced entity must return scene.in_use with referenced_by including net_config.
    let (del_code, del_body) = ops_run("scene.delete", &proj, &json!({"id": "p0"}));
    assert_eq!(del_code, 1, "expected delete blocked: {del_body}");
    assert_eq!(
        del_body["error"]["code"], "scene.in_use",
        "expected scene.in_use: {del_body}"
    );
    let refs = del_body["error"]["details"]["referenced_by"]
        .as_array()
        .expect("referenced_by array");
    assert!(
        refs.iter().any(|r| r.as_str() == Some("net_config")),
        "expected net_config in referenced_by: {del_body}"
    );

    // Renaming a referenced entity must update game.net.replicated_entities cleanly.
    let (ren_code, ren_body) = ops_run(
        "scene.rename",
        &proj,
        &json!({"id": "p0", "new_id": "hero"}),
    );
    assert_eq!(ren_code, 0, "expected rename to succeed: {ren_body}");

    let (sim_code, sim_body) = ops_run(
        "net.simulate",
        &proj,
        &json!({"clients": 2, "ticks": 30, "seed": 1}),
    );
    assert_eq!(sim_code, 0, "net.simulate after rename failed: {sim_body}");
    assert_eq!(sim_body["result"]["passed"], true);
    assert!(sim_body["result"]["server_entity_positions"]["hero"].is_array());
}
