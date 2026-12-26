//! Event queue, declarative state machines, and integrated script execution system (#176).
use crate::replay::{InputEvent, ReplayCheckpoint, validate_input_order};
use crate::runtime::{Runtime, RuntimeSystem, TickContext};
use crate::script::{
    ScriptCallEnv, ScriptCallOutcome, ScriptInstance, ScriptLogEntry, make_engine,
};
use formora_core::error::{Code, Error};
use formora_core::game::{
    CHECKPOINT_INTERVAL, GameValue, MAX_EVENT_CASCADE, MAX_EVENT_PAYLOAD_BYTES, MAX_EVENTS_HISTORY,
    MAX_TICKS, StateMachine, StateMachineState, StateTransition, normalize_f64,
};
use formora_core::operation::Result;
use formora_core::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};

fn is_null_value(v: &Value) -> bool {
    v.is_null()
}

/// One event emitted during runtime simulation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GameEvent {
    /// Zero-based tick index when the event was emitted.
    pub tick: u64,
    /// Monotonically increasing sequence number within the run.
    pub seq: u64,
    /// Event name (non-empty).
    pub name: String,
    /// Optional source entity ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// JSON payload (<= 4 KiB compact UTF-8).
    #[serde(default, skip_serializing_if = "is_null_value")]
    pub payload: Value,
}

struct FsmInstance {
    id: String,
    def: StateMachine,
    state: String,
    ticks_in_state: u64,
    entered_this_tick: bool,
}

impl FsmInstance {
    fn find_state(&self, name: &str) -> Option<&StateMachineState> {
        self.def.states.iter().find(|s| s.name == name)
    }

    fn apply_transition(
        &mut self,
        entity_id: &str,
        tr: &StateTransition,
        variables: &mut BTreeMap<String, GameValue>,
        pending: &mut VecDeque<(String, Option<String>, Value)>,
    ) {
        self.state = tr.to.clone();
        self.ticks_in_state = 0;
        self.entered_this_tick = true;

        for (k, v) in &tr.set_variables {
            variables.insert(k.clone(), v.normalized());
        }
        if let Some(ev_name) = &tr.emit {
            let payload = tr.emit_payload.clone().unwrap_or(Value::Null);
            pending.push_back((ev_name.clone(), Some(entity_id.to_owned()), payload));
        }
        if let Some(dest) = self.find_state(&self.state).cloned() {
            for (k, v) in &dest.on_enter_set_variables {
                variables.insert(k.clone(), v.normalized());
            }
            if let Some(ev_name) = &dest.on_enter_emit {
                let payload = dest.on_enter_payload.clone().unwrap_or(Value::Null);
                pending.push_back((ev_name.clone(), Some(entity_id.to_owned()), payload));
            }
        }
    }

    fn matches_non_event(
        tr: &StateTransition,
        current_state: &str,
        ticks_in_state: u64,
        variables: &BTreeMap<String, GameValue>,
    ) -> bool {
        if tr.from != current_state || tr.event.is_some() {
            return false;
        }
        if let Some(after) = tr.after_ticks {
            if ticks_in_state < after {
                return false;
            }
        }
        if let Some(cond) = &tr.variable {
            if !cond.evaluate(variables.get(&cond.name)) {
                return false;
            }
        }
        true
    }

    fn matches_event(
        tr: &StateTransition,
        current_state: &str,
        event_name: &str,
        ticks_in_state: u64,
        variables: &BTreeMap<String, GameValue>,
    ) -> bool {
        if tr.from != current_state || tr.event.as_deref() != Some(event_name) {
            return false;
        }
        if let Some(after) = tr.after_ticks {
            if ticks_in_state < after {
                return false;
            }
        }
        if let Some(cond) = &tr.variable {
            if !cond.evaluate(variables.get(&cond.name)) {
                return false;
            }
        }
        true
    }
}

