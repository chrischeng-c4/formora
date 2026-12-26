//! Operations registered by `formora-anim`.
//! See `docs/animation.md`.
use crate::driver::{parse_expression, topological_order};
use crate::eval::sample_scene;
use formora_core::anim::{
    Action, Driver, Extrapolation, Interpolation, Keyframe, MAX_EXPRESSION_CHARS, MAX_FPS,
    MAX_KEYS_PER_CHANNEL, MIN_FPS, check_rotation_mode_conflict, default_fps, resolve_target,
    valid_var_name,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_QUERY_LIMIT: usize = 100;
const MAX_QUERY_LIMIT: usize = 1000;

/// Calls [`Registry::add`] for each animation operation.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || ("scene.create", json!({"id": "cube", "kind": "cube"}));
    let cube_b = || ("scene.create", json!({"id": "target", "kind": "cube"}));
    let action = || {
        (
            "anim.action_create",
            json!({"action": "bob", "fps": 30, "start": 0, "end": 1, "loop": false}),
        )
    };
    let key = || {
        (
            "anim.key_set",
            json!({
                "action": "bob",
                "target": "/entities/cube/translation/2",
                "keys": [
                    {"time": 0, "value": 0, "interpolation": "linear"},
                    {"time": 1, "value": 10}
                ]
            }),
        )
    };
    let driver = || {
        (
            "anim.driver_set",
            json!({
                "target": "/entities/target/translation/0",
                "expression": "clamp(a*2, 0, 5)",
                "variables": {"a": "/entities/cube/translation/0"}
            }),
        )
    };

    for operation in [
        Operation::edit(
            "anim.action_create",
            "Create an animation action with fps, time range and loop flag",
            action_create,
        )
        .example(json!({"action": "bob", "fps": 30, "start": 0, "end": 1, "loop": true})),
        Operation::edit(
            "anim.key_set",
            "Add or overwrite keyframes on an action channel",
            key_set,
        )
        .example_after(
            [cube(), action()],
            json!({
                "action": "bob",
                "target": "/entities/cube/translation/2",
                "keys": [
                    {"time": 0, "value": 0, "interpolation": "linear"},
                    {"time": 1, "value": 10}
                ]
            }),
        ),
        Operation::edit(
            "anim.key_remove",
            "Remove keyframes in a time range from an action channel",
            key_remove,
        )
        .example_after(
            [cube(), action(), key()],
            json!({
                "action": "bob",
                "target": "/entities/cube/translation/2",
                "from": 0.5,
                "to": 1.0
            }),
        ),
        Operation::query(
            "anim.query",
            "List animation actions, channels, keyframes and drivers with paging",
            query,
        )
        .example_after(
            [cube(), action(), key()],
            json!({"action": "bob", "limit": 100}),
        ),
        Operation::query(
            "anim.sample",
            "Evaluate action channels and drivers at a time in seconds without editing the project",
            sample,
        )
        .example_after(
            [cube(), action(), key()],
            json!({"action": "bob", "time": 0.25}),
        ),
        Operation::edit(
            "anim.driver_set",
            "Create or replace a safe expression driver on a numeric property",
            driver_set,
        )
        .example_after(
            [cube(), cube_b()],
            json!({
                "target": "/entities/target/translation/0",
                "expression": "clamp(a*2, 0, 5)",
                "variables": {"a": "/entities/cube/translation/0"}
            }),
        ),
        Operation::edit(
            "anim.driver_remove",
            "Remove a property driver by target pointer",
            driver_remove,
        )
        .example_after(
            [cube(), cube_b(), driver()],
            json!({"target": "/entities/target/translation/0"}),
        ),
    ] {
        registry.add(operation)?;
    }
    crate::shapekey::register(registry)?;
    crate::rig::register(registry)?;
    crate::constraints::register(registry)?;
    crate::blending::register(registry)?;
    crate::retarget::register(registry)?;
    crate::gait_op::register(registry)?;
    Ok(())
}

// ---- anim.action_create ----

fn zero() -> f64 {
    0.0
}

