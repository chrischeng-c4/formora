//! Single-process deterministic multiplayer simulator (`net.simulate`).
//! Zero threads, zero hash maps, zero system clocks; driven solely by explicit `seed`.
use crate::net::protocol::{
    ClientInputPayload, FragmentReassembler, PacketKind, SnapshotAckPayload, SnapshotPayload,
    decode_datagram, decode_payload, encode_payload, fragment_message,
};
use crate::net::{
    CORRECTION_EPSILON, EntityReplicatedState, NetInputEvent, ReplicatedState,
    apply_server_only_events, dist3, ms_to_ticks, ownable_entities,
    sanitize_and_clamp_client_inputs, snapshot_interval_ticks,
};
use crate::replay::InputEvent;
use crate::rng::DeterministicRng;
use crate::runtime::Runtime;
use formora_core::error::{Code, Error};
use formora_core::game::{
    MAX_NET_CLIENTS, MAX_TICKS, NET_PROTOCOL_VERSION, NetConfig, normalize_f64,
};
use formora_core::operation::Result;
use formora_core::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Configuration for `net.simulate`.
#[derive(Debug, Clone)]
pub struct NetSimConfig {
    pub clients: usize,
    pub ticks: u64,
    pub tick_rate: u32,
    pub snapshot_rate: u32,
    pub interpolation_ms: u32,
    pub latency_ms: u32,
    pub jitter_ms: u32,
    pub loss: f64,
    pub seed: u64,
    pub fuzz_packets: u32,
    pub inputs: Vec<NetInputEvent>,
    pub server_events: Vec<InputEvent>,
}

/// Convergence record for a server-only teleport event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TeleportConvergence {
    pub entity: String,
    pub applied_tick: u64,
    pub converged_tick: Option<u64>,
    pub ticks_to_converge: Option<u64>,
    pub position_error: f64,
}

/// Per-client diagnostics returned by `net.simulate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClientSimDiagnostics {
    pub client_id: u8,
    pub owned_entity: Option<String>,
    pub state_sha256: String,
    pub corrections: u64,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub packets_dropped: u64,
    pub final_position_error: f64,
}

/// Full result returned by `net.simulate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NetSimResult {
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub clients: usize,
    pub ticks: u64,
    pub tick_rate: u32,
    pub snapshot_rate: u32,
    pub interpolation_ms: u32,
    pub latency_ms: u32,
    pub jitter_ms: u32,
    pub loss: f64,
    pub seed: u64,
    pub server_state_sha256: String,
    pub client_state_sha256: Vec<String>,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub packets_dropped: u64,
    pub fuzz_dropped_packets: u64,
    pub fragments_sent: u64,
    pub max_datagram_bytes: usize,
    pub bytes_sent: u64,
    pub corrections: Vec<u64>,
    pub total_corrections: u64,
    pub clamped_inputs: u64,
    pub max_server_tick_displacement: f64,
    pub max_client_position_error: f64,
    pub server_entity_positions: BTreeMap<String, [f64; 3]>,
    pub teleport_convergence: Vec<TeleportConvergence>,
    pub client_diagnostics: Vec<ClientSimDiagnostics>,
}

#[derive(Debug, Clone)]
struct InFlightPacket {
    deliver_tick: u64,
    seq: u64,
    bytes: Vec<u8>,
}

/// Ordered deterministic simulated network queue with latency, jitter, and loss.
struct SimLink {
    rng: DeterministicRng,
    latency_ms: f64,
    jitter_ms: f64,
    loss: f64,
    tick_rate: u32,
    next_seq: u64,
    queue: Vec<InFlightPacket>,
    sent: u64,
    received: u64,
    dropped: u64,
    bytes_sent: u64,
    max_datagram_bytes: usize,
}

impl SimLink {
    fn new(
        seed: u64,
        stream_id: &str,
        latency_ms: u32,
        jitter_ms: u32,
        loss: f64,
        tick_rate: u32,
    ) -> Self {
        Self {
            rng: DeterministicRng::from_stream(seed, stream_id),
            latency_ms: f64::from(latency_ms),
            jitter_ms: f64::from(jitter_ms),
            loss,
            tick_rate,
            next_seq: 0,
            queue: Vec::new(),
            sent: 0,
            received: 0,
            dropped: 0,
            bytes_sent: 0,
            max_datagram_bytes: 0,
        }
    }

