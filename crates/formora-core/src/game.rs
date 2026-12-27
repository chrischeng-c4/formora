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
pub const SAVE_SCHEMA_VERSION: u32 = 1;
pub const INPUT_LOG_SCHEMA_VERSION: u32 = 1;
pub const MAX_VALUE: f64 = 1e9;
pub const MAX_GAME_VARIABLES: usize = 1_024;
pub const MAX_END_CONDITIONS: usize = 256;
pub const MAX_INPUT_EVENTS: usize = 1_000_000;
pub const MAX_INPUT_LOG_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_REPLAY_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_SAVE_BYTES: u64 = 64 * 1024 * 1024;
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
pub const MAX_INPUT_BINDINGS: usize = 256;
pub const MAX_INPUT_CODES_PER_DEVICE: usize = 32;
pub const MAX_CHARACTER_SIZE: f64 = 100.0;
pub const MAX_TRIGGER_EXTENT: f64 = 1e6;
pub const MAX_CAMERA_DISTANCE: f64 = 1_000.0;
pub const MAX_CAMERA_HEIGHT: f64 = 1_000.0;
pub const MAX_CAMERA_CLIP_RADIUS: f64 = 10.0;
pub const MAX_CAMERA_PITCH_ABS: f64 = 89.9;
pub const MAX_LOOK_SPEED: f64 = 3_600.0;
pub const DEFAULT_MOVE_SPEED: f64 = 2.0;
pub const DEFAULT_CAMERA_DISTANCE: f64 = 4.0;
pub const DEFAULT_CAMERA_HEIGHT: f64 = 2.0;
pub const DEFAULT_CAMERA_SMOOTHING: f64 = 0.15;
pub const DEFAULT_CAMERA_CLIP_RADIUS: f64 = 0.2;
pub const DEFAULT_EYE_HEIGHT: f64 = 1.6;
pub const DEFAULT_PITCH_MIN: f64 = -89.0;
pub const DEFAULT_PITCH_MAX: f64 = 89.0;
pub const DEFAULT_LOOK_SPEED: f64 = 90.0;
pub const DEFAULT_NAV_AGENT_RADIUS: f64 = 0.3;
pub const DEFAULT_NAV_AGENT_HEIGHT: f64 = 1.8;
pub const DEFAULT_NAV_MAX_SLOPE_DEGREES: f64 = 45.0;
pub const DEFAULT_NAV_MAX_STEP: f64 = 0.3;
pub const DEFAULT_NAV_CELL_SIZE: f64 = 0.1;
pub const MAX_NAV_GRID_CELLS: u64 = 4_000_000;
pub const MAX_BT_DEPTH: usize = 32;
pub const MAX_BT_NODES: usize = 1_000;
pub const MAX_BEHAVIOR_TREES: usize = 256;
pub const DEFAULT_PERCEPTION_MEMORY_TICKS: u64 = 300;
pub const MAX_PERCEPTION_RANGE: f64 = 10_000.0;
pub const MAX_PERCEPTION_MEMORY_TICKS: u64 = 1_000_000;

fn default_memory_ticks() -> u64 {
    DEFAULT_PERCEPTION_MEMORY_TICKS
}
pub const NET_PROTOCOL_VERSION: u32 = 1;
pub const MAX_NET_CLIENTS: usize = 16;
pub const MAX_UDP_PAYLOAD_BYTES: usize = 1200;
pub const DEFAULT_SNAPSHOT_RATE: u32 = 20;
pub const DEFAULT_INTERPOLATION_MS: u32 = 100;
pub const MAX_INTERPOLATION_MS: u32 = 5_000;
pub const DEFAULT_NET_TIMEOUT_MS: u64 = 5_000;
pub const MIN_NET_TIMEOUT_MS: u64 = 100;
pub const MAX_NET_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_NET_BIND: &str = "127.0.0.1:47600";
pub const DEFAULT_MAX_INPUT_SPEED: f64 = 10.0;
pub const NET_REPLICATED_COMPONENTS: [&str; 5] = [
    "position",
    "rotation",
    "linear_velocity",
    "angular_velocity",
    "variables",
];
pub const DEFAULT_NET_REPLICATED_COMPONENTS: [&str; 4] = [
    "position",
    "rotation",
    "linear_velocity",
    "angular_velocity",
];

