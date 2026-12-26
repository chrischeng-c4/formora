//! Animation blending, NLA, state machines, 1D/2D blend spaces, foot locking, baking, and
//! foot-slide validation (`#163`, `0.4-05`). See `docs/anim-blending.md`.
pub mod blend_space;
pub mod foot_lock;
pub mod nla;
pub mod state_machine;

use self::blend_space::{evaluate_1d, evaluate_2d, validate_1d, validate_2d};
use self::foot_lock::{
    FootLockState, FootSlideResult, active_contact_interval, apply_foot_lock_ik,
    compute_hips_reach_drop, compute_world_matrices, infer_action_forward, measure_foot_slide,
};
use self::nla::{blend_pose, sample_action_bone_poses};
use self::state_machine::{Condition, eval_condition, parse_condition};
use formora_core::anim::{Action, ActionEvent, Channel, Extrapolation, Interpolation, Keyframe};
use formora_core::anim_graph::{
    AnimGraph, AnimState, AnimStateSource, DEFAULT_FOOT_SLIDE_MAX, DEFAULT_SIMULATION_DT,
    MAX_SIMULATION_STEPS, NlaTrack,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::motion::{BonePose, Rig, RigData};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::{Scene, check_new_id};
use glam::{DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// Registers all 6 animation blending operations (`anim.nla_set`, `anim.graph_set`,
/// `anim.event_set`, `anim.simulate`, `anim.bake`, `anim.foot_slide`).
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let rig = || {
        (
            "rig.template",
            json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
        )
    };
    let walk = || {
        (
            "anim.action_create",
            json!({"action": "walk", "fps": 60, "start": 0.0, "end": 1.0, "loop": true}),
        )
    };
    let run = || {
        (
            "anim.action_create",
            json!({"action": "run", "fps": 60, "start": 0.0, "end": 0.7, "loop": true}),
        )
    };
    let event = || {
        (
            "anim.event_set",
            json!({"action": "walk", "name": "contact.L", "from": 0.0, "to": 0.45}),
        )
    };
    let graph = || {
        (
            "anim.graph_set",
            json!({
                "graph": "locomotion",
                "definition": {
                    "parameters": {"speed": 1.4},
                    "initial_state": "move",
                    "states": [{
                        "name": "move",
                        "kind": "blend_space_1d",
                        "parameter": "speed",
                        "sync_phase": true,
                        "samples": [
                            {"action": "walk", "position": 1.4, "speed": 1.4, "period": 1.0},
                            {"action": "run", "position": 4.0, "speed": 4.0, "period": 0.7}
                        ]
                    }],
                    "transitions": []
                }
            }),
        )
    };
    let bake = || {
        (
            "anim.bake",
            json!({
                "rig": "hero",
                "graph": "locomotion",
                "action": "walk_run",
                "duration": 0.5,
                "dt": 0.1
            }),
        )
    };

    for op in [
        Operation::edit(
            "anim.nla_set",
            "Replace NLA tracks and strips on a rig (replace or additive, blend in/out, repeat, bone mask)",
            nla_set,
        )
        .example_after(
            [rig(), walk()],
            json!({
                "rig": "hero",
                "tracks": [{
                    "name": "base",
                    "strips": [{"action": "walk", "start": 0.0, "repeat": 2.0, "blend_in": 0.1}]
                }]
            }),
        ),
        Operation::edit(
            "anim.graph_set",
            "Create or replace an animation graph (parameters, states, transitions, 1D/2D blend spaces, foot lock)",
            graph_set,
        )
        .example_after(
            [rig(), walk(), run()],
            graph().1,
        ),
        Operation::edit(
            "anim.event_set",
            "Add or replace a named event interval on an animation action",
            event_set,
        )
        .example_after([walk()], event().1),
        Operation::query(
            "anim.simulate",
            "Run a fixed-timestep animation graph simulation and return states, blend weights, root and bone transforms",
            simulate_op,
        )
        .example_after(
            [rig(), walk(), run(), graph()],
            json!({
                "rig": "hero",
                "graph": "locomotion",
                "dt": 0.1,
                "duration": 0.5,
                "parameters": [{"time": 0.0, "speed": 2.7}]
            }),
        ),
        Operation::edit(
            "anim.bake",
            "Bake an animation graph or NLA stack evaluation into a reusable action",
            bake_op,
        )
        .example_after([rig(), walk(), run(), graph()], bake().1),
        Operation::query(
            "anim.foot_slide",
            "Measure maximum horizontal foot displacement during contact intervals (exit code 2 on failure)",
            foot_slide_op,
        )
        .example_after(
            [rig(), walk(), run(), event(), graph(), bake()],
            json!({"rig": "hero", "action": "walk_run", "feet": "foot.L,foot.R"}),
        ),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

// ---- Graph validation ----

fn validate_graph_against_scene(scene: &Scene, graph: &AnimGraph) -> Result<()> {
    if graph.states.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/definition/states",
            "animation graph must have at least one state",
        ));
    }
    let mut state_names = BTreeSet::new();
    for state in &graph.states {
        if state.name.trim().is_empty() || !state_names.insert(state.name.as_str()) {
            return Err(Error::new(
                Code::InputInvalid,
                "/definition/states",
                format!("duplicate or empty state name {}", quoted(&state.name)),
            ));
        }
    }
    if !state_names.contains(graph.initial_state.as_str()) {
        return Err(Error::new(
            Code::InputInvalid,
            "/definition/initial_state",
            format!(
                "initial_state {} does not exist in states",
                quoted(&graph.initial_state)
            ),
        ));
    }
    let allowed_params: BTreeSet<String> = graph.parameters.keys().cloned().collect();
    for (p, &v) in &graph.parameters {
        if p.trim().is_empty() || !v.is_finite() {
            return Err(Error::new(
                Code::InputInvalid,
                "/definition/parameters",
                format!("invalid parameter {}", quoted(p)),
            ));
        }
    }

    for state in &graph.states {
        match &state.source {
            AnimStateSource::Action { action, speed } => {
                if !scene.actions.contains_key(action) {
                    return Err(Error::new(
                        Code::AnimActionNotFound,
                        "/definition/states",
                        format!("action {} does not exist", quoted(action)),
                    ));
                }
                if !speed.is_finite() || *speed < 0.0 {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/definition/states",
                        "action speed must be finite and >= 0",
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
                if !allowed_params.contains(parameter) {
                    return Err(Error::new(
                        Code::AnimParameterUnknown,
                        "/definition/states",
                        format!("unknown parameter {}", quoted(parameter)),
                    ));
                }
                if !min_playback_rate.is_finite()
                    || !max_playback_rate.is_finite()
                    || *min_playback_rate <= 0.0
                    || min_playback_rate > max_playback_rate
                {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/definition/states",
                        "invalid playback rate bounds",
                    ));
                }
                validate_1d(samples)?;
                for s in samples {
                    if !scene.actions.contains_key(&s.action) {
                        return Err(Error::new(
                            Code::AnimActionNotFound,
                            "/definition/states",
                            format!("action {} does not exist", quoted(&s.action)),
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
                if !allowed_params.contains(parameter_x) {
                    return Err(Error::new(
                        Code::AnimParameterUnknown,
                        "/definition/states",
                        format!("unknown parameter {}", quoted(parameter_x)),
                    ));
                }
                if !allowed_params.contains(parameter_y) {
                    return Err(Error::new(
                        Code::AnimParameterUnknown,
                        "/definition/states",
                        format!("unknown parameter {}", quoted(parameter_y)),
                    ));
                }
                if !min_playback_rate.is_finite()
                    || !max_playback_rate.is_finite()
                    || *min_playback_rate <= 0.0
                    || min_playback_rate > max_playback_rate
                {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/definition/states",
                        "invalid playback rate bounds",
                    ));
                }
                let _ = validate_2d(samples)?;
                for s in samples {
                    if !scene.actions.contains_key(&s.action) {
                        return Err(Error::new(
                            Code::AnimActionNotFound,
                            "/definition/states",
                            format!("action {} does not exist", quoted(&s.action)),
                        ));
                    }
                }
            }
        }
    }

    for tr in &graph.transitions {
        if tr.from != "*" && !state_names.contains(tr.from.as_str()) {
            return Err(Error::new(
                Code::InputInvalid,
                "/definition/transitions",
                format!("unknown source state {}", quoted(&tr.from)),
            ));
        }
        if !state_names.contains(tr.to.as_str()) {
            return Err(Error::new(
                Code::InputInvalid,
                "/definition/transitions",
                format!("unknown destination state {}", quoted(&tr.to)),
            ));
        }
        if !tr.crossfade.is_finite() || tr.crossfade < 0.0 {
            return Err(Error::new(
                Code::InputInvalid,
                "/definition/transitions",
                "transition crossfade must be finite and >= 0",
            ));
        }
        let _ = parse_condition(&tr.condition, "/definition/transitions", &allowed_params)?;
    }

    if let Some(fl) = &graph.foot_lock {
        for foot in &fl.feet {
            if foot.bone.trim().is_empty() || foot.contact_event.trim().is_empty() {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/definition/foot_lock",
                    "foot_lock bone and contact_event must be non-empty",
                ));
            }
            if foot.chain_length == 0 || foot.chain_length > 32 {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/definition/foot_lock",
                    "foot_lock chain_length must be in 1..=32",
                ));
            }
            if !foot.ease_in.is_finite()
                || foot.ease_in < 0.0
                || !foot.ease_out.is_finite()
                || foot.ease_out < 0.0
            {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/definition/foot_lock",
                    "foot_lock ease_in and ease_out must be finite and >= 0",
                ));
            }
            if let Some(pole) = foot.pole {
                if !pole.iter().all(|v| v.is_finite()) {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/definition/foot_lock",
                        "foot_lock pole coordinates must be finite",
                    ));
                }
            }
        }
    }

    Ok(())
}

