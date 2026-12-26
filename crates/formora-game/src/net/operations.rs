//! The four `net.*` operations registered once: `net.configure`, `net.simulate`, `net.serve`, `net.join`.
//! See `docs/multiplayer.md`.
use crate::net::{
    JoinConfig, JoinResult, NetInputEvent, NetSimConfig, NetSimResult, ServeConfig, ServeResult,
    join_udp, load_net_input_log, serve_udp, simulate_network, validate_net_config,
};
use crate::replay::{InputEvent, load_input_log};
use formora_core::error::{Code, Error};
use formora_core::game::{
    DEFAULT_INTERPOLATION_MS, DEFAULT_NET_BIND, DEFAULT_NET_TIMEOUT_MS, DEFAULT_SNAPSHOT_RATE,
    DEFAULT_TICK_RATE, MAX_NET_CLIENTS, NET_PROTOCOL_VERSION, NetConfig,
};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

fn default_tick_rate() -> u32 {
    DEFAULT_TICK_RATE
}

fn default_clients() -> usize {
    2
}

fn default_expect_clients() -> usize {
    1
}

fn default_bind() -> String {
    DEFAULT_NET_BIND.to_owned()
}

fn default_timeout_ms() -> u64 {
    DEFAULT_NET_TIMEOUT_MS
}

fn default_protocol_version() -> u32 {
    NET_PROTOCOL_VERSION
}

fn default_sim_ticks() -> u64 {
    60
}