fn default_snapshot_rate() -> u32 {
    DEFAULT_SNAPSHOT_RATE
}

fn default_interpolation_ms() -> u32 {
    DEFAULT_INTERPOLATION_MS
}

fn default_max_clients() -> u32 {
    MAX_NET_CLIENTS as u32
}

pub fn default_replicated_components() -> Vec<String> {
    DEFAULT_NET_REPLICATED_COMPONENTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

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

fn default_move_speed() -> f64 {
    DEFAULT_MOVE_SPEED
}

fn default_camera_distance() -> f64 {
    DEFAULT_CAMERA_DISTANCE
}

fn default_camera_height() -> f64 {
    DEFAULT_CAMERA_HEIGHT
}

fn default_camera_smoothing() -> f64 {
    DEFAULT_CAMERA_SMOOTHING
}

fn default_camera_clip_radius() -> f64 {
    DEFAULT_CAMERA_CLIP_RADIUS
}

fn default_eye_height() -> f64 {
    DEFAULT_EYE_HEIGHT
}

fn default_pitch_min() -> f64 {
    DEFAULT_PITCH_MIN
}

fn default_pitch_max() -> f64 {
    DEFAULT_PITCH_MAX
}

fn default_look_speed() -> f64 {
    DEFAULT_LOOK_SPEED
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

/// Device key/button/axis codes bound to one logical input action or axis.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputBindingCodes {
    /// Keyboard codes (e.g. "KeyW", "KeyJ", "ArrowUp").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyboard: Vec<String>,
    /// Mouse codes (e.g. "MouseLeft", "MouseX", "MouseY").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mouse: Vec<String>,
    /// Gamepad codes (e.g. "ButtonSouth", "LeftStickY", "RightStickX").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gamepad: Vec<String>,
}

/// Logical input action and axis mappings stored in `project.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputMap {
    /// Discrete actions (button presses, value in -1.0..=1.0).
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub actions: BTreeMap<String, InputBindingCodes>,
    /// Continuous axes (value in -1.0..=1.0).
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub axes: BTreeMap<String, InputBindingCodes>,
}

impl InputMap {
    pub fn contains(&self, name: &str) -> bool {
        self.actions.contains_key(name) || self.axes.contains_key(name)
    }

    pub fn is_empty(&self) -> bool {
        self.actions.is_empty() && self.axes.is_empty()
    }
}

/// Horizontal collision disc character component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CharacterComponent {
    /// Collision disc radius in metres (> 0, <= 100).
    pub radius: f64,
    /// Character height in metres (> 0, <= 100).
    pub height: f64,
    /// Movement speed in metres/second for mapped move axes (default 2.0).
    #[serde(default = "default_move_speed")]
    pub speed: f64,
}

/// Planar melee attack sector component using `strike::ArcStrike`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MeleeComponent {
    /// Attack reach in metres (> 0, <= 100).
    pub reach: f64,
    /// Sector half-angle in degrees (0..=180).
    pub half_angle_degrees: f64,
    /// Strike height above character base in metres (0..=100, default 1.0).
    #[serde(default = "default_one")]
    pub height: f64,
}

/// Shape of a trigger volume centered on its entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TriggerShape {
    Box {
        /// Full box extents [x, y, z] in metres; all > 0 and <= 1e6.
        size: [f64; 3],
    },
    Sphere {
        /// Sphere radius in metres; > 0 and <= 1e6.
        radius: f64,
    },
}

/// Trigger volume component emitting enter/exit events once per crossing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TriggerComponent {
    /// Volume shape (box or sphere), centered on the entity world position.
    pub shape: TriggerShape,
    /// Event emitted on entry (boundary-inclusive).
    pub on_enter: String,
    /// Optional event emitted on exit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_exit: Option<String>,
    /// Original emit shorthand passed to `game.set_trigger`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emit: Option<String>,
}