// ---- Simulation core ----

/// World-space transform recorded for a bone at one simulation step.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SimBoneTransform {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
}

/// One fixed-timestep snapshot produced by `anim.simulate`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SimStep {
    pub step: usize,
    pub time: f64,
    pub state: String,
    pub state_weights: BTreeMap<String, f64>,
    pub action_weights: BTreeMap<String, f64>,
    pub blended_period: f64,
    pub playback_rate: f64,
    pub phase: f64,
    pub root_position: [f64; 3],
    pub bones: BTreeMap<String, SimBoneTransform>,
    /// Internal local bone poses used by `anim.bake` so baked channels remain canonical local poses.
    #[serde(skip)]
    #[schemars(skip)]
    pub(crate) local_poses: BTreeMap<String, BonePose>,
    /// Internal active actions at this step for exact contact interval baking.
    #[serde(skip)]
    #[schemars(skip)]
    pub(crate) active_actions: Vec<(String, f64, f64)>,
}

/// Output of `anim.simulate`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SimulateResult {
    pub rig: String,
    pub graph: String,
    pub dt: f64,
    pub duration: f64,
    pub step_count: usize,
    pub steps: Vec<SimStep>,
}

/// Parameter keyframe entry (`{"time": 0.0, "speed": 1.4, ...}`).
fn sample_parameters(
    base: &BTreeMap<String, f64>,
    keyframes: &[BTreeMap<String, f64>],
    time: f64,
) -> Result<BTreeMap<String, f64>> {
    let mut out = base.clone();
    if keyframes.is_empty() {
        return Ok(out);
    }
    // Verify all keys in keyframes refer to declared parameters (except "time").
    for kf in keyframes {
        for k in kf.keys() {
            if k != "time" && !base.contains_key(k) {
                return Err(Error::new(
                    Code::AnimParameterUnknown,
                    "/parameters",
                    format!("unknown parameter {}", quoted(k)),
                ));
            }
        }
    }
    // Sort keyframes by time stably.
    let mut sorted: Vec<(f64, &BTreeMap<String, f64>)> = Vec::with_capacity(keyframes.len());
    for kf in keyframes {
        let t = kf.get("time").copied().unwrap_or(0.0);
        if !t.is_finite() {
            return Err(Error::new(
                Code::AnimValueNotFinite,
                "/parameters",
                "parameter keyframe time must be finite",
            ));
        }
        sorted.push((t, kf));
    }
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

    for name in base.keys() {
        let mut pts: Vec<(f64, f64)> = Vec::new();
        for (t, kf) in &sorted {
            if let Some(&v) = kf.get(name) {
                pts.push((*t, v));
            }
        }
        if pts.is_empty() {
            continue;
        }
        let val = if time <= pts[0].0 {
            pts[0].1
        } else if time >= pts[pts.len() - 1].0 {
            pts[pts.len() - 1].1
        } else {
            let mut interp = pts[pts.len() - 1].1;
            for w in pts.windows(2) {
                if time >= w[0].0 && time <= w[1].0 {
                    let span = w[1].0 - w[0].0;
                    let alpha = if span > 1e-12 {
                        (time - w[0].0) / span
                    } else {
                        0.0
                    };
                    interp = w[0].1 + (w[1].1 - w[0].1) * alpha;
                    break;
                }
            }
            interp
        };
        out.insert(name.clone(), val);
    }

    Ok(out)
}

