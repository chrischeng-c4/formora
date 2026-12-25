//! The four `game.*` and `play.*` operations registered once. See `docs/game.md`.
use crate::replay::{load_input_log, load_replay, write_replay};
use crate::runtime::{ReplayResult, RunSummary, Runtime, StateQueryResult, verify_replay};
use formora_core::error::{Code, Error, quoted};
use formora_core::game::{
    DEFAULT_TICK_RATE, EndCondition, GameValue, MAX_END_CONDITIONS, MAX_GAME_VARIABLES, MAX_TICKS,
    MAX_VALUE, RandomComponent, VelocityComponent,
};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

fn default_tick_rate() -> u32 {
    DEFAULT_TICK_RATE
}

fn default_limit() -> usize {
    100
}

/// Registers `game.set_component`, `play.run`, `play.state`, and `play.replay`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || ("scene.create", json!({"id": "crate", "kind": "cube"}));
    for operation in [
        Operation::edit(
            "game.set_component",
            "Set or remove an entity game component (velocity, random) or rule (variable, end_condition)",
            set_component,
        )
        .example_after(
            [cube()],
            json!({
                "entity": "crate",
                "component": "velocity",
                "value": {"linear": [1.5, 0.0, 0.0]}
            }),
        ),
        Operation::external(
            "play.run",
            "Run fixed ticks without modifying the project and optionally record a replay file",
            play_run,
        )
        .example_after([cube()], json!({"ticks": 60, "seed": 7})),
        Operation::query(
            "play.state",
            "Query entities and game variables at a given tick with filtering and pagination",
            play_state,
        )
        .example_after([cube()], json!({"at_tick": 120, "seed": 7, "entity": "crate"})),
        Operation::query(
            "play.replay",
            "Replay a recorded file and verify every 60-tick checkpoint hash",
            play_replay,
        )
        .example_after([cube()], json!({"replay": "game/empty.replay.json"})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- game.set_component ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetComponentInput {
    /// Target entity ID. Required for velocity and random; optional for variable; omitted for end_condition.
    entity: Option<String>,
    /// Component or rule name: velocity, random, variable, or end_condition.
    component: String,
    /// Component or rule value. Pass null (or remove: true) to remove it.
    value: Option<Value>,
    /// Optional rule/variable name when not embedded inside value.
    name: Option<String>,
    /// True removes the component or rule.
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct SetComponentOutput {
    /// Component or rule name that was modified.
    component: String,
    /// Target entity ID, when scoped to an entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    entity: Option<String>,
    /// Variable or end condition name, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// True if the component or rule was removed.
    removed: bool,
}

fn require_entity_field(cx: &EditContext, entity: &Option<String>) -> Result<String> {
    let Some(id) = entity else {
        return Err(Error::new(
            Code::InputInvalid,
            "/entity",
            "this component requires an entity ID",
        ));
    };
    if !cx.scene().entities.contains_key(id) {
        return Err(Error::new(
            Code::EntityNotFound,
            "/entity",
            format!("entity {} does not exist", quoted(id)),
        ));
    }
    Ok(id.clone())
}

fn cleanup_entity_components(cx: &mut EditContext, entity_id: &str) {
    let empty = cx
        .scene()
        .game
        .components
        .get(entity_id)
        .is_some_and(|c| c.is_empty());
    if empty {
        cx.scene_mut().game.components.remove(entity_id);
    }
}

fn set_component(cx: &mut EditContext, input: SetComponentInput) -> Result<SetComponentOutput> {
    let removing = input.remove || input.value.is_none();
    match input.component.as_str() {
        "velocity" => {
            let entity_id = require_entity_field(cx, &input.entity)?;
            if removing {
                if let Some(comps) = cx.scene_mut().game.components.get_mut(&entity_id) {
                    comps.velocity = None;
                }
                cleanup_entity_components(cx, &entity_id);
            } else {
                let raw = input.value.expect("checked above");
                let mut vel: VelocityComponent = serde_json::from_value(raw).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!("invalid velocity component: {e}"),
                    )
                })?;
                if !vel
                    .linear
                    .iter()
                    .chain(&vel.angular)
                    .all(|c| c.is_finite() && c.abs() <= MAX_VALUE)
                {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!("velocity components must be finite and within +-{MAX_VALUE}"),
                    ));
                }
                vel.normalize();
                cx.scene_mut()
                    .game
                    .components
                    .entry(entity_id.clone())
                    .or_default()
                    .velocity = Some(vel);
            }
            Ok(SetComponentOutput {
                component: input.component,
                entity: Some(entity_id),
                name: None,
                removed: removing,
            })
        }
        "random" => {
            let entity_id = require_entity_field(cx, &input.entity)?;
            if removing {
                if let Some(comps) = cx.scene_mut().game.components.get_mut(&entity_id) {
                    comps.random = None;
                }
                cleanup_entity_components(cx, &entity_id);
            } else {
                let raw = input.value.expect("checked above");
                let rng: RandomComponent = serde_json::from_value(raw).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!("invalid random component: {e}"),
                    )
                })?;
                check_new_id("/value/stream_id", &rng.stream_id)?;
                if !rng.min.is_finite()
                    || !rng.max.is_finite()
                    || rng.min.abs() > MAX_VALUE
                    || rng.max.abs() > MAX_VALUE
                    || rng.min > rng.max
                {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!("random component requires finite min <= max within +-{MAX_VALUE}"),
                    ));
                }
                if let Some(var) = &rng.variable {
                    check_new_id("/value/variable", var)?;
                }
                cx.scene_mut()
                    .game
                    .components
                    .entry(entity_id.clone())
                    .or_default()
                    .random = Some(rng);
            }
            Ok(SetComponentOutput {
                component: input.component,
                entity: Some(entity_id),
                name: None,
                removed: removing,
            })
        }
        "variable" => {
            let entity_id = if input.entity.is_some() {
                Some(require_entity_field(cx, &input.entity)?)
            } else {
                None
            };
            let (var_name, var_val) = if removing {
                let name = input.name.ok_or_else(|| {
                    Error::new(
                        Code::InputInvalid,
                        "/name",
                        "removing a variable requires name",
                    )
                })?;
                (name, None)
            } else {
                let raw = input.value.expect("checked above");
                if let Some(name) = input.name {
                    let val = GameValue::from_json(&raw)
                        .map_err(|m| Error::new(Code::InputInvalid, "/value", m))?;
                    (name, Some(val))
                } else {
                    let obj = raw.as_object().ok_or_else(|| {
                        Error::new(
                            Code::InputInvalid,
                            "/name",
                            "provide name or value object {\"name\": ..., \"value\": ...}",
                        )
                    })?;
                    let name = obj
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            Error::new(
                                Code::InputInvalid,
                                "/value/name",
                                "variable object requires string field name",
                            )
                        })?
                        .to_owned();
                    let val_raw = obj.get("value").ok_or_else(|| {
                        Error::new(
                            Code::InputInvalid,
                            "/value/value",
                            "variable object requires field value",
                        )
                    })?;
                    let val = GameValue::from_json(val_raw)
                        .map_err(|m| Error::new(Code::InputInvalid, "/value/value", m))?;
                    (name, Some(val))
                }
            };
            check_new_id("/name", &var_name)?;
            match (&entity_id, var_val) {
                (Some(eid), Some(val)) => {
                    let exists = cx
                        .scene()
                        .game
                        .components
                        .get(eid)
                        .is_some_and(|c| c.variables.contains_key(&var_name));
                    let count = cx
                        .scene()
                        .game
                        .components
                        .get(eid)
                        .map_or(0, |c| c.variables.len());
                    if !exists && count >= MAX_GAME_VARIABLES {
                        return Err(Error::new(
                            Code::LimitExceeded,
                            "/name",
                            format!("entity has at most {MAX_GAME_VARIABLES} game variables"),
                        ));
                    }
                    cx.scene_mut()
                        .game
                        .components
                        .entry(eid.clone())
                        .or_default()
                        .variables
                        .insert(var_name.clone(), val);
                }
                (Some(eid), None) => {
                    if let Some(comps) = cx.scene_mut().game.components.get_mut(eid) {
                        comps.variables.remove(&var_name);
                    }
                    cleanup_entity_components(cx, eid);
                }
                (None, Some(val)) => {
                    let vars = &cx.scene().game.rules.variables;
                    if !vars.contains_key(&var_name) && vars.len() >= MAX_GAME_VARIABLES {
                        return Err(Error::new(
                            Code::LimitExceeded,
                            "/name",
                            format!("at most {MAX_GAME_VARIABLES} global game variables allowed"),
                        ));
                    }
                    cx.scene_mut()
                        .game
                        .rules
                        .variables
                        .insert(var_name.clone(), val);
                }
                (None, None) => {
                    cx.scene_mut().game.rules.variables.remove(&var_name);
                }
            }
            Ok(SetComponentOutput {
                component: input.component,
                entity: entity_id,
                name: Some(var_name),
                removed: removing,
            })
        }
        "end_condition" => {
            if input.entity.is_some() {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/entity",
                    "end_condition is a global game rule; omit entity",
                ));
            }
            let (cond_id, cond) = if removing {
                let id = input.name.ok_or_else(|| {
                    Error::new(
                        Code::InputInvalid,
                        "/name",
                        "removing an end_condition requires name",
                    )
                })?;
                (id, None)
            } else {
                let mut raw = input.value.expect("checked above");
                let id = if let Some(name) = input.name {
                    name
                } else {
                    let obj = raw.as_object_mut().ok_or_else(|| {
                        Error::new(
                            Code::InputInvalid,
                            "/name",
                            "provide name or include id inside value",
                        )
                    })?;
                    obj.remove("id")
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .ok_or_else(|| {
                            Error::new(
                                Code::InputInvalid,
                                "/value/id",
                                "end_condition requires name or value.id",
                            )
                        })?
                };
                if let Some(obj) = raw.as_object_mut() {
                    obj.remove("id");
                }
                let cond: EndCondition = serde_json::from_value(raw).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!("invalid end_condition: {e}"),
                    )
                })?;
                validate_end_condition(cx, &cond)?;
                (id, Some(cond))
            };
            check_new_id("/name", &cond_id)?;
            if let Some(cond) = cond {
                let conds = &cx.scene().game.rules.end_conditions;
                if !conds.contains_key(&cond_id) && conds.len() >= MAX_END_CONDITIONS {
                    return Err(Error::new(
                        Code::LimitExceeded,
                        "/name",
                        format!("at most {MAX_END_CONDITIONS} game end conditions allowed"),
                    ));
                }
                cx.scene_mut()
                    .game
                    .rules
                    .end_conditions
                    .insert(cond_id.clone(), cond);
            } else {
                cx.scene_mut().game.rules.end_conditions.remove(&cond_id);
            }
            Ok(SetComponentOutput {
                component: input.component,
                entity: None,
                name: Some(cond_id),
                removed: removing,
            })
        }
        other => Err(Error::new(
            Code::GameComponentUnknown,
            "/component",
            format!("unknown game component {}", quoted(other)),
        )
        .hint("use velocity, random, variable, or end_condition")),
    }
}

