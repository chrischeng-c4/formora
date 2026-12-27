//! Core data types for NLA tracks/strips, animation state machines, blend spaces, and foot lock.
//! See `docs/anim-blending.md`.
use crate::scene::{self, Scene, fail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of simulation steps permitted in a single `anim.simulate` or `anim.bake` run.
pub const MAX_SIMULATION_STEPS: usize = 100_000;
/// Default fixed simulation timestep in seconds (`1/60`).
pub const DEFAULT_SIMULATION_DT: f64 = 1.0 / 60.0;
/// Default state transition crossfade duration in seconds.
pub const DEFAULT_CROSSFADE: f64 = 0.2;
/// Default foot-lock ease-in and ease-out duration in seconds.
pub const DEFAULT_FOOT_LOCK_EASE: f64 = 0.05;
/// Default maximum allowed horizontal foot slide in metres.
pub const DEFAULT_FOOT_SLIDE_MAX: f64 = 0.01;
/// Default minimum phase-synchronized locomotion playback rate.
pub const DEFAULT_MIN_PLAYBACK_RATE: f64 = 0.5;
/// Default maximum phase-synchronized locomotion playback rate.
pub const DEFAULT_MAX_PLAYBACK_RATE: f64 = 2.0;

pub fn default_one() -> f64 {
    1.0
}

pub fn default_true() -> bool {
    true
}

pub fn default_crossfade() -> f64 {
    DEFAULT_CROSSFADE
}

pub fn default_foot_lock_ease() -> f64 {
    DEFAULT_FOOT_LOCK_EASE
}

pub fn default_chain_length() -> usize {
    2
}

pub fn default_min_playback_rate() -> f64 {
    DEFAULT_MIN_PLAYBACK_RATE
}

pub fn default_max_playback_rate() -> f64 {
    DEFAULT_MAX_PLAYBACK_RATE
}

/// Blending mode for an NLA strip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NlaBlendMode {
    /// Lerp/slerp from the current pose toward the strip pose.
    #[default]
    Replace,
    /// Multiply the current pose by the strip pose delta relative to its reference pose.
    Additive,
}

/// One action clip placed on an NLA track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NlaStrip {
    /// Action ID referenced by this strip.
    pub action: String,
    /// Strip start time in seconds. Defaults to `0.0`.
    #[serde(default)]
    pub start: f64,
    /// Number of action cycles to repeat. Defaults to `1.0`.
    #[serde(default = "default_one")]
    pub repeat: f64,
    /// Playback time scale factor. Defaults to `1.0`.
    #[serde(default = "default_one")]
    pub scale: f64,
    /// Fade-in duration in seconds. Defaults to `0.0`.
    #[serde(default)]
    pub blend_in: f64,
    /// Fade-out duration in seconds. Defaults to `0.0`.
    #[serde(default)]
    pub blend_out: f64,
    /// Strip blend mode (`replace` or `additive`). Defaults to `replace`.
    #[serde(default)]
    pub blend_mode: NlaBlendMode,
    /// Strip influence weight in `[0.0, 1.0]`. Defaults to `1.0`.
    #[serde(default = "default_one")]
    pub influence: f64,
    /// Optional list of bone names affected by this strip; empty means all bones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mask: Vec<String>,
}

/// One ordered NLA track on a rig.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NlaTrack {
    /// Track name.
    pub name: String,
    /// Whether this track is muted during evaluation.
    #[serde(default)]
    pub muted: bool,
    /// Strips on this track, evaluated in declaration order.
    #[serde(default)]
    pub strips: Vec<NlaStrip>,
}

/// One sample in a 1D blend space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlendSpaceSample1D {
    /// Action ID for this sample.
    pub action: String,
    /// Sample coordinate along the 1D blend axis.
    pub position: f64,
    /// Optional stride speed in m/s (defaults to `position` when positive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// Optional cycle period in seconds (defaults to `action.end - action.start`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<f64>,
}

/// One sample in a 2D blend space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlendSpaceSample2D {
    /// Action ID for this sample.
    pub action: String,
    /// Sample coordinate `[x, y]` in the 2D blend space.
    pub position: [f64; 2],
    /// Optional stride speed in m/s (defaults to `hypot(x, y)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// Optional cycle period in seconds (defaults to `action.end - action.start`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<f64>,
}