fn one() -> f64 {
    1.0
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ActionCreateInput {
    /// The new action ID: 1 to 128 of A-Z a-z 0-9 _ -.
    #[schemars(length(min = 1, max = 128))]
    action: String,
    /// Frames per second for display, baking and export (1 to 240). The default is 30.
    #[serde(default = "default_fps")]
    #[schemars(range(min = 1, max = 240))]
    fps: f64,
    /// Start time in seconds. The default is 0.
    #[serde(default = "zero")]
    start: f64,
    /// End time in seconds, at least start. The default is 1.
    #[serde(default = "one")]
    end: f64,
    /// Whether playback loops from end back to start. The default is false.
    #[serde(rename = "loop", default)]
    loop_playback: bool,
}

#[derive(Serialize, JsonSchema)]
struct ActionResult {
    /// The action ID.
    action: String,
}

fn action_create(cx: &mut EditContext, input: ActionCreateInput) -> Result<ActionResult> {
    check_new_id("/action", &input.action)?;
    if !input.fps.is_finite() || !(MIN_FPS..=MAX_FPS).contains(&input.fps) {
        return Err(Error::new(
            Code::InputInvalid,
            "/fps",
            format!("fps must be finite and between {MIN_FPS} and {MAX_FPS}"),
        ));
    }
    if !input.start.is_finite() || !input.end.is_finite() || input.start > input.end {
        return Err(Error::new(
            Code::InputInvalid,
            "/end",
            "start and end must be finite with start <= end",
        ));
    }
    let scene = cx.scene_mut();
    if scene.actions.contains_key(&input.action) {
        return Err(Error::new(
            Code::AnimActionExists,
            "/action",
            format!("action {} already exists", quoted(&input.action)),
        ));
    }
    scene.actions.insert(
        input.action.clone(),
        Action {
            fps: input.fps,
            start: input.start,
            end: input.end,
            loop_playback: input.loop_playback,
            channels: BTreeMap::new(),
            events: Vec::new(),
        },
    );
    Ok(ActionResult {
        action: input.action,
    })
}

// ---- anim.key_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeySetInput {
    /// Existing action ID.
    action: String,
    /// Canonical JSON Pointer to a numeric entity, light, camera or material property.
    target: String,
    /// One or more keyframes to add or overwrite at exact matching times.
    #[schemars(length(min = 1))]
    keys: Vec<Keyframe>,
    /// Extrapolation mode outside the keyframe time range (hold, cycle, cycle_offset).
    extrapolation: Option<Extrapolation>,
}

#[derive(Serialize, JsonSchema)]
struct KeySetResult {
    /// The action ID.
    action: String,
    /// The canonical target pointer.
    target: String,
    /// Total keyframes on the channel after the update.
    key_count: usize,
}

fn key_set(cx: &mut EditContext, input: KeySetInput) -> Result<KeySetResult> {
    let scene = cx.scene_mut();
    if !scene.actions.contains_key(&input.action) {
        return Err(Error::new(
            Code::AnimActionNotFound,
            "/action",
            format!("there is no action {}", quoted(&input.action)),
        )
        .hint("create it with anim.action_create"));
    }
    let target = resolve_target(scene, "/target", &input.target)?;
    let canonical = target.pointer();
    for (i, key) in input.keys.iter().enumerate() {
        if !key.time.is_finite() || !key.value.is_finite() {
            return Err(Error::new(
                Code::AnimValueNotFinite,
                format!("/keys/{i}"),
                "keyframe time and value must be finite",
            ));
        }
        for (field, handle) in [
            ("in_tangent", key.in_tangent),
            ("out_tangent", key.out_tangent),
        ] {
            if let Some(h) = handle {
                if !h[0].is_finite() || !h[1].is_finite() {
                    return Err(Error::new(
                        Code::AnimValueNotFinite,
                        format!("/keys/{i}/{field}"),
                        "tangent values must be finite",
                    ));
                }
            }
        }
    }

    let action = scene.actions.get_mut(&input.action).expect("checked above");
    check_rotation_mode_conflict(
        &input.action,
        action.channels.keys().map(String::as_str),
        &target,
        "/target",
    )?;
    let channel = action.channels.entry(canonical.clone()).or_default();
    if let Some(extrapolation) = input.extrapolation {
        channel.extrapolation = extrapolation;
    }
    // Use bit-exact ordered merge via map keyed by normalized time (treat -0.0 as 0.0).
    let mut by_time: BTreeMap<u64, Keyframe> = BTreeMap::new();
    let time_key = |t: f64| {
        if t == 0.0 {
            0.0_f64.to_bits()
        } else {
            t.to_bits()
        }
    };
    for existing in channel.keys.drain(..) {
        by_time.insert(time_key(existing.time), existing);
    }
    for new_key in input.keys {
        let norm_time = if new_key.time == 0.0 {
            0.0
        } else {
            new_key.time
        };
        let mut stored = new_key;
        stored.time = norm_time;
        by_time.insert(time_key(norm_time), stored);
    }
    if by_time.len() > MAX_KEYS_PER_CHANNEL {
        return Err(Error::new(
            Code::AnimLimitExceeded,
            "/keys",
            format!(
                "channel {} has {} keys, exceeding limit of {MAX_KEYS_PER_CHANNEL}",
                quoted(&canonical),
                by_time.len()
            ),
        ));
    }
    let mut merged: Vec<Keyframe> = by_time.into_values().collect();
    merged.sort_by(|a, b| a.time.total_cmp(&b.time));
    let key_count = merged.len();
    channel.keys = merged;
    Ok(KeySetResult {
        action: input.action,
        target: canonical,
        key_count,
    })
}