/// Combined deterministic runtime system handling FIFO events, state machines, and WASM scripts.
pub struct EventFsmScriptSystem {
    fsms: BTreeMap<String, FsmInstance>,
    scripts: BTreeMap<String, ScriptInstance>,
    ui_documents: BTreeMap<String, formora_core::ui::UiDocument>,
    events: Vec<GameEvent>,
    events_count: u64,
    events_digest: [u8; 32],
    logs: Vec<ScriptLogEntry>,
    last_error: Option<Error>,
    pending_external: Vec<(String, Option<String>, Value)>,
    last_tick_events: Vec<(String, Option<String>)>,
    last_tick_noise: Vec<(Option<String>, Value)>,
}

impl EventFsmScriptSystem {
    /// Initializes state machine and WASM script instances from `scene`.
    /// `script_assets` maps script ID (from `scene.game.scripts`) to validated WASM bytes.
    pub fn from_scene(scene: &Scene, script_assets: &BTreeMap<String, Vec<u8>>) -> Result<Self> {
        let mut fsms = BTreeMap::new();
        for (entity_id, comps) in &scene.game.components {
            if let Some(sm_id) = &comps.state_machine {
                let def = scene.game.state_machines.get(sm_id).ok_or_else(|| {
                    Error::new(
                        Code::SceneInvalid,
                        "",
                        format!("entity {entity_id:?} references missing state machine {sm_id:?}"),
                    )
                })?;
                fsms.insert(
                    entity_id.clone(),
                    FsmInstance {
                        id: sm_id.clone(),
                        state: def.initial.clone(),
                        def: def.clone(),
                        ticks_in_state: 0,
                        entered_this_tick: false,
                    },
                );
            }
        }

        let mut scripts = BTreeMap::new();
        let has_scripts = scene.game.components.values().any(|c| c.script.is_some());
        if has_scripts {
            let engine = make_engine();
            for (entity_id, comps) in &scene.game.components {
                if let Some(script_id) = &comps.script {
                    let meta = scene.game.scripts.get(script_id).ok_or_else(|| {
                        Error::new(
                            Code::SceneInvalid,
                            "",
                            format!("entity {entity_id:?} references missing script {script_id:?}"),
                        )
                    })?;
                    let bytes = script_assets.get(script_id).ok_or_else(|| {
                        Error::new(
                            Code::ProjectCorrupt,
                            "",
                            format!("missing WASM bytes for script {script_id:?}"),
                        )
                    })?;
                    let instance = ScriptInstance::instantiate(
                        &engine,
                        entity_id.clone(),
                        bytes,
                        meta.fuel_limit,
                    )?;
                    scripts.insert(entity_id.clone(), instance);
                }
            }
        }

        Ok(Self {
            fsms,
            scripts,
            ui_documents: scene.game.ui_documents.clone(),
            events: Vec::new(),
            events_count: 0,
            events_digest: [0u8; 32],
            logs: Vec::new(),
            last_error: None,
            pending_external: Vec::new(),
            last_tick_events: Vec::new(),
            last_tick_noise: Vec::new(),
        })
    }

    /// Queues external events (e.g. trigger enter/exit, melee strike) to be processed
    /// in FIFO order on the current tick.
    pub fn queue_external_events(
        &mut self,
        events: impl IntoIterator<Item = (String, Option<String>, Value)>,
    ) {
        self.pending_external.extend(events);
    }

    /// Drains `(name, entity)` pairs for events processed during the most recent tick.
    pub fn take_last_tick_events(&mut self) -> Vec<(String, Option<String>)> {
        std::mem::take(&mut self.last_tick_events)
    }

    /// Drains `(entity, payload)` pairs for `"noise"` events processed during the most recent tick.
    pub fn take_last_tick_noise(&mut self) -> Vec<(Option<String>, Value)> {
        std::mem::take(&mut self.last_tick_noise)
    }

