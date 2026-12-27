//! UDP and in-memory loopback transport implementing `net.serve` and `net.join`.
//!
//! Security notice: this transport has NO encryption and NO authentication.
//! Do NOT expose `net.serve` directly to the public internet; default bind is `127.0.0.1`.
use crate::net::protocol::{
    ClientInputPayload, FinalAckPayload, FragmentReassembler, HelloPayload, PacketKind,
    RejectPayload, SnapshotAckPayload, SnapshotPayload, UNASSIGNED_CLIENT_ID, WelcomePayload,
    decode_datagram, decode_payload, encode_payload, fragment_message,
};
use crate::net::{
    CORRECTION_EPSILON, EntityReplicatedState, NetInputEvent, ReplicatedState, effective_max_speed,
    ownable_entities, project_content_hash, sanitize_and_clamp_client_inputs,
    snapshot_interval_ticks,
};
use crate::replay::InputEvent;
use crate::runtime::Runtime;
use formora_core::error::{Code, Error};
use formora_core::game::{
    MAX_NET_CLIENTS, MAX_NET_TIMEOUT_MS, MAX_TICKS, MAX_UDP_PAYLOAD_BYTES, MIN_NET_TIMEOUT_MS,
    NetConfig,
};
use formora_core::operation::Result;
use formora_core::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{self, ErrorKind};
use std::net::{SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Abstraction over UDP datagram sockets so protocol state machines can be tested
/// both over real OS loopback sockets and in-memory loopback hubs.
pub trait DatagramIo {
    fn local_addr(&self) -> io::Result<SocketAddr>;
    fn send_to(&mut self, buf: &[u8], addr: SocketAddr) -> io::Result<usize>;
    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, SocketAddr)>>;
}

/// Real `std::net::UdpSocket` implementation of [`DatagramIo`].
pub struct UdpDatagramIo {
    socket: UdpSocket,
}

impl UdpDatagramIo {
    pub fn bind(addr: &str) -> Result<Self> {
        let socket = UdpSocket::bind(addr).map_err(|e| {
            Error::new(
                Code::NetBindFailed,
                "/bind",
                format!("failed to bind UDP socket on {addr:?}: {e}"),
            )
            .hint("use a free loopback address such as 127.0.0.1:47600 or 127.0.0.1:0")
        })?;
        socket.set_nonblocking(true).map_err(|e| {
            Error::new(
                Code::NetBindFailed,
                "/bind",
                format!("failed to configure non-blocking UDP socket on {addr:?}: {e}"),
            )
        })?;
        Ok(Self { socket })
    }
}

impl DatagramIo for UdpDatagramIo {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    fn send_to(&mut self, buf: &[u8], addr: SocketAddr) -> io::Result<usize> {
        self.socket.send_to(buf, addr)
    }

    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, SocketAddr)>> {
        match self.socket.recv_from(buf) {
            Ok((len, src)) => Ok(Some((len, src))),
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

/// Shared in-memory packet hub allowing full multi-threaded `serve` + `join` tests
/// without OS `sendto` permissions.
#[derive(Default)]
struct HubState {
    next_port: u16,
    queues: BTreeMap<SocketAddr, VecDeque<(SocketAddr, Vec<u8>)>>,
}

#[derive(Clone, Default)]
pub struct InMemoryHub {
    state: Arc<Mutex<HubState>>,
}

impl InMemoryHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bind(&self, port: u16) -> io::Result<InMemoryDatagramIo> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| io::Error::new(ErrorKind::Other, "hub mutex poisoned"))?;
        let assigned = if port == 0 {
            let p = 48_000_u16.saturating_add(guard.next_port);
            guard.next_port = guard.next_port.saturating_add(1);
            p
        } else {
            port
        };
        let addr: SocketAddr = format!("127.0.0.1:{assigned}")
            .parse()
            .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e))?;
        if guard.queues.contains_key(&addr) {
            return Err(io::Error::new(
                ErrorKind::AddrInUse,
                "address already bound",
            ));
        }
        guard.queues.insert(addr, VecDeque::new());
        Ok(InMemoryDatagramIo {
            addr,
            hub: self.clone(),
        })
    }
}

/// One virtual endpoint attached to an [`InMemoryHub`].
pub struct InMemoryDatagramIo {
    addr: SocketAddr,
    hub: InMemoryHub,
}

impl DatagramIo for InMemoryDatagramIo {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.addr)
    }

    fn send_to(&mut self, buf: &[u8], addr: SocketAddr) -> io::Result<usize> {
        let mut guard = self
            .hub
            .state
            .lock()
            .map_err(|_| io::Error::new(ErrorKind::Other, "hub mutex poisoned"))?;
        if let Some(q) = guard.queues.get_mut(&addr) {
            q.push_back((self.addr, buf.to_vec()));
        }
        Ok(buf.len())
    }

    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, SocketAddr)>> {
        let mut guard = self
            .hub
            .state
            .lock()
            .map_err(|_| io::Error::new(ErrorKind::Other, "hub mutex poisoned"))?;
        let Some(q) = guard.queues.get_mut(&self.addr) else {
            return Ok(None);
        };
        let Some((src, data)) = q.pop_front() else {
            return Ok(None);
        };
        let copy_len = data.len().min(buf.len());
        buf[..copy_len].copy_from_slice(&data[..copy_len]);
        Ok(Some((copy_len, src)))
    }
}

