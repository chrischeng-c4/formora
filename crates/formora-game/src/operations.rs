//! The eight `game.*`, `state_machine.*`, `script.*`, and `play.*` operations registered once.
//! See `docs/game.md`.
use crate::events::{EventFsmScriptSystem, GameEvent};
use crate::replay::{load_input_log, load_replay, write_replay};
use crate::runtime::{
    GameOutcome, ReplayResult, RunSummary, Runtime, StateQueryResult, verify_replay_with_assets,
};
use crate::script::{
    ScriptCheckProblem, ScriptCheckResult, check_script_bytes, parse_and_validate_script,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::game::{
    DEFAULT_TICK_RATE, EndCondition, FSM_COMPARE_OPS, GameValue, MAX_END_CONDITIONS,
    MAX_EVENT_PAYLOAD_BYTES, MAX_FSM_STATES, MAX_FSM_TRANSITIONS, MAX_GAME_VARIABLES,
    MAX_SCRIPT_BYTES, MAX_SCRIPT_FUEL, MAX_SCRIPTS, MAX_STATE_MACHINES, MAX_TICKS, MAX_VALUE,
    RandomComponent, ScriptAsset, StateMachine, StateMachineState, StateTransition,
    VelocityComponent,
};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::project::AssetId;
use formora_core::scene::{Scene, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

fn default_tick_rate() -> u32 {
    DEFAULT_TICK_RATE
}

fn default_limit() -> usize {
    100
}

/// Registers game, state machine, script, and play operations.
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
        Operation::edit(
            "state_machine.set",
            "Create or replace a JSON state machine document and optionally bind it to an entity",
            state_machine_set,
        )
        .example_after(
            [cube()],
            json!({
                "id": "door_sm",
                "entity": "crate",
                "initial": "closed",
                "states": [{"name": "closed"}, {"name": "open"}],
                "transitions": [{"from": "closed", "to": "open", "event": "door.open"}]
            }),
        ),
        Operation::edit(
            "script.add",
            "Import a WASM or WAT script as a content-addressed asset and optionally attach it to an entity",
            script_add,
        )
        .example_after(
            [cube()],
            json!({
                "id": "noop",
                "file": "game/noop.wat",
                "entity": "crate"
            }),
        ),
        Operation::query(
            "script.check",
            "Validate a script's syntax, exports, imports, and size without executing it",
            script_check,
        )
        .example_after([cube()], json!({"file": "game/noop.wat"})),
        Operation::external(
            "play.run",
            "Run fixed ticks without modifying the project and optionally record a replay file",
            play_run,
        )
        .example_after([cube()], json!({"ticks": 60, "seed": 7})),
        Operation::query(
            "play.state",
            "Query entities, game variables, and system snapshots at a given tick with filtering and pagination",
            play_state,
        )
        .example_after([cube()], json!({"at_tick": 120, "seed": 7, "entity": "crate"})),
        Operation::query(
            "play.events",
            "Run fixed ticks and list emitted events with optional name/entity filters and pagination",
            play_events,
        )
        .example_after([cube()], json!({"ticks": 60, "seed": 7})),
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

fn load_script_assets(
    scene: &Scene,
    load: impl Fn(&AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut out = BTreeMap::new();
    for (id, meta) in &scene.game.scripts {
        let asset_id: AssetId = meta.asset.parse()?;
        let bytes = load(&asset_id)?;
        out.insert(id.clone(), bytes.to_vec());
    }
    Ok(out)
}

fn read_script_file(path: &Path) -> Result<(Vec<u8>, bool)> {
    let file = std::fs::File::open(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/file",
            format!(
                "cannot open script file {}: {e}",
                quoted(&path.to_string_lossy())
            ),
        )
    })?;
    let mut buf = Vec::new();
    file.take((MAX_SCRIPT_BYTES as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/file",
                format!(
                    "cannot read script file {}: {e}",
                    quoted(&path.to_string_lossy())
                ),
            )
        })?;
    let too_large = buf.len() > MAX_SCRIPT_BYTES;
    Ok((buf, too_large))
}

fn format_from_path(path: &Path) -> &'static str {
    match path.extension().and_then(|s| s.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("wat") => "wat",
        _ => "wasm",
    }
}