    fn send(&mut self, current_tick: u64, datagram: Vec<u8>) {
        self.sent += 1;
        self.bytes_sent += datagram.len() as u64;
        if datagram.len() > self.max_datagram_bytes {
            self.max_datagram_bytes = datagram.len();
        }
        if self.loss >= 1.0 || (self.loss > 0.0 && self.rng.next_unit_f64() < self.loss) {
            self.dropped += 1;
            return;
        }
        let jitter = if self.jitter_ms > 0.0 {
            self.rng.next_range_f64(-self.jitter_ms, self.jitter_ms)
        } else {
            0.0
        };
        let eff_ms = (self.latency_ms + jitter).max(0.0);
        let delay_ticks = ms_to_ticks(eff_ms, self.tick_rate);
        let deliver_tick = current_tick + delay_ticks;
        let seq = self.next_seq;
        self.next_seq += 1;
        self.queue.push(InFlightPacket {
            deliver_tick,
            seq,
            bytes: datagram,
        });
    }

    fn drain_ready(&mut self, current_tick: u64) -> Vec<Vec<u8>> {
        let mut ready = Vec::new();
        let mut pending = Vec::new();
        for pkt in self.queue.drain(..) {
            if pkt.deliver_tick <= current_tick {
                ready.push(pkt);
            } else {
                pending.push(pkt);
            }
        }
        self.queue = pending;
        ready.sort_by_key(|p| (p.deliver_tick, p.seq));
        self.received += ready.len() as u64;
        ready.into_iter().map(|p| p.bytes).collect()
    }
}

struct SimClient {
    id: u8,
    owned_entity: Option<String>,
    predictor: Runtime,
    replicated: ReplicatedState,
    interp_buffer: BTreeMap<u64, ReplicatedState>,
    prediction_history: BTreeMap<u64, EntityReplicatedState>,
    sent_inputs: BTreeMap<u64, Vec<InputEvent>>,
    ack_input_seq: u32,
    next_input_seq: u32,
    next_msg_id: u32,
    corrections: u64,
    got_final: bool,
    reassembler: FragmentReassembler,
    c2s: SimLink,
    s2c: SimLink,
    // Server-side per-client baseline tracking for delta snapshots.
    server_baselines: BTreeMap<u64, ReplicatedState>,
    last_acked_baseline_tick: Option<u64>,
    server_last_acked_seq: u32,
}

impl SimClient {
    fn owned_predicted_pos(&self) -> Option<[f64; 3]> {
        let eid = self.owned_entity.as_deref()?;
        self.predictor.entities().get(eid).map(|s| s.position)
    }

    fn interpolate_remote(
        &self,
        entity_id: &str,
        render_tick: u64,
    ) -> Option<EntityReplicatedState> {
        let after = self.interp_buffer.range(render_tick..).next();
        let before = self.interp_buffer.range(..=render_tick).next_back();
        match (before, after) {
            (Some((t0, s0)), Some((t1, s1))) => {
                let e0 = s0.entities.get(entity_id)?;
                let e1 = s1.entities.get(entity_id)?;
                if t0 == t1 {
                    Some(e0.clone())
                } else {
                    let frac = (render_tick - t0) as f64 / (t1 - t0) as f64;
                    Some(EntityReplicatedState::interpolate(e0, e1, frac))
                }
            }
            (Some((_, s0)), None) => s0.entities.get(entity_id).cloned(),
            (None, Some((_, s1))) => s1.entities.get(entity_id).cloned(),
            (None, None) => self.replicated.entities.get(entity_id).cloned(),
        }
    }

