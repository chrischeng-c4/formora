//! Multiplayer networking: authoritative simulation, delta replication, client-side
//! prediction/reconciliation, remote entity interpolation, speed clamping, and UDP transport.
//! See `docs/multiplayer.md`.
pub mod operations;
pub mod protocol;
pub mod sim;
pub mod transport;

use crate::replay::{InputEvent, validate_input_order};
use crate::rng::DeterministicRng;
use crate::runtime::Runtime;
use formora_core::error::{Code, Error};
use formora_core::game::{
    DEFAULT_MAX_INPUT_SPEED, GameValue, INPUT_LOG_SCHEMA_VERSION, MAX_INPUT_EVENTS,
    MAX_INPUT_LOG_BYTES, MAX_NET_CLIENTS, MAX_UDP_PAYLOAD_BYTES, MAX_VALUE, NetConfig,
    normalize_f64,
};
use formora_core::json::value_from_slice;
use formora_core::operation::Result;
use formora_core::scene::Scene;
use glam::DQuat;
use protocol::{EntityDelta, SnapshotPayload, decode_datagram};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

pub use sim::{
    ClientSimDiagnostics, NetSimConfig, NetSimResult, TeleportConvergence, simulate_network,
};
pub use transport::{
    DatagramIo, InMemoryDatagramIo, InMemoryHub, JoinConfig, JoinResult, ServeConfig, ServeResult,
    UdpDatagramIo, join_udp, run_client_with_io, run_server_with_io, serve_udp,
};

/// Tolerance used for prediction reconciliation and error reporting.
pub const CORRECTION_EPSILON: f64 = 1e-6;

/// One input event optionally tagged with a client index (`0..16`) for `net.simulate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetInputEvent {
    /// Zero-based tick index at which this input is applied.
    pub tick: u64,
    /// Optional client index (`0..16`) for multi-client `net.simulate` input logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<u8>,
    /// Action name (e.g. `set_velocity`, `add_velocity`, `move_forward`, `teleport` for server).
    pub action: String,
    /// Optional target entity ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// Optional JSON payload for the action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

impl NetInputEvent {
    pub fn to_input_event(&self) -> InputEvent {
        InputEvent {
            tick: self.tick,
            action: self.action.clone(),
            entity: self.entity.clone(),
            value: self.value.clone(),
        }
    }

    pub fn from_input_event(ev: InputEvent, client: Option<u8>) -> Self {
        Self {
            tick: ev.tick,
            client,
            action: ev.action,
            entity: ev.entity,
            value: ev.value,
        }
    }
}

/// Network input log document compatible with standard `InputLog` (`schema_version: 1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetInputLog {
    pub schema_version: u32,
    pub events: Vec<NetInputEvent>,
}

/// Loads and validates a `NetInputLog` (accepting standard `InputLog` files as well).
pub fn load_net_input_log(path: &Path) -> Result<Vec<NetInputEvent>> {
    let meta = fs::metadata(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("cannot read {}: {e}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > MAX_INPUT_LOG_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            "/input_log",
            format!(
                "{} is {} bytes, limit is {MAX_INPUT_LOG_BYTES} bytes",
                path.display(),
                meta.len()
            ),
        ));
    }
    let bytes = fs::read(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("cannot read {}: {e}", path.display()),
        )
    })?;
    let raw = value_from_slice(&bytes).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("invalid JSON: {e}"),
        )
    })?;
    let log: NetInputLog = serde_json::from_value(raw).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/input_log",
            format!("invalid net input log: {e}"),
        )
    })?;
    if log.schema_version != INPUT_LOG_SCHEMA_VERSION {
        return Err(Error::new(
            Code::InputInvalid,
            "/input_log",
            format!(
                "unsupported input log schema_version {}, expected {INPUT_LOG_SCHEMA_VERSION}",
                log.schema_version
            ),
        ));
    }
    if log.events.len() > MAX_INPUT_EVENTS {
        return Err(Error::new(
            Code::LimitExceeded,
            "/input_log",
            format!(
                "input log has {} events, limit is {MAX_INPUT_EVENTS}",
                log.events.len()
            ),
        ));
    }
    let plain: Vec<InputEvent> = log
        .events
        .iter()
        .map(NetInputEvent::to_input_event)
        .collect();
    validate_input_order(&plain, "/input_log")?;
    for (idx, ev) in log.events.iter().enumerate() {
        if let Some(c) = ev.client {
            if usize::from(c) >= MAX_NET_CLIENTS {
                return Err(Error::new(
                    Code::NetServerFull,
                    format!("/input_log/events/{idx}/client"),
                    format!(
                        "client index {c} exceeds maximum of {}",
                        MAX_NET_CLIENTS - 1
                    ),
                ));
            }
        }
    }
    Ok(log.events)
}

