//! Fixed-tick deterministic runtime, state extension trait, and canonical state hashing.
use crate::replay::{InputEvent, Replay, ReplayCheckpoint, validate_input_order};
use crate::rng::DeterministicRng;
use crate::spatial::{SpatialRuntime, validate_input_events};
use formora_core::error::{Code, Error};
use formora_core::game::{
    CHECKPOINT_INTERVAL, EndCondition, GameValue, MAX_ENTITIES, MAX_TICK_RATE, MAX_TICKS,
    MAX_VALUE, MIN_TICK_RATE, REPLAY_SCHEMA_VERSION, normalize_f64,
};
use formora_core::operation::Result;
use formora_core::scene::Scene;
use formora_core::transforms::{decompose, world_matrices_validated};
use glam::{DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Outcome produced when a game end condition triggers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GameOutcome {
    /// ID of the end condition that triggered.
    pub condition: String,
    /// Configured outcome label (e.g. "win", "lose", "ended").
    pub outcome: String,
    /// Completed tick count at which the condition triggered.
    pub tick: u64,
}

/// Runtime state of a single entity at a given tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EntityRuntimeState {
    /// Position in metres (right-handed Z-up).
    pub position: [f64; 3],
    /// Unit quaternion rotation [x, y, z, w].
    pub rotation: [f64; 4],
    /// Linear velocity in metres per second.
    pub linear_velocity: [f64; 3],
    /// Angular velocity in radians per second.
    pub angular_velocity: [f64; 3],
    /// Latest sample from the entity's `random` component, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub random_value: Option<f64>,
    /// Per-entity game variables.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, GameValue>,
    /// Anchor position for exact linear displacement integration under constant velocity.
    #[serde(skip)]
    base_position: [f64; 3],
    /// Tick index when `base_position` was captured.
    #[serde(skip)]
    base_tick: u64,
}

impl EntityRuntimeState {
    fn from_scene_entity(
        pos: [f64; 3],
        rot: [f64; 4],
        lin: [f64; 3],
        ang: [f64; 3],
        variables: BTreeMap<String, GameValue>,
    ) -> Self {
        let pos = pos.map(normalize_f64);
        let rot = rot.map(normalize_f64);
        let lin = lin.map(normalize_f64);
        let ang = ang.map(normalize_f64);
        Self {
            position: pos,
            rotation: rot,
            linear_velocity: lin,
            angular_velocity: ang,
            random_value: None,
            variables,
            base_position: pos,
            base_tick: 0,
        }
    }

    /// Updates linear velocity and rebases the displacement anchor to avoid drift.
    pub fn set_linear_velocity(&mut self, linear: [f64; 3], current_tick: u64) {
        self.base_position = self.position;
        self.base_tick = current_tick;
        self.linear_velocity = linear.map(normalize_f64);
    }

    pub fn save_anchor(&self) -> ([f64; 3], u64) {
        (self.base_position, self.base_tick)
    }

    pub fn restore_anchor(&mut self, base_position: [f64; 3], base_tick: u64) {
        self.base_position = base_position.map(normalize_f64);
        self.base_tick = base_tick;
    }
}

/// Context passed to every registered [`RuntimeSystem`] once per tick.
pub struct TickContext<'a> {
    /// Zero-based tick index currently executing.
    pub tick: u64,
    /// Fixed tick rate in Hz.
    pub tick_rate: u32,
    /// Explicit PRNG seed of the run.
    pub seed: u64,
    /// All entities ordered by ID.
    pub entities: &'a mut BTreeMap<String, EntityRuntimeState>,
    /// Global game variables ordered by name.
    pub variables: &'a mut BTreeMap<String, GameValue>,
    /// Input events scheduled for this tick in log order.
    pub inputs: &'a [InputEvent],
    /// Authored end conditions ordered by ID.
    pub end_conditions: &'a BTreeMap<String, EndCondition>,
    /// Set when an end condition triggers.
    pub ended: &'a mut Option<GameOutcome>,
    /// Total number of input events applied so far.
    pub input_count: &'a mut u64,
    /// Rolling SHA-256 digest of all input events applied so far.
    pub input_digest: &'a mut [u8; 32],
}

/// Extension trait allowing future subsystems (events, scripts, AI, audio, UI, physics)
/// to execute deterministically each tick and participate in snapshots and state hashing.
pub trait RuntimeSystem: Send + Sync {
    /// Unique stable system name used in snapshots and canonical state hashes.
    fn name(&self) -> &str;
    /// Runs once per fixed tick in registered order.
    fn tick(&mut self, ctx: &mut TickContext<'_>);
    /// Returns deterministic JSON representing this system's current state.
    fn snapshot(&self) -> Value;
    /// Restores internal state from a snapshot produced by [`RuntimeSystem::snapshot`].
    fn restore(&mut self, state: &Value) -> Result<()>;
}

/// Summary returned by `play.run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunSummary {
    /// Fixed tick rate in Hz.
    pub tick_rate: u32,
    /// Requested maximum ticks.
    pub ticks: u64,
    /// Number of ticks actually completed (may be less than `ticks` if an end condition triggered).
    pub completed_ticks: u64,
    /// Simulated time in seconds (`completed_ticks / tick_rate`).
    pub time_seconds: f64,
    /// Explicit seed used for the run.
    pub seed: u64,
    /// Number of entities simulated.
    pub entity_count: usize,
    /// Number of input events applied.
    pub input_count: u64,
    /// Number of 60-tick checkpoints recorded.
    pub checkpoints: usize,
    /// Lowercase hex SHA-256 of the canonical final runtime state.
    pub final_state_sha256: String,
    /// End condition outcome if the run ended early.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<GameOutcome>,
    /// Path where the replay file was written, if `--record` was specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_to: Option<String>,
}