/// Configuration for `net.serve`.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    pub bind: String,
    pub ticks: u64,
    pub expect_clients: usize,
    pub tick_rate: u32,
    pub seed: u64,
    pub timeout_ms: u64,
    pub ready_file: Option<String>,
    pub protocol_version: u32,
    /// Optional fixed step pacing override for fast deterministic tests.
    pub step_interval_ms: Option<u64>,
}

/// Result returned by `net.serve`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ServeResult {
    pub addr: String,
    pub clients: usize,
    pub ticks: u64,
    pub completed_ticks: u64,
    pub tick_rate: u32,
    pub snapshot_rate: u32,
    pub project_sha256: String,
    pub state_sha256: String,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub packets_dropped: u64,
    pub fragments_sent: u64,
    pub bytes_sent: u64,
    pub clamped_inputs: u64,
}

/// Configuration for `net.join`.
#[derive(Debug, Clone)]
pub struct JoinConfig {
    pub server: String,
    pub timeout_ms: u64,
    pub protocol_version: u32,
    pub inputs: Vec<InputEvent>,
}

/// Result returned by `net.join`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JoinResult {
    pub client_id: u8,
    pub server: String,
    pub owned_entity: Option<String>,
    pub ticks: u64,
    pub tick_rate: u32,
    pub project_sha256: String,
    pub state_sha256: String,
    pub corrections: u64,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub packets_dropped: u64,
}

struct ConnectedClient {
    id: u8,
    addr: SocketAddr,
    owned_entity: Option<String>,
    seen_seqs: BTreeSet<u32>,
    highest_seq: u32,
    baselines: BTreeMap<u64, ReplicatedState>,
    last_acked_baseline: Option<u64>,
    got_final_ack: bool,
    reassembler: FragmentReassembler,
}

fn validate_timeout_ms(timeout_ms: u64) -> Result<Duration> {
    if !(MIN_NET_TIMEOUT_MS..=MAX_NET_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(Error::new(
            Code::InputInvalid,
            "/timeout_ms",
            format!("timeout_ms must be in {MIN_NET_TIMEOUT_MS}..={MAX_NET_TIMEOUT_MS}"),
        ));
    }
    Ok(Duration::from_millis(timeout_ms))
}

fn write_ready_file(path: &Path, addr: &str, project_sha256: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/ready_file",
                format!("cannot create directory {}: {e}", parent.display()),
            )
        })?;
    }
    let tmp = parent.join(format!(".ready.formora-{}.tmp", std::process::id()));
    let body = serde_json::json!({
        "addr": addr,
        "project_sha256": project_sha256,
    });
    let bytes = serde_json::to_vec(&body).unwrap_or_default();
    fs::write(&tmp, bytes)
        .and_then(|_| fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            Error::new(
                Code::InputInvalid,
                "/ready_file",
                format!("failed writing ready file {}: {e}", path.display()),
            )
        })
}

#[derive(Default)]
struct TxStats {
    protocol_version: u32,
    next_msg_id: u32,
    packets_sent: u64,
    fragments_sent: u64,
    bytes_sent: u64,
}

impl TxStats {
    fn new(protocol_version: u32) -> Self {
        Self {
            protocol_version,
            next_msg_id: 1,
            packets_sent: 0,
            fragments_sent: 0,
            bytes_sent: 0,
        }
    }
}

fn send_message<IO: DatagramIo, T: Serialize>(
    io: &mut IO,
    addr: SocketAddr,
    kind: PacketKind,
    client_id: u8,
    payload: &T,
    tx: &mut TxStats,
) {
    let Ok(encoded) = encode_payload(payload) else {
        return;
    };
    let Ok(frags) = fragment_message(
        tx.protocol_version,
        kind,
        tx.next_msg_id,
        client_id,
        &encoded,
    ) else {
        return;
    };
    tx.next_msg_id = tx.next_msg_id.wrapping_add(1);
    for f in frags {
        if io.send_to(&f, addr).is_ok() {
            tx.packets_sent += 1;
            tx.fragments_sent += 1;
            tx.bytes_sent += f.len() as u64;
        }
    }
}