/// Canonical replicated state of a single entity (only configured components are `Some`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EntityReplicatedState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear_velocity: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angular_velocity: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variables: Option<BTreeMap<String, GameValue>>,
}

impl EntityReplicatedState {
    /// Returns true if any replicated vector field differs by more than `epsilon`.
    pub fn differs_from(&self, other: &Self, epsilon: f64) -> bool {
        if !opt_vec3_eq(self.position, other.position, epsilon)
            || !opt_vec4_eq(self.rotation, other.rotation, epsilon)
            || !opt_vec3_eq(self.linear_velocity, other.linear_velocity, epsilon)
            || !opt_vec3_eq(self.angular_velocity, other.angular_velocity, epsilon)
        {
            return true;
        }
        self.variables != other.variables
    }

    /// Interpolates between `a` and `b` at factor `t` in `[0.0, 1.0]`.
    pub fn interpolate(a: &Self, b: &Self, t: f64) -> Self {
        let s = t.clamp(0.0, 1.0);
        let position = match (a.position, b.position) {
            (Some(p0), Some(p1)) => Some([
                normalize_f64(p0[0] + (p1[0] - p0[0]) * s),
                normalize_f64(p0[1] + (p1[1] - p0[1]) * s),
                normalize_f64(p0[2] + (p1[2] - p0[2]) * s),
            ]),
            (_, some) => some,
        };
        let rotation = match (a.rotation, b.rotation) {
            (Some(r0), Some(r1)) => {
                let qa = DQuat::from_xyzw(r0[0], r0[1], r0[2], r0[3]).normalize();
                let mut qb = DQuat::from_xyzw(r1[0], r1[1], r1[2], r1[3]).normalize();
                if qa.dot(qb) < 0.0 {
                    qb = -qb;
                }
                let q = qa.slerp(qb, s).normalize();
                Some(q.to_array().map(normalize_f64))
            }
            (_, some) => some,
        };
        let linear_velocity = match (a.linear_velocity, b.linear_velocity) {
            (Some(v0), Some(v1)) => Some([
                normalize_f64(v0[0] + (v1[0] - v0[0]) * s),
                normalize_f64(v0[1] + (v1[1] - v0[1]) * s),
                normalize_f64(v0[2] + (v1[2] - v0[2]) * s),
            ]),
            (_, some) => some,
        };
        let angular_velocity = match (a.angular_velocity, b.angular_velocity) {
            (Some(v0), Some(v1)) => Some([
                normalize_f64(v0[0] + (v1[0] - v0[0]) * s),
                normalize_f64(v0[1] + (v1[1] - v0[1]) * s),
                normalize_f64(v0[2] + (v1[2] - v0[2]) * s),
            ]),
            (_, some) => some,
        };
        let variables = if s < 0.5 {
            a.variables.clone()
        } else {
            b.variables.clone()
        };
        Self {
            position,
            rotation,
            linear_velocity,
            angular_velocity,
            variables,
        }
    }
}

fn opt_vec3_eq(a: Option<[f64; 3]>, b: Option<[f64; 3]>, eps: f64) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => {
            (x[0] - y[0]).abs() <= eps && (x[1] - y[1]).abs() <= eps && (x[2] - y[2]).abs() <= eps
        }
        (None, None) => true,
        _ => false,
    }
}

fn opt_vec4_eq(a: Option<[f64; 4]>, b: Option<[f64; 4]>, eps: f64) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => {
            let dot = (x[0] * y[0] + x[1] * y[1] + x[2] * y[2] + x[3] * y[3]).abs();
            // Equivalent unit quaternions q and -q match with dot ~= 1.
            (1.0 - dot).abs() <= eps
                || (x[0] - y[0]).abs() <= eps
                    && (x[1] - y[1]).abs() <= eps
                    && (x[2] - y[2]).abs() <= eps
                    && (x[3] - y[3]).abs() <= eps
        }
        (None, None) => true,
        _ => false,
    }
}