/// State returned by `play.state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StateQueryResult {
    /// Completed tick count represented by this state.
    pub tick: u64,
    /// Fixed tick rate in Hz.
    pub tick_rate: u32,
    /// Simulated time in seconds (`tick / tick_rate`).
    pub time_seconds: f64,
    /// Explicit seed used.
    pub seed: u64,
    /// Total entities matching the filter before pagination.
    pub total_entities: usize,
    /// Entities returned after filter and pagination, keyed by sorted ID.
    pub entities: BTreeMap<String, EntityRuntimeState>,
    /// Global game variables keyed by sorted name.
    pub variables: BTreeMap<String, GameValue>,
    /// Registered extension snapshots keyed by system name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub systems: BTreeMap<String, Value>,
    /// Canonical state SHA-256 at this tick.
    pub state_sha256: String,
    /// End condition outcome if the run ended at or before this tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<GameOutcome>,
}

/// Check result returned by `play.replay`.
/// When `passed` is `false`, `ok` remains `true` and the CLI exits with code 2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayResult {
    /// True if all checkpoints and final hash matched.
    pub passed: bool,
    /// Present when `passed` is false: `"play.replay_mismatch"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// First tick where the replay hash differed from the computed hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick: Option<u64>,
    /// Expected SHA-256 at the mismatch tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    /// Actual computed SHA-256 at the mismatch tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_sha256: Option<String>,
    /// Number of checkpoints verified before passing or failing.
    pub checkpoints_checked: usize,
    /// Total checkpoints present in the replay file.
    pub checkpoints_total: usize,
    /// Canonical state SHA-256 at the end of replay execution.
    pub final_state_sha256: String,
}

/// Validates tick rate, tick count, and entity count against runtime limits.
pub fn validate_limits(scene: &Scene, tick_rate: u32, ticks: u64) -> Result<()> {
    if !(MIN_TICK_RATE..=MAX_TICK_RATE).contains(&tick_rate) {
        return Err(Error::new(
            Code::PlayInvalidTickRate,
            "/tick_rate",
            format!("tick_rate {tick_rate} is outside {MIN_TICK_RATE}..={MAX_TICK_RATE} Hz"),
        ));
    }
    if ticks > MAX_TICKS {
        return Err(Error::new(
            Code::PlayTickLimit,
            "/ticks",
            format!("ticks {ticks} exceeds limit of {MAX_TICKS}"),
        ));
    }
    if scene.entities.len() > MAX_ENTITIES {
        return Err(Error::new(
            Code::PlayEntityLimit,
            "",
            format!(
                "scene has {} entities, exceeding runtime limit of {MAX_ENTITIES}",
                scene.entities.len()
            ),
        ));
    }
    Ok(())
}

fn hex_sha256(bytes: &[u8]) -> String {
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

fn hex_bytes(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in bytes {
        out.push(hex_digit(byte >> 4));
        out.push(hex_digit(byte & 0x0f));
    }
    out
}

/// Recursively normalizes `-0.0` floats to `0.0` and sorts object keys inside JSON values.
fn normalize_json(value: &mut Value) {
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
                normalize_json(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                normalize_json(v);
            }
        }
        _ => {}
    }
    value.sort_all_objects();
}

/// Deterministic fixed-tick simulation runtime.
pub struct Runtime {
    tick_rate: u32,
    seed: u64,
    completed_ticks: u64,
    entities: BTreeMap<String, EntityRuntimeState>,
    random_specs: BTreeMap<String, formora_core::game::RandomComponent>,
    variables: BTreeMap<String, GameValue>,
    end_conditions: BTreeMap<String, EndCondition>,
    ended: Option<GameOutcome>,
    input_count: u64,
    input_digest: [u8; 32],
    extensions: Vec<Box<dyn RuntimeSystem>>,
    extra_snapshots: BTreeMap<String, Value>,
    spatial: SpatialRuntime,
    ai: Option<crate::ai::AiSystem>,
    ai_scene: Option<Scene>,
    pending_noise: Vec<(Option<String>, Value)>,
}