/// Runs the authoritative server loop over any [`DatagramIo`] implementation.
pub fn run_server_with_io<IO: DatagramIo>(
    io: &mut IO,
    scene: &Scene,
    net_cfg: &NetConfig,
    cfg: &ServeConfig,
) -> Result<ServeResult> {
    let timeout = validate_timeout_ms(cfg.timeout_ms)?;
    if cfg.ticks > MAX_TICKS {
        return Err(Error::new(
            Code::PlayTickLimit,
            "/ticks",
            format!("ticks {} exceeds limit of {MAX_TICKS}", cfg.ticks),
        ));
    }
    let max_clients = (net_cfg.max_clients as usize).min(MAX_NET_CLIENTS);
    if cfg.expect_clients == 0 || cfg.expect_clients > max_clients {
        let code = if cfg.expect_clients > max_clients {
            Code::NetServerFull
        } else {
            Code::InputInvalid
        };
        return Err(Error::new(
            code,
            "/expect_clients",
            format!(
                "expect_clients {} must be in 1..={max_clients}",
                cfg.expect_clients
            ),
        ));
    }

    let local_addr = io.local_addr().map_err(|e| {
        Error::new(
            Code::NetBindFailed,
            "/bind",
            format!("local_addr failed: {e}"),
        )
    })?;
    let project_sha = project_content_hash(scene);
    if let Some(ready) = &cfg.ready_file {
        write_ready_file(Path::new(ready), &local_addr.to_string(), &project_sha)?;
    }

    let mut runtime = Runtime::from_scene(scene, cfg.tick_rate, cfg.seed, cfg.ticks)?;
    let ownable = ownable_entities(scene);
    let initial_rep = ReplicatedState::from_runtime(&runtime, net_cfg);

    let mut clients: BTreeMap<SocketAddr, ConnectedClient> = BTreeMap::new();
    let mut tx = TxStats::new(cfg.protocol_version);
    let mut packets_received = 0_u64;
    let mut packets_dropped = 0_u64;
    let mut clamped_inputs = 0_u64;
    let mut recv_buf = [0_u8; MAX_UDP_PAYLOAD_BYTES + 64];

    // Phase 1: accept expected clients with handshake checks.
    let accept_deadline = Instant::now() + timeout;
    while clients.len() < cfg.expect_clients {
        if Instant::now() >= accept_deadline {
            return Err(Error::new(
                Code::NetTimeout,
                "",
                format!(
                    "timed out waiting for {} clients (connected {})",
                    cfg.expect_clients,
                    clients.len()
                ),
            ));
        }
        match io.recv_from(&mut recv_buf) {
            Ok(Some((len, src))) => {
                packets_received += 1;
                let Ok((header, body)) = decode_datagram(&recv_buf[..len]) else {
                    packets_dropped += 1;
                    continue;
                };
                if header.kind != PacketKind::Hello {
                    packets_dropped += 1;
                    continue;
                }
                if header.protocol_version != cfg.protocol_version {
                    let rej = RejectPayload {
                        code: Code::NetVersionMismatch.as_str().to_owned(),
                        message: format!(
                            "protocol version {} does not match server version {}",
                            header.protocol_version, cfg.protocol_version
                        ),
                    };
                    send_message(
                        io,
                        src,
                        PacketKind::Reject,
                        UNASSIGNED_CLIENT_ID,
                        &rej,
                        &mut tx,
                    );
                    continue;
                }
                let Ok(hello) = decode_payload::<HelloPayload>(body) else {
                    packets_dropped += 1;
                    continue;
                };
                if hello.project_sha256 != project_sha {
                    let rej = RejectPayload {
                        code: Code::NetProjectMismatch.as_str().to_owned(),
                        message: format!(
                            "client project hash {} does not match server hash {}",
                            hello.project_sha256, project_sha
                        ),
                    };
                    send_message(
                        io,
                        src,
                        PacketKind::Reject,
                        UNASSIGNED_CLIENT_ID,
                        &rej,
                        &mut tx,
                    );
                    continue;
                }
                if let Some(existing) = clients.get(&src) {
                    let welcome = WelcomePayload {
                        client_id: existing.id,
                        tick_rate: cfg.tick_rate,
                        snapshot_rate: net_cfg.snapshot_rate,
                        interpolation_ms: net_cfg.interpolation_ms,
                        max_input_speed: effective_max_speed(
                            scene,
                            net_cfg,
                            existing.owned_entity.as_deref(),
                        ),
                        ticks: cfg.ticks,
                        owned_entity: existing.owned_entity.clone(),
                        seed: cfg.seed,
                    };
                    send_message(io, src, PacketKind::Welcome, existing.id, &welcome, &mut tx);
                    continue;
                }
                if clients.len() >= max_clients {
                    let rej = RejectPayload {
                        code: Code::NetServerFull.as_str().to_owned(),
                        message: format!("server is full ({max_clients} clients)"),
                    };
                    send_message(
                        io,
                        src,
                        PacketKind::Reject,
                        UNASSIGNED_CLIENT_ID,
                        &rej,
                        &mut tx,
                    );
                    continue;
                }
                let id = clients.len() as u8;
                let owned_entity = ownable.get(usize::from(id)).cloned();
                let mut baselines = BTreeMap::new();
                baselines.insert(0, initial_rep.clone());
                let welcome = WelcomePayload {
                    client_id: id,
                    tick_rate: cfg.tick_rate,
                    snapshot_rate: net_cfg.snapshot_rate,
                    interpolation_ms: net_cfg.interpolation_ms,
                    max_input_speed: effective_max_speed(scene, net_cfg, owned_entity.as_deref()),
                    ticks: cfg.ticks,
                    owned_entity: owned_entity.clone(),
                    seed: cfg.seed,
                };
                clients.insert(
                    src,
                    ConnectedClient {
                        id,
                        addr: src,
                        owned_entity,
                        seen_seqs: BTreeSet::new(),
                        highest_seq: 0,
                        baselines,
                        last_acked_baseline: Some(0),
                        got_final_ack: false,
                        reassembler: FragmentReassembler::new(),
                    },
                );
                send_message(io, src, PacketKind::Welcome, id, &welcome, &mut tx);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Err(_) => {
                packets_dropped += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    // Phase 2: step authoritative ticks and replicate delta snapshots.
    let snap_interval = snapshot_interval_ticks(cfg.tick_rate, net_cfg.snapshot_rate);
    let step_interval = match cfg.step_interval_ms {
        Some(ms) => Duration::from_millis(ms),
        None => Duration::from_secs_f64(1.0 / f64::from(cfg.tick_rate)),
    };
    let mut input_queue: BTreeMap<u64, Vec<InputEvent>> = BTreeMap::new();
    let mut next_tick_at = Instant::now();

    for tick in 0..cfg.ticks {
        let wait_until = next_tick_at + step_interval;
        loop {
            while let Ok(Some((len, src))) = io.recv_from(&mut recv_buf) {
                packets_received += 1;
                handle_server_datagram(
                    io,
                    &recv_buf[..len],
                    src,
                    scene,
                    net_cfg,
                    &runtime,
                    &project_sha,
                    max_clients,
                    tick,
                    &mut clients,
                    &mut input_queue,
                    &mut tx,
                    &mut packets_dropped,
                    &mut clamped_inputs,
                );
            }
            let now = Instant::now();
            if now >= wait_until {
                next_tick_at = wait_until;
                break;
            }
            std::thread::sleep((wait_until - now).min(Duration::from_millis(2)));
        }

        let tick_inputs = input_queue.remove(&tick).unwrap_or_default();
        runtime.step_tick(&tick_inputs);
        let completed = runtime.completed_ticks();

        if completed % snap_interval == 0 {
            let cur_rep = ReplicatedState::from_runtime(&runtime, net_cfg);
            for client in clients.values_mut() {
                let base_tick = client.last_acked_baseline;
                let base = base_tick.and_then(|t| client.baselines.get(&t));
                let snap = cur_rep.to_snapshot_payload(
                    completed,
                    base_tick,
                    base,
                    false,
                    client.highest_seq,
                );
                send_message(
                    io,
                    client.addr,
                    PacketKind::SnapshotFrag,
                    client.id,
                    &snap,
                    &mut tx,
                );
                client.baselines.insert(completed, cur_rep.clone());
                while client.baselines.len() > 64 {
                    if let Some(oldest) = client.baselines.keys().next().copied() {
                        client.baselines.remove(&oldest);
                    }
                }
            }
        }
    }

    // Drain any late inputs targeting ticks <= cfg.ticks? No: server is authoritative at cfg.ticks.
    // Phase 3: reliable final snapshot broadcast until all clients ack or timeout.
    let final_rep = ReplicatedState::from_runtime(&runtime, net_cfg);
    let final_hash = final_rep.sha256_hex();
    let final_tick = runtime.completed_ticks();
    let final_deadline = Instant::now() + timeout;
    let mut last_send = Instant::now() - Duration::from_secs(1);

    while !clients.values().all(|c| c.got_final_ack) && Instant::now() < final_deadline {
        if last_send.elapsed() >= Duration::from_millis(100) {
            last_send = Instant::now();
            for client in clients.values() {
                if client.got_final_ack {
                    continue;
                }
                let snap =
                    final_rep.to_snapshot_payload(final_tick, None, None, true, client.highest_seq);
                send_message(
                    io,
                    client.addr,
                    PacketKind::SnapshotFrag,
                    client.id,
                    &snap,
                    &mut tx,
                );
            }
        }
        while let Ok(Some((len, src))) = io.recv_from(&mut recv_buf) {
            packets_received += 1;
            let Ok((header, body)) = decode_datagram(&recv_buf[..len]) else {
                packets_dropped += 1;
                continue;
            };
            if header.kind == PacketKind::FinalAck {
                if let Some(client) = clients.get_mut(&src) {
                    if decode_payload::<FinalAckPayload>(body).is_ok() {
                        client.got_final_ack = true;
                    } else {
                        packets_dropped += 1;
                    }
                } else {
                    packets_dropped += 1;
                }
            } else {
                handle_server_datagram(
                    io,
                    &recv_buf[..len],
                    src,
                    scene,
                    net_cfg,
                    &runtime,
                    &project_sha,
                    max_clients,
                    final_tick,
                    &mut clients,
                    &mut input_queue,
                    &mut tx,
                    &mut packets_dropped,
                    &mut clamped_inputs,
                );
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    Ok(ServeResult {
        addr: local_addr.to_string(),
        clients: clients.len(),
        ticks: cfg.ticks,
        completed_ticks: final_tick,
        tick_rate: cfg.tick_rate,
        snapshot_rate: net_cfg.snapshot_rate,
        project_sha256: project_sha,
        state_sha256: final_hash,
        packets_sent: tx.packets_sent,
        packets_received,
        packets_dropped,
        fragments_sent: tx.fragments_sent,
        bytes_sent: tx.bytes_sent,
        clamped_inputs,
    })
}

#[allow(clippy::too_many_arguments)]
fn handle_server_datagram<IO: DatagramIo>(
    io: &mut IO,
    raw: &[u8],
    src: SocketAddr,
    scene: &Scene,
    net_cfg: &NetConfig,
    runtime: &Runtime,
    project_sha: &str,
    max_clients: usize,
    current_tick: u64,
    clients: &mut BTreeMap<SocketAddr, ConnectedClient>,
    input_queue: &mut BTreeMap<u64, Vec<InputEvent>>,
    tx: &mut TxStats,
    packets_dropped: &mut u64,
    clamped_inputs: &mut u64,
) {
    let Ok((header, body)) = decode_datagram(raw) else {
        *packets_dropped += 1;
        return;
    };
    if header.kind == PacketKind::Hello {
        if header.protocol_version != tx.protocol_version {
            let rej = RejectPayload {
                code: Code::NetVersionMismatch.as_str().to_owned(),
                message: format!(
                    "protocol version {} does not match server version {}",
                    header.protocol_version, tx.protocol_version
                ),
            };
            send_message(io, src, PacketKind::Reject, UNASSIGNED_CLIENT_ID, &rej, tx);
            return;
        }
        if let Ok(hello) = decode_payload::<HelloPayload>(body) {
            if hello.project_sha256 != project_sha {
                let rej = RejectPayload {
                    code: Code::NetProjectMismatch.as_str().to_owned(),
                    message: "project content hash mismatch".into(),
                };
                send_message(io, src, PacketKind::Reject, UNASSIGNED_CLIENT_ID, &rej, tx);
                return;
            }
        }
        if !clients.contains_key(&src) && clients.len() >= max_clients {
            let rej = RejectPayload {
                code: Code::NetServerFull.as_str().to_owned(),
                message: format!("server is full ({max_clients} clients)"),
            };
            send_message(io, src, PacketKind::Reject, UNASSIGNED_CLIENT_ID, &rej, tx);
        }
        return;
    }

    let Some(client) = clients.get_mut(&src) else {
        *packets_dropped += 1;
        return;
    };
    match header.kind {
        PacketKind::Input => {
            if let Ok(Some(full)) = client.reassembler.push(&header, body) {
                if let Ok(payload) = decode_payload::<ClientInputPayload>(&full) {
                    if !client.seen_seqs.insert(payload.seq) {
                        *packets_dropped += 1;
                        return;
                    }
                    if payload.seq > client.highest_seq {
                        client.highest_seq = payload.seq;
                    }
                    let plain: Vec<InputEvent> = payload
                        .events
                        .into_iter()
                        .map(|e| e.to_input_event())
                        .collect();
                    let (clean, c_cnt, d_cnt) =
                        sanitize_and_clamp_client_inputs(scene, net_cfg, runtime, &plain);
                    *clamped_inputs += c_cnt;
                    *packets_dropped += d_cnt;
                    let target_tick = payload.tick.max(current_tick);
                    input_queue.entry(target_tick).or_default().extend(clean);
                } else {
                    *packets_dropped += 1;
                }
            }
        }
        PacketKind::SnapshotAck => {
            if let Ok(ack) = decode_payload::<SnapshotAckPayload>(body) {
                if client
                    .last_acked_baseline
                    .is_none_or(|prev| ack.tick > prev)
                    && client.baselines.contains_key(&ack.tick)
                {
                    client.last_acked_baseline = Some(ack.tick);
                    client.baselines.retain(|t, _| *t >= ack.tick);
                }
            } else {
                *packets_dropped += 1;
            }
        }
        _ => {
            *packets_dropped += 1;
        }
    }
}

/// Runs the client handshake, input sending, prediction/reconciliation, and final snapshot
/// collection over any [`DatagramIo`] implementation.
pub fn run_client_with_io<IO: DatagramIo>(
    io: &mut IO,
    scene: &Scene,
    net_cfg: &NetConfig,
    cfg: &JoinConfig,
) -> Result<JoinResult> {
    let timeout = validate_timeout_ms(cfg.timeout_ms)?;
    let server_addr: SocketAddr = cfg.server.parse().map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/server",
            format!("invalid server socket address {:?}: {e}", cfg.server),
        )
    })?;
    let project_sha = project_content_hash(scene);
    let mut tx = TxStats::new(cfg.protocol_version);
    let mut packets_received = 0_u64;
    let mut packets_dropped = 0_u64;
    let mut recv_buf = [0_u8; MAX_UDP_PAYLOAD_BYTES + 64];

    // Phase 1: Hello -> Welcome (or Reject).
    let hello = HelloPayload {
        project_sha256: project_sha.clone(),
    };
    let handshake_deadline = Instant::now() + timeout;
    let mut last_hello = Instant::now() - Duration::from_secs(1);
    let welcome = loop {
        if Instant::now() >= handshake_deadline {
            return Err(Error::new(
                Code::NetTimeout,
                "/server",
                format!(
                    "handshake with {} timed out after {} ms",
                    cfg.server, cfg.timeout_ms
                ),
            ));
        }
        if last_hello.elapsed() >= Duration::from_millis(100) {
            last_hello = Instant::now();
            send_message(
                io,
                server_addr,
                PacketKind::Hello,
                UNASSIGNED_CLIENT_ID,
                &hello,
                &mut tx,
            );
        }
        match io.recv_from(&mut recv_buf) {
            Ok(Some((len, _))) => {
                packets_received += 1;
                let Ok((header, body)) = decode_datagram(&recv_buf[..len]) else {
                    packets_dropped += 1;
                    continue;
                };
                match header.kind {
                    PacketKind::Welcome => {
                        if let Ok(w) = decode_payload::<WelcomePayload>(body) {
                            break w;
                        }
                        packets_dropped += 1;
                    }
                    PacketKind::Reject => {
                        if let Ok(r) = decode_payload::<RejectPayload>(body) {
                            let code = Code::from_name(&r.code).unwrap_or(Code::InputInvalid);
                            return Err(Error::new(code, "", r.message));
                        }
                        packets_dropped += 1;
                    }
                    _ => {
                        packets_dropped += 1;
                    }
                }
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => {
                packets_dropped += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };

    // Phase 2: Send client inputs, predict locally, reconcile incoming snapshots until final snapshot.
    let mut predictor = Runtime::from_scene(scene, welcome.tick_rate, welcome.seed, welcome.ticks)?;
    let mut replicated = ReplicatedState::from_runtime(&predictor, net_cfg);
    let mut prediction_history: BTreeMap<u64, EntityReplicatedState> = BTreeMap::new();
    let mut reassembler = FragmentReassembler::new();
    let mut corrections = 0_u64;
    let mut next_input_seq = 1_u32;

    // Group input events by tick and send them immediately with per-tick seqs.
    let mut by_tick: BTreeMap<u64, Vec<InputEvent>> = BTreeMap::new();
    for ev in &cfg.inputs {
        by_tick.entry(ev.tick).or_default().push(ev.clone());
    }
    for (&tick, evs) in &by_tick {
        let payload = ClientInputPayload {
            seq: next_input_seq,
            tick,
            events: evs
                .iter()
                .cloned()
                .map(|e| NetInputEvent::from_input_event(e, Some(welcome.client_id)))
                .collect(),
        };
        next_input_seq = next_input_seq.wrapping_add(1);
        send_message(
            io,
            server_addr,
            PacketKind::Input,
            welcome.client_id,
            &payload,
            &mut tx,
        );
    }

    // Generous session deadline covering full server run duration + timeout.
    let run_budget =
        Duration::from_secs_f64((welcome.ticks as f64 / f64::from(welcome.tick_rate.max(1))) + 1.0);
    let session_deadline = Instant::now() + run_budget + timeout;

    let final_hash = loop {
        if Instant::now() >= session_deadline {
            return Err(Error::new(
                Code::NetTimeout,
                "/server",
                "timed out waiting for server final snapshot",
            ));
        }
        match io.recv_from(&mut recv_buf) {
            Ok(Some((len, _))) => {
                packets_received += 1;
                let Ok((header, body)) = decode_datagram(&recv_buf[..len]) else {
                    packets_dropped += 1;
                    continue;
                };
                if header.kind != PacketKind::SnapshotFrag {
                    packets_dropped += 1;
                    continue;
                }
                match reassembler.push(&header, body) {
                    Ok(Some(full)) => {
                        let Ok(snap) = decode_payload::<SnapshotPayload>(&full) else {
                            packets_dropped += 1;
                            continue;
                        };
                        // Advance predictor up to snap.tick before comparing.
                        while predictor.completed_ticks() < snap.tick {
                            let t = predictor.completed_ticks();
                            let evs = by_tick.get(&t).cloned().unwrap_or_default();
                            predictor.step_tick(&evs);
                            if let Some(owned) = &welcome.owned_entity {
                                let rep = ReplicatedState::from_runtime(&predictor, net_cfg);
                                if let Some(st) = rep.entities.get(owned) {
                                    prediction_history.insert(t + 1, st.clone());
                                }
                            }
                        }
                        replicated.apply_snapshot(&snap);
                        if !snap.is_final {
                            if let Some(owned) = &welcome.owned_entity {
                                if let (Some(prior), Some(auth)) = (
                                    prediction_history.get(&snap.tick),
                                    replicated.entities.get(owned),
                                ) {
                                    if prior.differs_from(auth, CORRECTION_EPSILON) {
                                        corrections += 1;
                                        replicated.apply_entity_to_runtime(&mut predictor, owned);
                                    }
                                }
                            }
                            let ack = SnapshotAckPayload {
                                tick: snap.tick,
                                ack_seq: snap.ack_input_seq,
                            };
                            send_message(
                                io,
                                server_addr,
                                PacketKind::SnapshotAck,
                                welcome.client_id,
                                &ack,
                                &mut tx,
                            );
                        } else {
                            let hash = replicated.sha256_hex();
                            let fack = FinalAckPayload {
                                tick: snap.tick,
                                state_sha256: hash.clone(),
                            };
                            // Send FinalAck redundantly once so server completes promptly.
                            for _ in 0..2 {
                                send_message(
                                    io,
                                    server_addr,
                                    PacketKind::FinalAck,
                                    welcome.client_id,
                                    &fack,
                                    &mut tx,
                                );
                            }
                            break hash;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        packets_dropped += 1;
                    }
                }
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Err(_) => {
                packets_dropped += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    };

    Ok(JoinResult {
        client_id: welcome.client_id,
        server: cfg.server.clone(),
        owned_entity: welcome.owned_entity,
        ticks: welcome.ticks,
        tick_rate: welcome.tick_rate,
        project_sha256: project_sha,
        state_sha256: final_hash,
        corrections,
        packets_sent: tx.packets_sent,
        packets_received,
        packets_dropped,
    })
}

/// Runs `net.serve` over a real `std::net::UdpSocket`.
pub fn serve_udp(scene: &Scene, net_cfg: &NetConfig, cfg: &ServeConfig) -> Result<ServeResult> {
    let mut io = UdpDatagramIo::bind(&cfg.bind)?;
    run_server_with_io(&mut io, scene, net_cfg, cfg)
}

/// Runs `net.join` over a real `std::net::UdpSocket`.
pub fn join_udp(scene: &Scene, net_cfg: &NetConfig, cfg: &JoinConfig) -> Result<JoinResult> {
    let mut io = UdpDatagramIo::bind("127.0.0.1:0")?;
    run_client_with_io(&mut io, scene, net_cfg, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::fuzz_packet_decoder;
    use formora_core::game::{CharacterComponent, EntityGameComponents, NET_PROTOCOL_VERSION};
    use formora_core::scene::{Entity, EntityKind, Geometry, Transform};
    use serde_json::json;

    fn test_scene() -> Scene {
        let mut scene = Scene::default();
        for (id, pos) in [("p0", [0.0, 0.0, 0.0]), ("p1", [0.0, 2.0, 0.0])] {
            scene.entities.insert(
                id.into(),
                Entity {
                    name: id.into(),
                    parent: None,
                    transform: Transform {
                        translation: pos,
                        ..Transform::default()
                    },
                    content: EntityKind::Mesh {
                        geometry: Geometry::Cube {
                            size: [0.5, 0.5, 1.0],
                        },
                        material: None,
                    },
                },
            );
            scene.game.components.insert(
                id.into(),
                EntityGameComponents {
                    character: Some(CharacterComponent {
                        radius: 0.3,
                        height: 1.6,
                        speed: 4.0,
                    }),
                    ..EntityGameComponents::default()
                },
            );
        }
        scene
    }

    #[test]
    fn in_memory_serve_and_two_joins_converge() {
        let hub = InMemoryHub::new();
        let mut s_io = hub.bind(0).unwrap();
        let s_addr = s_io.local_addr().unwrap().to_string();
        let mut c0_io = hub.bind(0).unwrap();
        let mut c1_io = hub.bind(0).unwrap();

        let scene = test_scene();
        let net_cfg = NetConfig::default();

        let server_addr = s_addr.clone();
        let s_scene = scene.clone();
        let s_net = net_cfg.clone();
        let s_handle = std::thread::spawn(move || {
            run_server_with_io(
                &mut s_io,
                &s_scene,
                &s_net,
                &ServeConfig {
                    bind: s_addr,
                    ticks: 60,
                    expect_clients: 2,
                    tick_rate: 60,
                    seed: 7,
                    timeout_ms: 2_000,
                    ready_file: None,
                    protocol_version: NET_PROTOCOL_VERSION,
                    step_interval_ms: Some(1),
                },
            )
        });

        let c0_scene = scene.clone();
        let c0_net = net_cfg.clone();
        let c0_addr = server_addr.clone();
        let c0_handle = std::thread::spawn(move || {
            run_client_with_io(
                &mut c0_io,
                &c0_scene,
                &c0_net,
                &JoinConfig {
                    server: c0_addr,
                    timeout_ms: 2_000,
                    protocol_version: NET_PROTOCOL_VERSION,
                    inputs: vec![InputEvent {
                        tick: 0,
                        action: "set_velocity".into(),
                        entity: Some("p0".into()),
                        value: Some(json!({"linear": [2.0, 0.0, 0.0]})),
                    }],
                },
            )
        });

        let c1_scene = scene.clone();
        let c1_net = net_cfg.clone();
        let c1_handle = std::thread::spawn(move || {
            run_client_with_io(
                &mut c1_io,
                &c1_scene,
                &c1_net,
                &JoinConfig {
                    server: server_addr,
                    timeout_ms: 2_000,
                    protocol_version: NET_PROTOCOL_VERSION,
                    inputs: vec![InputEvent {
                        tick: 5,
                        action: "set_velocity".into(),
                        entity: Some("p1".into()),
                        value: Some(json!({"linear": [0.0, 1.5, 0.0]})),
                    }],
                },
            )
        });

        let sr = s_handle.join().unwrap().unwrap();
        let r0 = c0_handle.join().unwrap().unwrap();
        let r1 = c1_handle.join().unwrap().unwrap();
        assert_eq!(sr.clients, 2);
        assert_eq!(r0.state_sha256, sr.state_sha256);
        assert_eq!(r1.state_sha256, sr.state_sha256);
    }

    #[test]
    fn in_memory_project_mismatch_and_version_mismatch_and_timeout() {
        let hub = InMemoryHub::new();
        let mut s_io = hub.bind(0).unwrap();
        let s_addr = s_io.local_addr().unwrap().to_string();
        let mut c_mm_io = hub.bind(0).unwrap();
        let mut c_ver_io = hub.bind(0).unwrap();
        let mut c_ok_io = hub.bind(0).unwrap();

        let scene = test_scene();
        let mut diff_scene = scene.clone();
        diff_scene.entities.insert(
            "extra".into(),
            Entity {
                name: "extra".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        let net_cfg = NetConfig::default();

        let s_scene = scene.clone();
        let s_net = net_cfg.clone();
        let s_addr_clone = s_addr.clone();
        let s_handle = std::thread::spawn(move || {
            run_server_with_io(
                &mut s_io,
                &s_scene,
                &s_net,
                &ServeConfig {
                    bind: s_addr_clone,
                    ticks: 10,
                    expect_clients: 1,
                    tick_rate: 60,
                    seed: 1,
                    timeout_ms: 2_000,
                    ready_file: None,
                    protocol_version: NET_PROTOCOL_VERSION,
                    step_interval_ms: Some(1),
                },
            )
        });

        let mm_err = run_client_with_io(
            &mut c_mm_io,
            &diff_scene,
            &net_cfg,
            &JoinConfig {
                server: s_addr.clone(),
                timeout_ms: 1_000,
                protocol_version: NET_PROTOCOL_VERSION,
                inputs: vec![],
            },
        )
        .unwrap_err();
        assert_eq!(mm_err.code, Code::NetProjectMismatch);

        let ver_err = run_client_with_io(
            &mut c_ver_io,
            &scene,
            &net_cfg,
            &JoinConfig {
                server: s_addr.clone(),
                timeout_ms: 1_000,
                protocol_version: 999,
                inputs: vec![],
            },
        )
        .unwrap_err();
        assert_eq!(ver_err.code, Code::NetVersionMismatch);

        let ok = run_client_with_io(
            &mut c_ok_io,
            &scene,
            &net_cfg,
            &JoinConfig {
                server: s_addr,
                timeout_ms: 2_000,
                protocol_version: NET_PROTOCOL_VERSION,
                inputs: vec![],
            },
        )
        .unwrap();
        let sr = s_handle.join().unwrap().unwrap();
        assert_eq!(ok.state_sha256, sr.state_sha256);

        // Timeout against non-existent hub endpoint.
        let mut lone_io = hub.bind(0).unwrap();
        let timeout_err = run_client_with_io(
            &mut lone_io,
            &scene,
            &net_cfg,
            &JoinConfig {
                server: "127.0.0.1:49999".into(),
                timeout_ms: 150,
                protocol_version: NET_PROTOCOL_VERSION,
                inputs: vec![],
            },
        )
        .unwrap_err();
        assert_eq!(timeout_err.code, Code::NetTimeout);
    }

    #[test]
    fn fuzz_10000_packets_drops_all() {
        assert_eq!(fuzz_packet_decoder(1337, 10_000), 10_000);
    }

    #[test]
    fn protocol_fragment_reassembly_and_rejection_edges() {
        use crate::net::protocol::{DropReason, HEADER_LEN, MAX_FRAGMENT_PAYLOAD, encode_datagram};
        let mut big = Vec::with_capacity(MAX_FRAGMENT_PAYLOAD * 2 + 123);
        for i in 0..(MAX_FRAGMENT_PAYLOAD * 2 + 123) {
            big.push((i % 251) as u8);
        }
        let frags =
            fragment_message(NET_PROTOCOL_VERSION, PacketKind::SnapshotFrag, 7, 0, &big).unwrap();
        assert_eq!(frags.len(), 3);
        for f in &frags {
            assert!(f.len() <= MAX_UDP_PAYLOAD_BYTES);
        }
        // Deliver out of order: 2, 0, duplicate 0, 1.
        let mut re = FragmentReassembler::new();
        let (h2, b2) = decode_datagram(&frags[2]).unwrap();
        assert_eq!(re.push(&h2, b2), Ok(None));
        let (h0, b0) = decode_datagram(&frags[0]).unwrap();
        assert_eq!(re.push(&h0, b0), Ok(None));
        assert_eq!(re.push(&h0, b0), Err(DropReason::DuplicateFragment));
        let (h1, b1) = decode_datagram(&frags[1]).unwrap();
        assert_eq!(re.push(&h1, b1), Ok(Some(big)));

        // Corrupt CRC rejected.
        let mut bad = frags[0].clone();
        bad[HEADER_LEN] ^= 0xFF;
        assert_eq!(decode_datagram(&bad), Err(DropReason::BadChecksum));

        // Oversized (> 1200 bytes) rejected.
        let oversized = vec![0_u8; MAX_UDP_PAYLOAD_BYTES + 1];
        assert_eq!(decode_datagram(&oversized), Err(DropReason::TooLarge));

        // Truncated (< 24 bytes) rejected.
        assert_eq!(decode_datagram(&[1, 2, 3]), Err(DropReason::TooShort));

        // Bad fragment header rejected.
        assert_eq!(
            encode_datagram(NET_PROTOCOL_VERSION, PacketKind::Input, 2, 2, 1, 0, b"hi"),
            Err(DropReason::BadFragmentHeader)
        );
    }

    #[test]
    fn in_memory_server_full_rejects_extra_client_and_drops_server_only_actions() {
        let hub = InMemoryHub::new();
        let mut s_io = hub.bind(0).unwrap();
        let s_addr = s_io.local_addr().unwrap().to_string();
        let mut c0_io = hub.bind(0).unwrap();
        let mut c1_io = hub.bind(0).unwrap();

        let scene = test_scene();
        let net_cfg = NetConfig {
            max_clients: 1,
            ..NetConfig::default()
        };
        let s_scene = scene.clone();
        let s_net = net_cfg.clone();
        let s_addr_clone = s_addr.clone();
        let s_handle = std::thread::spawn(move || {
            run_server_with_io(
                &mut s_io,
                &s_scene,
                &s_net,
                &ServeConfig {
                    bind: s_addr_clone,
                    ticks: 20,
                    expect_clients: 1,
                    tick_rate: 60,
                    seed: 2,
                    timeout_ms: 2_000,
                    ready_file: None,
                    protocol_version: NET_PROTOCOL_VERSION,
                    step_interval_ms: Some(1),
                },
            )
        });

        let c0_scene = scene.clone();
        let c0_net = net_cfg.clone();
        let c0_addr = s_addr.clone();
        let c0_handle = std::thread::spawn(move || {
            run_client_with_io(
                &mut c0_io,
                &c0_scene,
                &c0_net,
                &JoinConfig {
                    server: c0_addr,
                    timeout_ms: 2_000,
                    protocol_version: NET_PROTOCOL_VERSION,
                    // Attempt unauthorized server-only teleport from client.
                    inputs: vec![InputEvent {
                        tick: 0,
                        action: "teleport".into(),
                        entity: Some("p0".into()),
                        value: Some(json!([99.0, 0.0, 0.0])),
                    }],
                },
            )
        });

        // Give c0 a brief head start so c1 hits full server.
        std::thread::sleep(Duration::from_millis(20));
        let full_err = run_client_with_io(
            &mut c1_io,
            &scene,
            &net_cfg,
            &JoinConfig {
                server: s_addr,
                timeout_ms: 1_000,
                protocol_version: NET_PROTOCOL_VERSION,
                inputs: vec![],
            },
        );
        let sr = s_handle.join().unwrap().unwrap();
        let r0 = c0_handle.join().unwrap().unwrap();
        assert_eq!(r0.state_sha256, sr.state_sha256);
        // Client teleport must have been dropped by server.
        assert!(sr.packets_dropped >= 1, "expected dropped teleport: {sr:?}");
        if let Err(err) = full_err {
            assert!(
                matches!(err.code, Code::NetServerFull | Code::NetTimeout),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn udp_bind_invalid_addr_returns_net_bind_failed() {
        let err = UdpDatagramIo::bind("not-an-address").err().unwrap();
        assert_eq!(err.code, Code::NetBindFailed);
    }
}