/// Complete replicated state snapshot containing ONLY configured entities, components, and variables.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReplicatedState {
    pub entities: BTreeMap<String, EntityReplicatedState>,
    pub variables: BTreeMap<String, GameValue>,
}

impl ReplicatedState {
    /// Extracts the replicated subset of `runtime` according to `config`.
    pub fn from_runtime(runtime: &Runtime, config: &NetConfig) -> Self {
        let comp_set: BTreeSet<&str> = config
            .replicated_components
            .iter()
            .map(String::as_str)
            .collect();
        let rep_pos = comp_set.contains("position");
        let rep_rot = comp_set.contains("rotation");
        let rep_lin = comp_set.contains("linear_velocity");
        let rep_ang = comp_set.contains("angular_velocity");
        let rep_vars = comp_set.contains("variables");

        let entity_filter: Option<BTreeSet<&str>> = config
            .replicated_entities
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect());

        let mut entities = BTreeMap::new();
        for (id, st) in runtime.entities() {
            if let Some(filter) = &entity_filter {
                if !filter.contains(id.as_str()) {
                    continue;
                }
            }
            let vars = if rep_vars {
                Some(
                    st.variables
                        .iter()
                        .map(|(k, v)| (k.clone(), v.normalized()))
                        .collect(),
                )
            } else {
                None
            };
            entities.insert(
                id.clone(),
                EntityReplicatedState {
                    position: rep_pos.then(|| st.position.map(normalize_f64)),
                    rotation: rep_rot.then(|| st.rotation.map(normalize_f64)),
                    linear_velocity: rep_lin.then(|| st.linear_velocity.map(normalize_f64)),
                    angular_velocity: rep_ang.then(|| st.angular_velocity.map(normalize_f64)),
                    variables: vars,
                },
            );
        }