/// Camera rig mode for `game.set_camera`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CameraMode {
    #[default]
    Follow,
    FirstPerson,
}

/// Camera follow / first-person rig attached to a camera entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraRigComponent {
    /// Target entity ID followed or inhabited by the camera.
    pub target: String,
    /// Camera mode: `follow` (default) or `first_person`.
    #[serde(default)]
    pub mode: CameraMode,
    /// Horizontal follow distance behind target in metres (> 0, <= 1000).
    #[serde(default = "default_camera_distance")]
    pub distance: f64,
    /// Vertical offset above target origin in metres (-1000..=1000).
    #[serde(default = "default_camera_height")]
    pub height: f64,
    /// Fixed per-tick smoothing factor in `(0.0, 1.0]` for `follow` mode.
    #[serde(default = "default_camera_smoothing")]
    pub smoothing: f64,
    /// Obstacle clipping disc radius in metres (>= 0, <= 10) for `follow` mode.
    #[serde(default = "default_camera_clip_radius")]
    pub clip_radius: f64,
    /// Eye height above target origin in metres (>= 0, <= 100) for `first_person` mode.
    #[serde(default = "default_eye_height")]
    pub eye_height: f64,
    /// Initial pitch angle in degrees (clamped to `[pitch_min_degrees, pitch_max_degrees]`).
    #[serde(default)]
    pub pitch_degrees: f64,
    /// Minimum pitch angle in degrees (-89.9..=89.9).
    #[serde(default = "default_pitch_min")]
    pub pitch_min_degrees: f64,
    /// Maximum pitch angle in degrees (-89.9..=89.9).
    #[serde(default = "default_pitch_max")]
    pub pitch_max_degrees: f64,
    /// Initial yaw angle in degrees around +Z (`0` faces `+X`).
    #[serde(default)]
    pub yaw_degrees: f64,
    /// Pitch angular rate in degrees/second at `look_pitch = 1.0`.
    #[serde(default = "default_look_speed")]
    pub pitch_speed_degrees: f64,
    /// Yaw angular rate in degrees/second at `look_yaw = 1.0`.
    #[serde(default = "default_look_speed")]
    pub yaw_speed_degrees: f64,
}

/// Content-addressed navigation mesh metadata stored in `project.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NavMeshMeta {
    /// Content-addressed asset ID (64 lowercase hex SHA-256) holding the serialized navmesh JSON.
    pub asset: String,
    /// SHA-256 of canonical static scene geometry at build time (used to detect `nav.stale`).
    pub geometry_sha256: String,
    /// Agent radius in metres used for boundary erosion.
    pub agent_radius: f64,
    /// Agent overhead clearance in metres.
    pub agent_height: f64,
    /// Maximum walkable surface slope in degrees.
    pub max_slope_degrees: f64,
    /// Maximum walkable step height between adjacent cells in metres.
    pub max_step: f64,
    /// Horizontal heightfield grid cell size in metres.
    pub cell_size: f64,
    /// Number of merged convex polygons in the navmesh.
    pub polygon_count: usize,
    /// Number of unique vertices in the navmesh.
    pub vertex_count: usize,
    /// Total heightfield grid cells (`nx * ny`) used during build.
    pub cell_count: u64,
}

/// Declarative JSON behavior tree document stored in `project.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BehaviorTreeDoc {
    /// Optional bound entity ID participating in scene reference tracking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// Root behavior tree node JSON (`sequence`, `selector`, `inverter`, `repeat`, `wait`, `move_to`, `emit_event`, `condition`).
    pub root: Value,
}

