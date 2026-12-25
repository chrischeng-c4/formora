//! Authored game components and rules stored in a [`Scene`].
//! Units: metres, seconds, metres/second, radians/second.
use crate::scene::{Scene, SceneError, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const DEFAULT_TICK_RATE: u32 = 60;
pub const MIN_TICK_RATE: u32 = 1;
pub const MAX_TICK_RATE: u32 = 240;
pub const MAX_TICKS: u64 = 1_000_000;
pub const MAX_ENTITIES: usize = 10_000;
pub const CHECKPOINT_INTERVAL: u64 = 60;
pub const REPLAY_SCHEMA_VERSION: u32 = 1;
pub const INPUT_LOG_SCHEMA_VERSION: u32 = 1;
pub const MAX_VALUE: f64 = 1e9;
pub const MAX_GAME_VARIABLES: usize = 1_024;
pub const MAX_END_CONDITIONS: usize = 256;
pub const MAX_INPUT_EVENTS: usize = 1_000_000;
pub const MAX_INPUT_LOG_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_REPLAY_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_EVENT_PAYLOAD_BYTES: usize = 4 * 1024;
pub const MAX_EVENT_CASCADE: usize = 64;
pub const MAX_SCRIPT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SCRIPT_MEMORY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SCRIPT_MEMORY_PAGES: u64 = (MAX_SCRIPT_MEMORY_BYTES / (64 * 1024)) as u64;
pub const DEFAULT_SCRIPT_FUEL: u64 = 1_000_000;
pub const MAX_SCRIPT_FUEL: u64 = 100_000_000;
pub const MAX_SCRIPT_LOG_BYTES: usize = 1024;
pub const MAX_SCRIPT_LOGS: usize = 1_024;
pub const MAX_STATE_MACHINES: usize = 1_024;
pub const MAX_FSM_STATES: usize = 256;
pub const MAX_FSM_TRANSITIONS: usize = 1_024;
pub const MAX_SCRIPTS: usize = 256;
pub const MAX_EVENTS_HISTORY: usize = 10_000;

/// Valid comparison operators for state machine variable conditions.
pub const FSM_COMPARE_OPS: [&str; 6] = ["==", "!=", "<", "<=", ">", ">="];

fn default_script_fuel() -> u64 {
    DEFAULT_SCRIPT_FUEL
}

/// Normalizes negative zero to positive zero so canonical JSON and hashes stay identical.
pub fn normalize_f64(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn is_zero_vec(v: &[f64; 3]) -> bool {
    *v == [0.0, 0.0, 0.0]
}

fn default_one() -> f64 {
    1.0
}

fn default_outcome() -> String {
    "ended".to_owned()
}

fn valid_vec3(v: &[f64; 3]) -> bool {
    v.iter().all(|c| c.is_finite() && c.abs() <= MAX_VALUE)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VelocityComponent {
    /// Linear velocity in metres per second.
    pub linear: [f64; 3],
    /// Angular velocity in radians per second. Defaults to [0, 0, 0].
    #[serde(default, skip_serializing_if = "is_zero_vec")]
    pub angular: [f64; 3],
}

impl VelocityComponent {
    pub fn normalize(&mut self) {
        for c in &mut self.linear {
            *c = normalize_f64(*c);
        }
        for c in &mut self.angular {
            *c = normalize_f64(*c);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RandomComponent {
    /// Explicit stream ID mixed with the run seed and entity ID.
    pub stream_id: String,
    /// Lower bound of generated samples. Defaults to 0.0.
    #[serde(default)]
    pub min: f64,
    /// Upper bound of generated samples. Defaults to 1.0.
    #[serde(default = "default_one")]
    pub max: f64,
    /// Optional global game variable updated each tick with the sampled value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variable: Option<String>,
}

/// Scalar value stored in game variables.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum GameValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl GameValue {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Float(v) => v.is_finite() && v.abs() <= MAX_VALUE,
            Self::Bool(_) | Self::Int(_) | Self::Text(_) => true,
        }
    }

    pub fn normalized(&self) -> Self {
        match self {
            Self::Float(v) => Self::Float(normalize_f64(*v)),
            other => other.clone(),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(v) => Some(*v as f64),
            Self::Float(v) => Some(*v),
            Self::Bool(_) | Self::Text(_) => None,
        }
    }

    pub fn from_json(value: &Value) -> std::result::Result<Self, String> {
        match value {
            Value::Bool(b) => Ok(Self::Bool(*b)),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(Self::Int(i))
                } else if let Some(f) = n.as_f64() {
                    if !f.is_finite() || f.abs() > MAX_VALUE {
                        Err(format!("number must be finite and within +-{MAX_VALUE}"))
                    } else {
                        Ok(Self::Float(normalize_f64(f)))
                    }
                } else {
                    Err("number is out of range for i64/f64".into())
                }
            }
            Value::String(s) => Ok(Self::Text(s.clone())),
            _ => Err("variable value must be a boolean, number, or string".into()),
        }
    }

    pub fn to_canonical_json(&self) -> Value {
        match self {
            Self::Bool(b) => json!(b),
            Self::Int(i) => json!(i),
            Self::Float(f) => json!(normalize_f64(*f)),
            Self::Text(s) => json!(s),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    Eq,
    Gt,
    Gte,
    Lt,
    Lte,
}

impl CompareOp {
    pub fn evaluate(self, lhs: f64, rhs: f64) -> bool {
        match self {
            Self::Eq => (lhs - rhs).abs() <= 1e-12,
            Self::Gt => lhs > rhs,
            Self::Gte => lhs >= rhs,
            Self::Lt => lhs < rhs,
            Self::Lte => lhs <= rhs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    pub fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EndCondition {
    MaxTicks {
        /// Completed tick count at which the game ends.
        ticks: u64,
        /// Outcome label reported when triggered.
        #[serde(default = "default_outcome")]
        outcome: String,
    },
    VariableEquals {
        /// Global variable name.
        variable: String,
        /// Target scalar value.
        value: GameValue,
        /// Outcome label reported when triggered.
        #[serde(default = "default_outcome")]
        outcome: String,
    },
    VariableCompare {
        /// Global variable name.
        variable: String,
        /// Comparison operator.
        op: CompareOp,
        /// Numeric threshold.
        value: f64,
        /// Outcome label reported when triggered.
        #[serde(default = "default_outcome")]
        outcome: String,
    },
    EntityPosition {
        /// Entity ID whose world-space runtime position is tested.
        entity: String,
        /// Coordinate axis (x, y, or z) in metres.
        axis: Axis,
        /// Comparison operator.
        op: CompareOp,
        /// Threshold position in metres.
        value: f64,
        /// Outcome label reported when triggered.
        #[serde(default = "default_outcome")]
        outcome: String,
    },
}

/// Variable comparison condition used inside a [`StateTransition`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VariableCondition {
    /// Global game variable name.
    pub name: String,
    /// Comparison operator: `==`, `!=`, `<`, `<=`, `>`, or `>=`.
    pub op: String,
    /// Target value to compare against.
    pub value: GameValue,
}

impl VariableCondition {
    /// Evaluates this condition against `actual` (or missing variable).
    pub fn evaluate(&self, actual: Option<&GameValue>) -> bool {
        let Some(actual) = actual else {
            return self.op == "!=";
        };
        match self.op.as_str() {
            "==" => values_equal(actual, &self.value),
            "!=" => !values_equal(actual, &self.value),
            "<" => compare_numeric(actual, &self.value, |a, b| a < b),
            "<=" => compare_numeric(actual, &self.value, |a, b| a <= b),
            ">" => compare_numeric(actual, &self.value, |a, b| a > b),
            ">=" => compare_numeric(actual, &self.value, |a, b| a >= b),
            _ => false,
        }
    }
}

fn values_equal(a: &GameValue, b: &GameValue) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() <= 1e-12,
        _ => a == b,
    }
}

fn compare_numeric(a: &GameValue, b: &GameValue, pred: impl FnOnce(f64, f64) -> bool) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => pred(x, y),
        _ => false,
    }
}

/// One state inside a [`StateMachine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateMachineState {
    /// Unique state name within the state machine.
    pub name: String,
    /// Optional event emitted when entering this state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_enter_emit: Option<String>,
    /// Optional JSON payload (<= 4 KiB) attached to `on_enter_emit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_enter_payload: Option<Value>,
    /// Optional global variables written when entering this state.
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub on_enter_set_variables: BTreeMap<String, GameValue>,
}