    pub fn has_active_components(&self) -> bool {
        !self.fsms.is_empty() || !self.scripts.is_empty()
    }

    pub fn events(&self) -> &[GameEvent] {
        &self.events
    }

    pub fn events_count(&self) -> u64 {
        self.events_count
    }

    pub fn logs(&self) -> &[ScriptLogEntry] {
        &self.logs
    }

    /// Captures full deterministic state of FSMs, WASM scripts, event queue, and logs.
    pub fn save_state(&self) -> EventSystemSaveState {
        let fsms = self
            .fsms
            .iter()
            .map(|(entity_id, fsm)| {
                (
                    entity_id.clone(),
                    FsmSaveState {
                        id: fsm.id.clone(),
                        state: fsm.state.clone(),
                        ticks_in_state: fsm.ticks_in_state,
                        entered_this_tick: fsm.entered_this_tick,
                    },
                )
            })
            .collect();
        let scripts = self
            .scripts
            .iter()
            .map(|(entity_id, script)| (entity_id.clone(), script.save_state()))
            .collect();
        EventSystemSaveState {
            fsms,
            scripts,
            events_count: self.events_count,
            events_digest: hex_bytes(&self.events_digest),
            events: self.events.clone(),
            logs: self.logs.clone(),
            pending_external: self.pending_external.clone(),
            last_tick_events: self.last_tick_events.clone(),
            last_tick_noise: self.last_tick_noise.clone(),
        }
    }

    /// Restores full deterministic state of FSMs, WASM scripts, event queue, and logs.
    pub fn restore_state(&mut self, state: &EventSystemSaveState) -> Result<()> {
        for (entity_id, saved) in &state.fsms {
            if let Some(fsm) = self.fsms.get_mut(entity_id) {
                if fsm.find_state(&saved.state).is_none() {
                    return Err(Error::new(
                        Code::SaveChecksumMismatch,
                        "",
                        format!(
                            "saved FSM state {:?} does not exist for entity {entity_id:?}",
                            saved.state
                        ),
                    ));
                }
                fsm.state = saved.state.clone();
                fsm.ticks_in_state = saved.ticks_in_state;
                fsm.entered_this_tick = saved.entered_this_tick;
            }
        }
        for (entity_id, saved) in &state.scripts {
            if let Some(script) = self.scripts.get_mut(entity_id) {
                script.restore_state(saved)?;
            }
        }
        self.events_count = state.events_count;
        self.events_digest = parse_hex_32(&state.events_digest).ok_or_else(|| {
            Error::new(
                Code::SaveChecksumMismatch,
                "",
                "saved events_digest is not a valid 32-byte hex digest",
            )
        })?;
        self.events = state.events.clone();
        self.logs = state.logs.clone();
        self.pending_external = state.pending_external.clone();
        self.last_tick_events = state.last_tick_events.clone();
        self.last_tick_noise = state.last_tick_noise.clone();
        Ok(())
    }

    pub fn take_error(&mut self) -> Option<Error> {
        self.last_error.take()
    }

    /// Runs `ticks` ticks against `rt`, returning checkpoints every 60 ticks and propagating
    /// any runtime error from events, state machines, or scripts.
    pub fn run_ticks(
        &mut self,
        rt: &mut Runtime,
        ticks: u64,
        inputs: &[InputEvent],
    ) -> Result<Vec<ReplayCheckpoint>> {
        validate_input_order(inputs, "/input_log")?;
        validate_input_events_for_runtime(rt, inputs, "/input_log")?;
        if ticks > MAX_TICKS {
            return Err(Error::new(
                Code::PlayTickLimit,
                "/ticks",
                format!("ticks {ticks} exceeds limit of {MAX_TICKS}"),
            ));
        }
        rt.set_extra_snapshots(self.system_snapshots());
        let mut cursor = 0_usize;
        let mut checkpoints = Vec::new();
        for _ in 0..ticks {
            if rt.ended().is_some() {
                break;
            }
            let current_tick = rt.completed_ticks();
            while cursor < inputs.len() && inputs[cursor].tick < current_tick {
                cursor += 1;
            }
            let start = cursor;
            while cursor < inputs.len() && inputs[cursor].tick == current_tick {
                cursor += 1;
            }
            let slice = &inputs[start..cursor];
            rt.step_tick_with(slice, self);
            if let Some(err) = self.take_error() {
                return Err(err);
            }
            if rt.completed_ticks() % CHECKPOINT_INTERVAL == 0 {
                checkpoints.push(ReplayCheckpoint {
                    tick: rt.completed_ticks(),
                    state_sha256: rt.state_sha256(),
                });
            }
        }
        Ok(checkpoints)
    }