fn validate_end_condition(cx: &EditContext, cond: &EndCondition) -> Result<()> {
    let bad = |path, msg: String| Err(Error::new(Code::InputInvalid, path, msg));
    let check_outcome = |outcome: &str| {
        if outcome.trim().is_empty() {
            bad("/value/outcome", "outcome must not be empty".into())
        } else {
            Ok(())
        }
    };
    let check_threshold = |value: f64| {
        if !value.is_finite() || value.abs() > MAX_VALUE {
            bad(
                "/value/value",
                format!("threshold must be finite and within +-{MAX_VALUE}"),
            )
        } else {
            Ok(())
        }
    };
    match cond {
        EndCondition::MaxTicks { ticks, outcome } => {
            if *ticks > MAX_TICKS {
                return bad(
                    "/value/ticks",
                    format!("ticks {ticks} exceeds limit of {MAX_TICKS}"),
                );
            }
            check_outcome(outcome)
        }
        EndCondition::VariableEquals {
            variable,
            value,
            outcome,
        } => {
            check_new_id("/value/variable", variable)?;
            if !value.is_valid() {
                return bad(
                    "/value/value",
                    format!("value must be finite and within +-{MAX_VALUE}"),
                );
            }
            check_outcome(outcome)
        }
        EndCondition::VariableCompare {
            variable,
            value,
            outcome,
            ..
        } => {
            check_new_id("/value/variable", variable)?;
            check_threshold(*value)?;
            check_outcome(outcome)
        }
        EndCondition::EntityPosition {
            entity,
            value,
            outcome,
            ..
        } => {
            if !cx.scene().entities.contains_key(entity) {
                return Err(Error::new(
                    Code::EntityNotFound,
                    "/value/entity",
                    format!("entity {} does not exist", quoted(entity)),
                ));
            }
            check_threshold(*value)?;
            check_outcome(outcome)
        }
    }
}