struct StateEval {
    poses: BTreeMap<String, BonePose>,
    action_weights: BTreeMap<String, f64>,
    blended_period: f64,
    #[allow(dead_code)]
    blended_stride_speed: f64,
    playback_rate: f64,
    /// Horizontal root velocity vector `[vx, vy, 0]` in m/s for this state.
    root_velocity: [f64; 3],
    /// Active `(action_id, action_time, weight)` pairs for contact interval queries.
    active_actions: Vec<(String, f64, f64)>,
}

fn evaluate_state(
    scene: &Scene,
    rig_id: &str,
    rig_data: &RigData,
    state: &AnimState,
    params: &BTreeMap<String, f64>,
    phase: f64,
    state_time: f64,
) -> Result<StateEval> {
    match &state.source {
        AnimStateSource::Action { action, speed } => {
            let act = scene.actions.get(action).ok_or_else(|| {
                Error::new(
                    Code::AnimActionNotFound,
                    "/graph",
                    format!("action {} does not exist", quoted(action)),
                )
            })?;
            let dur = (act.end - act.start).max(0.0);
            let looping = state.loop_playback.unwrap_or(act.loop_playback);
            let local_t = if dur <= 1e-12 {
                act.start
            } else if looping {
                act.start + (state_time * speed).rem_euclid(dur)
            } else {
                act.start + (state_time * speed).clamp(0.0, dur)
            };
            let poses = sample_action_bone_poses(act, rig_id, rig_data, local_t)?;
            Ok(StateEval {
                poses,
                action_weights: BTreeMap::from([(action.clone(), 1.0)]),
                blended_period: dur,
                blended_stride_speed: 0.0,
                playback_rate: *speed,
                root_velocity: [0.0; 3],
                active_actions: vec![(action.clone(), local_t, 1.0)],
            })
        }
        AnimStateSource::BlendSpace1D {
            parameter,
            samples,
            sync_phase,
            playback_rate_override,
            min_playback_rate,
            max_playback_rate,
        } => {
            let req = *params.get(parameter).ok_or_else(|| {
                Error::new(
                    Code::AnimParameterUnknown,
                    "/parameters",
                    format!("unknown parameter {}", quoted(parameter)),
                )
            })?;
            let weights = evaluate_1d(samples, req)?;
            let mut blended_period = 0.0_f64;
            let mut blended_speed = 0.0_f64;
            let mut action_weights: BTreeMap<String, f64> = BTreeMap::new();
            for &(idx, w) in &weights {
                let s = &samples[idx];
                let act = scene.actions.get(&s.action).ok_or_else(|| {
                    Error::new(
                        Code::AnimActionNotFound,
                        "/graph",
                        format!("action {} does not exist", quoted(&s.action)),
                    )
                })?;
                let p = s.period.unwrap_or((act.end - act.start).max(0.0));
                let sp = s.speed.unwrap_or_else(|| s.position.max(0.0));
                blended_period += w * p;
                blended_speed += w * sp;
                *action_weights.entry(s.action.clone()).or_insert(0.0) += w;
            }
            let playback_rate = if let Some(forced) = playback_rate_override {
                *forced
            } else if *sync_phase && blended_speed > 1e-12 {
                (req / blended_speed).clamp(*min_playback_rate, *max_playback_rate)
            } else {
                1.0
            };

            let mut blended_poses: BTreeMap<String, BonePose> = rig_data
                .bones
                .keys()
                .map(|n| (n.clone(), BonePose::default()))
                .collect();
            let mut acc_weight = 0.0_f64;
            let mut active_actions = Vec::with_capacity(weights.len());
            for &(idx, w) in &weights {
                let s = &samples[idx];
                let act = &scene.actions[&s.action];
                let dur = (act.end - act.start).max(0.0);
                let local_t = if dur <= 1e-12 {
                    act.start
                } else if *sync_phase {
                    act.start + phase.rem_euclid(1.0) * dur
                } else {
                    act.start + (state_time * playback_rate).rem_euclid(dur)
                };
                active_actions.push((s.action.clone(), local_t, w));
                let sample_poses = sample_action_bone_poses(act, rig_id, rig_data, local_t)?;
                if acc_weight == 0.0 {
                    blended_poses = sample_poses;
                } else {
                    let frac = w / (acc_weight + w);
                    for (bone, spose) in sample_poses {
                        if let Some(cur) = blended_poses.get_mut(&bone) {
                            *cur = blend_pose(cur, &spose, frac);
                        }
                    }
                }
                acc_weight += w;
            }

            let actual_speed = blended_speed * playback_rate;
            let mut fwd_x = 0.0_f64;
            let mut fwd_y = 0.0_f64;
            if let Ok((compiled, names)) = Rig::from_bones(&rig_data.bones) {
                let name_to_idx: BTreeMap<String, usize> = names
                    .iter()
                    .enumerate()
                    .map(|(i, n)| (n.clone(), i))
                    .collect();
                for &(idx, w) in &weights {
                    let s = &samples[idx];
                    if let Some(act) = scene.actions.get(&s.action) {
                        let fwd = infer_action_forward(
                            rig_data,
                            &compiled,
                            &names,
                            &name_to_idx,
                            act,
                            rig_id,
                        );
                        fwd_x += w * fwd[0];
                        fwd_y += w * fwd[1];
                    }
                }
            }
            let fwd_len = libm::hypot(fwd_x, fwd_y);
            let root_velocity = if fwd_len > 1e-6 {
                [
                    fwd_x / fwd_len * actual_speed,
                    fwd_y / fwd_len * actual_speed,
                    0.0,
                ]
            } else {
                [0.0, actual_speed, 0.0]
            };
            Ok(StateEval {
                poses: blended_poses,
                action_weights,
                blended_period,
                blended_stride_speed: blended_speed,
                playback_rate,
                root_velocity,
                active_actions,
            })
        }
        AnimStateSource::BlendSpace2D {
            parameter_x,
            parameter_y,
            samples,
            sync_phase,
            playback_rate_override,
            min_playback_rate,
            max_playback_rate,
        } => {
            let px = *params.get(parameter_x).ok_or_else(|| {
                Error::new(
                    Code::AnimParameterUnknown,
                    "/parameters",
                    format!("unknown parameter {}", quoted(parameter_x)),
                )
            })?;
            let py = *params.get(parameter_y).ok_or_else(|| {
                Error::new(
                    Code::AnimParameterUnknown,
                    "/parameters",
                    format!("unknown parameter {}", quoted(parameter_y)),
                )
            })?;
            let weights = evaluate_2d(samples, [px, py])?;
            let req = libm::hypot(px, py);
            let mut blended_period = 0.0_f64;
            let mut blended_speed = 0.0_f64;
            let mut action_weights: BTreeMap<String, f64> = BTreeMap::new();
            for &(idx, w) in &weights {
                let s = &samples[idx];
                let act = scene.actions.get(&s.action).ok_or_else(|| {
                    Error::new(
                        Code::AnimActionNotFound,
                        "/graph",
                        format!("action {} does not exist", quoted(&s.action)),
                    )
                })?;
                let p = s.period.unwrap_or((act.end - act.start).max(0.0));
                let sp = s
                    .speed
                    .unwrap_or_else(|| libm::hypot(s.position[0], s.position[1]));
                blended_period += w * p;
                blended_speed += w * sp;
                *action_weights.entry(s.action.clone()).or_insert(0.0) += w;
            }
            let playback_rate = if let Some(forced) = playback_rate_override {
                *forced
            } else if *sync_phase && blended_speed > 1e-12 {
                (req / blended_speed).clamp(*min_playback_rate, *max_playback_rate)
            } else {
                1.0
            };

            let mut blended_poses: BTreeMap<String, BonePose> = rig_data
                .bones
                .keys()
                .map(|n| (n.clone(), BonePose::default()))
                .collect();
            let mut acc_weight = 0.0_f64;
            let mut active_actions = Vec::with_capacity(weights.len());
            for &(idx, w) in &weights {
                let s = &samples[idx];
                let act = &scene.actions[&s.action];
                let dur = (act.end - act.start).max(0.0);
                let local_t = if dur <= 1e-12 {
                    act.start
                } else if *sync_phase {
                    act.start + phase.rem_euclid(1.0) * dur
                } else {
                    act.start + (state_time * playback_rate).rem_euclid(dur)
                };
                active_actions.push((s.action.clone(), local_t, w));
                let sample_poses = sample_action_bone_poses(act, rig_id, rig_data, local_t)?;
                if acc_weight == 0.0 {
                    blended_poses = sample_poses;
                } else {
                    let frac = w / (acc_weight + w);
                    for (bone, spose) in sample_poses {
                        if let Some(cur) = blended_poses.get_mut(&bone) {
                            *cur = blend_pose(cur, &spose, frac);
                        }
                    }
                }
                acc_weight += w;
            }

            let actual_speed = blended_speed * playback_rate;
            let root_velocity = if req > 1e-12 {
                [px / req * actual_speed, py / req * actual_speed, 0.0]
            } else {
                [0.0; 3]
            };
            Ok(StateEval {
                poses: blended_poses,
                action_weights,
                blended_period,
                blended_stride_speed: blended_speed,
                playback_rate,
                root_velocity,
                active_actions,
            })
        }
    }
}