// ---- anim.key_remove ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeyRemoveInput {
    /// Existing action ID.
    action: String,
    /// Target JSON Pointer of the channel.
    target: String,
    /// Inclusive range start time in seconds.
    from: f64,
    /// Inclusive range end time in seconds (`>= from`).
    to: f64,
}

#[derive(Serialize, JsonSchema)]
struct KeyRemoveResult {
    /// The action ID.
    action: String,
    /// The canonical target pointer.
    target: String,
    /// Number of removed keyframes.
    removed: usize,
}

fn key_remove(cx: &mut EditContext, input: KeyRemoveInput) -> Result<KeyRemoveResult> {
    if !input.from.is_finite() || !input.to.is_finite() || input.from > input.to {
        return Err(Error::new(
            Code::InputInvalid,
            "/to",
            "from and to must be finite with from <= to",
        ));
    }
    let scene = cx.scene_mut();
    if !scene.actions.contains_key(&input.action) {
        return Err(Error::new(
            Code::AnimActionNotFound,
            "/action",
            format!("there is no action {}", quoted(&input.action)),
        ));
    }
    let target = resolve_target(scene, "/target", &input.target)?;
    let canonical = target.pointer();
    let action = scene.actions.get_mut(&input.action).expect("checked above");
    let mut removed = 0;
    if let Some(channel) = action.channels.get_mut(&canonical) {
        let before = channel.keys.len();
        channel
            .keys
            .retain(|k| !(k.time >= input.from && k.time <= input.to));
        removed = before - channel.keys.len();
        if channel.keys.is_empty() {
            action.channels.remove(&canonical);
        }
    }
    Ok(KeyRemoveResult {
        action: input.action,
        target: canonical,
        removed,
    })
}

// ---- anim.query ----