/// Registers `net.configure`, `net.simulate`, `net.serve`, and `net.join`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || ("scene.create", json!({"id": "player", "kind": "cube"}));
    for operation in [
        Operation::edit(
            "net.configure",
            "Configure multiplayer replication scope, snapshot rate, interpolation delay, and input speed clamp",
            net_configure,
        )
        .example_after(
            [cube()],
            json!({"snapshot_rate": 20, "interpolation_ms": 100}),
        ),
        Operation::query(
            "net.simulate",
            "Run a deterministic single-process simulation of an authoritative server, clients, and simulated network",
            net_simulate,
        )
        .example_after(
            [cube()],
            json!({"clients": 2, "ticks": 60, "latency_ms": 50, "jitter_ms": 10, "loss": 0.05, "seed": 7}),
        ),
        Operation::external(
            "net.serve",
            "Run an authoritative UDP server on loopback (no encryption; do not expose to the public internet)",
            net_serve,
        )
        .example_after(
            [cube()],
            json!({"bind": "127.0.0.1:0", "ticks": 1, "expect_clients": 1, "timeout_ms": 100}),
        ),
        Operation::external(
            "net.join",
            "Connect to a net.serve UDP server, send inputs, predict/reconcile, and report replicated state hash",
            net_join,
        )
        .example_after(
            [cube()],
            json!({"server": "127.0.0.1:47600", "timeout_ms": 100}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- net.configure ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetConfigureInput {
    /// Snapshot broadcast rate in Hz (1..=240). Defaults to existing value or 20.
    snapshot_rate: Option<u32>,
    /// Remote entity interpolation delay in milliseconds (0..=5000). Defaults to existing value or 100.
    interpolation_ms: Option<u32>,
    /// Maximum simultaneous clients (1..=16). Defaults to existing value or 16.
    max_clients: Option<u32>,
    /// Optional server-side clamp on client input speed in metres/second.
    max_input_speed: Option<f64>,
    /// Replicated entity components (position, rotation, linear_velocity, angular_velocity, variables).
    replicated_components: Option<Vec<String>>,
    /// Optional allow-list of global game variable names to replicate.
    replicated_variables: Option<Vec<String>>,
    /// Optional allow-list of entity IDs to replicate.
    replicated_entities: Option<Vec<String>>,
}

#[derive(Serialize, JsonSchema)]
struct NetConfigureOutput {
    snapshot_rate: u32,
    interpolation_ms: u32,
    max_clients: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_input_speed: Option<f64>,
    replicated_components: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replicated_variables: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replicated_entities: Option<Vec<String>>,
}

fn dedup_sorted(items: Vec<String>) -> Vec<String> {
    items
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn net_configure(cx: &mut EditContext, input: NetConfigureInput) -> Result<NetConfigureOutput> {
    let mut cfg = cx.scene().game.net.clone().unwrap_or_default();
    if let Some(rate) = input.snapshot_rate {
        cfg.snapshot_rate = rate;
    }
    if let Some(ms) = input.interpolation_ms {
        cfg.interpolation_ms = ms;
    }
    if let Some(mc) = input.max_clients {
        cfg.max_clients = mc;
    }
    if let Some(speed) = input.max_input_speed {
        cfg.max_input_speed = Some(speed);
    }
    if let Some(comps) = input.replicated_components {
        cfg.replicated_components = dedup_sorted(comps);
    }
    if let Some(vars) = input.replicated_variables {
        cfg.replicated_variables = Some(dedup_sorted(vars));
    }
    if let Some(ents) = input.replicated_entities {
        cfg.replicated_entities = Some(dedup_sorted(ents));
    }
    validate_net_config(cx.scene(), &cfg)?;
    let out = NetConfigureOutput {
        snapshot_rate: cfg.snapshot_rate,
        interpolation_ms: cfg.interpolation_ms,
        max_clients: cfg.max_clients,
        max_input_speed: cfg.max_input_speed,
        replicated_components: cfg.replicated_components.clone(),
        replicated_variables: cfg.replicated_variables.clone(),
        replicated_entities: cfg.replicated_entities.clone(),
    };
    cx.scene_mut().game.net = Some(cfg);
    Ok(out)
}

// ---- net.simulate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetSimulateInput {
    /// Number of simulated clients (1..=16). Defaults to 2.
    #[serde(default = "default_clients")]
    clients: usize,
    /// Number of fixed ticks to simulate (0..=1,000,000). Defaults to 60.
    #[serde(default = "default_sim_ticks")]
    ticks: u64,
    /// Fixed simulation tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Optional snapshot rate override in Hz (1..=240). Defaults to project `game.net.snapshot_rate` or 20.
    snapshot_rate: Option<u32>,
    /// Optional interpolation delay override in ms (0..=5000). Defaults to project `game.net.interpolation_ms` or 100.
    interpolation_ms: Option<u32>,
    /// Simulated one-way network latency in milliseconds (0..=10,000). Defaults to 0.
    #[serde(default)]
    latency_ms: u32,
    /// Simulated one-way latency jitter in milliseconds (+/- jitter, 0..=5,000). Defaults to 0.
    #[serde(default)]
    jitter_ms: u32,
    /// Simulated packet drop probability in 0.0..=1.0. Defaults to 0.0.
    #[serde(default)]
    loss: f64,
    /// Explicit PRNG seed for deterministic network timing and loss. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to an input log JSON file (events may include optional `client` index 0..15).
    input_log: Option<String>,
    /// Optional inline authoritative server-only events (e.g. `teleport`).
    #[serde(default)]
    server_events: Vec<InputEvent>,
    /// Optional count of seeded random malformed packets to feed through the server decoder (0..=100,000).
    #[serde(default)]
    fuzz_packets: u32,
}

fn net_simulate(cx: &mut QueryContext, input: NetSimulateInput) -> Result<NetSimResult> {
    if input.latency_ms > 10_000 {
        return Err(Error::new(
            Code::InputInvalid,
            "/latency_ms",
            "latency_ms must be in 0..=10000",
        ));
    }
    if input.jitter_ms > 5_000 {
        return Err(Error::new(
            Code::InputInvalid,
            "/jitter_ms",
            "jitter_ms must be in 0..=5000",
        ));
    }
    let scene = cx.scene()?;
    let mut net_cfg = scene.game.net.clone().unwrap_or_default();
    if let Some(rate) = input.snapshot_rate {
        net_cfg.snapshot_rate = rate;
    }
    if let Some(ms) = input.interpolation_ms {
        net_cfg.interpolation_ms = ms;
    }
    validate_net_config(scene, &net_cfg)?;
    let inputs: Vec<NetInputEvent> = match &input.input_log {
        Some(path) => load_net_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    let sim_cfg = NetSimConfig {
        clients: input.clients,
        ticks: input.ticks,
        tick_rate: input.tick_rate,
        snapshot_rate: net_cfg.snapshot_rate,
        interpolation_ms: net_cfg.interpolation_ms,
        latency_ms: input.latency_ms,
        jitter_ms: input.jitter_ms,
        loss: input.loss,
        seed: input.seed,
        fuzz_packets: input.fuzz_packets,
        inputs,
        server_events: input.server_events,
    };
    simulate_network(scene, &net_cfg, &sim_cfg)
}

// ---- net.serve ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetServeInput {
    /// UDP bind address. Defaults to `127.0.0.1:47600` (loopback only; no encryption).
    #[serde(default = "default_bind")]
    bind: String,
    /// Number of fixed ticks to run after expected clients connect. Defaults to 60.
    #[serde(default = "default_sim_ticks")]
    ticks: u64,
    /// Number of clients to wait for before starting simulation (1..=16). Defaults to 1.
    #[serde(default = "default_expect_clients")]
    expect_clients: usize,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Optional snapshot rate override in Hz.
    snapshot_rate: Option<u32>,
    /// Optional interpolation delay override in ms.
    interpolation_ms: Option<u32>,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Handshake and final acknowledgement timeout in ms (100..=60000). Defaults to 5000.
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
    /// Optional path to write JSON `{"addr":"...","project_sha256":"..."}` once bound.
    ready_file: Option<String>,
    /// Protocol version for handshake checks. Defaults to 1.
    #[serde(default = "default_protocol_version")]
    protocol_version: u32,
}

fn net_serve(cx: &mut ExternalContext, input: NetServeInput) -> Result<ServeResult> {
    if input.expect_clients > MAX_NET_CLIENTS {
        return Err(Error::new(
            Code::NetServerFull,
            "/expect_clients",
            format!(
                "expect_clients {} exceeds maximum of {MAX_NET_CLIENTS}",
                input.expect_clients
            ),
        ));
    }
    let scene = cx.scene()?;
    let mut net_cfg = scene.game.net.clone().unwrap_or_else(|| NetConfig {
        snapshot_rate: DEFAULT_SNAPSHOT_RATE,
        interpolation_ms: DEFAULT_INTERPOLATION_MS,
        ..NetConfig::default()
    });
    if let Some(rate) = input.snapshot_rate {
        net_cfg.snapshot_rate = rate;
    }
    if let Some(ms) = input.interpolation_ms {
        net_cfg.interpolation_ms = ms;
    }
    validate_net_config(scene, &net_cfg)?;
    let cfg = ServeConfig {
        bind: input.bind,
        ticks: input.ticks,
        expect_clients: input.expect_clients,
        tick_rate: input.tick_rate,
        seed: input.seed,
        timeout_ms: input.timeout_ms,
        ready_file: input.ready_file,
        protocol_version: input.protocol_version,
        step_interval_ms: None,
    };
    serve_udp(scene, &net_cfg, &cfg)
}

// ---- net.join ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetJoinInput {
    /// Server UDP address to connect to. Defaults to `127.0.0.1:47600`.
    #[serde(default = "default_bind")]
    server: String,
    /// Optional path to a standard `InputLog` JSON file.
    input_log: Option<String>,
    /// Handshake and session timeout in ms (100..=60000). Defaults to 5000.
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
    /// Protocol version sent in handshake. Defaults to 1.
    #[serde(default = "default_protocol_version")]
    protocol_version: u32,
}

fn net_join(cx: &mut ExternalContext, input: NetJoinInput) -> Result<JoinResult> {
    let scene = cx.scene()?;
    let net_cfg = scene.game.net.clone().unwrap_or_default();
    let inputs = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    let cfg = JoinConfig {
        server: input.server,
        timeout_ms: input.timeout_ms,
        protocol_version: input.protocol_version,
        inputs,
    };
    join_udp(scene, &net_cfg, &cfg)
}