        let var_filter: Option<BTreeSet<&str>> = config
            .replicated_variables
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect());

        let mut variables = BTreeMap::new();
        for (name, value) in runtime.variables() {
            if let Some(filter) = &var_filter {
                if !filter.contains(name.as_str()) {
                    continue;
                }
            }
            variables.insert(name.clone(), value.normalized());
        }

        Self {
            entities,
            variables,
        }
    }

    /// Computes canonical lowercase hex SHA-256 of ONLY this replicated state.
    pub fn sha256_hex(&self) -> String {
        let mut root = Map::new();
        let mut ents = Map::new();
        for (id, st) in &self.entities {
            let mut obj = Map::new();
            if let Some(ang) = st.angular_velocity {
                obj.insert("angular_velocity".into(), json!(ang.map(normalize_f64)));
            }
            if let Some(lin) = st.linear_velocity {
                obj.insert("linear_velocity".into(), json!(lin.map(normalize_f64)));
            }
            if let Some(pos) = st.position {
                obj.insert("position".into(), json!(pos.map(normalize_f64)));
            }
            if let Some(rot) = st.rotation {
                obj.insert("rotation".into(), json!(rot.map(normalize_f64)));
            }
            if let Some(vars) = &st.variables {
                let mut vm = Map::new();
                for (k, v) in vars {
                    vm.insert(k.clone(), v.to_canonical_json());
                }
                obj.insert("variables".into(), Value::Object(vm));
            }
            ents.insert(id.clone(), Value::Object(obj));
        }
        let mut vars = Map::new();
        for (k, v) in &self.variables {
            vars.insert(k.clone(), v.to_canonical_json());
        }
        root.insert("entities".into(), Value::Object(ents));
        root.insert("variables".into(), Value::Object(vars));
        let mut value = Value::Object(root);
        value.sort_all_objects();
        let bytes = serde_json::to_vec(&value).unwrap_or_default();
        hex_sha256(&bytes)
    }

    /// Builds a delta `SnapshotPayload` relative to `baseline` (`None` = full snapshot).
    pub fn to_snapshot_payload(
        &self,
        tick: u64,
        baseline_tick: Option<u64>,
        baseline: Option<&Self>,
        is_final: bool,
        ack_input_seq: u32,
    ) -> SnapshotPayload {
        let mut entities = BTreeMap::new();
        for (id, cur) in &self.entities {
            let base = baseline.and_then(|b| b.entities.get(id));
            let mut delta = EntityDelta::default();
            if cur.position != base.and_then(|b| b.position) {
                delta.position = cur.position;
            }
            if cur.rotation != base.and_then(|b| b.rotation) {
                delta.rotation = cur.rotation;
            }
            if cur.linear_velocity != base.and_then(|b| b.linear_velocity) {
                delta.linear_velocity = cur.linear_velocity;
            }
            if cur.angular_velocity != base.and_then(|b| b.angular_velocity) {
                delta.angular_velocity = cur.angular_velocity;
            }
            if let Some(cur_vars) = &cur.variables {
                let base_vars = base.and_then(|b| b.variables.as_ref());
                for (k, v) in cur_vars {
                    if base_vars.and_then(|bv| bv.get(k)) != Some(v) {
                        delta.variables.insert(k.clone(), v.clone());
                    }
                }
                if let Some(bv) = base_vars {
                    for k in bv.keys() {
                        if !cur_vars.contains_key(k) {
                            delta.removed_variables.push(k.clone());
                        }
                    }
                }
            }
            if !delta.is_empty() {
                entities.insert(id.clone(), delta);
            }
        }

        let mut variables = BTreeMap::new();
        let mut removed_variables = Vec::new();
        for (k, v) in &self.variables {
            if baseline.and_then(|b| b.variables.get(k)) != Some(v) {
                variables.insert(k.clone(), v.clone());
            }
        }
        if let Some(base) = baseline {
            for k in base.variables.keys() {
                if !self.variables.contains_key(k) {
                    removed_variables.push(k.clone());
                }
            }
        }

        SnapshotPayload {
            tick,
            baseline_tick,
            is_final,
            ack_input_seq,
            entities,
            variables,
            removed_variables,
        }
    }

    /// Applies a full or delta `SnapshotPayload` onto this replicated state.
    pub fn apply_snapshot(&mut self, snap: &SnapshotPayload) {
        for (id, delta) in &snap.entities {
            let entry = self.entities.entry(id.clone()).or_default();
            if let Some(pos) = delta.position {
                entry.position = Some(pos.map(normalize_f64));
            }
            if let Some(rot) = delta.rotation {
                entry.rotation = Some(rot.map(normalize_f64));
            }
            if let Some(lin) = delta.linear_velocity {
                entry.linear_velocity = Some(lin.map(normalize_f64));
            }
            if let Some(ang) = delta.angular_velocity {
                entry.angular_velocity = Some(ang.map(normalize_f64));
            }
            if !delta.variables.is_empty() || !delta.removed_variables.is_empty() {
                let vars = entry.variables.get_or_insert_with(BTreeMap::new);
                for (k, v) in &delta.variables {
                    vars.insert(k.clone(), v.normalized());
                }
                for k in &delta.removed_variables {
                    vars.remove(k);
                }
            }
        }
        for (k, v) in &snap.variables {
            self.variables.insert(k.clone(), v.normalized());
        }
        for k in &snap.removed_variables {
            self.variables.remove(k);
        }
    }

    /// Copies replicated entity fields into a `Runtime` for client rollback & replay.
    pub fn apply_entity_to_runtime(&self, runtime: &mut Runtime, entity_id: &str) {
        if let Some(rep) = self.entities.get(entity_id) {
            if let Some(pos) = rep.position {
                runtime.set_entity_position(entity_id, pos);
            }
            if let Some(rot) = rep.rotation {
                runtime.set_entity_rotation(entity_id, rot);
            }
            if let Some(lin) = rep.linear_velocity {
                runtime.set_entity_linear_velocity(entity_id, lin);
            }
            if let Some(ang) = rep.angular_velocity {
                runtime.set_entity_angular_velocity(entity_id, ang);
            }
            if let Some(vars) = &rep.variables {
                if let Some(st) = runtime.entities_mut().get_mut(entity_id) {
                    st.variables = vars.clone();
                }
            }
        }
    }
}