// ---- state_machine.set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StateMachineSetInput {
    /// State machine ID.
    id: String,
    /// Optional entity ID to bind this state machine to.
    entity: Option<String>,
    /// Initial state name (must exist in `states`).
    initial: String,
    /// Ordered list of states.
    states: Vec<StateMachineState>,
    /// Ordered list of transitions (first match wins).
    #[serde(default)]
    transitions: Vec<StateTransition>,
}

#[derive(Serialize, JsonSchema)]
struct StateMachineSetOutput {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    entity: Option<String>,
    state_count: usize,
    transition_count: usize,
}

fn state_machine_set(
    cx: &mut EditContext,
    input: StateMachineSetInput,
) -> Result<StateMachineSetOutput> {
    check_new_id("/id", &input.id)?;
    if let Some(eid) = &input.entity {
        if !cx.scene().entities.contains_key(eid) {
            return Err(Error::new(
                Code::EntityNotFound,
                "/entity",
                format!("entity {} does not exist", quoted(eid)),
            ));
        }
    }
    if !cx.scene().game.state_machines.contains_key(&input.id)
        && cx.scene().game.state_machines.len() >= MAX_STATE_MACHINES
    {
        return Err(Error::new(
            Code::LimitExceeded,
            "/id",
            format!("at most {MAX_STATE_MACHINES} state machines allowed"),
        ));
    }
    if input.states.is_empty() || input.states.len() > MAX_FSM_STATES {
        return Err(Error::new(
            Code::InputInvalid,
            "/states",
            format!("state machine must have 1..={MAX_FSM_STATES} states"),
        ));
    }
    if input.transitions.len() > MAX_FSM_TRANSITIONS {
        return Err(Error::new(
            Code::LimitExceeded,
            "/transitions",
            format!("at most {MAX_FSM_TRANSITIONS} transitions allowed"),
        ));
    }
    let mut state_names = BTreeSet::new();
    for (idx, st) in input.states.iter().enumerate() {
        if st.name.trim().is_empty() {
            return Err(Error::new(
                Code::InputInvalid,
                format!("/states/{idx}/name"),
                "state name must not be empty",
            ));
        }
        if !state_names.insert(st.name.as_str()) {
            return Err(Error::new(
                Code::InputInvalid,
                format!("/states/{idx}/name"),
                format!("duplicate state name {}", quoted(&st.name)),
            ));
        }
        if let Some(ev) = &st.on_enter_emit {
            if ev.trim().is_empty() {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("/states/{idx}/on_enter_emit"),
                    "on_enter_emit must not be empty",
                ));
            }
        }
        if let Some(payload) = &st.on_enter_payload {
            let len = serde_json::to_vec(payload).map_or(usize::MAX, |b| b.len());
            if len > MAX_EVENT_PAYLOAD_BYTES {
                return Err(Error::new(
                    Code::LimitExceeded,
                    format!("/states/{idx}/on_enter_payload"),
                    format!("event payload exceeds {MAX_EVENT_PAYLOAD_BYTES} bytes"),
                ));
            }
        }
        if st.on_enter_set_variables.len() > MAX_GAME_VARIABLES {
            return Err(Error::new(
                Code::LimitExceeded,
                format!("/states/{idx}/on_enter_set_variables"),
                format!("at most {MAX_GAME_VARIABLES} variables allowed"),
            ));
        }
        for (k, v) in &st.on_enter_set_variables {
            check_new_id(&format!("/states/{idx}/on_enter_set_variables/{k}"), k)?;
            if !v.is_valid() {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("/states/{idx}/on_enter_set_variables/{k}"),
                    format!("variable value must be finite and within +-{MAX_VALUE}"),
                ));
            }
        }
    }
    if !state_names.contains(input.initial.as_str()) {
        return Err(Error::new(
            Code::StateMachineUnknownState,
            "/initial",
            format!(
                "initial state {} is not defined in states",
                quoted(&input.initial)
            ),
        ));
    }
    for (idx, tr) in input.transitions.iter().enumerate() {
        if !state_names.contains(tr.from.as_str()) {
            return Err(Error::new(
                Code::StateMachineUnknownState,
                format!("/transitions/{idx}/from"),
                format!("unknown source state {}", quoted(&tr.from)),
            ));
        }
        if !state_names.contains(tr.to.as_str()) {
            return Err(Error::new(
                Code::StateMachineUnknownState,
                format!("/transitions/{idx}/to"),
                format!("unknown target state {}", quoted(&tr.to)),
            ));
        }
        if tr.event.is_none() && tr.after_ticks.is_none() && tr.variable.is_none() {
            return Err(Error::new(
                Code::StateMachineInvalidCondition,
                format!("/transitions/{idx}"),
                "transition must specify at least one of event, after_ticks, or variable",
            ));
        }
        if let Some(ev) = &tr.event {
            if ev.trim().is_empty() {
                return Err(Error::new(
                    Code::StateMachineInvalidCondition,
                    format!("/transitions/{idx}/event"),
                    "transition event name must not be empty",
                ));
            }
        }
        if let Some(ticks) = tr.after_ticks {
            if ticks > MAX_TICKS {
                return Err(Error::new(
                    Code::StateMachineInvalidCondition,
                    format!("/transitions/{idx}/after_ticks"),
                    format!("after_ticks {ticks} exceeds limit of {MAX_TICKS}"),
                ));
            }
        }
        if let Some(cond) = &tr.variable {
            if check_new_id("", &cond.name).is_err() {
                return Err(Error::new(
                    Code::StateMachineInvalidCondition,
                    format!("/transitions/{idx}/variable/name"),
                    format!("invalid variable name {}", quoted(&cond.name)),
                ));
            }
            if !FSM_COMPARE_OPS.contains(&cond.op.as_str()) {
                return Err(Error::new(
                    Code::StateMachineInvalidCondition,
                    format!("/transitions/{idx}/variable/op"),
                    format!(
                        "invalid comparison operator {}; expected one of ==, !=, <, <=, >, >=",
                        quoted(&cond.op)
                    ),
                ));
            }
            if !cond.value.is_valid() {
                return Err(Error::new(
                    Code::StateMachineInvalidCondition,
                    format!("/transitions/{idx}/variable/value"),
                    format!("comparison value must be finite and within +-{MAX_VALUE}"),
                ));
            }
            if matches!(cond.op.as_str(), "<" | "<=" | ">" | ">=") && cond.value.as_f64().is_none()
            {
                return Err(Error::new(
                    Code::StateMachineInvalidCondition,
                    format!("/transitions/{idx}/variable/value"),
                    format!("ordered operator {} requires a numeric value", cond.op),
                ));
            }
        }
        if let Some(payload) = &tr.emit_payload {
            let len = serde_json::to_vec(payload).map_or(usize::MAX, |b| b.len());
            if len > MAX_EVENT_PAYLOAD_BYTES {
                return Err(Error::new(
                    Code::LimitExceeded,
                    format!("/transitions/{idx}/emit_payload"),
                    format!("event payload exceeds {MAX_EVENT_PAYLOAD_BYTES} bytes"),
                ));
            }
        }
        if let Some(ev) = &tr.emit {
            if ev.trim().is_empty() {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("/transitions/{idx}/emit"),
                    "transition emit event name must not be empty",
                ));
            }
        }
        if tr.set_variables.len() > MAX_GAME_VARIABLES {
            return Err(Error::new(
                Code::LimitExceeded,
                format!("/transitions/{idx}/set_variables"),
                format!("at most {MAX_GAME_VARIABLES} variables allowed"),
            ));
        }
        for (k, v) in &tr.set_variables {
            check_new_id(&format!("/transitions/{idx}/set_variables/{k}"), k)?;
            if !v.is_valid() {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("/transitions/{idx}/set_variables/{k}"),
                    format!("variable value must be finite and within +-{MAX_VALUE}"),
                ));
            }
        }
    }

    let state_count = input.states.len();
    let transition_count = input.transitions.len();
    let old_entity = cx
        .scene()
        .game
        .state_machines
        .get(&input.id)
        .and_then(|sm| sm.entity.clone());
    if let Some(old_eid) = old_entity {
        if old_eid != *input.entity.as_deref().unwrap_or("") {
            if let Some(comps) = cx.scene_mut().game.components.get_mut(&old_eid) {
                if comps.state_machine.as_deref() == Some(&input.id) {
                    comps.state_machine = None;
                }
            }
            cleanup_entity_components(cx, &old_eid);
        }
    }
    let sm = StateMachine {
        entity: input.entity.clone(),
        initial: input.initial,
        states: input.states,
        transitions: input.transitions,
    };
    cx.scene_mut()
        .game
        .state_machines
        .insert(input.id.clone(), sm);
    if let Some(eid) = &input.entity {
        cx.scene_mut()
            .game
            .components
            .entry(eid.clone())
            .or_default()
            .state_machine = Some(input.id.clone());
    }
    Ok(StateMachineSetOutput {
        id: input.id,
        entity: input.entity,
        state_count,
        transition_count,
    })
}