fn default_limit() -> usize {
    DEFAULT_QUERY_LIMIT
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryInput {
    /// Filter to a single action ID.
    action: Option<String>,
    /// Filter to a single target JSON Pointer.
    target: Option<String>,
    /// Maximum keyframe rows per page (1 to 1000). The default is 100.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 1000))]
    limit: usize,
    /// Zero-based keyframe offset when paginating. The default is 0.
    #[serde(default)]
    offset: usize,
    /// Cursor returned by a previous page (`REVISION:OFFSET`). Overrides offset.
    cursor: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct ActionSummary {
    action: String,
    fps: f64,
    start: f64,
    end: f64,
    #[serde(rename = "loop")]
    loop_playback: bool,
    channels: Vec<ChannelSummary>,
}

#[derive(Serialize, JsonSchema)]
struct ChannelSummary {
    target: String,
    extrapolation: Extrapolation,
    key_count: usize,
}

#[derive(Serialize, JsonSchema)]
struct KeyRow {
    action: String,
    target: String,
    time: f64,
    value: f64,
    interpolation: Interpolation,
    #[serde(skip_serializing_if = "Option::is_none")]
    in_tangent: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    out_tangent: Option<[f64; 2]>,
}

#[derive(Serialize, JsonSchema)]
struct DriverRow {
    target: String,
    expression: String,
    variables: BTreeMap<String, String>,
}

#[derive(Serialize, JsonSchema)]
struct QueryResult {
    /// Matching actions and their channel summaries in deterministic ID order.
    actions: Vec<ActionSummary>,
    /// Matching drivers in deterministic target order.
    drivers: Vec<DriverRow>,
    /// Keyframes for this page.
    keys: Vec<KeyRow>,
    /// Total matching keyframes across all pages.
    total: usize,
    /// Cursor for the next page, or null after the last page.
    next_cursor: Option<String>,
}

fn query(cx: &mut QueryContext, input: QueryInput) -> Result<QueryResult> {
    if !(1..=MAX_QUERY_LIMIT).contains(&input.limit) {
        return Err(Error::new(
            Code::InputInvalid,
            "/limit",
            format!("limit must be between 1 and {MAX_QUERY_LIMIT}"),
        ));
    }
    let scene = cx.scene()?;
    let start_offset = if let Some(cursor) = &input.cursor {
        let Some((rev_s, off_s)) = cursor.split_once(':') else {
            return Err(Error::new(
                Code::InputInvalid,
                "/cursor",
                format!("{} is not a cursor", quoted(cursor)),
            ));
        };
        let (Ok(rev), Ok(off)) = (rev_s.parse::<u64>(), off_s.parse::<usize>()) else {
            return Err(Error::new(
                Code::InputInvalid,
                "/cursor",
                format!("{} is not a cursor", quoted(cursor)),
            ));
        };
        if rev != scene.revision {
            return Err(Error::new(
                Code::RevisionConflict,
                "/cursor",
                format!("cursor is of revision {rev}, not {}", scene.revision),
            ));
        }
        off
    } else {
        input.offset
    };

    if let Some(action_id) = &input.action {
        if !scene.actions.contains_key(action_id) {
            return Err(Error::new(
                Code::AnimActionNotFound,
                "/action",
                format!("there is no action {}", quoted(action_id)),
            ));
        }
    }

    let mut actions = Vec::new();
    let mut all_keys = Vec::new();
    for (action_id, action) in &scene.actions {
        if input.action.as_deref().is_some_and(|a| a != action_id) {
            continue;
        }
        let mut channels = Vec::new();
        for (target_ptr, channel) in &action.channels {
            if input.target.as_deref().is_some_and(|t| t != target_ptr) {
                continue;
            }
            channels.push(ChannelSummary {
                target: target_ptr.clone(),
                extrapolation: channel.extrapolation,
                key_count: channel.keys.len(),
            });
            for k in &channel.keys {
                all_keys.push(KeyRow {
                    action: action_id.clone(),
                    target: target_ptr.clone(),
                    time: k.time,
                    value: k.value,
                    interpolation: k.interpolation,
                    in_tangent: k.in_tangent,
                    out_tangent: k.out_tangent,
                });
            }
        }
        actions.push(ActionSummary {
            action: action_id.clone(),
            fps: action.fps,
            start: action.start,
            end: action.end,
            loop_playback: action.loop_playback,
            channels,
        });
    }

    let drivers: Vec<DriverRow> = scene
        .drivers
        .iter()
        .filter(|(target_ptr, _)| input.target.as_deref().is_none_or(|t| t == *target_ptr))
        .map(|(target_ptr, driver)| DriverRow {
            target: target_ptr.clone(),
            expression: driver.expression.clone(),
            variables: driver.variables.clone(),
        })
        .collect();

    let total = all_keys.len();
    let start = start_offset.min(total);
    let end = start.saturating_add(input.limit).min(total);
    let keys = all_keys.into_iter().skip(start).take(end - start).collect();
    let next_cursor = (end < total).then(|| format!("{}:{end}", scene.revision));

    Ok(QueryResult {
        actions,
        drivers,
        keys,
        total,
        next_cursor,
    })
}

// ---- anim.sample ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SampleInput {
    /// Optional action ID to evaluate before drivers.
    action: Option<String>,
    /// Evaluation time in seconds (finite `f64`).
    time: f64,
}

#[derive(Serialize, JsonSchema)]
struct SampleResult {
    /// The action evaluated, or null if only drivers ran.
    action: Option<String>,
    /// Evaluation time in seconds.
    time: f64,
    /// Sampled property values keyed by canonical JSON Pointer.
    values: BTreeMap<String, f64>,
    /// World-space head positions `[x, y, z]` per rig and bone when the scene contains rigs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    bone_world_positions: BTreeMap<String, BTreeMap<String, [f64; 3]>>,
}

fn sample(cx: &mut QueryContext, input: SampleInput) -> Result<SampleResult> {
    let scene = cx.scene()?;
    let values = sample_scene(scene, input.action.as_deref(), input.time)?;
    let mut bone_world_positions: BTreeMap<String, BTreeMap<String, [f64; 3]>> = BTreeMap::new();
    for (rig_id, rig_data) in &scene.rigs {
        if rig_data.bones.is_empty() {
            continue;
        }
        let Ok((compiled, names)) = formora_core::motion::Rig::from_bones(&rig_data.bones) else {
            continue;
        };
        let mut local_deltas = Vec::with_capacity(names.len());
        for bone in &names {
            let mut pose = rig_data.pose.get(bone).cloned().unwrap_or_default();
            for axis in 0..3 {
                if let Some(&v) =
                    values.get(&format!("/rigs/{rig_id}/bones/{bone}/translation/{axis}"))
                {
                    pose.translation[axis] = v;
                }
                if let Some(&v) = values.get(&format!("/rigs/{rig_id}/bones/{bone}/scale/{axis}")) {
                    pose.scale[axis] = v;
                }
            }
            let has_quat = (0..4)
                .any(|c| values.contains_key(&format!("/rigs/{rig_id}/bones/{bone}/rotation/{c}")));
            if has_quat {
                for comp in 0..4 {
                    if let Some(&v) =
                        values.get(&format!("/rigs/{rig_id}/bones/{bone}/rotation/{comp}"))
                    {
                        pose.rotation[comp] = v;
                    }
                }
            } else {
                let has_euler = (0..3).any(|a| {
                    values.contains_key(&format!(
                        "/rigs/{rig_id}/bones/{bone}/rotation_euler_degrees/{a}"
                    ))
                });
                if has_euler {
                    let mut deg = [0.0_f64; 3];
                    for (axis, d) in deg.iter_mut().enumerate() {
                        if let Some(&v) = values.get(&format!(
                            "/rigs/{rig_id}/bones/{bone}/rotation_euler_degrees/{axis}"
                        )) {
                            *d = v;
                        }
                    }
                    pose.rotation = formora_core::motion::euler_degrees_to_quat(deg).to_array();
                }
            }
            let q = glam::DQuat::from_array(pose.rotation);
            let q = if q.length_squared() > 0.0 {
                q.normalize()
            } else {
                glam::DQuat::IDENTITY
            };
            local_deltas.push(glam::DMat4::from_scale_rotation_translation(
                glam::DVec3::from_array(pose.scale),
                q,
                glam::DVec3::from_array(pose.translation),
            ));
        }
        if let Ok(worlds) = compiled.posed_world_matrices_f64(&local_deltas) {
            let mut rig_map = BTreeMap::new();
            for (idx, bone) in names.iter().enumerate() {
                rig_map.insert(bone.clone(), worlds[idx].w_axis.truncate().to_array());
            }
            bone_world_positions.insert(rig_id.clone(), rig_map);
        }
    }
    Ok(SampleResult {
        action: input.action,
        time: input.time,
        values,
        bone_world_positions,
    })
}

// ---- anim.driver_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DriverSetInput {
    /// Canonical JSON Pointer of the driven numeric property.
    target: String,
    /// Safe expression (max 1024 chars, depth 32): + - * / ( ) min max abs clamp sin cos.
    expression: String,
    /// Named variable bindings mapping identifier to numeric property JSON Pointer.
    #[serde(default)]
    variables: BTreeMap<String, String>,
}