/// Runs a fixed-timestep deterministic animation graph simulation.
pub fn simulate_graph(
    scene: &Scene,
    rig_id: &str,
    graph_id: &str,
    dt: f64,
    duration: f64,
    param_keyframes: &[BTreeMap<String, f64>],
) -> Result<SimulateResult> {
    if !dt.is_finite() || dt <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/dt",
            "dt must be finite and > 0",
        ));
    }
    if !duration.is_finite() || duration < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/duration",
            "duration must be finite and >= 0",
        ));
    }
    let steps_f = libm::ceil(duration / dt);
    if !steps_f.is_finite() || steps_f > MAX_SIMULATION_STEPS as f64 {
        return Err(Error::new(
            Code::AnimLimitExceeded,
            "/duration",
            format!(
                "simulation requires {steps_f} steps, exceeding maximum {MAX_SIMULATION_STEPS}"
            ),
        ));
    }
    let step_count = (steps_f as usize) + 1;

    let rig_data = scene.rigs.get(rig_id).ok_or_else(|| {
        Error::new(
            Code::RigNotFound,
            "/rig",
            format!("there is no rig {}", quoted(rig_id)),
        )
    })?;
    let graph = scene.anim_graphs.get(graph_id).ok_or_else(|| {
        Error::new(
            Code::InputInvalid,
            "/graph",
            format!("animation graph {} does not exist", quoted(graph_id)),
        )
    })?;
    validate_graph_against_scene(scene, graph)?;
    if let Some(fl) = &graph.foot_lock {
        for foot in &fl.feet {
            if !rig_data.bones.contains_key(&foot.bone) {
                return Err(Error::new(
                    Code::RigBoneNotFound,
                    "/graph/foot_lock",
                    format!(
                        "foot_lock bone {} does not exist on rig {}",
                        quoted(&foot.bone),
                        quoted(rig_id)
                    ),
                ));
            }
        }
    }

    let (compiled, names) = Rig::from_bones(&rig_data.bones)?;
    let name_to_idx: BTreeMap<String, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();
    let state_map: BTreeMap<&str, &AnimState> =
        graph.states.iter().map(|s| (s.name.as_str(), s)).collect();
    let allowed_params: BTreeSet<String> = graph.parameters.keys().cloned().collect();
    let compiled_transitions: Vec<(&str, &str, Condition, f64)> = graph
        .transitions
        .iter()
        .map(|tr| {
            let cond = parse_condition(&tr.condition, "/transitions", &allowed_params)?;
            Ok((tr.from.as_str(), tr.to.as_str(), cond, tr.crossfade))
        })
        .collect::<Result<_>>()?;

    let root_bone_name = if rig_data.bones.contains_key("root") {
        Some("root".to_owned())
    } else {
        names.first().cloned()
    };

    let mut cur_state = graph.initial_state.clone();
    let mut prev_state: Option<String> = None;
    let mut fade_elapsed = 0.0_f64;
    let mut fade_duration = 0.0_f64;
    let mut state_time = 0.0_f64;
    let mut prev_state_time = 0.0_f64;
    let mut phase = 0.0_f64;
    let mut root_pos = DVec3::ZERO;
    let mut foot_states: BTreeMap<String, FootLockState> = BTreeMap::new();
    let mut prev_local_rots: BTreeMap<String, DQuat> = BTreeMap::new();
    let mut steps = Vec::with_capacity(step_count);

    for step in 0..step_count {
        let time = (step as f64 * dt).min(duration);
        let params = sample_parameters(&graph.parameters, param_keyframes, time)?;

        // At most one transition per step, in declaration order.
        for (from, to, cond, crossfade) in &compiled_transitions {
            if (*from == "*" || *from == cur_state)
                && *to != cur_state
                && eval_condition(cond, &params, "/transitions")?
            {
                prev_state = Some(cur_state.clone());
                prev_state_time = state_time;
                cur_state = (*to).to_owned();
                state_time = 0.0;
                fade_elapsed = 0.0;
                fade_duration = *crossfade;
                break;
            }
        }

        let cur_eval = evaluate_state(
            scene,
            rig_id,
            rig_data,
            state_map[cur_state.as_str()],
            &params,
            phase,
            state_time,
        )?;

        let mut poses = cur_eval.poses;
        let mut state_weights = BTreeMap::new();
        let mut action_weights = cur_eval.action_weights;
        let mut active_actions = cur_eval.active_actions;
        let mut step_root_velocity = DVec3::from_array(cur_eval.root_velocity);

        if let Some(prev_name) = &prev_state {
            if fade_duration > 1e-12 && fade_elapsed < fade_duration {
                let alpha = (fade_elapsed / fade_duration).clamp(0.0, 1.0);
                let prev_w = 1.0 - alpha;
                let prev_eval = evaluate_state(
                    scene,
                    rig_id,
                    rig_data,
                    state_map[prev_name.as_str()],
                    &params,
                    phase,
                    prev_state_time,
                )?;
                step_root_velocity = DVec3::from_array(prev_eval.root_velocity) * prev_w
                    + step_root_velocity * alpha;
                for (bone, ppose) in prev_eval.poses {
                    if let Some(cur) = poses.get_mut(&bone) {
                        *cur = blend_pose(&ppose, cur, alpha);
                    }
                }
                for (act, w) in &mut action_weights {
                    *w *= alpha;
                    let _ = act;
                }
                for (act, w) in prev_eval.action_weights {
                    *action_weights.entry(act).or_insert(0.0) += w * prev_w;
                }
                for (_, _, w) in &mut active_actions {
                    *w *= alpha;
                }
                for (a, t, w) in prev_eval.active_actions {
                    active_actions.push((a, t, w * prev_w));
                }
                state_weights.insert(prev_name.clone(), prev_w);
                state_weights.insert(cur_state.clone(), alpha);
            } else {
                prev_state = None;
                state_weights.insert(cur_state.clone(), 1.0);
            }
        } else {
            state_weights.insert(cur_state.clone(), 1.0);
        }

        // Apply world-space root advancement transformed into the root bone's local space.
        if let Some(root_name) = &root_bone_name {
            if let (Some(&root_idx), Some(rp)) =
                (name_to_idx.get(root_name), poses.get_mut(root_name))
            {
                let rest_inv = compiled.rest_world_matrices()[root_idx].inverse();
                let local_offset = rest_inv.transform_vector3(root_pos);
                rp.translation[0] += local_offset.x;
                rp.translation[1] += local_offset.y;
                rp.translation[2] += local_offset.z;
            }
        }

        // Optional foot_lock IK node (modifies `poses` in place via IK; never overwrites output FK).
        if let Some(fl) = &graph.foot_lock {
            if fl.enabled {
                let worlds_before = compute_world_matrices(rig_data, &compiled, &names, &poses);
                let mut active_locks: Vec<(formora_core::anim_graph::FootLockFoot, DVec3)> =
                    Vec::new();
                let mut releasing_locks: Vec<(formora_core::anim_graph::FootLockFoot, DVec3, f64)> =
                    Vec::new();

                for foot in &fl.feet {
                    // Use weighted contact identically to bake_op (`sum_w >= 0.5`).
                    let in_contact_weight: f64 = active_actions
                        .iter()
                        .filter_map(|(act_id, act_t, w)| {
                            let act = scene.actions.get(act_id)?;
                            active_contact_interval(act, &foot.contact_event, *act_t).map(|_| *w)
                        })
                        .sum();

                    let fstate = foot_states.entry(foot.bone.clone()).or_default();
                    if in_contact_weight >= 0.5 {
                        if !fstate.locked {
                            fstate.locked = true;
                            fstate.elapsed_in_contact = 0.0;
                            fstate.release_elapsed = 0.0;
                            if let Some(&idx) = name_to_idx.get(&foot.bone) {
                                fstate.anchor = Some(worlds_before[idx].w_axis.truncate());
                            }
                        } else {
                            fstate.elapsed_in_contact += dt;
                        }
                        if let Some(anchor) = fstate.anchor {
                            active_locks.push((foot.clone(), anchor));
                        }
                    } else if fstate.locked {
                        // Smoothly ease out over `ease_out` seconds after leaving contact.
                        fstate.release_elapsed += dt;
                        if foot.ease_out > 1e-12 && fstate.release_elapsed < foot.ease_out {
                            if let Some(anchor) = fstate.anchor {
                                let w =
                                    (1.0 - fstate.release_elapsed / foot.ease_out).clamp(0.0, 1.0);
                                releasing_locks.push((foot.clone(), anchor, w));
                            }
                        } else {
                            fstate.locked = false;
                            fstate.anchor = None;
                            fstate.elapsed_in_contact = 0.0;
                            fstate.release_elapsed = 0.0;
                        }
                    }
                }

                // Minimally lower `hips` in world -Z if any locked anchor exceeds 0.99 * leg_reach
                // (while horizontal distance remains < 0.98 * leg_reach).
                if !active_locks.is_empty() {
                    if let Some((hips_name, drop_z)) = compute_hips_reach_drop(
                        rig_data,
                        &compiled,
                        &names,
                        &name_to_idx,
                        &poses,
                        &active_locks,
                    ) {
                        if let Some(&hips_idx) = name_to_idx.get(&hips_name) {
                            let worlds_now =
                                compute_world_matrices(rig_data, &compiled, &names, &poses);
                            let world_to_local = worlds_now[hips_idx].inverse();
                            let local_drop =
                                world_to_local.transform_vector3(DVec3::new(0.0, 0.0, -drop_z));
                            if let Some(hp) = poses.get_mut(&hips_name) {
                                hp.translation[0] += local_drop.x;
                                hp.translation[1] += local_drop.y;
                                hp.translation[2] += local_drop.z;
                            }
                        }
                    }
                }

                let vel_xy = libm::hypot(step_root_velocity.x, step_root_velocity.y);
                let step_fwd = if vel_xy > 1e-6 {
                    [step_root_velocity.x / vel_xy, step_root_velocity.y / vel_xy]
                } else {
                    foot_lock::infer_rig_forward(rig_data)
                };
                for (foot, anchor) in &active_locks {
                    let mut foot_eff = foot.clone();
                    if foot_eff.pole.is_none() {
                        foot_eff.pole = Some([
                            anchor.x + step_fwd[0] * 10.0,
                            anchor.y + step_fwd[1] * 10.0,
                            anchor.z + 0.5,
                        ]);
                    }
                    apply_foot_lock_ik(
                        rig_data,
                        &compiled,
                        &names,
                        &name_to_idx,
                        &mut poses,
                        &foot_eff,
                        *anchor,
                        1.0,
                    );
                }
                for (foot, anchor, w) in &releasing_locks {
                    let mut foot_eff = foot.clone();
                    if foot_eff.pole.is_none() {
                        foot_eff.pole = Some([
                            anchor.x + step_fwd[0] * 10.0,
                            anchor.y + step_fwd[1] * 10.0,
                            anchor.z + 0.5,
                        ]);
                    }
                    apply_foot_lock_ik(
                        rig_data,
                        &compiled,
                        &names,
                        &name_to_idx,
                        &mut poses,
                        &foot_eff,
                        *anchor,
                        *w,
                    );
                }
            }
        }

        // Prevent abrupt angular snaps only for unlocked/releasing bones (never fight active IK lock).
        let locked_bones: BTreeSet<String> = graph
            .foot_lock
            .as_ref()
            .filter(|fl| fl.enabled)
            .map(|fl| {
                fl.feet
                    .iter()
                    .filter(|f| {
                        foot_states
                            .get(&f.bone)
                            .is_some_and(|st| st.locked && st.release_elapsed == 0.0)
                    })
                    .flat_map(|f| {
                        let mut set = Vec::new();
                        let mut cur = rig_data.bones.get(&f.bone).and_then(|b| b.parent.clone());
                        for _ in 0..f.chain_length {
                            if let Some(name) = cur {
                                cur = rig_data.bones.get(&name).and_then(|b| b.parent.clone());
                                set.push(name);
                            }
                        }
                        set
                    })
                    .collect()
            })
            .unwrap_or_default();
        if graph.foot_lock.as_ref().is_some_and(|fl| fl.enabled) {
            const MAX_STEP_RAD: f64 = 6.0 * std::f64::consts::PI / 180.0;
            for (bone, pose) in &mut poses {
                if locked_bones.contains(bone) {
                    continue;
                }
                let q = DQuat::from_array(pose.rotation).normalize();
                if let Some(&pq) = prev_local_rots.get(bone) {
                    let dot = pq.dot(q).abs().min(1.0);
                    let angle = 2.0 * libm::acos(dot);
                    if angle > MAX_STEP_RAD {
                        let t = MAX_STEP_RAD / angle;
                        let q_aligned = if pq.dot(q) < 0.0 { -q } else { q };
                        let damped = pq.slerp(q_aligned, t).normalize();
                        pose.rotation = damped.to_array();
                    }
                }
            }
        }
        for (bone, pose) in &poses {
            prev_local_rots.insert(bone.clone(), DQuat::from_array(pose.rotation).normalize());
        }

        // Record world bone transforms strictly from FK `worlds[idx]` computed from `poses`.
        let worlds = compute_world_matrices(rig_data, &compiled, &names, &poses);
        let mut bones = BTreeMap::new();
        for (idx, name) in names.iter().enumerate() {
            let (_, rot, pos) = worlds[idx].to_scale_rotation_translation();
            bones.insert(
                name.clone(),
                SimBoneTransform {
                    position: pos.to_array(),
                    rotation: rot.normalize().to_array(),
                },
            );
        }

        steps.push(SimStep {
            step,
            time,
            state: cur_state.clone(),
            state_weights,
            action_weights,
            blended_period: cur_eval.blended_period,
            playback_rate: cur_eval.playback_rate,
            phase: phase.rem_euclid(1.0),
            root_position: root_pos.to_array(),
            bones,
            local_poses: poses,
            active_actions,
        });

        // Advance time, phase, and root motion for next step.
        if step + 1 < step_count {
            let next_t = ((step + 1) as f64 * dt).min(duration);
            let step_dt = next_t - time;
            state_time += step_dt;
            if prev_state.is_some() {
                prev_state_time += step_dt;
                fade_elapsed += step_dt;
            }
            if cur_eval.blended_period > 1e-12 {
                phase = (phase + step_dt * cur_eval.playback_rate / cur_eval.blended_period)
                    .rem_euclid(1.0);
            }
            root_pos += step_root_velocity * step_dt;
        }
    }

    Ok(SimulateResult {
        rig: rig_id.to_owned(),
        graph: graph_id.to_owned(),
        dt,
        duration,
        step_count,
        steps,
    })
}