// ---- script.add ----

fn default_script_fuel() -> u64 {
    formora_core::game::DEFAULT_SCRIPT_FUEL
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScriptAddInput {
    /// Script ID.
    id: String,
    /// Path to a `.wasm` binary or `.wat` text file (<= 4 MiB).
    file: String,
    /// Optional entity ID to attach the script to.
    entity: Option<String>,
    /// Per-call fuel limit (1..=100,000,000). Defaults to 1,000,000.
    #[serde(default = "default_script_fuel")]
    fuel_limit: u64,
}

#[derive(Serialize, JsonSchema)]
struct ScriptAddOutput {
    id: String,
    asset: String,
    size_bytes: usize,
    source_format: String,
    fuel_limit: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    entity: Option<String>,
    imports: Vec<String>,
    exports: Vec<String>,
}

fn script_add(cx: &mut EditContext, input: ScriptAddInput) -> Result<ScriptAddOutput> {
    check_new_id("/id", &input.id)?;
    if input.fuel_limit == 0 || input.fuel_limit > MAX_SCRIPT_FUEL {
        return Err(Error::new(
            Code::InputInvalid,
            "/fuel_limit",
            format!("fuel_limit must be in 1..={MAX_SCRIPT_FUEL}"),
        ));
    }
    if let Some(eid) = &input.entity {
        if !cx.scene().entities.contains_key(eid) {
            return Err(Error::new(
                Code::EntityNotFound,
                "/entity",
                format!("entity {} does not exist", quoted(eid)),
            ));
        }
    }
    if !cx.scene().game.scripts.contains_key(&input.id)
        && cx.scene().game.scripts.len() >= MAX_SCRIPTS
    {
        return Err(Error::new(
            Code::LimitExceeded,
            "/id",
            format!("at most {MAX_SCRIPTS} scripts allowed"),
        ));
    }
    let path = Path::new(&input.file);
    let (bytes, too_large) = read_script_file(path)?;
    if too_large {
        return Err(Error::new(
            Code::ScriptTooLarge,
            "/file",
            format!("script file exceeds limit of {MAX_SCRIPT_BYTES} bytes (4 MiB)"),
        ));
    }
    let format = format_from_path(path);
    let validated = parse_and_validate_script(&bytes, format)?;
    let size_bytes = validated.wasm_bytes.len();
    let asset_id = cx.add_asset(validated.wasm_bytes)?;
    let asset_str = asset_id.to_string();
    let meta = ScriptAsset {
        asset: asset_str.clone(),
        size_bytes,
        source_format: validated.source_format.clone(),
        fuel_limit: input.fuel_limit,
    };
    cx.scene_mut().game.scripts.insert(input.id.clone(), meta);
    if let Some(eid) = &input.entity {
        cx.scene_mut()
            .game
            .components
            .entry(eid.clone())
            .or_default()
            .script = Some(input.id.clone());
    }
    Ok(ScriptAddOutput {
        id: input.id,
        asset: asset_str,
        size_bytes,
        source_format: validated.source_format,
        fuel_limit: input.fuel_limit,
        entity: input.entity,
        imports: validated.imports,
        exports: validated.exports,
    })
}

// ---- script.check ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScriptCheckInput {
    /// Existing script ID stored in the project.
    id: Option<String>,
    /// Local `.wasm` or `.wat` file to validate without importing.
    file: Option<String>,
}