#[derive(Serialize, JsonSchema)]
struct DriverResult {
    /// The canonical driven target pointer.
    target: String,
}

fn driver_set(cx: &mut EditContext, input: DriverSetInput) -> Result<DriverResult> {
    let scene = cx.scene_mut();
    let target = resolve_target(scene, "/target", &input.target)?;
    let canonical = target.pointer();
    if input.expression.chars().count() > MAX_EXPRESSION_CHARS {
        return Err(parse_expression(&input.expression, "/expression", None).unwrap_err());
    }
    let mut resolved_vars = BTreeMap::new();
    for (name, var_ptr) in &input.variables {
        if !valid_var_name(name) {
            return Err(Error::new(
                Code::InputInvalid,
                "/variables",
                format!("invalid driver variable name {}", quoted(name)),
            )
            .hint("use an identifier matching [A-Za-z_][A-Za-z0-9_]*"));
        }
        let var_target = resolve_target(scene, &format!("/variables/{name}"), var_ptr)?;
        resolved_vars.insert(name.clone(), var_target.pointer());
    }
    let allowed: BTreeSet<String> = resolved_vars.keys().cloned().collect();
    let _ = parse_expression(&input.expression, "/expression", Some(&allowed))?;

    let mut candidate = scene.drivers.clone();
    candidate.insert(
        canonical.clone(),
        Driver {
            expression: input.expression,
            variables: resolved_vars,
        },
    );
    let _ = topological_order(&candidate)?;
    scene.drivers = candidate;
    Ok(DriverResult { target: canonical })
}