/// Evaluation source for an animation state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnimStateSource {
    /// Single action clip.
    Action {
        /// Action ID.
        action: String,
        /// Playback speed multiplier. Defaults to `1.0`.
        #[serde(default = "default_one")]
        speed: f64,
    },
    /// 1D linear blend space.
    #[serde(rename = "blend_space_1d")]
    BlendSpace1D {
        /// Graph parameter driving the blend axis.
        parameter: String,
        /// Samples along the axis.
        samples: Vec<BlendSpaceSample1D>,
        /// Synchronize normalized phase across samples and scale playback rate by stride speed.
        #[serde(default)]
        sync_phase: bool,
        /// Optional forced playback rate (bypasses automatic stride speed matching).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        playback_rate_override: Option<f64>,
        /// Minimum automatic playback rate clamp. Defaults to `0.5`.
        #[serde(default = "default_min_playback_rate")]
        min_playback_rate: f64,
        /// Maximum automatic playback rate clamp. Defaults to `2.0`.
        #[serde(default = "default_max_playback_rate")]
        max_playback_rate: f64,
    },
    /// 2D triangulated blend space.
    #[serde(rename = "blend_space_2d")]
    BlendSpace2D {
        /// Graph parameter driving the X axis.
        parameter_x: String,
        /// Graph parameter driving the Y axis.
        parameter_y: String,
        /// Samples in 2D space.
        samples: Vec<BlendSpaceSample2D>,
        /// Synchronize normalized phase across samples and scale playback rate by stride speed.
        #[serde(default)]
        sync_phase: bool,
        /// Optional forced playback rate (bypasses automatic stride speed matching).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        playback_rate_override: Option<f64>,
        /// Minimum automatic playback rate clamp. Defaults to `0.5`.
        #[serde(default = "default_min_playback_rate")]
        min_playback_rate: f64,
        /// Maximum automatic playback rate clamp. Defaults to `2.0`.
        #[serde(default = "default_max_playback_rate")]
        max_playback_rate: f64,
    },
}

/// One state in an animation state machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AnimState {
    /// Unique state name within the graph.
    pub name: String,
    /// Action or blend-space source for this state.
    #[serde(flatten)]
    pub source: AnimStateSource,
    /// Optional synchronization group name for phase alignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_group: Option<String>,
    /// Optional loop override (defaults to the action's loop flag).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_playback: Option<bool>,
}

/// One transition between states in an animation state machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnimTransition {
    /// Source state name, or `"*"` for any state.
    pub from: String,
    /// Destination state name.
    pub to: String,
    /// Boolean expression over graph parameters (supports `<, <=, >, >=, ==, !=, &&, ||`).
    pub condition: String,
    /// Crossfade duration in seconds. Defaults to `0.2`.
    #[serde(default = "default_crossfade")]
    pub crossfade: f64,
}

/// One foot tracked by the `foot_lock` node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FootLockFoot {
    /// Foot bone name on the rig.
    pub bone: String,
    /// Contact event interval name on the active action(s).
    pub contact_event: String,
    /// IK chain length ending at the foot's parent (shin) or foot bone. Defaults to `2`.
    #[serde(default = "default_chain_length")]
    pub chain_length: usize,
    /// Ease-in duration in seconds when entering contact. Defaults to `0.05`.
    #[serde(default = "default_foot_lock_ease")]
    pub ease_in: f64,
    /// Ease-out duration in seconds when leaving contact. Defaults to `0.05`.
    #[serde(default = "default_foot_lock_ease")]
    pub ease_out: f64,
    /// Optional pole vector hint in world coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pole: Option<[f64; 3]>,
}

/// Configuration for the contact-interval `foot_lock` IK node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FootLockConfig {
    /// Whether foot locking is active. Defaults to `true`.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Feet to lock during contact intervals.
    #[serde(default)]
    pub feet: Vec<FootLockFoot>,
}

/// Complete animation graph (parameters, state machine, blend spaces, optional foot lock).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnimGraph {
    /// Declared numeric parameters and their default values.
    #[serde(default, deserialize_with = "crate::scene::unique_map")]
    pub parameters: BTreeMap<String, f64>,
    /// Name of the initial state.
    pub initial_state: String,
    /// States in declaration order.
    #[serde(default)]
    pub states: Vec<AnimState>,
    /// Transitions evaluated in declaration order (at most one triggers per step).
    #[serde(default)]
    pub transitions: Vec<AnimTransition>,
    /// Optional foot-locking IK configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foot_lock: Option<FootLockConfig>,
}