fn script_check(cx: &mut QueryContext, input: ScriptCheckInput) -> Result<ScriptCheckResult> {
    match (input.id, input.file) {
        (Some(id), None) => {
            let scene = cx.scene()?;
            let meta = scene.game.scripts.get(&id).ok_or_else(|| {
                Error::new(
                    Code::InputInvalid,
                    "/id",
                    format!("script {} does not exist", quoted(&id)),
                )
            })?;
            let asset_id: AssetId = meta.asset.parse()?;
            let bytes = cx.asset(&asset_id)?;
            Ok(check_script_bytes(&bytes, "wasm"))
        }
        (None, Some(file_path)) => {
            let path = Path::new(&file_path);
            let (bytes, too_large) = read_script_file(path)?;
            if too_large {
                return Ok(ScriptCheckResult {
                    passed: false,
                    problems: vec![ScriptCheckProblem {
                        code: Code::ScriptTooLarge.as_str().to_owned(),
                        message: format!(
                            "script file exceeds limit of {MAX_SCRIPT_BYTES} bytes (4 MiB)"
                        ),
                        path: Some("/file".to_owned()),
                    }],
                    size_bytes: bytes.len(),
                    imports: Vec::new(),
                    exports: Vec::new(),
                });
            }
            let format = format_from_path(path);
            Ok(check_script_bytes(&bytes, format))
        }
        _ => Err(Error::new(
            Code::InputInvalid,
            "",
            "provide exactly one of id or file",
        )),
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
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    let use_sys = sys.has_active_components() || events.iter().any(|e| e.action == "emit_event");
    let checkpoints = if use_sys {
        sys.run_ticks(&mut runtime, input.ticks, &events)?
    } else {
        runtime.run(input.ticks, &events)?
    };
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
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    let use_sys = sys.has_active_components() || events.iter().any(|e| e.action == "emit_event");
    if use_sys {
        let _ = sys.run_ticks(&mut runtime, input.at_tick, &events)?;
    } else {
        let _ = runtime.run(input.at_tick, &events)?;
    }
    Ok(runtime.query_state(input.entity.as_deref(), input.offset, input.limit))
}

// ---- play.events ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlayEventsInput {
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
    /// Optional exact event name filter.
    name: Option<String>,
    /// Optional exact source entity ID filter.
    entity: Option<String>,
    /// Pagination offset. Defaults to 0.
    #[serde(default)]
    offset: usize,
    /// Maximum number of events to return. Defaults to 100.
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Serialize, JsonSchema)]
struct PlayEventsResult {
    tick_rate: u32,
    ticks: u64,
    completed_ticks: u64,
    seed: u64,
    total_events: usize,
    events: Vec<GameEvent>,
    state_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended: Option<GameOutcome>,
}

fn play_events(cx: &mut QueryContext, input: PlayEventsInput) -> Result<PlayEventsResult> {
    let scene = cx.scene()?;
    let mut runtime = Runtime::from_scene(scene, input.tick_rate, input.seed, input.ticks)?;
    let input_events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    let _ = sys.run_ticks(&mut runtime, input.ticks, &input_events)?;
    let filtered: Vec<&GameEvent> = sys
        .events()
        .iter()
        .filter(|ev| input.name.as_deref().is_none_or(|n| ev.name == n))
        .filter(|ev| {
            input
                .entity
                .as_deref()
                .is_none_or(|e| ev.entity.as_deref() == Some(e))
        })
        .collect();
    let total_events = filtered.len();
    let events = filtered
        .into_iter()
        .skip(input.offset)
        .take(input.limit)
        .cloned()
        .collect();
    Ok(PlayEventsResult {
        tick_rate: input.tick_rate,
        ticks: input.ticks,
        completed_ticks: runtime.completed_ticks(),
        seed: input.seed,
        total_events,
        events,
        state_sha256: runtime.state_sha256(),
        ended: runtime.ended().cloned(),
    })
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
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    verify_replay_with_assets(scene, &replay, &script_assets)
}