impl Runtime {
    /// Builds a runtime initialized from `scene`, enforcing runtime limits.
    pub fn from_scene(scene: &Scene, tick_rate: u32, seed: u64, max_ticks: u64) -> Result<Self> {
        validate_limits(scene, tick_rate, max_ticks)?;
        let world =
            world_matrices_validated(scene).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
        let mut entities = BTreeMap::new();
        let mut random_specs = BTreeMap::new();
        for (id, entity) in &scene.entities {
            let comps = scene.game.components.get(id);
            let (lin, ang) = comps
                .and_then(|c| c.velocity.as_ref())
                .map_or(([0.0; 3], [0.0; 3]), |v| (v.linear, v.angular));
            let vars = comps
                .map(|c| {
                    c.variables
                        .iter()
                        .map(|(k, v)| (k.clone(), v.normalized()))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(rng) = comps.and_then(|c| c.random.as_ref()) {
                random_specs.insert(id.clone(), rng.clone());
            }
            let scale_hint = DVec3::from_array(entity.transform.scale)
                * DVec3::from_array(entity.transform.delta.scale);
            let (world_pos, world_rot, _) = decompose(world[id], scale_hint);
            entities.insert(
                id.clone(),
                EntityRuntimeState::from_scene_entity(
                    world_pos.to_array(),
                    world_rot.to_array(),
                    lin,
                    ang,
                    vars,
                ),
            );
        }
        let variables = scene
            .game
            .rules
            .variables
            .iter()
            .map(|(k, v)| (k.clone(), v.normalized()))
            .collect();
        let end_conditions = scene.game.rules.end_conditions.clone();
        let spatial = SpatialRuntime::from_scene(scene, &entities)?;
        let mut rt = Self {
            tick_rate,
            seed,
            completed_ticks: 0,
            entities,
            random_specs,
            variables,
            end_conditions,
            ended: None,
            input_count: 0,
            input_digest: [0_u8; 32],
            extensions: Vec::new(),
            extra_snapshots: BTreeMap::new(),
            spatial,
            ai: None,
            ai_scene: None,
            pending_noise: Vec::new(),
        };
        rt.attach_ai(scene, None);
        Ok(rt)
    }

    /// Enables AI perception and behavior trees for `scene` when any AI component is present.
    pub fn attach_ai(&mut self, scene: &Scene, navmesh: Option<crate::navmesh::NavMeshData>) {
        let ai = crate::ai::AiSystem::from_scene(scene, navmesh);
        if ai.is_active() {
            self.ai = Some(ai);
            self.ai_scene = Some(scene.clone());
        } else {
            self.ai = None;
            self.ai_scene = None;
        }
        self.pending_noise.clear();
    }

    pub fn has_ai(&self) -> bool {
        self.ai.as_ref().is_some_and(crate::ai::AiSystem::is_active)
    }

    pub fn ai(&self) -> Option<&crate::ai::AiSystem> {
        self.ai.as_ref()
    }

    pub fn ai_mut(&mut self) -> Option<&mut crate::ai::AiSystem> {
        self.ai.as_mut()
    }

    /// Evaluates tick-0 perception once for `play.ai_state --at-tick 0`.
    pub fn evaluate_initial_ai_perception(&mut self) {
        if let (Some(ai), Some(scene)) = (&mut self.ai, &self.ai_scene) {
            ai.evaluate_initial_perception(scene, &self.spatial, &self.entities);
        }
    }

    pub fn input_map(&self) -> Option<&formora_core::game::InputMap> {
        self.spatial.input_map.as_ref()
    }

    pub fn has_spatial(&self) -> bool {
        self.spatial.is_active()
    }

    pub fn spatial(&self) -> &SpatialRuntime {
        &self.spatial
    }

    pub fn entities(&self) -> &BTreeMap<String, EntityRuntimeState> {
        &self.entities
    }

    pub fn entities_mut(&mut self) -> &mut BTreeMap<String, EntityRuntimeState> {
        &mut self.entities
    }

    pub fn variables(&self) -> &BTreeMap<String, GameValue> {
        &self.variables
    }

    pub fn variables_mut(&mut self) -> &mut BTreeMap<String, GameValue> {
        &mut self.variables
    }

    pub fn tick_rate(&self) -> u32 {
        self.tick_rate
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Sets an entity's authoritative position and rebases its linear displacement anchor.
    pub fn set_entity_position(&mut self, id: &str, pos: [f64; 3]) -> bool {
        if let Some(st) = self.entities.get_mut(id) {
            let norm = pos.map(normalize_f64);
            st.position = norm;
            st.base_position = norm;
            st.base_tick = self.completed_ticks;
            true
        } else {
            false
        }
    }

    /// Sets an entity's rotation quaternion `[x, y, z, w]`.
    pub fn set_entity_rotation(&mut self, id: &str, rot: [f64; 4]) -> bool {
        if let Some(st) = self.entities.get_mut(id) {
            st.rotation = rot.map(normalize_f64);
            true
        } else {
            false
        }
    }

    /// Sets an entity's linear velocity and rebases its linear displacement anchor.
    pub fn set_entity_linear_velocity(&mut self, id: &str, lin: [f64; 3]) -> bool {
        if let Some(st) = self.entities.get_mut(id) {
            st.set_linear_velocity(lin, self.completed_ticks);
            true
        } else {
            false
        }
    }

    /// Sets an entity's angular velocity in rad/s.
    pub fn set_entity_angular_velocity(&mut self, id: &str, ang: [f64; 3]) -> bool {
        if let Some(st) = self.entities.get_mut(id) {
            st.angular_velocity = ang.map(normalize_f64);
            true
        } else {
            false
        }
    }

    /// Sets the completed tick count (used during client prediction rollback & replay).
    pub fn set_completed_ticks(&mut self, tick: u64) {
        self.completed_ticks = tick;
        for st in self.entities.values_mut() {
            st.base_position = st.position;
            st.base_tick = tick;
        }
    }

    /// Clears `ended` when rolling back a client predictor to an earlier authoritative snapshot.
    pub fn clear_ended(&mut self) {
        self.ended = None;
    }

    /// Registers a custom [`RuntimeSystem`] extension executed after built-in systems.
    pub fn register_system(&mut self, system: Box<dyn RuntimeSystem>) {
        self.extensions.push(system);
    }

    pub fn completed_ticks(&self) -> u64 {
        self.completed_ticks
    }

    pub fn ended(&self) -> Option<&GameOutcome> {
        self.ended.as_ref()
    }

    /// Executes one fixed tick (`tick = self.completed_ticks`) in documented system order:
    /// 1. `input`, 2. `random`, 3. `motion`, 4. `rules`, 5. registered `RuntimeSystem`s.
    pub fn step_tick(&mut self, tick_inputs: &[InputEvent]) {
        if self.ended.is_some() {
            return;
        }
        let tick = self.completed_ticks;
        let tick_rate = self.tick_rate;
        let seed = self.seed;

        // 1. Input system.
        apply_inputs(
            tick_inputs,
            tick,
            &mut self.entities,
            &mut self.variables,
            &mut self.input_count,
            &mut self.input_digest,
        );
        if self.spatial.is_active() {
            self.spatial
                .apply_mapped_inputs(tick_inputs, tick, &mut self.entities);
            for ev in tick_inputs {
                if ev.action == "emit_event" {
                    if let Some(name) = ev
                        .value
                        .as_ref()
                        .and_then(|v| v.get("name"))
                        .and_then(Value::as_str)
                    {
                        self.spatial.handle_event(name, ev.entity.as_deref());
                    }
                }
            }
        }

        // 2. Random system (entities processed in sorted ID order).
        for (entity_id, spec) in &self.random_specs {
            let mut rng = DeterministicRng::for_tick(seed, &spec.stream_id, entity_id, tick);
            let sample = normalize_f64(rng.next_range_f64(spec.min, spec.max));
            if let Some(state) = self.entities.get_mut(entity_id) {
                state.random_value = Some(sample);
            }
            if let Some(var) = &spec.variable {
                self.variables.insert(var.clone(), GameValue::Float(sample));
            }
        }

        // 3. Doors & Motion system (entities processed in sorted ID order).
        let inv_rate = 1.0 / f64::from(tick_rate);
        let completed = tick + 1;
        if self.spatial.is_active() {
            self.spatial.step_doors(tick_rate, &mut self.entities);
        }
        integrate_all_entities(
            &mut self.entities,
            &self.spatial,
            tick_rate,
            completed,
            inv_rate,
        );

        // 4. Triggers, combat & cameras.
        if self.spatial.is_active() {
            let _ = self.spatial.step_triggers_and_combat(&self.entities);
            self.spatial.step_cameras(tick_rate, &mut self.entities);
        }

        // 5. Rules system (end conditions evaluated in sorted ID order).
        self.ended = evaluate_end_conditions(
            &self.end_conditions,
            &self.entities,
            &self.variables,
            completed,
        );

        // 6. Custom registered RuntimeSystem extensions.
        for system in &mut self.extensions {
            let mut ctx = TickContext {
                tick,
                tick_rate,
                seed,
                entities: &mut self.entities,
                variables: &mut self.variables,
                inputs: tick_inputs,
                end_conditions: &self.end_conditions,
                ended: &mut self.ended,
                input_count: &mut self.input_count,
                input_digest: &mut self.input_digest,
            };
            system.tick(&mut ctx);
        }

        self.completed_ticks = completed;
    }

    /// Executes one fixed tick including a borrowed [`crate::events::EventFsmScriptSystem`],
    /// merging its deterministic snapshots into [`Self::extension_snapshots`] and `state_sha256`.
    pub fn step_tick_with(
        &mut self,
        tick_inputs: &[InputEvent],
        system: &mut crate::events::EventFsmScriptSystem,
    ) {
        if self.ended.is_some() {
            return;
        }
        let tick = self.completed_ticks;
        let tick_rate = self.tick_rate;
        let seed = self.seed;

        apply_inputs(
            tick_inputs,
            tick,
            &mut self.entities,
            &mut self.variables,
            &mut self.input_count,
            &mut self.input_digest,
        );
        if self.spatial.is_active() {
            self.spatial
                .apply_mapped_inputs(tick_inputs, tick, &mut self.entities);
        }

        for (entity_id, spec) in &self.random_specs {
            let mut rng = DeterministicRng::for_tick(seed, &spec.stream_id, entity_id, tick);
            let sample = normalize_f64(rng.next_range_f64(spec.min, spec.max));
            if let Some(state) = self.entities.get_mut(entity_id) {
                state.random_value = Some(sample);
            }
            if let Some(var) = &spec.variable {
                self.variables.insert(var.clone(), GameValue::Float(sample));
            }
        }

        let inv_rate = 1.0 / f64::from(tick_rate);
        let completed = tick + 1;
        if self.spatial.is_active() {
            self.spatial.step_doors(tick_rate, &mut self.entities);
        }
        integrate_all_entities(
            &mut self.entities,
            &self.spatial,
            tick_rate,
            completed,
            inv_rate,
        );

        if self.spatial.is_active() {
            let spatial_events = self.spatial.step_triggers_and_combat(&self.entities);
            system.queue_external_events(
                spatial_events
                    .into_iter()
                    .map(|ev| (ev.name, ev.entity, ev.payload)),
            );
            self.spatial.step_cameras(tick_rate, &mut self.entities);
        }
        if let (Some(ai), Some(ai_scene)) = (&mut self.ai, &self.ai_scene) {
            let noise = std::mem::take(&mut self.pending_noise);
            let ai_events = ai.step_tick(
                crate::ai::AiTickInput {
                    tick,
                    tick_rate,
                    scene: ai_scene,
                    spatial: &self.spatial,
                    variables: &self.variables,
                    noise_events: &noise,
                },
                &mut self.entities,
            );
            if !ai_events.is_empty() {
                system.queue_external_events(ai_events);
            }
        }

        self.ended = evaluate_end_conditions(
            &self.end_conditions,
            &self.entities,
            &self.variables,
            completed,
        );

        {
            let mut ctx = TickContext {
                tick,
                tick_rate,
                seed,
                entities: &mut self.entities,
                variables: &mut self.variables,
                inputs: tick_inputs,
                end_conditions: &self.end_conditions,
                ended: &mut self.ended,
                input_count: &mut self.input_count,
                input_digest: &mut self.input_digest,
            };
            system.tick(&mut ctx);
            if self.spatial.is_active() {
                for (name, entity) in system.take_last_tick_events() {
                    self.spatial.handle_event(&name, entity.as_deref());
                }
            } else {
                let _ = system.take_last_tick_events();
            }
            let noise = system.take_last_tick_noise();
            if self.ai.is_some() && !noise.is_empty() {
                self.pending_noise = noise;
            }
            for ext in &mut self.extensions {
                ext.tick(&mut ctx);
            }
        }

        self.extra_snapshots = system.system_snapshots();
        self.completed_ticks = completed;
    }

    /// Runs up to `ticks` ticks applying ordered `inputs`, collecting checkpoints every 60 ticks.
    pub fn run(&mut self, ticks: u64, inputs: &[InputEvent]) -> Result<Vec<ReplayCheckpoint>> {
        validate_input_order(inputs, "/input_log")?;
        validate_input_events(self.spatial.input_map.as_ref(), inputs, "/input_log")?;
        if ticks > MAX_TICKS {
            return Err(Error::new(
                Code::PlayTickLimit,
                "/ticks",
                format!("ticks {ticks} exceeds limit of {MAX_TICKS}"),
            ));
        }
        let mut cursor = 0_usize;
        let mut checkpoints = Vec::new();
        for _ in 0..ticks {
            if self.ended.is_some() {
                break;
            }
            let current_tick = self.completed_ticks;
            while cursor < inputs.len() && inputs[cursor].tick < current_tick {
                cursor += 1;
            }
            let start = cursor;
            while cursor < inputs.len() && inputs[cursor].tick == current_tick {
                cursor += 1;
            }
            let slice = &inputs[start..cursor];
            self.step_tick(slice);
            if self.completed_ticks % CHECKPOINT_INTERVAL == 0 {
                checkpoints.push(ReplayCheckpoint {
                    tick: self.completed_ticks,
                    state_sha256: self.state_sha256(),
                });
            }
        }
        Ok(checkpoints)
    }

    /// Replaces the merged extra snapshot entries included in [`Self::extension_snapshots`]
    /// and canonical state hashing.
    pub fn set_extra_snapshots(&mut self, snapshots: BTreeMap<String, Value>) {
        self.extra_snapshots = snapshots;
    }

    /// Returns the deterministic snapshots of all registered extension systems.
    pub fn extension_snapshots(&self) -> BTreeMap<String, Value> {
        let mut map = BTreeMap::new();
        for (name, raw) in &self.extra_snapshots {
            let mut snap = raw.clone();
            normalize_json(&mut snap);
            map.insert(name.clone(), snap);
        }
        if self.spatial.is_active() {
            let mut spatial_map = BTreeMap::new();
            self.spatial
                .insert_snapshots(&self.entities, &mut spatial_map);
            for (name, mut snap) in spatial_map {
                normalize_json(&mut snap);
                map.insert(name, snap);
            }
        }
        if let Some(ai) = &self.ai {
            if let Some(mut snap) = ai.snapshot() {
                normalize_json(&mut snap);
                map.insert("ai".to_owned(), snap);
            }
        }
        for system in &self.extensions {
            let mut snap = system.snapshot();
            normalize_json(&mut snap);
            map.insert(system.name().to_owned(), snap);
        }
        map
    }

    /// Restores extension system states from a snapshot map produced by [`Self::extension_snapshots`].
    pub fn restore_extensions(&mut self, snapshots: &BTreeMap<String, Value>) -> Result<()> {
        for system in &mut self.extensions {
            if let Some(state) = snapshots.get(system.name()) {
                system.restore(state)?;
            }
        }
        Ok(())
    }

    /// Builds the canonical normalized JSON value representing the current runtime state.
    pub fn canonical_state_value(&self) -> Value {
        let mut entities_map = Map::new();
        for (id, state) in &self.entities {
            let mut obj = Map::new();
            obj.insert("angular_velocity".into(), json!(state.angular_velocity));
            obj.insert("linear_velocity".into(), json!(state.linear_velocity));
            obj.insert("position".into(), json!(state.position));
            if let Some(rv) = state.random_value {
                obj.insert("random_value".into(), json!(normalize_f64(rv)));
            }
            obj.insert("rotation".into(), json!(state.rotation));
            if !state.variables.is_empty() {
                let vars: Map<String, Value> = state
                    .variables
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_canonical_json()))
                    .collect();
                obj.insert("variables".into(), Value::Object(vars));
            }
            entities_map.insert(id.clone(), Value::Object(obj));
        }
        let vars_map: Map<String, Value> = self
            .variables
            .iter()
            .map(|(k, v)| (k.clone(), v.to_canonical_json()))
            .collect();
        let systems_map: Map<String, Value> = self.extension_snapshots().into_iter().collect();
        let mut root = json!({
            "ended": self.ended,
            "entities": entities_map,
            "input_count": self.input_count,
            "input_digest": hex_bytes(&self.input_digest),
            "seed": self.seed,
            "systems": systems_map,
            "tick": self.completed_ticks,
            "tick_rate": self.tick_rate,
            "time_seconds": normalize_f64((self.completed_ticks as f64) / f64::from(self.tick_rate)),
            "variables": vars_map,
        });
        normalize_json(&mut root);
        root
    }

    /// Computes the lowercase hex SHA-256 of the canonical runtime state.
    pub fn state_sha256(&self) -> String {
        canonical_state_sha256(&self.canonical_state_value())
    }

    /// Produces a [`RunSummary`] after calling [`Self::run`].
    pub fn summary(
        &self,
        requested_ticks: u64,
        checkpoints: usize,
        recorded_to: Option<String>,
    ) -> RunSummary {
        RunSummary {
            tick_rate: self.tick_rate,
            ticks: requested_ticks,
            completed_ticks: self.completed_ticks,
            time_seconds: normalize_f64((self.completed_ticks as f64) / f64::from(self.tick_rate)),
            seed: self.seed,
            entity_count: self.entities.len(),
            input_count: self.input_count,
            checkpoints,
            final_state_sha256: self.state_sha256(),
            ended: self.ended.clone(),
            recorded_to,
        }
    }

    /// Builds a [`Replay`] record from a completed run.
    pub fn to_replay(
        &self,
        project_revision: u64,
        inputs: Vec<InputEvent>,
        checkpoints: Vec<ReplayCheckpoint>,
    ) -> Replay {
        Replay {
            schema_version: REPLAY_SCHEMA_VERSION,
            project_revision,
            tick_rate: self.tick_rate,
            ticks: self.completed_ticks,
            seed: self.seed,
            inputs,
            checkpoints,
            final_state_sha256: self.state_sha256(),
        }
    }

    /// Produces a filtered and paginated [`StateQueryResult`].
    pub fn query_state(
        &self,
        entity_filter: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> StateQueryResult {
        let matched: Vec<(&String, &EntityRuntimeState)> = self
            .entities
            .iter()
            .filter(|(id, _)| entity_filter.is_none_or(|f| id.as_str() == f))
            .collect();
        let total_entities = matched.len();
        let entities = matched
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(id, state)| (id.clone(), state.clone()))
            .collect();
        StateQueryResult {
            tick: self.completed_ticks,
            tick_rate: self.tick_rate,
            time_seconds: normalize_f64((self.completed_ticks as f64) / f64::from(self.tick_rate)),
            seed: self.seed,
            total_entities,
            entities,
            variables: self.variables.clone(),
            systems: self.extension_snapshots(),
            state_sha256: self.state_sha256(),
            ended: self.ended.clone(),
        }
    }

    pub fn tick_rate(&self) -> u32 {
        self.tick_rate
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn variables(&self) -> &BTreeMap<String, GameValue> {
        &self.variables
    }

    /// Captures full deterministic runtime state (including motion anchors, spatial, and pending noise).
    pub fn save_state(&self) -> RuntimeSaveState {
        let mut entities = BTreeMap::new();
        for (id, st) in &self.entities {
            let (base_position, base_tick) = st.save_anchor();
            entities.insert(
                id.clone(),
                EntitySaveState {
                    position: st.position.map(normalize_f64),
                    rotation: st.rotation.map(normalize_f64),
                    linear_velocity: st.linear_velocity.map(normalize_f64),
                    angular_velocity: st.angular_velocity.map(normalize_f64),
                    random_value: st.random_value.map(normalize_f64),
                    variables: st.variables.clone(),
                    base_position: base_position.map(normalize_f64),
                    base_tick,
                },
            );
        }
        RuntimeSaveState {
            entities,
            variables: self.variables.clone(),
            ended: self.ended.clone(),
            input_count: self.input_count,
            input_digest: hex_bytes(&self.input_digest),
            spatial: self.spatial.save_state(),
            pending_noise: self.pending_noise.clone(),
            extra_snapshots: self.extra_snapshots.clone(),
        }
    }

    /// Restores full deterministic runtime state from a `.fsave` snapshot.
    pub fn restore_state(&mut self, tick: u64, state: &RuntimeSaveState) -> Result<()> {
        self.completed_ticks = tick;
        for (id, saved) in &state.entities {
            if saved.base_tick > tick {
                return Err(Error::new(
                    Code::SaveChecksumMismatch,
                    "",
                    format!(
                        "saved entity {id:?} has base_tick {} after save tick {tick}",
                        saved.base_tick
                    ),
                ));
            }
            if let Some(ent) = self.entities.get_mut(id) {
                ent.position = saved.position.map(normalize_f64);
                ent.rotation = saved.rotation.map(normalize_f64);
                ent.linear_velocity = saved.linear_velocity.map(normalize_f64);
                ent.angular_velocity = saved.angular_velocity.map(normalize_f64);
                ent.random_value = saved.random_value.map(normalize_f64);
                ent.variables = saved.variables.clone();
                ent.restore_anchor(saved.base_position, saved.base_tick);
            }
        }
        self.variables = state.variables.clone();
        self.ended = state.ended.clone();
        self.input_count = state.input_count;
        self.input_digest = parse_hex_32(&state.input_digest).ok_or_else(|| {
            Error::new(
                Code::SaveChecksumMismatch,
                "",
                "saved input_digest is not a valid 32-byte hex digest",
            )
        })?;
        self.spatial.restore_state(&state.spatial);
        self.pending_noise = state.pending_noise.clone();
        self.extra_snapshots = state.extra_snapshots.clone();
        Ok(())
    }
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

/// Serializable state of one entity including motion integration anchor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntitySaveState {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
    pub linear_velocity: [f64; 3],
    pub angular_velocity: [f64; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub random_value: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, GameValue>,
    pub base_position: [f64; 3],
    pub base_tick: u64,
}

/// Serializable state of [`Runtime`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeSaveState {
    #[serde(default)]
    pub entities: BTreeMap<String, EntitySaveState>,
    #[serde(default)]
    pub variables: BTreeMap<String, GameValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<GameOutcome>,
    pub input_count: u64,
    pub input_digest: String,
    #[serde(default)]
    pub spatial: crate::spatial::SpatialSaveState,
    #[serde(default)]
    pub pending_noise: Vec<(Option<String>, Value)>,
    #[serde(default)]
    pub extra_snapshots: BTreeMap<String, Value>,
}

/// Computes the lowercase hex SHA-256 of a canonical JSON state value.
pub fn canonical_state_sha256(state: &Value) -> String {
    let mut normalized = state.clone();
    normalize_json(&mut normalized);
    let bytes = serde_json::to_vec(&normalized).expect("canonical JSON serializes");
    hex_sha256(&bytes)
}

/// Replays `replay` against `scene` and verifies every checkpoint and final hash.
pub fn verify_replay(scene: &Scene, replay: &Replay) -> Result<ReplayResult> {
    verify_replay_with_assets(scene, replay, &BTreeMap::new())
}

/// Replays `replay` against `scene` with loaded WASM script bytes and verifies every checkpoint.
pub fn verify_replay_with_assets(
    scene: &Scene,
    replay: &Replay,
    script_assets: &BTreeMap<String, Vec<u8>>,
) -> Result<ReplayResult> {
    verify_replay_with_assets_and_nav(scene, replay, script_assets, None)
}

/// Replays `replay` against `scene` with loaded WASM script bytes and optional navmesh data.
pub fn verify_replay_with_assets_and_nav(
    scene: &Scene,
    replay: &Replay,
    script_assets: &BTreeMap<String, Vec<u8>>,
    navmesh: Option<crate::navmesh::NavMeshData>,
) -> Result<ReplayResult> {
    if replay.project_revision != scene.revision {
        return Err(Error::new(
            Code::PlayRevisionMismatch,
            "/replay",
            format!(
                "replay recorded for project revision {}, but current revision is {}",
                replay.project_revision, scene.revision
            ),
        )
        .hint("re-record the replay against the current project revision"));
    }
    validate_input_order(&replay.inputs, "/replay")?;
    let mut runtime = Runtime::from_scene(scene, replay.tick_rate, replay.seed, replay.ticks)?;
    runtime.attach_ai(scene, navmesh);
    validate_input_events(runtime.input_map(), &replay.inputs, "/replay")?;
    let mut sys = crate::events::EventFsmScriptSystem::from_scene(scene, script_assets)?;
    let use_sys = sys.has_active_components()
        || runtime.has_spatial()
        || runtime.has_ai()
        || replay
            .inputs
            .iter()
            .any(|ev| ev.action == "emit_event" || ev.action == "ui.press");
    if use_sys {
        runtime.set_extra_snapshots(sys.system_snapshots());
    }
    let checkpoints_total = replay.checkpoints.len();
    let mut cp_idx = 0_usize;
    let mut input_idx = 0_usize;

    for tick in 0..replay.ticks {
        if runtime.ended().is_some() {
            break;
        }
        let start = input_idx;
        while input_idx < replay.inputs.len() && replay.inputs[input_idx].tick == tick {
            input_idx += 1;
        }
        let slice = &replay.inputs[start..input_idx];
        if use_sys {
            runtime.step_tick_with(slice, &mut sys);
            if let Some(err) = sys.take_error() {
                return Err(err);
            }
        } else {
            runtime.step_tick(slice);
        }

        if cp_idx < checkpoints_total
            && runtime.completed_ticks() == replay.checkpoints[cp_idx].tick
        {
            let expected = &replay.checkpoints[cp_idx].state_sha256;
            let actual = runtime.state_sha256();
            let checked = cp_idx + 1;
            if actual != *expected {
                return Ok(ReplayResult {
                    passed: false,
                    code: Some(Code::PlayReplayMismatch.as_str().to_owned()),
                    tick: Some(runtime.completed_ticks()),
                    expected_sha256: Some(expected.clone()),
                    actual_sha256: Some(actual.clone()),
                    checkpoints_checked: checked,
                    checkpoints_total,
                    final_state_sha256: actual,
                });
            }
            cp_idx = checked;
        }
    }

    let final_hash = runtime.state_sha256();
    if cp_idx < checkpoints_total {
        let missing = &replay.checkpoints[cp_idx];
        return Ok(ReplayResult {
            passed: false,
            code: Some(Code::PlayReplayMismatch.as_str().to_owned()),
            tick: Some(missing.tick),
            expected_sha256: Some(missing.state_sha256.clone()),
            actual_sha256: Some(final_hash.clone()),
            checkpoints_checked: cp_idx,
            checkpoints_total,
            final_state_sha256: final_hash,
        });
    }
    if final_hash != replay.final_state_sha256 {
        return Ok(ReplayResult {
            passed: false,
            code: Some(Code::PlayReplayMismatch.as_str().to_owned()),
            tick: Some(runtime.completed_ticks()),
            expected_sha256: Some(replay.final_state_sha256.clone()),
            actual_sha256: Some(final_hash.clone()),
            checkpoints_checked: cp_idx,
            checkpoints_total,
            final_state_sha256: final_hash,
        });
    }
    Ok(ReplayResult {
        passed: true,
        code: None,
        tick: None,
        expected_sha256: None,
        actual_sha256: None,
        checkpoints_checked: cp_idx,
        checkpoints_total,
        final_state_sha256: final_hash,
    })
}

fn integrate_all_entities(
    entities: &mut BTreeMap<String, EntityRuntimeState>,
    spatial: &SpatialRuntime,
    tick_rate: u32,
    completed: u64,
    inv_rate: f64,
) {
    let char_ids: Vec<String> = entities
        .keys()
        .filter(|id| spatial.has_character(id))
        .cloned()
        .collect();
    for char_id in char_ids {
        let (pos, lin, ang) = {
            let st = &entities[&char_id];
            (st.position, st.linear_velocity, st.angular_velocity)
        };
        let disp = [lin[0] * inv_rate, lin[1] * inv_rate, lin[2] * inv_rate];
        let next_pos = if disp != [0.0, 0.0, 0.0] {
            spatial.move_character(&char_id, entities, pos, disp)
        } else {
            pos
        };
        if let Some(st) = entities.get_mut(&char_id) {
            st.position = next_pos;
            st.base_position = next_pos;
            st.base_tick = completed;
            if ang != [0.0, 0.0, 0.0] {
                integrate_angular(&mut st.rotation, ang, inv_rate);
            }
        }
    }
    for (id, state) in entities.iter_mut() {
        if spatial.has_character(id) {
            continue;
        }
        let elapsed_steps = completed.saturating_sub(state.base_tick) as f64;
        for axis in 0..3 {
            if state.linear_velocity[axis] != 0.0 {
                let disp = (state.linear_velocity[axis] * elapsed_steps) / f64::from(tick_rate);
                let next = state.base_position[axis] + disp;
                if disp.is_finite() && next.is_finite() {
                    state.position[axis] = normalize_f64(next);
                }
            }
        }
        if state.angular_velocity != [0.0, 0.0, 0.0] {
            integrate_angular(&mut state.rotation, state.angular_velocity, inv_rate);
        }
    }
}

fn integrate_angular(rotation: &mut [f64; 4], angular: [f64; 3], dt: f64) {
    let wx = angular[0];
    let wy = angular[1];
    let wz = angular[2];
    let speed = libm::sqrt(wx * wx + wy * wy + wz * wz);
    if speed <= 0.0 {
        return;
    }
    let half = 0.5 * speed * dt;
    let s = libm::sin(half) / speed;
    let c = libm::cos(half);
    let delta = DQuat::from_xyzw(wx * s, wy * s, wz * s, c);
    let current = DQuat::from_xyzw(rotation[0], rotation[1], rotation[2], rotation[3]);
    let next = (delta * current).normalize();
    *rotation = next.to_array().map(normalize_f64);
}

fn parse_vec3(value: &Value) -> Option<[f64; 3]> {
    let arr = value.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    let x = arr[0].as_f64()?;
    let y = arr[1].as_f64()?;
    let z = arr[2].as_f64()?;
    if [x, y, z]
        .iter()
        .all(|c| c.is_finite() && c.abs() <= MAX_VALUE)
    {
        Some([x, y, z])
    } else {
        None
    }
}

fn apply_inputs(
    inputs: &[InputEvent],
    tick: u64,
    entities: &mut BTreeMap<String, EntityRuntimeState>,
    variables: &mut BTreeMap<String, GameValue>,
    input_count: &mut u64,
    input_digest: &mut [u8; 32],
) {
    for event in inputs {
        *input_count += 1;
        let mut hasher = Sha256::new();
        hasher.update(*input_digest);
        let mut encoded = serde_json::to_value(event).expect("input event serializes");
        normalize_json(&mut encoded);
        hasher.update(serde_json::to_vec(&encoded).expect("normalized event serializes"));
        *input_digest = hasher.finalize().into();

        match event.action.as_str() {
            "set_velocity" => {
                if let (Some(entity_id), Some(payload)) = (&event.entity, &event.value) {
                    if let Some(state) = entities.get_mut(entity_id) {
                        if let Some(lin) = parse_vec3(payload) {
                            state.set_linear_velocity(lin, tick);
                        } else if let Some(obj) = payload.as_object() {
                            if let Some(lin) = obj.get("linear").and_then(parse_vec3) {
                                state.set_linear_velocity(lin, tick);
                            }
                            if let Some(ang) = obj.get("angular").and_then(parse_vec3) {
                                state.angular_velocity = ang.map(normalize_f64);
                            }
                        }
                    }
                }
            }
            "add_velocity" => {
                if let (Some(entity_id), Some(payload)) = (&event.entity, &event.value) {
                    if let (Some(state), Some(delta)) =
                        (entities.get_mut(entity_id), parse_vec3(payload))
                    {
                        let next = [
                            state.linear_velocity[0] + delta[0],
                            state.linear_velocity[1] + delta[1],
                            state.linear_velocity[2] + delta[2],
                        ];
                        if next.iter().all(|c| c.is_finite() && c.abs() <= MAX_VALUE) {
                            state.set_linear_velocity(next, tick);
                        }
                    }
                }
            }
            "set_variable" => {
                if let Some(obj) = event.value.as_ref().and_then(Value::as_object) {
                    if let (Some(name), Some(raw_val)) =
                        (obj.get("name").and_then(Value::as_str), obj.get("value"))
                    {
                        if let Ok(val) = GameValue::from_json(raw_val) {
                            if let Some(entity_id) = &event.entity {
                                if let Some(state) = entities.get_mut(entity_id) {
                                    state.variables.insert(name.to_owned(), val);
                                }
                            } else {
                                variables.insert(name.to_owned(), val);
                            }
                        }
                    }
                }
            }
            "add_variable" => {
                if let Some(obj) = event.value.as_ref().and_then(Value::as_object) {
                    if let (Some(name), Some(delta)) = (
                        obj.get("name").and_then(Value::as_str),
                        obj.get("delta").and_then(Value::as_f64),
                    ) {
                        if delta.is_finite() && delta.abs() <= MAX_VALUE {
                            let target = if let Some(entity_id) = &event.entity {
                                entities.get_mut(entity_id).map(|s| &mut s.variables)
                            } else {
                                Some(&mut *variables)
                            };
                            if let Some(map) = target {
                                let cur = map.get(name).and_then(GameValue::as_f64).unwrap_or(0.0);
                                let next = cur + delta;
                                if next.is_finite() && next.abs() <= MAX_VALUE {
                                    map.insert(
                                        name.to_owned(),
                                        GameValue::Float(normalize_f64(next)),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn evaluate_end_conditions(
    conditions: &BTreeMap<String, EndCondition>,
    entities: &BTreeMap<String, EntityRuntimeState>,
    variables: &BTreeMap<String, GameValue>,
    completed_ticks: u64,
) -> Option<GameOutcome> {
    for (id, cond) in conditions {
        let (triggered, outcome) = match cond {
            EndCondition::MaxTicks { ticks, outcome } => (completed_ticks >= *ticks, outcome),
            EndCondition::VariableEquals {
                variable,
                value,
                outcome,
            } => (variables.get(variable) == Some(value), outcome),
            EndCondition::VariableCompare {
                variable,
                op,
                value,
                outcome,
            } => {
                let hit = variables
                    .get(variable)
                    .and_then(GameValue::as_f64)
                    .is_some_and(|lhs| op.evaluate(lhs, *value));
                (hit, outcome)
            }
            EndCondition::EntityPosition {
                entity,
                axis,
                op,
                value,
                outcome,
            } => {
                let hit = entities
                    .get(entity)
                    .is_some_and(|e| op.evaluate(e.position[axis.index()], *value));
                (hit, outcome)
            }
        };
        if triggered {
            return Some(GameOutcome {
                condition: id.clone(),
                outcome: outcome.clone(),
                tick: completed_ticks,
            });
        }
    }
    None
}