    fn reconcile_snapshot(
        &mut self,
        snap: &SnapshotPayload,
        current_client_tick: u64,
        net_cfg: &NetConfig,
    ) {
        self.replicated.apply_snapshot(snap);
        self.interp_buffer
            .insert(snap.tick, self.replicated.clone());
        while self.interp_buffer.len() > 128 {
            if let Some(oldest) = self.interp_buffer.keys().next().copied() {
                self.interp_buffer.remove(&oldest);
            }
        }
        if snap.ack_input_seq > self.ack_input_seq {
            self.ack_input_seq = snap.ack_input_seq;
        }
        if snap.is_final {
            self.got_final = true;
            if let Some(owned) = self.owned_entity.clone() {
                self.replicated
                    .apply_entity_to_runtime(&mut self.predictor, &owned);
            }
            return;
        }

        // Prune prediction history older than snapshot tick.
        self.prediction_history.retain(|t, _| *t >= snap.tick);

        if let Some(owned) = self.owned_entity.clone() {
            if let Some(server_owned) = self.replicated.entities.get(&owned) {
                let prior = self.prediction_history.get(&snap.tick);
                let diverged =
                    prior.is_some_and(|p| p.differs_from(server_owned, CORRECTION_EPSILON));
                if diverged {
                    self.corrections += 1;
                    // Roll back predictor to authoritative state at `snap.tick` and replay unacked inputs.
                    self.replicated
                        .apply_entity_to_runtime(&mut self.predictor, &owned);
                    self.predictor.set_completed_ticks(snap.tick);
                    self.predictor.clear_ended();
                    for t in snap.tick..current_client_tick {
                        let evs = self.sent_inputs.get(&t).cloned().unwrap_or_default();
                        self.predictor.step_tick(&evs);
                        let rep = ReplicatedState::from_runtime(&self.predictor, net_cfg);
                        if let Some(st) = rep.entities.get(&owned) {
                            self.prediction_history.insert(t + 1, st.clone());
                        }
                    }
                } else if prior.is_none() {
                    // Snapshot arrived for a tick we hadn't yet cached — keep baseline synced.
                    self.prediction_history
                        .insert(snap.tick, server_owned.clone());
                }
            }
        }
        // Prune acknowledged input history.
        self.sent_inputs.retain(|t, _| *t >= snap.tick);
    }
}