/// Sight and hearing perception configuration attached to an entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PerceptionComponent {
    /// Maximum sight range in metres (>= 0, <= 10,000).
    pub sight_range: f64,
    /// Full sight cone angle in degrees (0..=360).
    pub sight_angle_degrees: f64,
    /// Maximum hearing range in metres (>= 0, <= 10,000) for `noise` events.
    pub hearing_range: f64,
    /// Memory retention duration in ticks after losing sight or hearing (default 300).
    #[serde(default = "default_memory_ticks")]
    pub memory_ticks: u64,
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
    pub character: Option<CharacterComponent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub melee: Option<MeleeComponent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<TriggerComponent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_rig: Option<CameraRigComponent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perception: Option<PerceptionComponent>,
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
            && self.character.is_none()
            && self.melee.is_none()
            && self.trigger.is_none()
            && self.camera_rig.is_none()
            && self.state_machine.is_none()
            && self.script.is_none()
            && self.behavior_tree.is_none()
            && self.perception.is_none()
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

/// Multiplayer replication and transport configuration stored in `game.net`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetConfig {
    /// Authoritative snapshot broadcast rate in Hz (1..=240, default 20).
    #[serde(default = "default_snapshot_rate")]
    pub snapshot_rate: u32,
    /// Remote entity interpolation delay in milliseconds (0..=5000, default 100).
    #[serde(default = "default_interpolation_ms")]
    pub interpolation_ms: u32,
    /// Maximum number of simultaneously connected clients (1..=16, default 16).
    #[serde(default = "default_max_clients")]
    pub max_clients: u32,
    /// Optional server-side clamp on client input speed in metres/second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_speed: Option<f64>,
    /// Replicated entity components included in snapshots and replicated state hash.
    #[serde(default = "default_replicated_components")]
    pub replicated_components: Vec<String>,
    /// Optional allow-list of global game variable names to replicate (`None` = all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicated_variables: Option<Vec<String>>,
    /// Optional allow-list of entity IDs to replicate (`None` = all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicated_entities: Option<Vec<String>>,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            snapshot_rate: DEFAULT_SNAPSHOT_RATE,
            interpolation_ms: DEFAULT_INTERPOLATION_MS,
            max_clients: MAX_NET_CLIENTS as u32,
            max_input_speed: None,
            replicated_components: default_replicated_components(),
            replicated_variables: None,
            replicated_entities: None,
        }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_map: Option<InputMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navmesh: Option<NavMeshMeta>,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub behavior_trees: BTreeMap<String, BehaviorTreeDoc>,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub ui_documents: BTreeMap<String, crate::ui::UiDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<NetConfig>,
}