    /// Returns the snapshot maps merged into `result.systems` (`events`, `state_machines`, `scripts`).
    pub fn system_snapshots(&self) -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        if !self.fsms.is_empty() {
            let mut sm_map = Map::new();
            for (entity_id, fsm) in &self.fsms {
                sm_map.insert(
                    entity_id.clone(),
                    json!({
                        "id": fsm.id,
                        "state": fsm.state,
                        "ticks_in_state": fsm.ticks_in_state,
                    }),
                );
            }
            out.insert("state_machines".to_owned(), Value::Object(sm_map));
        }
        if !self.scripts.is_empty() {
            let mut sc_map = Map::new();
            for (entity_id, script) in &self.scripts {
                sc_map.insert(entity_id.clone(), script.snapshot());
            }
            out.insert("scripts".to_owned(), Value::Object(sc_map));
        }
        if self.events_count > 0 || !self.logs.is_empty() {
            out.insert(
                "events".to_owned(),
                json!({
                    "count": self.events_count,
                    "sha256": hex_bytes(&self.events_digest),
                    "log_count": self.logs.len(),
                }),
            );
        }
        out
    }

    fn record_event(
        &mut self,
        tick: u64,
        name: String,
        entity: Option<String>,
        payload: Value,
    ) -> Result<()> {
        let encoded = serde_json::to_vec(&payload).map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/payload",
                format!("event payload is not valid JSON: {e}"),
            )
        })?;
        if encoded.len() > MAX_EVENT_PAYLOAD_BYTES {
            return Err(Error::new(
                Code::LimitExceeded,
                "/payload",
                format!(
                    "event {name:?} payload ({} bytes) exceeds limit of {MAX_EVENT_PAYLOAD_BYTES} bytes",
                    encoded.len()
                ),
            ));
        }
        let event = GameEvent {
            tick,
            seq: self.events_count,
            name,
            entity,
            payload,
        };
        let mut hasher = Sha256::new();
        hasher.update(self.events_digest);
        hasher.update(serde_json::to_vec(&event).expect("game event serializes"));
        self.events_digest = hasher.finalize().into();
        self.events_count += 1;
        if self.events.len() < MAX_EVENTS_HISTORY {
            self.events.push(event);
        }
        Ok(())
    }

    fn apply_script_outcome(
        &mut self,
        ctx: &mut TickContext<'_>,
        entity_id: &str,
        outcome: ScriptCallOutcome,
        pending: &mut VecDeque<(String, Option<String>, Value)>,
    ) {
        if let Some(ent) = ctx.entities.get_mut(entity_id) {
            for (axis, val) in outcome.position_updates.into_iter().enumerate() {
                if let Some(v) = val {
                    ent.position[axis] = normalize_f64(v);
                }
            }
            if outcome.position_updates.iter().any(Option::is_some) {
                ent.set_linear_velocity(ent.linear_velocity, ctx.tick + 1);
            }
            let mut next_vel = ent.linear_velocity;
            let mut vel_changed = false;
            for (axis, val) in outcome.velocity_updates.into_iter().enumerate() {
                if let Some(v) = val {
                    next_vel[axis] = normalize_f64(v);
                    vel_changed = true;
                }
            }
            if vel_changed {
                ent.set_linear_velocity(next_vel, ctx.tick + 1);
            }
        }
        for (k, v) in outcome.variable_updates {
            ctx.variables.insert(k, v.normalized());
        }
        for log in outcome.logs {
            if self.logs.len() < formora_core::game::MAX_SCRIPT_LOGS {
                self.logs.push(log);
            }
        }
        for ev in outcome.emitted_events {
            pending.push_back((ev.name, Some(entity_id.to_owned()), ev.payload));
        }
    }

    fn execute_tick(&mut self, ctx: &mut TickContext<'_>) -> Result<()> {
        let mut pending: VecDeque<(String, Option<String>, Value)> =
            self.pending_external.drain(..).collect();
        self.last_tick_events.clear();
        self.last_tick_noise.clear();

        // 1. Collect `emit_event` input actions scheduled for this tick in log order.
        for input in ctx.inputs {
            if input.action == "emit_event" {
                let Some(obj) = input.value.as_ref().and_then(Value::as_object) else {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/input_log",
                        "emit_event action requires object value {\"name\": ..., \"payload\"?: ...}",
                    ));
                };
                let Some(name) = obj.get("name").and_then(Value::as_str) else {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/input_log",
                        "emit_event action requires string field name",
                    ));
                };
                if name.trim().is_empty() {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/input_log",
                        "emit_event name must not be empty",
                    ));
                }
                let payload = obj.get("payload").cloned().unwrap_or(Value::Null);
                let payload_len = serde_json::to_vec(&payload).map_or(usize::MAX, |b| b.len());
                if payload_len > MAX_EVENT_PAYLOAD_BYTES {
                    return Err(Error::new(
                        Code::LimitExceeded,
                        "/input_log",
                        format!(
                            "event {name:?} payload ({payload_len} bytes) exceeds limit of {MAX_EVENT_PAYLOAD_BYTES} bytes"
                        ),
                    ));
                }
                pending.push_back((name.to_owned(), input.entity.clone(), payload));
            } else if input.action == "ui.press" {
                let (ui_id, node_id) = parse_ui_press_target(input)?;
                if let Some((ev_name, btn_id, payload)) = crate::ui::resolve_ui_press(
                    &self.ui_documents,
                    ctx.variables,
                    ui_id.as_deref(),
                    &node_id,
                )? {
                    let payload_len = serde_json::to_vec(&payload).map_or(usize::MAX, |b| b.len());
                    if payload_len > MAX_EVENT_PAYLOAD_BYTES {
                        return Err(Error::new(
                            Code::LimitExceeded,
                            "/input_log",
                            format!(
                                "event {ev_name:?} payload ({payload_len} bytes) exceeds limit of {MAX_EVENT_PAYLOAD_BYTES} bytes"
                            ),
                        ));
                    }
                    pending.push_back((ev_name, Some(btn_id), payload));
                }
            }
        }

        // 2. Advance FSM timers and evaluate non-event transitions (sorted by entity ID).
        for (entity_id, fsm) in &mut self.fsms {
            if !fsm.entered_this_tick {
                fsm.ticks_in_state = fsm.ticks_in_state.saturating_add(1);
            }
            let matched = fsm
                .def
                .transitions
                .iter()
                .find(|tr| {
                    FsmInstance::matches_non_event(
                        tr,
                        &fsm.state,
                        fsm.ticks_in_state,
                        ctx.variables,
                    )
                })
                .cloned();
            if let Some(tr) = matched {
                fsm.apply_transition(entity_id, &tr, ctx.variables, &mut pending);
            }
        }

        // 3. Run script `on_tick` hooks (sorted by entity ID).
        let script_ids: Vec<String> = self.scripts.keys().cloned().collect();
        for entity_id in script_ids {
            let (position, velocity) = ctx
                .entities
                .get(&entity_id)
                .map_or(([0.0; 3], [0.0; 3]), |e| (e.position, e.linear_velocity));
            let env = ScriptCallEnv {
                tick: ctx.tick,
                seed: ctx.seed,
                position,
                velocity,
                variables: ctx.variables,
                active_event_name: "",
                active_event_payload: "",
            };
            let outcome = self
                .scripts
                .get_mut(&entity_id)
                .expect("script exists")
                .call_on_tick(&env)?;
            self.apply_script_outcome(ctx, &entity_id, outcome, &mut pending);
        }

        // 4. Drain FIFO event queue with cascade cap of 64 events per tick.
        let mut processed = 0usize;
        while let Some((name, entity, payload)) = pending.pop_front() {
            if processed >= MAX_EVENT_CASCADE {
                let details = Map::from_iter([
                    ("tick".into(), json!(ctx.tick)),
                    ("processed".into(), json!(processed)),
                    ("limit".into(), json!(MAX_EVENT_CASCADE)),
                ]);
                return Err(Error::new(
                    Code::EventCascadeLimit,
                    "",
                    format!(
                        "tick {}: event cascade exceeded limit of {MAX_EVENT_CASCADE} (processed {processed})",
                        ctx.tick
                    ),
                )
                .details(details));
            }
            processed += 1;
            let payload_json = serde_json::to_string(&payload).map_err(|e| {
                Error::new(
                    Code::InputInvalid,
                    "/payload",
                    format!("event payload serialization failed: {e}"),
                )
            })?;
            let noise_payload = if name == "noise" {
                Some(payload.clone())
            } else {
                None
            };
            self.record_event(ctx.tick, name.clone(), entity.clone(), payload)?;
            if let Some(np) = noise_payload {
                self.last_tick_noise.push((entity.clone(), np));
            }
            self.last_tick_events.push((name.clone(), entity));

            // Dispatch to state machines (sorted by entity ID).
            for (entity_id, fsm) in &mut self.fsms {
                let matched = fsm
                    .def
                    .transitions
                    .iter()
                    .find(|tr| {
                        FsmInstance::matches_event(
                            tr,
                            &fsm.state,
                            &name,
                            fsm.ticks_in_state,
                            ctx.variables,
                        )
                    })
                    .cloned();
                if let Some(tr) = matched {
                    fsm.apply_transition(entity_id, &tr, ctx.variables, &mut pending);
                }
            }

            // Dispatch to scripts `on_event` (sorted by entity ID).
            let script_ids: Vec<String> = self.scripts.keys().cloned().collect();
            for entity_id in script_ids {
                let (position, velocity) = ctx
                    .entities
                    .get(&entity_id)
                    .map_or(([0.0; 3], [0.0; 3]), |e| (e.position, e.linear_velocity));
                let env = ScriptCallEnv {
                    tick: ctx.tick,
                    seed: ctx.seed,
                    position,
                    velocity,
                    variables: ctx.variables,
                    active_event_name: &name,
                    active_event_payload: &payload_json,
                };
                let outcome = self
                    .scripts
                    .get_mut(&entity_id)
                    .expect("script exists")
                    .call_on_event(&env)?;
                self.apply_script_outcome(ctx, &entity_id, outcome, &mut pending);
            }
        }

        // 5. Reset `entered_this_tick` markers for the next tick.
        for fsm in self.fsms.values_mut() {
            fsm.entered_this_tick = false;
        }
        Ok(())
    }
}