/// Validates all NLA tracks and animation graphs in the scene.
pub fn validate(scene: &Scene) -> scene::Result<()> {
    for (rig_id, tracks) in &scene.nla_tracks {
        if !scene.rigs.contains_key(rig_id) {
            return fail(format!("nla_tracks references missing rig {rig_id}"));
        }
        for track in tracks {
            if track.name.trim().is_empty() {
                return fail(format!("nla_tracks[{rig_id}]: track name cannot be empty"));
            }
            for strip in &track.strips {
                if !scene.actions.contains_key(&strip.action) {
                    return fail(format!(
                        "nla_tracks[{rig_id}]: strip references missing action {}",
                        strip.action
                    ));
                }
                if !strip.start.is_finite()
                    || !strip.repeat.is_finite()
                    || strip.repeat <= 0.0
                    || !strip.scale.is_finite()
                    || strip.scale <= 0.0
                    || !strip.blend_in.is_finite()
                    || strip.blend_in < 0.0
                    || !strip.blend_out.is_finite()
                    || strip.blend_out < 0.0
                    || !strip.influence.is_finite()
                    || !(0.0..=1.0).contains(&strip.influence)
                {
                    return fail(format!(
                        "nla_tracks[{rig_id}]: invalid strip parameters for action {}",
                        strip.action
                    ));
                }
            }
        }
    }

    for (graph_id, graph) in &scene.anim_graphs {
        if graph.states.is_empty() {
            return fail(format!(
                "anim_graph {graph_id}: must have at least one state"
            ));
        }
        let mut names = BTreeSet::new();
        for state in &graph.states {
            if state.name.trim().is_empty() || !names.insert(state.name.as_str()) {
                return fail(format!(
                    "anim_graph {graph_id}: duplicate or empty state name '{}'",
                    state.name
                ));
            }
        }
        if !names.contains(graph.initial_state.as_str()) {
            return fail(format!(
                "anim_graph {graph_id}: initial_state '{}' does not exist",
                graph.initial_state
            ));
        }
        for (p, &v) in &graph.parameters {
            if p.trim().is_empty() || !v.is_finite() {
                return fail(format!("anim_graph {graph_id}: invalid parameter '{p}'"));
            }
        }
        for state in &graph.states {
            match &state.source {
                AnimStateSource::Action { action, speed } => {
                    if !scene.actions.contains_key(action) {
                        return fail(format!(
                            "anim_graph {graph_id}: state '{}' references missing action '{action}'",
                            state.name
                        ));
                    }
                    if !speed.is_finite() || *speed < 0.0 {
                        return fail(format!(
                            "anim_graph {graph_id}: state '{}' has invalid speed {speed}",
                            state.name
                        ));
                    }
                }
                AnimStateSource::BlendSpace1D {
                    parameter,
                    samples,
                    min_playback_rate,
                    max_playback_rate,
                    ..
                } => {
                    if !graph.parameters.contains_key(parameter) {
                        return fail(format!(
                            "anim_graph {graph_id}: state '{}' references unknown parameter '{parameter}'",
                            state.name
                        ));
                    }
                    if !min_playback_rate.is_finite()
                        || !max_playback_rate.is_finite()
                        || *min_playback_rate <= 0.0
                        || min_playback_rate > max_playback_rate
                    {
                        return fail(format!(
                            "anim_graph {graph_id}: state '{}' has invalid playback rate bounds",
                            state.name
                        ));
                    }
                    for s in samples {
                        if !scene.actions.contains_key(&s.action) {
                            return fail(format!(
                                "anim_graph {graph_id}: state '{}' references missing action '{}'",
                                state.name, s.action
                            ));
                        }
                        if !s.position.is_finite() {
                            return fail(format!(
                                "anim_graph {graph_id}: state '{}' has non-finite sample position",
                                state.name
                            ));
                        }
                    }
                }
                AnimStateSource::BlendSpace2D {
                    parameter_x,
                    parameter_y,
                    samples,
                    min_playback_rate,
                    max_playback_rate,
                    ..
                } => {
                    if !graph.parameters.contains_key(parameter_x)
                        || !graph.parameters.contains_key(parameter_y)
                    {
                        return fail(format!(
                            "anim_graph {graph_id}: state '{}' references unknown parameter",
                            state.name
                        ));
                    }
                    if !min_playback_rate.is_finite()
                        || !max_playback_rate.is_finite()
                        || *min_playback_rate <= 0.0
                        || min_playback_rate > max_playback_rate
                    {
                        return fail(format!(
                            "anim_graph {graph_id}: state '{}' has invalid playback rate bounds",
                            state.name
                        ));
                    }
                    for s in samples {
                        if !scene.actions.contains_key(&s.action) {
                            return fail(format!(
                                "anim_graph {graph_id}: state '{}' references missing action '{}'",
                                state.name, s.action
                            ));
                        }
                        if !s.position[0].is_finite() || !s.position[1].is_finite() {
                            return fail(format!(
                                "anim_graph {graph_id}: state '{}' has non-finite sample position",
                                state.name
                            ));
                        }
                    }
                }
            }
        }
        for tr in &graph.transitions {
            if (tr.from != "*" && !names.contains(tr.from.as_str()))
                || !names.contains(tr.to.as_str())
                || !tr.crossfade.is_finite()
                || tr.crossfade < 0.0
            {
                return fail(format!(
                    "anim_graph {graph_id}: invalid transition '{}' -> '{}'",
                    tr.from, tr.to
                ));
            }
        }
        if let Some(fl) = &graph.foot_lock {
            for foot in &fl.feet {
                if foot.bone.trim().is_empty()
                    || foot.contact_event.trim().is_empty()
                    || foot.chain_length == 0
                    || foot.chain_length > 32
                    || !foot.ease_in.is_finite()
                    || foot.ease_in < 0.0
                    || !foot.ease_out.is_finite()
                    || foot.ease_out < 0.0
                    || foot.pole.is_some_and(|p| !p.iter().all(|v| v.is_finite()))
                {
                    return fail(format!(
                        "anim_graph {graph_id}: invalid foot_lock entry for bone '{}'",
                        foot.bone
                    ));
                }
            }
        }
    }

    Ok(())
}