/// Computes the canonical SHA-256 content hash of a scene for handshake verification.
pub fn project_content_hash(scene: &Scene) -> String {
    let mut root = Map::new();
    root.insert(
        "entities".into(),
        serde_json::to_value(&scene.entities).unwrap_or(Value::Null),
    );
    root.insert(
        "doors".into(),
        serde_json::to_value(&scene.doors).unwrap_or(Value::Null),
    );
    root.insert(
        "game".into(),
        serde_json::to_value(&scene.game).unwrap_or(Value::Null),
    );
    root.insert(
        "physics_bodies".into(),
        serde_json::to_value(&scene.physics_bodies).unwrap_or(Value::Null),
    );
    root.insert(
        "physics_colliders".into(),
        serde_json::to_value(&scene.physics_colliders).unwrap_or(Value::Null),
    );
    root.insert(
        "physics_joints".into(),
        serde_json::to_value(&scene.physics_joints).unwrap_or(Value::Null),
    );
    root.insert(
        "physics_fields".into(),
        serde_json::to_value(&scene.physics_fields).unwrap_or(Value::Null),
    );
    let mut value = Value::Object(root);
    normalize_json_value(&mut value);
    let bytes = serde_json::to_vec(&value).unwrap_or_default();
    hex_sha256(&bytes)
}

fn normalize_json_value(value: &mut Value) {
    match value {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if f == 0.0 && f.is_sign_negative() {
                    *value = json!(0.0);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize_json_value(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                normalize_json_value(v);
            }
        }
        _ => {}
    }
    value.sort_all_objects();
}

pub(crate) fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(hex_digit(byte >> 4));
        out.push(hex_digit(byte & 0x0f));
    }
    out
}

fn hex_digit(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'a' + (n - 10)) as char,
    }
}

/// Returns the deterministic list of player-ownable entity IDs for a scene.
pub fn ownable_entities(scene: &Scene) -> Vec<String> {
    let mut chars: Vec<String> = scene
        .game
        .components
        .iter()
        .filter(|(_, c)| c.character.is_some())
        .map(|(id, _)| id.clone())
        .collect();
    if !chars.is_empty() {
        return chars;
    }
    chars = scene
        .game
        .components
        .iter()
        .filter(|(_, c)| c.velocity.is_some())
        .map(|(id, _)| id.clone())
        .collect();
    if !chars.is_empty() {
        return chars;
    }
    scene.entities.keys().cloned().collect()
}

/// Computes the effective speed limit (m/s) for an entity on the authoritative server.
pub fn effective_max_speed(scene: &Scene, net: &NetConfig, entity_id: Option<&str>) -> f64 {
    if let Some(speed) = net.max_input_speed {
        return speed;
    }
    if let Some(eid) = entity_id {
        if let Some(ch) = scene
            .game
            .components
            .get(eid)
            .and_then(|c| c.character.as_ref())
        {
            return ch.speed;
        }
    }
    DEFAULT_MAX_INPUT_SPEED
}

fn clamp_vec3_speed(mut v: [f64; 3], max_speed: f64) -> ([f64; 3], bool) {
    let sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if !sq.is_finite() {
        return ([0.0, 0.0, 0.0], true);
    }
    let speed = libm::sqrt(sq);
    if speed > max_speed && speed > 0.0 {
        let scale = max_speed / speed;
        v[0] = normalize_f64(v[0] * scale);
        v[1] = normalize_f64(v[1] * scale);
        v[2] = normalize_f64(v[2] * scale);
        (v, true)
    } else {
        (v.map(normalize_f64), false)
    }
}

fn parse_vec3_safe(value: &Value) -> Option<[f64; 3]> {
    let arr = value.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    let x = arr[0].as_f64()?;
    let y = arr[1].as_f64()?;
    let z = arr[2].as_f64()?;
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some([x, y, z])
    } else {
        None
    }
}