// ---- play.run ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlayRunInput {
    /// Number of fixed ticks to run (0..=1,000,000).
    ticks: u64,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to a JSON input log file.
    input_log: Option<String>,
    /// Optional output path for the replay JSON file (must be outside the project folder).
    record: Option<String>,
    /// Allow overwriting an existing replay file. Defaults to false.
    #[serde(default)]
    overwrite: bool,
}

fn play_run(cx: &mut ExternalContext, input: PlayRunInput) -> Result<RunSummary> {
    let scene = cx.scene()?;
    if let Some(record_path) = &input.record {
        if cx.is_in_project(Path::new(record_path)) {
            return Err(Error::new(
                Code::InputInvalid,
                "/record",
                "replay output path must be outside the project folder",
            )
            .hint("choose a path outside --project"));
        }
    }
    let mut runtime = Runtime::from_scene(scene, input.tick_rate, input.seed, input.ticks)?;
    let events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    let checkpoints = runtime.run(input.ticks, &events)?;
    let recorded_to = if let Some(record_path) = &input.record {
        let replay = runtime.to_replay(scene.revision, events, checkpoints.clone());
        write_replay(Path::new(record_path), &replay, input.overwrite)?;
        Some(record_path.clone())
    } else {
        None
    };
    Ok(runtime.summary(input.ticks, checkpoints.len(), recorded_to))
}

// ---- play.state ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlayStateInput {
    /// Completed tick index to inspect (0..=1,000,000).
    at_tick: u64,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to a JSON input log file.
    input_log: Option<String>,
    /// Optional entity ID filter.
    entity: Option<String>,
    /// Pagination offset in sorted entity ID order. Defaults to 0.
    #[serde(default)]
    offset: usize,
    /// Maximum number of entities to return. Defaults to 100.
    #[serde(default = "default_limit")]
    limit: usize,
}

fn play_state(cx: &mut QueryContext, input: PlayStateInput) -> Result<StateQueryResult> {
    let scene = cx.scene()?;
    let mut runtime = Runtime::from_scene(scene, input.tick_rate, input.seed, input.at_tick)?;
    let events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    let _ = runtime.run(input.at_tick, &events)?;
    Ok(runtime.query_state(input.entity.as_deref(), input.offset, input.limit))
}

// ---- play.replay ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlayReplayInput {
    /// Path to the recorded replay JSON file.
    replay: String,
}

fn play_replay(cx: &mut QueryContext, input: PlayReplayInput) -> Result<ReplayResult> {
    let scene = cx.scene()?;
    let replay = load_replay(Path::new(&input.replay))?;
    verify_replay(scene, &replay)
}
