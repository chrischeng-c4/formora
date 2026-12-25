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

/// Authored game components attached to one entity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntityGameComponents {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity: Option<VelocityComponent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub random: Option<RandomComponent>,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub variables: BTreeMap<String, GameValue>,
}

impl EntityGameComponents {
    pub fn is_empty(&self) -> bool {
        self.velocity.is_none() && self.random.is_none() && self.variables.is_empty()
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
}

impl GameData {
    pub fn is_empty(&self) -> bool {
        self.components.is_empty() && self.rules.is_empty()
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
    }
    Ok(())
}