/// Validates and clamps untrusted client inputs on the authoritative server.
/// Rejects server-only actions (`teleport`, `set_position`) and clamps velocities/axes to `max_speed`.
/// Returns `(sanitized_events, clamped_count, dropped_count)`.
pub fn sanitize_and_clamp_client_inputs(
    scene: &Scene,
    net: &NetConfig,
    runtime: &Runtime,
    events: &[InputEvent],
) -> (Vec<InputEvent>, u64, u64) {
    let mut out = Vec::with_capacity(events.len());
    let mut clamped = 0_u64;
    let mut dropped = 0_u64;
    for ev in events {
        match ev.action.as_str() {
            "teleport" | "set_position" => {
                // Server-only authoritative actions are rejected from clients.
                dropped += 1;
                continue;
            }
            "set_velocity" => {
                let max_speed = effective_max_speed(scene, net, ev.entity.as_deref());
                let Some(val) = &ev.value else {
                    dropped += 1;
                    continue;
                };
                if let Some(lin) = parse_vec3_safe(val) {
                    let (c_lin, was_clamped) = clamp_vec3_speed(lin, max_speed);
                    if was_clamped {
                        clamped += 1;
                    }
                    let mut copy = ev.clone();
                    copy.value = Some(json!(c_lin));
                    out.push(copy);
                } else if let Some(obj) = val.as_object() {
                    let mut new_obj = obj.clone();
                    if let Some(raw_lin) = obj.get("linear") {
                        if let Some(lin) = parse_vec3_safe(raw_lin) {
                            let (c_lin, was_clamped) = clamp_vec3_speed(lin, max_speed);
                            if was_clamped {
                                clamped += 1;
                            }
                            new_obj.insert("linear".into(), json!(c_lin));
                        } else {
                            dropped += 1;
                            continue;
                        }
                    }
                    let mut copy = ev.clone();
                    copy.value = Some(Value::Object(new_obj));
                    out.push(copy);
                } else {
                    dropped += 1;
                }
            }
            "add_velocity" => {
                let max_speed = effective_max_speed(scene, net, ev.entity.as_deref());
                let Some(delta) = ev.value.as_ref().and_then(parse_vec3_safe) else {
                    dropped += 1;
                    continue;
                };
                let cur = ev
                    .entity
                    .as_deref()
                    .and_then(|eid| runtime.entities().get(eid))
                    .map_or([0.0; 3], |s| s.linear_velocity);
                let combined = [cur[0] + delta[0], cur[1] + delta[1], cur[2] + delta[2]];
                let (c_vel, was_clamped) = clamp_vec3_speed(combined, max_speed);
                if was_clamped {
                    clamped += 1;
                    out.push(InputEvent {
                        tick: ev.tick,
                        action: "set_velocity".into(),
                        entity: ev.entity.clone(),
                        value: Some(json!({"linear": c_vel})),
                    });
                } else {
                    out.push(ev.clone());
                }
            }
            "move_forward" | "move_x" | "move_right" | "move_y" => {
                let raw_val = match &ev.value {
                    None => 1.0,
                    Some(Value::Bool(true)) => 1.0,
                    Some(Value::Bool(false)) => 0.0,
                    Some(Value::Number(n)) => match n.as_f64() {
                        Some(f) if f.is_finite() => f,
                        _ => {
                            dropped += 1;
                            continue;
                        }
                    },
                    _ => {
                        dropped += 1;
                        continue;
                    }
                };
                let mut copy = ev.clone();
                let mut clamped_val = raw_val.clamp(-1.0, 1.0);
                if (clamped_val - raw_val).abs() > 0.0 {
                    clamped += 1;
                }
                // Also ensure speed never exceeds net.max_input_speed when lower than character.speed.
                if let Some(limit) = net.max_input_speed {
                    let char_speed = ev
                        .entity
                        .as_deref()
                        .and_then(|eid| scene.game.components.get(eid))
                        .and_then(|c| c.character.as_ref())
                        .map_or(DEFAULT_MAX_INPUT_SPEED, |c| c.speed);
                    if char_speed > limit && char_speed > 0.0 {
                        let ratio = limit / char_speed;
                        if clamped_val.abs() > ratio {
                            clamped_val = clamped_val.signum() * ratio;
                            clamped += 1;
                        }
                    }
                }
                copy.value = Some(json!(normalize_f64(clamped_val)));
                out.push(copy);
            }
            _ => out.push(ev.clone()),
        }
    }
    (out, clamped, dropped)
}

/// Applies authoritative server-only events (`teleport` / `set_position`).
pub fn apply_server_only_events(runtime: &mut Runtime, events: &[InputEvent]) {
    for ev in events {
        if ev.action == "teleport" || ev.action == "set_position" {
            if let (Some(eid), Some(pos)) = (
                ev.entity.as_deref(),
                ev.value.as_ref().and_then(parse_vec3_safe),
            ) {
                if pos.iter().all(|c| c.is_finite() && c.abs() <= MAX_VALUE) {
                    runtime.set_entity_position(eid, pos);
                }
            }
        }
    }
}