impl GameData {
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
            && self.rules.is_empty()
            && self.state_machines.is_empty()
            && self.scripts.is_empty()
            && self.input_map.is_none()
            && self.navmesh.is_none()
            && self.behavior_trees.is_empty()
            && self.ui_documents.is_empty()
            && self.net.is_none()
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
        if let Some(ch) = &comps.character {
            if !ch.radius.is_finite()
                || ch.radius <= 0.0
                || ch.radius > MAX_CHARACTER_SIZE
                || !ch.height.is_finite()
                || ch.height <= 0.0
                || ch.height > MAX_CHARACTER_SIZE
                || !ch.speed.is_finite()
                || ch.speed < 0.0
                || ch.speed > MAX_VALUE
            {
                return fail(format!("invalid game character component: {entity_id}"));
            }
        }
        if let Some(melee) = &comps.melee {
            if !melee.reach.is_finite()
                || melee.reach <= 0.0
                || melee.reach > MAX_CHARACTER_SIZE
                || !melee.half_angle_degrees.is_finite()
                || !(0.0..=180.0).contains(&melee.half_angle_degrees)
                || !melee.height.is_finite()
                || !(0.0..=MAX_CHARACTER_SIZE).contains(&melee.height)
            {
                return fail(format!("invalid game melee component: {entity_id}"));
            }
        }
        if let Some(trigger) = &comps.trigger {
            let valid_shape = match trigger.shape {
                TriggerShape::Box { size } => size
                    .iter()
                    .all(|s| s.is_finite() && *s > 0.0 && *s <= MAX_TRIGGER_EXTENT),
                TriggerShape::Sphere { radius } => {
                    radius.is_finite() && radius > 0.0 && radius <= MAX_TRIGGER_EXTENT
                }
            };
            if !valid_shape
                || trigger.on_enter.trim().is_empty()
                || trigger
                    .on_exit
                    .as_deref()
                    .is_some_and(|e| e.trim().is_empty())
            {
                return fail(format!("invalid game trigger component: {entity_id}"));
            }
        }
        if let Some(rig) = &comps.camera_rig {
            if !scene.entities.contains_key(&rig.target)
                || !rig.distance.is_finite()
                || rig.distance <= 0.0
                || rig.distance > MAX_CAMERA_DISTANCE
                || !rig.height.is_finite()
                || rig.height.abs() > MAX_CAMERA_HEIGHT
                || !rig.smoothing.is_finite()
                || rig.smoothing <= 0.0
                || rig.smoothing > 1.0
                || !rig.clip_radius.is_finite()
                || !(0.0..=MAX_CAMERA_CLIP_RADIUS).contains(&rig.clip_radius)
                || !rig.eye_height.is_finite()
                || !(0.0..=MAX_CHARACTER_SIZE).contains(&rig.eye_height)
                || !rig.pitch_degrees.is_finite()
                || !rig.pitch_min_degrees.is_finite()
                || !rig.pitch_max_degrees.is_finite()
                || rig.pitch_min_degrees < -MAX_CAMERA_PITCH_ABS
                || rig.pitch_max_degrees > MAX_CAMERA_PITCH_ABS
                || rig.pitch_min_degrees > rig.pitch_max_degrees
                || !rig.yaw_degrees.is_finite()
                || rig.yaw_degrees.abs() > MAX_VALUE
                || !rig.pitch_speed_degrees.is_finite()
                || !(0.0..=MAX_LOOK_SPEED).contains(&rig.pitch_speed_degrees)
                || !rig.yaw_speed_degrees.is_finite()
                || !(0.0..=MAX_LOOK_SPEED).contains(&rig.yaw_speed_degrees)
            {
                return fail(format!("invalid game camera_rig component: {entity_id}"));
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
        if let Some(bt_id) = &comps.behavior_tree {
            if !game.behavior_trees.contains_key(bt_id) {
                return fail(format!(
                    "entity {entity_id} references missing behavior tree: {bt_id}"
                ));
            }
        }
        if let Some(p) = &comps.perception {
            if !p.sight_range.is_finite()
                || !(0.0..=MAX_PERCEPTION_RANGE).contains(&p.sight_range)
                || !p.sight_angle_degrees.is_finite()
                || !(0.0..=360.0).contains(&p.sight_angle_degrees)
                || !p.hearing_range.is_finite()
                || !(0.0..=MAX_PERCEPTION_RANGE).contains(&p.hearing_range)
                || p.memory_ticks > MAX_PERCEPTION_MEMORY_TICKS
            {
                return fail(format!("invalid perception component on {entity_id}"));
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
    if let Some(map) = &game.input_map {
        if map.actions.len() > MAX_INPUT_BINDINGS || map.axes.len() > MAX_INPUT_BINDINGS {
            return fail(format!(
                "input map exceeds limit of {MAX_INPUT_BINDINGS} bindings"
            ));
        }
        for (name, codes) in map.actions.iter().chain(&map.axes) {
            if !valid_id(name) {
                return fail(format!("invalid input binding name: {name}"));
            }
            for list in [&codes.keyboard, &codes.mouse, &codes.gamepad] {
                if list.len() > MAX_INPUT_CODES_PER_DEVICE
                    || list.iter().any(|c| c.trim().is_empty())
                {
                    return fail(format!("invalid input codes for binding: {name}"));
                }
            }
        }
    }
    if let Some(nav) = &game.navmesh {
        if nav.asset.parse::<crate::project::AssetId>().is_err()
            || nav.geometry_sha256.len() != 64
            || !nav.agent_radius.is_finite()
            || nav.agent_radius <= 0.0
            || !nav.agent_height.is_finite()
            || nav.agent_height <= 0.0
            || !nav.max_slope_degrees.is_finite()
            || !(0.0..=89.9).contains(&nav.max_slope_degrees)
            || !nav.max_step.is_finite()
            || nav.max_step < 0.0
            || !nav.cell_size.is_finite()
            || nav.cell_size <= 0.0
            || nav.cell_count > MAX_NAV_GRID_CELLS
        {
            return fail("invalid game navmesh metadata");
        }
    }
    if game.behavior_trees.len() > MAX_BEHAVIOR_TREES {
        return fail(format!(
            "too many behavior trees: {}, limit is {MAX_BEHAVIOR_TREES}",
            game.behavior_trees.len()
        ));
    }
    for (id, bt) in &game.behavior_trees {
        if !valid_id(id) {
            return fail(format!("invalid behavior tree ID: {id}"));
        }
        if let Some(entity) = &bt.entity {
            if !scene.entities.contains_key(entity) {
                return fail(format!(
                    "behavior tree {id} references missing entity: {entity}"
                ));
            }
        }
        if !bt.root.is_object() {
            return fail(format!("behavior tree {id} root must be a JSON object"));
        }
    }
    if game.ui_documents.len() > crate::ui::MAX_UI_DOCUMENTS {
        return fail(format!(
            "too many UI documents: {}, limit is {}",
            game.ui_documents.len(),
            crate::ui::MAX_UI_DOCUMENTS
        ));
    }
    for (id, doc) in &game.ui_documents {
        if !valid_id(id) {
            return fail(format!("invalid UI document ID: {id}"));
        }
        if let Err(err) =
            crate::ui::validate_ui_document(doc, &game.rules.variables, &scene.images, "")
        {
            return fail(format!("UI document {id}: {}", err.message));
        }
    }
    if let Some(net) = &game.net {
        if !(MIN_TICK_RATE..=MAX_TICK_RATE).contains(&net.snapshot_rate) {
            return fail(format!(
                "invalid net.snapshot_rate: {}, expected {MIN_TICK_RATE}..={MAX_TICK_RATE}",
                net.snapshot_rate
            ));
        }
        if net.interpolation_ms > MAX_INTERPOLATION_MS {
            return fail(format!(
                "invalid net.interpolation_ms: {}, expected 0..={MAX_INTERPOLATION_MS}",
                net.interpolation_ms
            ));
        }
        if net.max_clients == 0 || net.max_clients as usize > MAX_NET_CLIENTS {
            return fail(format!(
                "invalid net.max_clients: {}, expected 1..={MAX_NET_CLIENTS}",
                net.max_clients
            ));
        }
        if let Some(speed) = net.max_input_speed {
            if !speed.is_finite() || speed <= 0.0 || speed > MAX_VALUE {
                return fail(format!("invalid net.max_input_speed: {speed}"));
            }
        }
        if net.replicated_components.is_empty() {
            return fail("net.replicated_components must not be empty");
        }
        for comp in &net.replicated_components {
            if !NET_REPLICATED_COMPONENTS.contains(&comp.as_str()) {
                return fail(format!("unknown net replicated component: {comp}"));
            }
        }
        if let Some(vars) = &net.replicated_variables {
            if vars.len() > MAX_GAME_VARIABLES {
                return fail("net.replicated_variables exceeds limit");
            }
            for v in vars {
                if !valid_id(v) {
                    return fail(format!("invalid net.replicated_variables entry: {v}"));
                }
            }
        }
        if let Some(ents) = &net.replicated_entities {
            if ents.len() > MAX_ENTITIES {
                return fail("net.replicated_entities exceeds limit");
            }
            for e in ents {
                if !scene.entities.contains_key(e) {
                    return fail(format!(
                        "net.replicated_entities references missing entity: {e}"
                    ));
                }
            }
        }
    }
    Ok(())
}