impl StateMachineState {
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            on_enter_emit: None,
            on_enter_payload: None,
            on_enter_set_variables: BTreeMap::new(),
        }
    }
}

/// One transition rule inside a [`StateMachine`]. First matching transition in order wins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateTransition {
    /// Source state name.
    pub from: String,
    /// Destination state name.
    pub to: String,
    /// Optional event name that triggers this transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// Optional elapsed ticks in `from` required for this transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_ticks: Option<u64>,
    /// Optional global variable comparison condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variable: Option<VariableCondition>,
    /// Optional event emitted when this transition fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emit: Option<String>,
    /// Optional JSON payload (<= 4 KiB) attached to `emit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emit_payload: Option<Value>,
    /// Optional global variables written when this transition fires.
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub set_variables: BTreeMap<String, GameValue>,
}

/// Declarative JSON state machine definition stored in `project.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateMachine {
    /// Optional bound entity ID participating in scene reference tracking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// Initial state name (must exist in `states`).
    pub initial: String,
    /// Ordered list of valid states.
    pub states: Vec<StateMachineState>,
    /// Ordered list of transitions (first matching transition wins).
    #[serde(default)]
    pub transitions: Vec<StateTransition>,
}

/// Authored WASM script reference stored in `project.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScriptAsset {
    /// Content-addressed asset ID (`assets/<sha256>`) holding validated WASM bytes.
    pub asset: String,
    /// Size of the stored WASM binary in bytes.
    pub size_bytes: usize,
    /// Original import format (`"wasm"` or `"wat"`).
    pub source_format: String,
    /// Per-call fuel limit (default 1,000,000).
    #[serde(default = "default_script_fuel")]
    pub fuel_limit: u64,
}