/// Generates `count` seeded pseudo-random malformed/oversized/truncated packets and verifies
/// the decoder drops them without panicking. Returns the count dropped.
pub fn fuzz_packet_decoder(seed: u64, count: usize) -> u64 {
    let mut rng = DeterministicRng::from_stream(seed, "net.fuzz");
    let mut dropped = 0_u64;
    for i in 0..count {
        let len = match i % 5 {
            0 => (rng.next_u64() % 24) as usize, // truncated
            1 => (MAX_UDP_PAYLOAD_BYTES + 1) + (rng.next_u64() % 512) as usize, // oversized
            2 => 24 + (rng.next_u64() % 1176) as usize, // valid size, random garbage
            3 => 24 + (rng.next_u64() % 64) as usize, // wrong CRC with magic
            _ => (rng.next_u64() % 1500) as usize, // fully random
        };
        let mut buf = vec![0_u8; len];
        for b in &mut buf {
            *b = (rng.next_u64() & 0xFF) as u8;
        }
        if i % 5 == 3 && buf.len() >= 24 {
            buf[0..4].copy_from_slice(&protocol::MAGIC);
            buf[8] = ((rng.next_u64() % 12) + 1) as u8;
        }
        if decode_datagram(&buf).is_err() {
            dropped += 1;
        }
    }
    dropped
}

/// Validates a `NetConfig`'s field bounds and returns structured operation errors.
pub fn validate_net_config(scene: &Scene, cfg: &NetConfig) -> Result<()> {
    if !(formora_core::game::MIN_TICK_RATE..=formora_core::game::MAX_TICK_RATE)
        .contains(&cfg.snapshot_rate)
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/snapshot_rate",
            format!(
                "snapshot_rate {} is outside {}..={} Hz",
                cfg.snapshot_rate,
                formora_core::game::MIN_TICK_RATE,
                formora_core::game::MAX_TICK_RATE
            ),
        ));
    }
    if cfg.interpolation_ms > formora_core::game::MAX_INTERPOLATION_MS {
        return Err(Error::new(
            Code::InputInvalid,
            "/interpolation_ms",
            format!(
                "interpolation_ms {} exceeds {}",
                cfg.interpolation_ms,
                formora_core::game::MAX_INTERPOLATION_MS
            ),
        ));
    }
    if cfg.max_clients == 0 || cfg.max_clients as usize > MAX_NET_CLIENTS {
        let code = if cfg.max_clients as usize > MAX_NET_CLIENTS {
            Code::NetServerFull
        } else {
            Code::InputInvalid
        };
        return Err(Error::new(
            code,
            "/max_clients",
            format!(
                "max_clients {} must be in 1..={MAX_NET_CLIENTS}",
                cfg.max_clients
            ),
        ));
    }
    if let Some(speed) = cfg.max_input_speed {
        if !speed.is_finite() || speed <= 0.0 || speed > MAX_VALUE {
            return Err(Error::new(
                Code::InputInvalid,
                "/max_input_speed",
                format!("max_input_speed must be finite in (0, {MAX_VALUE}]"),
            ));
        }
    }
    if cfg.replicated_components.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/replicated_components",
            "replicated_components must not be empty",
        ));
    }
    for comp in &cfg.replicated_components {
        if !formora_core::game::NET_REPLICATED_COMPONENTS.contains(&comp.as_str()) {
            return Err(Error::new(
                Code::InputInvalid,
                "/replicated_components",
                format!("unknown replicated component {comp:?}"),
            )
            .hint("allowed: position, rotation, linear_velocity, angular_velocity, variables"));
        }
    }
    if let Some(ents) = &cfg.replicated_entities {
        for e in ents {
            if !scene.entities.contains_key(e) {
                return Err(Error::new(
                    Code::EntityNotFound,
                    "/replicated_entities",
                    format!("entity {e:?} does not exist"),
                ));
            }
        }
    }
    Ok(())
}

/// Computes integer snapshot interval in ticks from `tick_rate` and `snapshot_rate`.
pub fn snapshot_interval_ticks(tick_rate: u32, snapshot_rate: u32) -> u64 {
    let rate = snapshot_rate.max(1);
    let interval = libm::round(f64::from(tick_rate) / f64::from(rate)) as u64;
    interval.max(1)
}

/// Computes integer tick delay for a latency in milliseconds at `tick_rate`.
pub fn ms_to_ticks(ms: f64, tick_rate: u32) -> u64 {
    if ms <= 0.0 {
        0
    } else {
        libm::round(ms * f64::from(tick_rate) / 1000.0).max(0.0) as u64
    }
}

/// Computes Euclidean distance between two 3D points.
pub fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    libm::sqrt(dx * dx + dy * dy + dz * dz)
}