impl RuntimeSystem for EventFsmScriptSystem {
    fn name(&self) -> &str {
        "events"
    }

    fn tick(&mut self, ctx: &mut TickContext<'_>) {
        if let Err(err) = self.execute_tick(ctx) {
            self.last_error = Some(err);
        }
    }

    fn snapshot(&self) -> Value {
        let mut root = Map::new();
        for (k, v) in self.system_snapshots() {
            root.insert(k, v);
        }
        Value::Object(root)
    }

    fn restore(&mut self, state: &Value) -> Result<()> {
        if let Some(sm_map) = state.get("state_machines").and_then(Value::as_object) {
            for (entity_id, entry) in sm_map {
                if let Some(fsm) = self.fsms.get_mut(entity_id) {
                    if let Some(st) = entry.get("state").and_then(Value::as_str) {
                        fsm.state = st.to_owned();
                    }
                    if let Some(ticks) = entry.get("ticks_in_state").and_then(Value::as_u64) {
                        fsm.ticks_in_state = ticks;
                    }
                }
            }
        }
        Ok(())
    }
}

fn parse_ui_press_target(input: &InputEvent) -> Result<(Option<String>, String)> {
    match &input.value {
        Some(Value::Object(obj)) => {
            let ui_id = match obj.get("ui") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Null) | None => input.entity.clone(),
                Some(_) => {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/input_log",
                        "ui.press field 'ui' must be a string",
                    ));
                }
            };
            let node_id = obj
                .get("node")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Error::new(
                        Code::InputInvalid,
                        "/input_log",
                        "ui.press requires string field 'node'",
                    )
                })?;
            Ok((ui_id, node_id.to_owned()))
        }
        Some(Value::String(node_id)) => Ok((input.entity.clone(), node_id.clone())),
        _ => Err(Error::new(
            Code::InputInvalid,
            "/input_log",
            "ui.press action requires object value {\"ui\"?: ..., \"node\": ...} or node ID string",
        )),
    }
}