impl ScriptAsset {
    pub fn new(
        asset: impl Into<String>,
        size_bytes: usize,
        source_format: impl Into<String>,
    ) -> Self {
        Self {
            asset: asset.into(),
            size_bytes,
            source_format: source_format.into(),
            fuel_limit: DEFAULT_SCRIPT_FUEL,
        }
    }
}

/// Authored game components attached to one entity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntityGameComponents {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity: Option<VelocityComponent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub random: Option<RandomComponent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub variables: BTreeMap<String, GameValue>,
}

impl EntityGameComponents {
    pub fn is_empty(&self) -> bool {
        self.velocity.is_none()
            && self.random.is_none()
            && self.state_machine.is_none()
            && self.script.is_none()
            && self.variables.is_empty()
    }
}

/// Global game rules stored in `project.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GameRules {
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub variables: BTreeMap<String, GameValue>,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub end_conditions: BTreeMap<String, EndCondition>,
}

impl GameRules {
    pub fn is_empty(&self) -> bool {
        self.variables.is_empty() && self.end_conditions.is_empty()
    }
}

/// The `game` section of `project.json`. Omitted when empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GameData {
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub components: BTreeMap<String, EntityGameComponents>,
    #[serde(default, skip_serializing_if = "GameRules::is_empty")]
    pub rules: GameRules,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub state_machines: BTreeMap<String, StateMachine>,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub scripts: BTreeMap<String, ScriptAsset>,
}

impl GameData {
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
            && self.rules.is_empty()
            && self.state_machines.is_empty()
            && self.scripts.is_empty()
    }
}