/// Runs a deterministic single-process simulation of 1 authoritative server + `cfg.clients` clients.
pub fn simulate_network(
    scene: &Scene,
    net_cfg: &NetConfig,
    cfg: &NetSimConfig,
) -> Result<NetSimResult> {
    if cfg.clients == 0 || cfg.clients > MAX_NET_CLIENTS {
        let code = if cfg.clients > MAX_NET_CLIENTS {
            Code::NetServerFull
        } else {
            Code::InputInvalid
        };
        return Err(Error::new(
            code,
            "/clients",
            format!("clients {} must be in 1..={MAX_NET_CLIENTS}", cfg.clients),
        ));
    }
    if cfg.ticks > MAX_TICKS {
        return Err(Error::new(
            Code::PlayTickLimit,
            "/ticks",
            format!("ticks {} exceeds limit of {MAX_TICKS}", cfg.ticks),
        ));
    }
    if !cfg.loss.is_finite() || !(0.0..=1.0).contains(&cfg.loss) {
        return Err(Error::new(
            Code::InputInvalid,
            "/loss",
            format!("loss must be finite in 0.0..=1.0, got {}", cfg.loss),
        ));
    }
    if cfg.fuzz_packets > 100_000 {
        return Err(Error::new(
            Code::InputInvalid,
            "/fuzz_packets",
            "fuzz_packets must be in 0..=100_000",
        ));
    }

    let mut server = Runtime::from_scene(scene, cfg.tick_rate, cfg.seed, cfg.ticks)?;
    let initial_rep = ReplicatedState::from_runtime(&server, net_cfg);
    let ownable = ownable_entities(scene);

    // Organize client inputs by (client_id, tick) and server-only events by tick.
    let mut client_inputs_by_tick: Vec<BTreeMap<u64, Vec<InputEvent>>> =
        vec![BTreeMap::new(); cfg.clients];
    for ev in &cfg.inputs {
        let cid = usize::from(ev.client.unwrap_or(0));
        if cid >= cfg.clients {
            return Err(Error::new(
                Code::InputInvalid,
                "/input_log",
                format!(
                    "input event references client {cid}, but simulation has {} clients",
                    cfg.clients
                ),
            ));
        }
        client_inputs_by_tick[cid]
            .entry(ev.tick)
            .or_default()
            .push(ev.to_input_event());
    }

    let mut server_events_by_tick: BTreeMap<u64, Vec<InputEvent>> = BTreeMap::new();
    for ev in &cfg.server_events {
        server_events_by_tick
            .entry(ev.tick)
            .or_default()
            .push(ev.clone());
    }

    let mut clients = Vec::with_capacity(cfg.clients);
    for i in 0..cfg.clients {
        let cid = i as u8;
        let owned = ownable.get(i).cloned();
        let predictor = Runtime::from_scene(scene, cfg.tick_rate, cfg.seed, cfg.ticks)?;
        let c2s = SimLink::new(
            cfg.seed,
            &format!("c2s:{cid}"),
            cfg.latency_ms,
            cfg.jitter_ms,
            cfg.loss,
            cfg.tick_rate,
        );
        let s2c = SimLink::new(
            cfg.seed,
            &format!("s2c:{cid}"),
            cfg.latency_ms,
            cfg.jitter_ms,
            cfg.loss,
            cfg.tick_rate,
        );
        let mut server_baselines = BTreeMap::new();
        server_baselines.insert(0, initial_rep.clone());
        let mut interp_buffer = BTreeMap::new();
        interp_buffer.insert(0, initial_rep.clone());
        clients.push(SimClient {
            id: cid,
            owned_entity: owned,
            predictor,
            replicated: initial_rep.clone(),
            interp_buffer,
            prediction_history: BTreeMap::new(),
            sent_inputs: BTreeMap::new(),
            ack_input_seq: 0,
            next_input_seq: 1,
            next_msg_id: 1,
            corrections: 0,
            got_final: false,
            reassembler: FragmentReassembler::new(),
            c2s,
            s2c,
            server_baselines,
            last_acked_baseline_tick: Some(0),
            server_last_acked_seq: 0,
        });
    }

    let snap_interval = snapshot_interval_ticks(cfg.tick_rate, cfg.snapshot_rate);
    let interp_ticks = ms_to_ticks(f64::from(cfg.interpolation_ms), cfg.tick_rate);
    let mut server_next_msg_id = 1_u32;
    let mut fragments_sent = 0_u64;
    let mut clamped_inputs = 0_u64;
    let mut server_dropped_packets = 0_u64;
    let mut max_server_tick_displacement = 0.0_f64;

    // Optional fuzz injection (AC 6): run deterministic malformed packets through decoder.
    let fuzz_dropped_packets = if cfg.fuzz_packets > 0 {
        let d = crate::net::fuzz_packet_decoder(cfg.seed, cfg.fuzz_packets as usize);
        server_dropped_packets += d;
        d
    } else {
        0
    };

    // Pending teleports for AC 4 convergence measurement.
    let mut pending_teleports: Vec<(TeleportConvergence, Option<usize>)> = Vec::new();
    let mut server_input_queue: BTreeMap<u64, Vec<InputEvent>> = BTreeMap::new();

    for tick in 0..cfg.ticks {
        // 1. Each client schedules inputs for `tick`, predicts locally, and sends to server.
        for (i, client) in clients.iter_mut().enumerate() {
            let tick_evs = client_inputs_by_tick[i]
                .get(&tick)
                .cloned()
                .unwrap_or_default();
            if !tick_evs.is_empty() {
                let seq = client.next_input_seq;
                client.next_input_seq = client.next_input_seq.wrapping_add(1);
                let payload = ClientInputPayload {
                    seq,
                    tick,
                    events: tick_evs
                        .iter()
                        .cloned()
                        .map(|e| NetInputEvent::from_input_event(e, Some(client.id)))
                        .collect(),
                };
                if let Ok(encoded) = encode_payload(&payload) {
                    if let Ok(frags) = fragment_message(
                        NET_PROTOCOL_VERSION,
                        PacketKind::Input,
                        client.next_msg_id,
                        client.id,
                        &encoded,
                    ) {
                        client.next_msg_id = client.next_msg_id.wrapping_add(1);
                        for f in frags {
                            fragments_sent += 1;
                            client.c2s.send(tick, f);
                        }
                    }
                }
                client.sent_inputs.insert(tick, tick_evs.clone());
            }

            // Advance client local predictor (only for ticks not already ended).
            client.predictor.step_tick(&tick_evs);
            if let Some(owned) = &client.owned_entity {
                let rep = ReplicatedState::from_runtime(&client.predictor, net_cfg);
                if let Some(st) = rep.entities.get(owned) {
                    client.prediction_history.insert(tick + 1, st.clone());
                }
            }
        }

        // 2. Deliver client->server packets arriving at `tick`.
        for client in &mut clients {
            for raw in client.c2s.drain_ready(tick) {
                let Ok((header, body)) = decode_datagram(&raw) else {
                    server_dropped_packets += 1;
                    continue;
                };
                match header.kind {
                    PacketKind::Input => {
                        if let Ok(payload) = decode_payload::<ClientInputPayload>(body) {
                            if payload.seq > client.server_last_acked_seq {
                                client.server_last_acked_seq = payload.seq;
                            }
                            let plain: Vec<InputEvent> = payload
                                .events
                                .into_iter()
                                .map(|e| e.to_input_event())
                                .collect();
                            let (clean, c_cnt, d_cnt) =
                                sanitize_and_clamp_client_inputs(scene, net_cfg, &server, &plain);
                            clamped_inputs += c_cnt;
                            server_dropped_packets += d_cnt;
                            // Queue at payload.tick (if in the past due to latency, apply this tick).
                            let target_tick = payload.tick.max(tick);
                            server_input_queue
                                .entry(target_tick)
                                .or_default()
                                .extend(clean);
                        } else {
                            server_dropped_packets += 1;
                        }
                    }
                    PacketKind::SnapshotAck => {
                        if let Ok(ack) = decode_payload::<SnapshotAckPayload>(body) {
                            if client
                                .last_acked_baseline_tick
                                .is_none_or(|prev| ack.tick > prev)
                                && client.server_baselines.contains_key(&ack.tick)
                            {
                                client.last_acked_baseline_tick = Some(ack.tick);
                                client.server_baselines.retain(|t, _| *t >= ack.tick);
                            }
                        } else {
                            server_dropped_packets += 1;
                        }
                    }
                    _ => {
                        server_dropped_packets += 1;
                    }
                }
            }
        }

        // 3. Apply authoritative server-only events (e.g. teleport) and step server tick.
        let prev_positions: BTreeMap<String, [f64; 3]> = server
            .entities()
            .iter()
            .map(|(k, v)| (k.clone(), v.position))
            .collect();

        let mut teleported_this_tick = false;
        if let Some(s_evs) = server_events_by_tick.get(&tick) {
            for ev in s_evs {
                if ev.action == "teleport" || ev.action == "set_position" {
                    teleported_this_tick = true;
                    if let Some(eid) = &ev.entity {
                        let owner_idx = clients
                            .iter()
                            .position(|c| c.owned_entity.as_deref() == Some(eid.as_str()));
                        pending_teleports.push((
                            TeleportConvergence {
                                entity: eid.clone(),
                                applied_tick: tick + 1,
                                converged_tick: None,
                                ticks_to_converge: None,
                                position_error: f64::INFINITY,
                            },
                            owner_idx,
                        ));
                    }
                }
            }
            apply_server_only_events(&mut server, s_evs);
        }

        let server_inputs = server_input_queue.remove(&tick).unwrap_or_default();
        server.step_tick(&server_inputs);

        if !teleported_this_tick {
            for (eid, st) in server.entities() {
                if let Some(prev) = prev_positions.get(eid) {
                    let step_d = dist3(*prev, st.position);
                    if step_d > max_server_tick_displacement {
                        max_server_tick_displacement = step_d;
                    }
                }
            }
        }

        let completed = server.completed_ticks();

        // 4. Broadcast delta snapshots at configured `snapshot_rate`.
        if completed % snap_interval == 0 {
            let cur_rep = ReplicatedState::from_runtime(&server, net_cfg);
            for client in &mut clients {
                let base_tick = client.last_acked_baseline_tick;
                let base = base_tick.and_then(|t| client.server_baselines.get(&t));
                let payload = cur_rep.to_snapshot_payload(
                    completed,
                    base_tick,
                    base,
                    false,
                    client.server_last_acked_seq,
                );
                if let Ok(encoded) = encode_payload(&payload) {
                    if let Ok(frags) = fragment_message(
                        NET_PROTOCOL_VERSION,
                        PacketKind::SnapshotFrag,
                        server_next_msg_id,
                        client.id,
                        &encoded,
                    ) {
                        server_next_msg_id = server_next_msg_id.wrapping_add(1);
                        for f in frags {
                            fragments_sent += 1;
                            client.s2c.send(tick, f);
                        }
                    }
                }
                client.server_baselines.insert(completed, cur_rep.clone());
                while client.server_baselines.len() > 64 {
                    if let Some(oldest) = client.server_baselines.keys().next().copied() {
                        client.server_baselines.remove(&oldest);
                    }
                }
            }
        }

        // 5. Deliver server->client snapshots arriving at `tick` and reconcile clients.
        for client in &mut clients {
            for raw in client.s2c.drain_ready(tick) {
                let Ok((header, body)) = decode_datagram(&raw) else {
                    client.s2c.dropped += 1;
                    continue;
                };
                if header.kind != PacketKind::SnapshotFrag {
                    client.s2c.dropped += 1;
                    continue;
                }
                match client.reassembler.push(&header, body) {
                    Ok(Some(full)) => {
                        if let Ok(snap) = decode_payload::<SnapshotPayload>(&full) {
                            client.reconcile_snapshot(&snap, completed, net_cfg);
                            let ack = SnapshotAckPayload {
                                tick: snap.tick,
                                ack_seq: snap.ack_input_seq,
                            };
                            if let Ok(enc) = encode_payload(&ack) {
                                if let Ok(frags) = fragment_message(
                                    NET_PROTOCOL_VERSION,
                                    PacketKind::SnapshotAck,
                                    client.next_msg_id,
                                    client.id,
                                    &enc,
                                ) {
                                    client.next_msg_id = client.next_msg_id.wrapping_add(1);
                                    for f in frags {
                                        fragments_sent += 1;
                                        client.c2s.send(tick, f);
                                    }
                                }
                            }
                        } else {
                            client.s2c.dropped += 1;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        client.s2c.dropped += 1;
                    }
                }
            }
        }

        // 6. Track AC 4 teleport convergence against owning client (or interpolated client 0).
        for (rec, owner_idx) in &mut pending_teleports {
            if rec.converged_tick.is_some() || completed < rec.applied_tick {
                continue;
            }
            if let Some(srv_pos) = server.entities().get(&rec.entity).map(|s| s.position) {
                let cli_pos = if let Some(idx) = *owner_idx {
                    clients[idx].owned_predicted_pos()
                } else {
                    let render_tick = completed.saturating_sub(interp_ticks);
                    clients[0]
                        .interpolate_remote(&rec.entity, render_tick)
                        .and_then(|s| s.position)
                };
                if let Some(cp) = cli_pos {
                    let err = dist3(cp, srv_pos);
                    if err < 0.001 {
                        rec.converged_tick = Some(completed);
                        rec.ticks_to_converge = Some(completed - rec.applied_tick);
                        rec.position_error = normalize_f64(err);
                    } else {
                        rec.position_error = normalize_f64(err);
                    }
                }
            }
        }
    }

    // 7. Reliable end-of-session full final snapshot with retransmission until FinalAck (or timeout).
    let final_rep = ReplicatedState::from_runtime(&server, net_cfg);
    let final_tick = server.completed_ticks();
    let max_flush_ticks = ms_to_ticks(5_000.0, cfg.tick_rate).max(60);
    let retransmit_every = ms_to_ticks(120.0, cfg.tick_rate).max(1);

    for offset in 0..max_flush_ticks {
        if clients.iter().all(|c| c.got_final) {
            break;
        }
        let t = cfg.ticks + offset;
        if offset % retransmit_every == 0 {
            for client in &mut clients {
                if client.got_final {
                    continue;
                }
                let payload = final_rep.to_snapshot_payload(
                    final_tick,
                    None,
                    None,
                    true,
                    client.server_last_acked_seq,
                );
                if let Ok(encoded) = encode_payload(&payload) {
                    if let Ok(frags) = fragment_message(
                        NET_PROTOCOL_VERSION,
                        PacketKind::SnapshotFrag,
                        server_next_msg_id,
                        client.id,
                        &encoded,
                    ) {
                        server_next_msg_id = server_next_msg_id.wrapping_add(1);
                        for f in frags {
                            fragments_sent += 1;
                            client.s2c.send(t, f);
                        }
                    }
                }
            }
        }
        for client in &mut clients {
            for raw in client.s2c.drain_ready(t) {
                let Ok((header, body)) = decode_datagram(&raw) else {
                    continue;
                };
                if header.kind != PacketKind::SnapshotFrag {
                    continue;
                }
                if let Ok(Some(full)) = client.reassembler.push(&header, body) {
                    if let Ok(snap) = decode_payload::<SnapshotPayload>(&full) {
                        if snap.is_final {
                            client.reconcile_snapshot(&snap, final_tick, net_cfg);
                        }
                    }
                }
            }
        }
    }

    let server_hash = final_rep.sha256_hex();
    let mut client_hashes = Vec::with_capacity(clients.len());
    let mut corrections = Vec::with_capacity(clients.len());
    let mut total_corrections = 0_u64;
    let mut packets_sent = 0_u64;
    let mut packets_received = 0_u64;
    let mut packets_dropped = server_dropped_packets;
    let mut bytes_sent = 0_u64;
    let mut max_datagram_bytes = 0_usize;
    let mut max_client_position_error = 0.0_f64;
    let mut client_diagnostics = Vec::with_capacity(clients.len());

    for client in &clients {
        let ch = client.replicated.sha256_hex();
        let final_pos_err = client
            .owned_entity
            .as_deref()
            .and_then(|eid| {
                let sp = final_rep.entities.get(eid)?.position?;
                let cp = client.replicated.entities.get(eid)?.position?;
                Some(dist3(sp, cp))
            })
            .unwrap_or(0.0);
        if final_pos_err > max_client_position_error {
            max_client_position_error = final_pos_err;
        }
        let sent = client.c2s.sent + client.s2c.sent;
        let recv = client.c2s.received + client.s2c.received;
        let drop = client.c2s.dropped + client.s2c.dropped;
        packets_sent += sent;
        packets_received += recv;
        packets_dropped += drop;
        bytes_sent += client.c2s.bytes_sent + client.s2c.bytes_sent;
        max_datagram_bytes = max_datagram_bytes
            .max(client.c2s.max_datagram_bytes)
            .max(client.s2c.max_datagram_bytes);
        corrections.push(client.corrections);
        total_corrections += client.corrections;
        client_hashes.push(ch.clone());
        client_diagnostics.push(ClientSimDiagnostics {
            client_id: client.id,
            owned_entity: client.owned_entity.clone(),
            state_sha256: ch,
            corrections: client.corrections,
            packets_sent: sent,
            packets_received: recv,
            packets_dropped: drop,
            final_position_error: normalize_f64(final_pos_err),
        });
    }

    let server_entity_positions: BTreeMap<String, [f64; 3]> = server
        .entities()
        .iter()
        .map(|(k, v)| (k.clone(), v.position.map(normalize_f64)))
        .collect();

    let passed = client_hashes.iter().all(|h| h == &server_hash);

    Ok(NetSimResult {
        passed,
        code: (!passed).then(|| Code::NetDesync.as_str().to_owned()),
        clients: cfg.clients,
        ticks: cfg.ticks,
        tick_rate: cfg.tick_rate,
        snapshot_rate: cfg.snapshot_rate,
        interpolation_ms: cfg.interpolation_ms,
        latency_ms: cfg.latency_ms,
        jitter_ms: cfg.jitter_ms,
        loss: cfg.loss,
        seed: cfg.seed,
        server_state_sha256: server_hash,
        client_state_sha256: client_hashes,
        packets_sent,
        packets_received,
        packets_dropped,
        fuzz_dropped_packets,
        fragments_sent,
        max_datagram_bytes,
        bytes_sent,
        corrections,
        total_corrections,
        clamped_inputs,
        max_server_tick_displacement: normalize_f64(max_server_tick_displacement),
        max_client_position_error: normalize_f64(max_client_position_error),
        server_entity_positions,
        teleport_convergence: pending_teleports.into_iter().map(|(r, _)| r).collect(),
        client_diagnostics,
    })
}