fn validate_input_events_for_runtime(
    rt: &Runtime,
    inputs: &[InputEvent],
    path: &str,
) -> Result<()> {
    crate::spatial::validate_input_events(rt.input_map(), inputs, path)
}

fn hex_bytes(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn parse_hex_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = match bytes[i * 2] {
            b'0'..=b'9' => bytes[i * 2] - b'0',
            b'a'..=b'f' => bytes[i * 2] - b'a' + 10,
            b'A'..=b'F' => bytes[i * 2] - b'A' + 10,
            _ => return None,
        };
        let lo = match bytes[i * 2 + 1] {
            b'0'..=b'9' => bytes[i * 2 + 1] - b'0',
            b'a'..=b'f' => bytes[i * 2 + 1] - b'a' + 10,
            b'A'..=b'F' => bytes[i * 2 + 1] - b'A' + 10,
            _ => return None,
        };
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

/// Serializable state of one state machine instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsmSaveState {
    pub id: String,
    pub state: String,
    pub ticks_in_state: u64,
    pub entered_this_tick: bool,
}

/// Serializable state of [`EventFsmScriptSystem`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventSystemSaveState {
    #[serde(default)]
    pub fsms: BTreeMap<String, FsmSaveState>,
    #[serde(default)]
    pub scripts: BTreeMap<String, crate::script::ScriptSaveState>,
    pub events_count: u64,
    pub events_digest: String,
    #[serde(default)]
    pub events: Vec<GameEvent>,
    #[serde(default)]
    pub logs: Vec<ScriptLogEntry>,
    #[serde(default)]
    pub pending_external: Vec<(String, Option<String>, Value)>,
    #[serde(default)]
    pub last_tick_events: Vec<(String, Option<String>)>,
    #[serde(default)]
    pub last_tick_noise: Vec<(Option<String>, Value)>,
}

impl Default for EventSystemSaveState {
    fn default() -> Self {
        Self {
            fsms: BTreeMap::new(),
            scripts: BTreeMap::new(),
            events_count: 0,
            events_digest: "0".repeat(64),
            events: Vec::new(),
            logs: Vec::new(),
            pending_external: Vec::new(),
            last_tick_events: Vec::new(),
            last_tick_noise: Vec::new(),
        }
    }
}