// ---- Operations ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NlaSetInput {
    /// Existing rig ID.
    rig: String,
    /// Ordered NLA tracks replacing any previous tracks on this rig.
    tracks: Vec<NlaTrack>,
}

#[derive(Serialize, JsonSchema)]
struct NlaSetResult {
    rig: String,
    track_count: usize,
}

fn nla_set(cx: &mut EditContext, input: NlaSetInput) -> Result<NlaSetResult> {
    let scene = cx.scene_mut();
    if !scene.rigs.contains_key(&input.rig) {
        return Err(Error::new(
            Code::RigNotFound,
            "/rig",
            format!("there is no rig {}", quoted(&input.rig)),
        ));
    }
    for track in &input.tracks {
        if track.name.trim().is_empty() {
            return Err(Error::new(
                Code::InputInvalid,
                "/tracks",
                "NLA track name cannot be empty",
            ));
        }
        for strip in &track.strips {
            if !scene.actions.contains_key(&strip.action) {
                return Err(Error::new(
                    Code::AnimActionNotFound,
                    "/tracks",
                    format!("action {} does not exist", quoted(&strip.action)),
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
                return Err(Error::new(
                    Code::InputInvalid,
                    "/tracks",
                    "invalid NLA strip parameter",
                ));
            }
            for bone in &strip.mask {
                if !scene.rigs[&input.rig].bones.contains_key(bone) {
                    return Err(Error::new(
                        Code::RigBoneNotFound,
                        "/tracks",
                        format!(
                            "mask bone {} does not exist on rig {}",
                            quoted(bone),
                            quoted(&input.rig)
                        ),
                    ));
                }
            }
        }
    }
    let count = input.tracks.len();
    if count == 0 {
        scene.nla_tracks.remove(&input.rig);
    } else {
        scene.nla_tracks.insert(input.rig.clone(), input.tracks);
    }
    Ok(NlaSetResult {
        rig: input.rig,
        track_count: count,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GraphSetInput {
    /// Graph ID (1..=128 ASCII chars).
    graph: String,
    /// Animation graph definition JSON object.
    definition: Option<AnimGraph>,
    /// Inline declared numeric parameters (when not using `definition`).
    parameters: Option<BTreeMap<String, f64>>,
    /// Inline initial state name (when not using `definition`).
    initial_state: Option<String>,
    /// Inline states list (when not using `definition`).
    states: Option<Vec<AnimState>>,
    /// Inline transitions list (when not using `definition`).
    transitions: Option<Vec<formora_core::anim_graph::AnimTransition>>,
    /// Inline optional foot-lock configuration (when not using `definition`).
    foot_lock: Option<formora_core::anim_graph::FootLockConfig>,
}

#[derive(Serialize, JsonSchema)]
struct GraphSetResult {
    graph: String,
    state_count: usize,
    transition_count: usize,
}

fn graph_set(cx: &mut EditContext, input: GraphSetInput) -> Result<GraphSetResult> {
    check_new_id("/graph", &input.graph)?;
    let has_inline = input.parameters.is_some()
        || input.initial_state.is_some()
        || input.states.is_some()
        || input.transitions.is_some()
        || input.foot_lock.is_some();
    let definition: AnimGraph = if let Some(def) = input.definition {
        if has_inline {
            return Err(Error::new(
                Code::InputInvalid,
                "/definition",
                "pass either `definition` or inline graph fields, not both",
            ));
        }
        def
    } else if let Some(initial_state) = input.initial_state {
        AnimGraph {
            parameters: input.parameters.unwrap_or_default(),
            initial_state,
            states: input.states.unwrap_or_default(),
            transitions: input.transitions.unwrap_or_default(),
            foot_lock: input.foot_lock,
        }
    } else {
        return Err(Error::new(
            Code::InputInvalid,
            "/definition",
            "missing animation graph definition",
        ));
    };

    let scene = cx.scene_mut();
    validate_graph_against_scene(scene, &definition)?;
    let state_count = definition.states.len();
    let transition_count = definition.transitions.len();
    scene.anim_graphs.insert(input.graph.clone(), definition);
    Ok(GraphSetResult {
        graph: input.graph,
        state_count,
        transition_count,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EventSetInput {
    /// Existing action ID.
    action: String,
    /// Event name (e.g. `contact.L`).
    name: String,
    /// Interval start time in seconds.
    from: f64,
    /// Interval end time in seconds (`>= from`).
    to: f64,
}

#[derive(Serialize, JsonSchema)]
struct EventSetResult {
    action: String,
    name: String,
    from: f64,
    to: f64,
    event_count: usize,
}

fn event_set(cx: &mut EditContext, input: EventSetInput) -> Result<EventSetResult> {
    if input.name.trim().is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/name",
            "event name cannot be empty",
        ));
    }
    if !input.from.is_finite() || !input.to.is_finite() || input.from > input.to {
        return Err(Error::new(
            Code::InputInvalid,
            "/to",
            "event interval must be finite with from <= to",
        ));
    }
    let scene = cx.scene_mut();
    let action = scene.actions.get_mut(&input.action).ok_or_else(|| {
        Error::new(
            Code::AnimActionNotFound,
            "/action",
            format!("there is no action {}", quoted(&input.action)),
        )
    })?;
    action.events.retain(|ev| ev.name != input.name);
    action.events.push(ActionEvent {
        name: input.name.clone(),
        from: input.from,
        to: input.to,
    });
    action.events.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.from.total_cmp(&b.from))
            .then_with(|| a.to.total_cmp(&b.to))
    });
    let event_count = action.events.len();
    Ok(EventSetResult {
        action: input.action,
        name: input.name,
        from: input.from,
        to: input.to,
        event_count,
    })
}

fn default_dt() -> f64 {
    DEFAULT_SIMULATION_DT
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SimulateInput {
    /// Existing rig ID.
    rig: String,
    /// Existing animation graph ID.
    graph: String,
    /// Fixed timestep in seconds. Defaults to `1/60`.
    #[serde(default = "default_dt")]
    dt: f64,
    /// Total simulation duration in seconds.
    duration: f64,
    /// Optional time-varying parameter keyframes (`[{"time": 0, "speed": 1.4}, ...]`).
    #[serde(default)]
    parameters: Vec<BTreeMap<String, f64>>,
}

fn simulate_op(cx: &mut QueryContext, input: SimulateInput) -> Result<SimulateResult> {
    simulate_graph(
        cx.scene()?,
        &input.rig,
        &input.graph,
        input.dt,
        input.duration,
        &input.parameters,
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BakeInput {
    /// Existing rig ID.
    rig: String,
    /// Optional existing animation graph ID (otherwise bakes NLA tracks).
    graph: Option<String>,
    /// Target action ID to create or replace.
    action: String,
    /// Duration to bake in seconds.
    duration: f64,
    /// Fixed timestep in seconds. Defaults to `1/60`.
    #[serde(default = "default_dt")]
    dt: f64,
    /// Optional parameter keyframes (either array directly or `{"parameters": [...]}`).
    #[serde(default)]
    parameters: Vec<BTreeMap<String, f64>>,
}

#[derive(Serialize, JsonSchema)]
struct BakeResult {
    rig: String,
    action: String,
    duration: f64,
    dt: f64,
    step_count: usize,
    channel_count: usize,
}

fn bake_op(cx: &mut EditContext, input: BakeInput) -> Result<BakeResult> {
    check_new_id("/action", &input.action)?;
    if !input.dt.is_finite() || input.dt <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/dt",
            "dt must be finite and > 0",
        ));
    }
    if !input.duration.is_finite() || input.duration < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/duration",
            "duration must be finite and >= 0",
        ));
    }
    let sim = if let Some(graph_id) = &input.graph {
        simulate_graph(
            cx.scene(),
            &input.rig,
            graph_id,
            input.dt,
            input.duration,
            &input.parameters,
        )?
    } else {
        // NLA-only bake path.
        let steps_f = libm::ceil(input.duration / input.dt);
        if !steps_f.is_finite() || steps_f > MAX_SIMULATION_STEPS as f64 {
            return Err(Error::new(
                Code::AnimLimitExceeded,
                "/duration",
                format!("bake requires {steps_f} steps, exceeding maximum {MAX_SIMULATION_STEPS}"),
            ));
        }
        let step_count = (steps_f as usize) + 1;
        let rig_data = cx.scene().rigs.get(&input.rig).ok_or_else(|| {
            Error::new(
                Code::RigNotFound,
                "/rig",
                format!("there is no rig {}", quoted(&input.rig)),
            )
        })?;
        let (compiled, names) = Rig::from_bones(&rig_data.bones)?;
        let mut steps = Vec::with_capacity(step_count);
        for step in 0..step_count {
            let time = (step as f64 * input.dt).min(input.duration);
            let poses = nla::evaluate_nla(cx.scene(), &input.rig, time)?;
            let worlds = compute_world_matrices(rig_data, &compiled, &names, &poses);
            let mut bones = BTreeMap::new();
            for (idx, name) in names.iter().enumerate() {
                let (_, rot, pos) = worlds[idx].to_scale_rotation_translation();
                bones.insert(
                    name.clone(),
                    SimBoneTransform {
                        position: pos.to_array(),
                        rotation: rot.normalize().to_array(),
                    },
                );
            }
            steps.push(SimStep {
                step,
                time,
                state: "nla".into(),
                state_weights: BTreeMap::from([("nla".into(), 1.0)]),
                action_weights: BTreeMap::new(),
                blended_period: 0.0,
                playback_rate: 1.0,
                phase: 0.0,
                root_position: [0.0; 3],
                bones,
                local_poses: poses,
                active_actions: Vec::new(),
            });
        }
        SimulateResult {
            rig: input.rig.clone(),
            graph: "nla".into(),
            dt: input.dt,
            duration: input.duration,
            step_count,
            steps,
        }
    };

    // Build action channels from canonical LOCAL bone poses at exact simulation timestamps.
    let mut channels: BTreeMap<String, Channel> = BTreeMap::new();
    for step in &sim.steps {
        for (bone, pose) in &step.local_poses {
            for axis in 0..3 {
                let key = format!("/rigs/{}/bones/{bone}/translation/{axis}", input.rig);
                channels
                    .entry(key)
                    .or_insert_with(|| Channel {
                        extrapolation: Extrapolation::Hold,
                        keys: Vec::with_capacity(sim.step_count),
                    })
                    .keys
                    .push(Keyframe {
                        time: step.time,
                        value: pose.translation[axis],
                        interpolation: Interpolation::Linear,
                        in_tangent: None,
                        out_tangent: None,
                    });
            }
            for comp in 0..4 {
                let key = format!("/rigs/{}/bones/{bone}/rotation/{comp}", input.rig);
                channels
                    .entry(key)
                    .or_insert_with(|| Channel {
                        extrapolation: Extrapolation::Hold,
                        keys: Vec::with_capacity(sim.step_count),
                    })
                    .keys
                    .push(Keyframe {
                        time: step.time,
                        value: pose.rotation[comp],
                        interpolation: Interpolation::Linear,
                        in_tangent: None,
                        out_tangent: None,
                    });
            }
        }
    }

    // Record contact events mapped across baked duration matching `simulate_graph`'s active_actions.
    let mut events = Vec::new();
    if let Some(graph_id) = &input.graph {
        if let Some(graph) = cx.scene().anim_graphs.get(graph_id) {
            if let Some(fl) = &graph.foot_lock {
                let mut cur_start: BTreeMap<String, f64> = BTreeMap::new();
                let mut prev_time = 0.0_f64;
                for step in &sim.steps {
                    for foot in &fl.feet {
                        let in_contact_weight: f64 = step
                            .active_actions
                            .iter()
                            .filter_map(|(act_id, act_t, w)| {
                                let act = cx.scene().actions.get(act_id)?;
                                active_contact_interval(act, &foot.contact_event, *act_t)
                                    .map(|_| *w)
                            })
                            .sum();
                        let active = in_contact_weight >= 0.5;
                        if active {
                            cur_start
                                .entry(foot.contact_event.clone())
                                .or_insert(step.time);
                        } else if let Some(from) = cur_start.remove(&foot.contact_event) {
                            events.push(ActionEvent {
                                name: foot.contact_event.clone(),
                                from,
                                to: prev_time.max(from),
                            });
                        }
                    }
                    prev_time = step.time;
                }
                for (name, from) in cur_start {
                    events.push(ActionEvent {
                        name,
                        from,
                        to: input.duration,
                    });
                }
            }
        }
    }
    events.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.from.total_cmp(&b.from))
            .then_with(|| a.to.total_cmp(&b.to))
    });

    let channel_count = channels.len();
    let fps = (1.0 / input.dt).clamp(1.0, 240.0);
    cx.scene_mut().actions.insert(
        input.action.clone(),
        Action {
            fps,
            start: 0.0,
            end: input.duration,
            loop_playback: false,
            channels,
            events,
        },
    );

    Ok(BakeResult {
        rig: input.rig,
        action: input.action,
        duration: input.duration,
        dt: input.dt,
        step_count: sim.step_count,
        channel_count,
    })
}

fn default_foot_slide_max() -> f64 {
    DEFAULT_FOOT_SLIDE_MAX
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FootSlideInput {
    /// Existing rig ID.
    rig: String,
    /// Existing action ID.
    action: String,
    /// Comma-separated bone names or JSON array of bone names (e.g. `foot.L,foot.R`).
    feet: FeetArg,
    /// Maximum allowed horizontal foot slide in metres. Defaults to `0.01`.
    #[serde(default = "default_foot_slide_max")]
    max: f64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
enum FeetArg {
    Csv(String),
    List(Vec<String>),
}

impl FeetArg {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::Csv(s) => s
                .split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect(),
            Self::List(v) => v,
        }
    }
}

fn foot_slide_op(cx: &mut QueryContext, input: FootSlideInput) -> Result<FootSlideResult> {
    if !input.max.is_finite() || input.max < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/max",
            "max foot slide threshold must be finite and >= 0",
        ));
    }
    let feet = input.feet.into_vec();
    if feet.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/feet",
            "at least one foot bone name is required",
        ));
    }
    measure_foot_slide(cx.scene()?, &input.rig, &input.action, &feet, input.max)
}