// ---- anim.driver_remove ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DriverRemoveInput {
    /// Target JSON Pointer of the driver to remove.
    target: String,
}

fn driver_remove(cx: &mut EditContext, input: DriverRemoveInput) -> Result<DriverResult> {
    let scene = cx.scene_mut();
    if scene.drivers.remove(&input.target).is_none() {
        return Err(Error::new(
            Code::AnimTargetNotFound,
            "/target",
            format!("no driver exists on {}", quoted(&input.target)),
        ));
    }
    Ok(DriverResult {
        target: input.target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::operation::Project;
    use formora_core::scene::Scene;

    fn reg() -> Registry {
        let mut r = Registry::new();
        formora_core::operations::register(&mut r).unwrap();
        register(&mut r).unwrap();
        r
    }

    fn run(r: &Registry, scene: &Scene, op: &str, input: serde_json::Value) -> Scene {
        r.run(op, input, Some(Project::of(scene)))
            .unwrap()
            .scene
            .unwrap()
    }

    fn err(r: &Registry, scene: &Scene, op: &str, input: serde_json::Value) -> Code {
        r.run(op, input, Some(Project::of(scene))).unwrap_err().code
    }

    #[test]
    fn operation_validation_and_pagination_paths() {
        let r = reg();
        let mut s = Scene::default();
        s = run(
            &r,
            &s,
            "scene.create",
            json!({"id": "cube", "kind": "cube"}),
        );
        assert_eq!(
            err(
                &r,
                &s,
                "anim.action_create",
                json!({"action": "a", "fps": 0})
            ),
            Code::InputInvalid
        );
        assert_eq!(
            err(
                &r,
                &s,
                "anim.action_create",
                json!({"action": "a", "start": 2, "end": 1})
            ),
            Code::InputInvalid
        );
        s = run(
            &r,
            &s,
            "anim.action_create",
            json!({"action": "bob", "fps": 30, "start": 0, "end": 1}),
        );
        assert_eq!(
            err(&r, &s, "anim.action_create", json!({"action": "bob"})),
            Code::AnimActionExists
        );
        s = run(
            &r,
            &s,
            "anim.key_set",
            json!({
                "action": "bob",
                "target": "/entities/cube/translation/0",
                "extrapolation": "cycle",
                "keys": [
                    {"time": 1.0, "value": 5.0},
                    {"time": -0.0, "value": 0.0},
                    {"time": 0.0, "value": 1.0}
                ]
            }),
        );
        assert_eq!(
            err(
                &r,
                &s,
                "anim.key_remove",
                json!({"action": "bob", "target": "/entities/cube/translation/0", "from": 2.0, "to": 1.0})
            ),
            Code::InputInvalid
        );
        assert_eq!(
            err(
                &r,
                &s,
                "anim.key_remove",
                json!({"action": "missing", "target": "/entities/cube/translation/0", "from": 0.0, "to": 1.0})
            ),
            Code::AnimActionNotFound
        );
        assert_eq!(
            err(&r, &s, "anim.query", json!({"action": "missing"})),
            Code::AnimActionNotFound
        );
        assert_eq!(
            err(&r, &s, "anim.query", json!({"cursor": "bad"})),
            Code::InputInvalid
        );
        assert_eq!(
            err(&r, &s, "anim.query", json!({"cursor": "a:b"})),
            Code::InputInvalid
        );
        assert_eq!(
            err(&r, &s, "anim.query", json!({"cursor": "999:0"})),
            Code::RevisionConflict
        );
        let page1 = r
            .run(
                "anim.query",
                json!({"action": "bob", "target": "/entities/cube/translation/0", "limit": 1}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .result;
        let cursor = page1["next_cursor"].as_str().unwrap();
        let page2 = r
            .run(
                "anim.query",
                json!({"cursor": cursor, "limit": 1}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .result;
        assert_eq!(page2["keys"].as_array().unwrap().len(), 1);
        assert!(page2["next_cursor"].is_null());

        // Non-matching action/target filter branches.
        let s2 = run(&r, &s, "anim.action_create", json!({"action": "other"}));
        let filtered = r
            .run(
                "anim.query",
                json!({"action": "bob", "target": "/entities/cube/translation/1"}),
                Some(Project::of(&s2)),
            )
            .unwrap()
            .result;
        assert_eq!(filtered["total"], 0);

        // Expression length limit and missing driver removal.
        assert_eq!(
            err(
                &r,
                &s,
                "anim.driver_set",
                json!({
                    "target": "/entities/cube/translation/0",
                    "expression": "1+".repeat(600),
                    "variables": {}
                })
            ),
            Code::AnimExpressionInvalid
        );
        assert_eq!(
            err(
                &r,
                &s,
                "anim.driver_remove",
                json!({"target": "/entities/cube/translation/0"})
            ),
            Code::AnimTargetNotFound
        );
        // Non-finite key / tangent and invalid limit/range rejected by Registry.
        assert_eq!(
            err(&r, &s, "anim.query", json!({"limit": 0})),
            Code::InputInvalid
        );
        assert_eq!(
            err(&r, &s, "anim.query", json!({"limit": 1001})),
            Code::InputInvalid
        );
        let removed_empty = r
            .run(
                "anim.key_remove",
                json!({"action": "bob", "target": "/entities/cube/translation/1", "from": 0.0, "to": 1.0}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .result;
        assert_eq!(removed_empty["removed"], 0);
        let removed_all = r
            .run(
                "anim.key_remove",
                json!({"action": "bob", "target": "/entities/cube/translation/0", "from": 0.0, "to": 1.0}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .result;
        assert_eq!(removed_all["removed"], 2);
        // Driver set & remove round-trip.
        let s = run(
            &r,
            &s,
            "anim.driver_set",
            json!({
                "target": "/entities/cube/translation/1",
                "expression": "a * 2",
                "variables": {"a": "/entities/cube/translation/0"}
            }),
        );
        let queried_drv = r
            .run(
                "anim.query",
                json!({"target": "/entities/cube/translation/1"}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .result;
        assert_eq!(queried_drv["drivers"].as_array().unwrap().len(), 1);
        let s = run(
            &r,
            &s,
            "anim.driver_remove",
            json!({"target": "/entities/cube/translation/1"}),
        );
        assert!(s.drivers.is_empty());

        for bad_var in ["", "123bad", "a/b", "a+b"] {
            assert_eq!(
                err(
                    &r,
                    &s,
                    "anim.driver_set",
                    json!({
                        "target": "/entities/cube/translation/1",
                        "expression": "1",
                        "variables": {bad_var: "/entities/cube/translation/0"}
                    })
                ),
                Code::InputInvalid,
                "expected InputInvalid for var {bad_var:?}"
            );
        }
    }
}