pub(crate) fn validate(scene: &Scene) -> std::result::Result<(), SceneError> {
    let game = &scene.game;
    if game.rules.variables.len() > MAX_GAME_VARIABLES {
        return fail(format!(
            "too many game variables: {}, limit is {MAX_GAME_VARIABLES}",
            game.rules.variables.len()
        ));
    }
    for (name, value) in &game.rules.variables {
        if !valid_id(name) || !value.is_valid() {
            return fail(format!("invalid game variable: {name}"));
        }
    }
    if game.rules.end_conditions.len() > MAX_END_CONDITIONS {
        return fail(format!(
            "too many game end conditions: {}, limit is {MAX_END_CONDITIONS}",
            game.rules.end_conditions.len()
        ));
    }
    for (id, cond) in &game.rules.end_conditions {
        if !valid_id(id) {
            return fail(format!("invalid game end condition ID: {id}"));
        }
        match cond {
            EndCondition::MaxTicks { ticks, outcome } => {
                if *ticks > MAX_TICKS || outcome.trim().is_empty() {
                    return fail(format!("invalid game end condition: {id}"));
                }
            }
            EndCondition::VariableEquals {
                variable,
                value,
                outcome,
            } => {
                if !valid_id(variable) || !value.is_valid() || outcome.trim().is_empty() {
                    return fail(format!("invalid game end condition: {id}"));
                }
            }
            EndCondition::VariableCompare {
                variable,
                value,
                outcome,
                ..
            } => {
                if !valid_id(variable)
                    || !value.is_finite()
                    || value.abs() > MAX_VALUE
                    || outcome.trim().is_empty()
                {
                    return fail(format!("invalid game end condition: {id}"));
                }
            }
            EndCondition::EntityPosition {
                entity,
                value,
                outcome,
                ..
            } => {
                if !scene.entities.contains_key(entity)
                    || !value.is_finite()
                    || value.abs() > MAX_VALUE
                    || outcome.trim().is_empty()
                {
                    return fail(format!("invalid game end condition: {id}"));
                }
            }
        }
    }
    for (entity_id, comps) in &game.components {
        if !scene.entities.contains_key(entity_id) {
            return fail(format!(
                "game components reference missing entity: {entity_id}"
            ));
        }
        if let Some(vel) = &comps.velocity {
            if !valid_vec3(&vel.linear) || !valid_vec3(&vel.angular) {
                return fail(format!("invalid game velocity component: {entity_id}"));
            }
        }
        if let Some(rng) = &comps.random {
            if !valid_id(&rng.stream_id)
                || !rng.min.is_finite()
                || !rng.max.is_finite()
                || rng.min.abs() > MAX_VALUE
                || rng.max.abs() > MAX_VALUE
                || rng.min > rng.max
                || rng.variable.as_deref().is_some_and(|v| !valid_id(v))
            {
                return fail(format!("invalid game random component: {entity_id}"));
            }
        }
        if comps.variables.len() > MAX_GAME_VARIABLES {
            return fail(format!(
                "too many entity game variables on {entity_id}: {}, limit is {MAX_GAME_VARIABLES}",
                comps.variables.len()
            ));
        }
        for (name, value) in &comps.variables {
            if !valid_id(name) || !value.is_valid() {
                return fail(format!(
                    "invalid entity game variable {name} on {entity_id}"
                ));
            }
        }
        if let Some(sm_id) = &comps.state_machine {
            if !game.state_machines.contains_key(sm_id) {
                return fail(format!(
                    "entity {entity_id} references missing state machine: {sm_id}"
                ));
            }
        }
        if let Some(script_id) = &comps.script {
            if !game.scripts.contains_key(script_id) {
                return fail(format!(
                    "entity {entity_id} references missing script: {script_id}"
                ));
            }
        }
    }
    if game.state_machines.len() > MAX_STATE_MACHINES {
        return fail(format!(
            "too many state machines: {}, limit is {MAX_STATE_MACHINES}",
            game.state_machines.len()
        ));
    }
    for (id, sm) in &game.state_machines {
        if !valid_id(id) {
            return fail(format!("invalid state machine ID: {id}"));
        }
        if let Some(entity) = &sm.entity {
            if !scene.entities.contains_key(entity) {
                return fail(format!(
                    "state machine {id} references missing entity: {entity}"
                ));
            }
        }
        if sm.states.is_empty() || sm.states.len() > MAX_FSM_STATES {
            return fail(format!(
                "state machine {id} must have 1..={MAX_FSM_STATES} states"
            ));
        }
        if sm.transitions.len() > MAX_FSM_TRANSITIONS {
            return fail(format!(
                "state machine {id} has too many transitions: {}, limit is {MAX_FSM_TRANSITIONS}",
                sm.transitions.len()
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        for st in &sm.states {
            if st.name.trim().is_empty() || !names.insert(st.name.as_str()) {
                return fail(format!(
                    "state machine {id} has empty or duplicate state: {}",
                    st.name
                ));
            }
            if let Some(ev) = &st.on_enter_emit {
                if ev.trim().is_empty() {
                    return fail(format!(
                        "state machine {id} state {} has empty on_enter_emit",
                        st.name
                    ));
                }
            }
            if let Some(payload) = &st.on_enter_payload {
                let len = serde_json::to_vec(payload).map_or(usize::MAX, |b| b.len());
                if len > MAX_EVENT_PAYLOAD_BYTES {
                    return fail(format!(
                        "state machine {id} state {} on_enter_payload exceeds {MAX_EVENT_PAYLOAD_BYTES} bytes",
                        st.name
                    ));
                }
            }
            if st.on_enter_set_variables.len() > MAX_GAME_VARIABLES {
                return fail(format!(
                    "state machine {id} state {} has too many on_enter_set_variables",
                    st.name
                ));
            }
            for (k, v) in &st.on_enter_set_variables {
                if !valid_id(k) || !v.is_valid() {
                    return fail(format!(
                        "state machine {id} state {} has invalid on_enter_set_variables entry: {k}",
                        st.name
                    ));
                }
            }
        }
        if !names.contains(sm.initial.as_str()) {
            return fail(format!(
                "state machine {id} initial state {} does not exist",
                sm.initial
            ));
        }
        for tr in &sm.transitions {
            if !names.contains(tr.from.as_str()) || !names.contains(tr.to.as_str()) {
                return fail(format!(
                    "state machine {id} transition references unknown state: {} -> {}",
                    tr.from, tr.to
                ));
            }
            if tr.event.is_none() && tr.after_ticks.is_none() && tr.variable.is_none() {
                return fail(format!(
                    "state machine {id} transition {} -> {} has no condition",
                    tr.from, tr.to
                ));
            }
            if let Some(ev) = &tr.event {
                if ev.trim().is_empty() {
                    return fail(format!("state machine {id} transition has empty event"));
                }
            }
            if let Some(ticks) = tr.after_ticks {
                if ticks > MAX_TICKS {
                    return fail(format!(
                        "state machine {id} transition after_ticks exceeds {MAX_TICKS}"
                    ));
                }
            }
            if let Some(cond) = &tr.variable {
                if !valid_id(&cond.name)
                    || !FSM_COMPARE_OPS.contains(&cond.op.as_str())
                    || !cond.value.is_valid()
                {
                    return fail(format!(
                        "state machine {id} has invalid variable condition on {}",
                        cond.name
                    ));
                }
                if matches!(cond.op.as_str(), "<" | "<=" | ">" | ">=")
                    && cond.value.as_f64().is_none()
                {
                    return fail(format!(
                        "state machine {id} ordered comparison {} requires numeric value",
                        cond.op
                    ));
                }
            }
            if let Some(payload) = &tr.emit_payload {
                let len = serde_json::to_vec(payload).map_or(usize::MAX, |b| b.len());
                if len > MAX_EVENT_PAYLOAD_BYTES {
                    return fail(format!(
                        "state machine {id} transition emit_payload exceeds {MAX_EVENT_PAYLOAD_BYTES} bytes"
                    ));
                }
            }
            if let Some(ev) = &tr.emit {
                if ev.trim().is_empty() {
                    return fail(format!("state machine {id} transition has empty emit"));
                }
            }
            if tr.set_variables.len() > MAX_GAME_VARIABLES {
                return fail(format!(
                    "state machine {id} transition has too many set_variables"
                ));
            }
            for (k, v) in &tr.set_variables {
                if !valid_id(k) || !v.is_valid() {
                    return fail(format!(
                        "state machine {id} transition has invalid set_variables entry: {k}"
                    ));
                }
            }
        }
    }
    if game.scripts.len() > MAX_SCRIPTS {
        return fail(format!(
            "too many scripts: {}, limit is {MAX_SCRIPTS}",
            game.scripts.len()
        ));
    }
    for (id, script) in &game.scripts {
        if !valid_id(id)
            || script.asset.parse::<crate::project::AssetId>().is_err()
            || script.size_bytes > MAX_SCRIPT_BYTES
            || !matches!(script.source_format.as_str(), "wasm" | "wat")
            || script.fuel_limit == 0
            || script.fuel_limit > MAX_SCRIPT_FUEL
        {
            return fail(format!("invalid script definition: {id}"));
        }
    }
    Ok(())
}
