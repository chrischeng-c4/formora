//! The eight `game.*`, `state_machine.*`, `script.*`, and `play.*` operations registered once.
//! See `docs/game.md`.
use crate::events::{EventFsmScriptSystem, GameEvent};
use crate::replay::{InputLog, load_input_log, load_replay, write_input_log, write_replay};
use crate::runtime::{
    GameOutcome, ReplayResult, RunSummary, Runtime, StateQueryResult,
    verify_replay_with_assets_and_nav,
};
use crate::script::{
    ScriptCheckProblem, ScriptCheckResult, check_script_bytes, parse_and_validate_script,
};
use crate::spatial::validate_input_events;
use crate::template::build_template;
use crate::ttf::TtfFont;
use crate::ui::{DecodedImage, UiLayoutResult, compute_layout, render_ui_png};
use formora_core::error::{Code, Error, quoted};
use formora_core::game::{
    CameraMode, CameraRigComponent, CharacterComponent, DEFAULT_CAMERA_CLIP_RADIUS,
    DEFAULT_CAMERA_DISTANCE, DEFAULT_CAMERA_HEIGHT, DEFAULT_CAMERA_SMOOTHING, DEFAULT_EYE_HEIGHT,
    DEFAULT_LOOK_SPEED, DEFAULT_PITCH_MAX, DEFAULT_PITCH_MIN, DEFAULT_TICK_RATE, EndCondition,
    FSM_COMPARE_OPS, GameValue, InputBindingCodes, InputMap, MAX_CAMERA_CLIP_RADIUS,
    MAX_CAMERA_DISTANCE, MAX_CAMERA_HEIGHT, MAX_CAMERA_PITCH_ABS, MAX_CHARACTER_SIZE,
    MAX_END_CONDITIONS, MAX_EVENT_PAYLOAD_BYTES, MAX_FSM_STATES, MAX_FSM_TRANSITIONS,
    MAX_GAME_VARIABLES, MAX_INPUT_BINDINGS, MAX_INPUT_CODES_PER_DEVICE, MAX_LOOK_SPEED,
    MAX_SCRIPT_BYTES, MAX_SCRIPT_FUEL, MAX_SCRIPTS, MAX_STATE_MACHINES, MAX_TICKS,
    MAX_TRIGGER_EXTENT, MAX_VALUE, MeleeComponent, RandomComponent, ScriptAsset, StateMachine,
    StateMachineState, StateTransition, TriggerComponent, TriggerShape, VelocityComponent,
};
use formora_core::image::decode_rgba8_png;
use formora_core::operation::{
    CreateContext, EditContext, ExternalContext, Operation, QueryContext, RegistrationError,
    Registry, Result, Warning,
};
use formora_core::project::AssetId;
use formora_core::scene::{EntityKind, Scene, check_new_id};
use formora_core::ui::{
    MAX_UI_DOCUMENTS, UiDocument, UiNode, check_ui_viewport, validate_ui_document,
};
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
            "Set or remove an entity game component (velocity, random, character, melee) or rule (variable, end_condition)",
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
            "input.set_map",
            "Define logical action and axis mappings to keyboard, mouse, and gamepad codes",
            input_set_map,
        )
        .example(json!({
            "actions": {"attack": {"keyboard": ["KeyJ"], "mouse": ["MouseLeft"]}},
            "axes": {"move_forward": {"keyboard": ["KeyW", "KeyS"], "gamepad": ["LeftStickY"]}}
        })),
        Operation::edit(
            "game.set_camera",
            "Configure a camera entity in follow (smoothing + planar clipping) or first_person (eye height + clamped pitch) mode",
            game_set_camera,
        )
        .example_after(
            [
                cube(),
                ("scene.create", json!({"id": "main", "kind": "camera"})),
            ],
            json!({
                "camera": "main",
                "target": "crate",
                "mode": "follow",
                "distance": 4.0,
                "height": 2.0
            }),
        ),
        Operation::edit(
            "game.set_trigger",
            "Attach a box or sphere trigger volume emitting enter/exit events once per crossing",
            game_set_trigger,
        )
        .example_after(
            [cube()],
            json!({
                "entity": "crate",
                "shape": "box",
                "size": [1.0, 1.0, 2.0],
                "emit": "goal.reached"
            }),
        ),
        Operation::create_with_assets(
            "game.template",
            "Create a new project from a built-in playable game template (robot_course)",
            game_template,
        )
        .example(json!({"name": "robot_course"})),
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
            "play.query_sight",
            "Query distance and line-of-sight visibility between two entities at a given tick using Occluders",
            play_query_sight,
        )
        .example_after(
            [
                ("scene.create", json!({"id": "guard", "kind": "cube"})),
                (
                    "scene.create",
                    json!({"id": "robot", "kind": "cube", "translation": [4.0, 0.0, 0.0]}),
                ),
            ],
            json!({"from": "guard", "to": "robot", "at_tick": 0}),
        ),
        Operation::query(
            "play.replay",
            "Replay a recorded file and verify every 60-tick checkpoint hash",
            play_replay,
        )
        .example_after([cube()], json!({"replay": "game/empty.replay.json"})),
        Operation::external(
            "cook.build",
            "Cook a project into a deterministic, self-contained content folder",
            cook_build,
        )
        .example_after(
            [cube()],
            json!({"target": "linux-x86_64", "output": "cooked"}),
        ),
        Operation::external(
            "package.build",
            "Cook a project and bundle it with a runtime executable and manifest",
            package_build,
        )
        .example_after([cube()], json!({"target": "linux-x86_64", "output": "pkg"})),
        Operation::query(
            "package.verify",
            "Verify a cooked or packaged folder against its manifest and SHA-256 digests",
            package_verify,
        )
        .without_project()
        .example(json!({"dir": "pkg"})),
        Operation::external(
            "audio.render",
            "Run headless play and mix triggered audio events into a 48 kHz stereo WAV",
            audio_render,
        )
        .example_after(
            [cube()],
            json!({"ticks": 6, "seed": 7, "output": "mix.wav"}),
        ),
    ] {
        registry.add(operation)?;
    }
    crate::ragdoll::register(registry)?;
    crate::nav_ai_ops::register(registry)?;
    crate::save::register(registry)?;
    register_ui(registry)?;
    crate::net::operations::register(registry)?;
    Ok(())
}

// ---- cook.build / package.build / package.verify ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CookBuildInput {
    /// Target triple: windows-x86_64, linux-x86_64, macos-aarch64, or macos-x86_64.
    target: String,
    /// Output directory for cooked content (must be outside the project folder).
    #[schemars(length(min = 1))]
    output: String,
    /// Allow overwriting an existing cooked or packaged output directory. Defaults to false.
    #[serde(default)]
    overwrite: bool,
}

fn cook_build(cx: &mut ExternalContext, input: CookBuildInput) -> Result<crate::cook::CookSummary> {
    let out = Path::new(&input.output);
    let in_project = cx.is_in_project(out);
    crate::cook::build_cooked(
        cx.scene()?,
        |id| cx.asset(id),
        &input.target,
        out,
        input.overwrite,
        in_project,
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PackageBuildInput {
    /// Target triple: windows-x86_64, linux-x86_64, macos-aarch64, or macos-x86_64.
    target: String,
    /// Path to a prebuilt runner executable. Required when target differs from host target.
    runner: Option<String>,
    /// Output directory for the packaged game (must be outside the project folder).
    #[schemars(length(min = 1))]
    output: String,
    /// Allow overwriting an existing cooked or packaged output directory. Defaults to false.
    #[serde(default)]
    overwrite: bool,
}

fn package_build(
    cx: &mut ExternalContext,
    input: PackageBuildInput,
) -> Result<crate::package::PackageBuildSummary> {
    let out = Path::new(&input.output);
    let in_project = cx.is_in_project(out);
    crate::package::build_package(
        cx.scene()?,
        |id| cx.asset(id),
        &input.target,
        input.runner.as_deref().map(Path::new),
        out,
        input.overwrite,
        in_project,
    )
}

fn default_verify_dir() -> String {
    ".".to_owned()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PackageVerifyInput {
    /// Cooked or packaged directory to verify. Defaults to ".".
    #[serde(default = "default_verify_dir")]
    dir: String,
}

fn package_verify(
    _: &mut QueryContext,
    input: PackageVerifyInput,
) -> Result<crate::package::PackageVerifyResult> {
    Ok(crate::package::verify_package(Path::new(&input.dir)))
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
        "character" => {
            let entity_id = require_entity_field(cx, &input.entity)?;
            if removing {
                if let Some(comps) = cx.scene_mut().game.components.get_mut(&entity_id) {
                    comps.character = None;
                }
                cleanup_entity_components(cx, &entity_id);
            } else {
                let raw = input.value.expect("checked above");
                let ch: CharacterComponent = serde_json::from_value(raw).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!("invalid character component: {e}"),
                    )
                })?;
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
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!(
                            "character requires finite 0 < radius/height <= {MAX_CHARACTER_SIZE} and 0 <= speed <= {MAX_VALUE}"
                        ),
                    ));
                }
                cx.scene_mut()
                    .game
                    .components
                    .entry(entity_id.clone())
                    .or_default()
                    .character = Some(ch);
            }
            Ok(SetComponentOutput {
                component: input.component,
                entity: Some(entity_id),
                name: None,
                removed: removing,
            })
        }
        "melee" => {
            let entity_id = require_entity_field(cx, &input.entity)?;
            if removing {
                if let Some(comps) = cx.scene_mut().game.components.get_mut(&entity_id) {
                    comps.melee = None;
                }
                cleanup_entity_components(cx, &entity_id);
            } else {
                let raw = input.value.expect("checked above");
                let melee: MeleeComponent = serde_json::from_value(raw).map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!("invalid melee component: {e}"),
                    )
                })?;
                if !melee.reach.is_finite()
                    || melee.reach <= 0.0
                    || melee.reach > MAX_CHARACTER_SIZE
                    || !melee.half_angle_degrees.is_finite()
                    || !(0.0..=180.0).contains(&melee.half_angle_degrees)
                    || !melee.height.is_finite()
                    || !(0.0..=MAX_CHARACTER_SIZE).contains(&melee.height)
                {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/value",
                        format!(
                            "melee requires finite 0 < reach <= {MAX_CHARACTER_SIZE}, 0 <= half_angle_degrees <= 180, 0 <= height <= {MAX_CHARACTER_SIZE}"
                        ),
                    ));
                }
                cx.scene_mut()
                    .game
                    .components
                    .entry(entity_id.clone())
                    .or_default()
                    .melee = Some(melee);
            }
            Ok(SetComponentOutput {
                component: input.component,
                entity: Some(entity_id),
                name: None,
                removed: removing,
            })
        }
        other => Err(Error::new(
            Code::GameComponentUnknown,
            "/component",
            format!("unknown game component {}", quoted(other)),
        )
        .hint("use velocity, random, character, melee, variable, or end_condition")),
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

pub fn load_script_assets(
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
    /// Fixed tick rate in Hz (1..=240). Defaults to 60 (or the save's tick rate when --from-save is set).
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0 (or the save's seed when --from-save is set).
    #[serde(default)]
    seed: u64,
    /// Optional path to a `.fsave` file to resume simulation from.
    from_save: Option<String>,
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
    let loaded_save = match &input.from_save {
        Some(path) => {
            let loaded = crate::save::load_save_file(Path::new(path), "/from_save")?;
            crate::save::verify_save_matches_scene(&loaded.save, scene, "/from_save")?;
            Some(loaded.save)
        }
        None => None,
    };
    let (tick_rate, seed, total_limit) = if let Some(save) = &loaded_save {
        (
            save.tick_rate,
            save.seed,
            save.tick.saturating_add(input.ticks),
        )
    } else {
        (input.tick_rate, input.seed, input.ticks)
    };
    let mut runtime = Runtime::from_scene(scene, tick_rate, seed, total_limit)?;
    let navmesh = crate::nav_ai_ops::load_navmesh_asset(scene, |id| cx.asset(id))?;
    runtime.attach_ai(scene, navmesh);
    let events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    validate_input_events(runtime.input_map(), &events, "/input_log")?;
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    if let Some(save) = &loaded_save {
        crate::save::restore_game(save, &mut runtime, &mut sys)?;
    }
    let use_sys = sys.has_active_components()
        || sys.events_count() > 0
        || !sys.logs().is_empty()
        || runtime.has_spatial()
        || runtime.has_ai()
        || events
            .iter()
            .any(|e| e.action == "emit_event" || e.action == "ui.press");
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
    let navmesh = crate::nav_ai_ops::load_navmesh_asset(scene, |id| cx.asset(id))?;
    runtime.attach_ai(scene, navmesh);
    let events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    validate_input_events(runtime.input_map(), &events, "/input_log")?;
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    let use_sys = sys.has_active_components()
        || runtime.has_spatial()
        || runtime.has_ai()
        || events
            .iter()
            .any(|e| e.action == "emit_event" || e.action == "ui.press");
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
    let navmesh = crate::nav_ai_ops::load_navmesh_asset(scene, |id| cx.asset(id))?;
    runtime.attach_ai(scene, navmesh);
    let input_events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    validate_input_events(runtime.input_map(), &input_events, "/input_log")?;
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
    let navmesh = crate::nav_ai_ops::load_navmesh_asset(scene, |id| cx.asset(id))?;
    verify_replay_with_assets_and_nav(scene, &replay, &script_assets, navmesh)
}

// ---- input.set_map ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InputSetMapInput {
    /// Discrete actions mapped to keyboard, mouse, and gamepad codes.
    #[serde(default)]
    actions: BTreeMap<String, InputBindingCodes>,
    /// Continuous axes mapped to keyboard, mouse, and gamepad codes.
    #[serde(default)]
    axes: BTreeMap<String, InputBindingCodes>,
    /// Remove the input map from the project when true.
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct InputSetMapOutput {
    actions: usize,
    axes: usize,
    removed: bool,
}

fn input_set_map(cx: &mut EditContext, input: InputSetMapInput) -> Result<InputSetMapOutput> {
    if input.remove {
        cx.scene_mut().game.input_map = None;
        return Ok(InputSetMapOutput {
            actions: 0,
            axes: 0,
            removed: true,
        });
    }
    if input.actions.len() > MAX_INPUT_BINDINGS || input.axes.len() > MAX_INPUT_BINDINGS {
        return Err(Error::new(
            Code::LimitExceeded,
            "",
            format!("input map supports at most {MAX_INPUT_BINDINGS} actions and axes"),
        ));
    }
    for (section, map) in [("/actions", &input.actions), ("/axes", &input.axes)] {
        for (name, codes) in map {
            check_new_id(&format!("{section}/{name}"), name)?;
            for (device, list) in [
                ("keyboard", &codes.keyboard),
                ("mouse", &codes.mouse),
                ("gamepad", &codes.gamepad),
            ] {
                if list.len() > MAX_INPUT_CODES_PER_DEVICE {
                    return Err(Error::new(
                        Code::LimitExceeded,
                        format!("{section}/{name}/{device}"),
                        format!("at most {MAX_INPUT_CODES_PER_DEVICE} codes per device"),
                    ));
                }
                if list.iter().any(|c| c.trim().is_empty()) {
                    return Err(Error::new(
                        Code::InputInvalid,
                        format!("{section}/{name}/{device}"),
                        "device code must not be empty",
                    ));
                }
            }
        }
    }
    let actions = input.actions.len();
    let axes = input.axes.len();
    cx.scene_mut().game.input_map = Some(InputMap {
        actions: input.actions,
        axes: input.axes,
    });
    Ok(InputSetMapOutput {
        actions,
        axes,
        removed: false,
    })
}

// ---- game.set_camera ----

fn default_cam_distance() -> f64 {
    DEFAULT_CAMERA_DISTANCE
}
fn default_cam_height() -> f64 {
    DEFAULT_CAMERA_HEIGHT
}
fn default_cam_smoothing() -> f64 {
    DEFAULT_CAMERA_SMOOTHING
}
fn default_cam_clip_radius() -> f64 {
    DEFAULT_CAMERA_CLIP_RADIUS
}
fn default_cam_eye_height() -> f64 {
    DEFAULT_EYE_HEIGHT
}
fn default_cam_pitch_min() -> f64 {
    DEFAULT_PITCH_MIN
}
fn default_cam_pitch_max() -> f64 {
    DEFAULT_PITCH_MAX
}
fn default_cam_look_speed() -> f64 {
    DEFAULT_LOOK_SPEED
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetCameraInput {
    /// Camera entity ID.
    camera: String,
    /// Target entity ID followed or inhabited by the camera.
    target: Option<String>,
    /// Camera mode: `follow` (default) or `first_person`.
    #[serde(default)]
    mode: CameraMode,
    /// Follow horizontal distance in metres (> 0, <= 1000). Default 4.0.
    #[serde(default = "default_cam_distance")]
    distance: f64,
    /// Follow vertical height offset in metres (-1000..=1000). Default 2.0.
    #[serde(default = "default_cam_height")]
    height: f64,
    /// Fixed per-tick smoothing factor in (0.0, 1.0] for follow mode. Default 0.15.
    #[serde(default = "default_cam_smoothing")]
    smoothing: f64,
    /// Collision disc radius in metres for follow mode planar::clip. Default 0.2.
    #[serde(default = "default_cam_clip_radius")]
    clip_radius: f64,
    /// Eye height above target position in metres for first_person mode. Default 1.6.
    #[serde(default = "default_cam_eye_height")]
    eye_height: f64,
    /// Initial pitch angle in degrees. Default 0.0.
    #[serde(default)]
    pitch_degrees: f64,
    /// Minimum pitch angle in degrees (-89.9..=89.9). Default -89.0.
    #[serde(default = "default_cam_pitch_min")]
    pitch_min_degrees: f64,
    /// Maximum pitch angle in degrees (-89.9..=89.9). Default 89.0.
    #[serde(default = "default_cam_pitch_max")]
    pitch_max_degrees: f64,
    /// Initial yaw angle in degrees around +Z (0 faces +X). Default 0.0.
    #[serde(default)]
    yaw_degrees: f64,
    /// Pitch angular rate in degrees/second at look_pitch = 1.0. Default 90.0.
    #[serde(default = "default_cam_look_speed")]
    pitch_speed_degrees: f64,
    /// Yaw angular rate in degrees/second at look_yaw = 1.0. Default 90.0.
    #[serde(default = "default_cam_look_speed")]
    yaw_speed_degrees: f64,
    /// Remove the camera rig from the camera entity when true.
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct SetCameraOutput {
    camera: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    mode: CameraMode,
    removed: bool,
}

fn game_set_camera(cx: &mut EditContext, input: SetCameraInput) -> Result<SetCameraOutput> {
    let Some(cam_ent) = cx.scene().entities.get(&input.camera) else {
        return Err(Error::new(
            Code::EntityNotFound,
            "/camera",
            format!("camera entity {} does not exist", quoted(&input.camera)),
        ));
    };
    if !matches!(cam_ent.content, EntityKind::Camera { .. }) {
        return Err(Error::new(
            Code::InputInvalid,
            "/camera",
            format!("entity {} is not a camera", quoted(&input.camera)),
        ));
    }
    if input.remove {
        if let Some(comps) = cx.scene_mut().game.components.get_mut(&input.camera) {
            comps.camera_rig = None;
        }
        cleanup_entity_components(cx, &input.camera);
        return Ok(SetCameraOutput {
            camera: input.camera,
            target: None,
            mode: input.mode,
            removed: true,
        });
    }
    let Some(target) = input.target else {
        return Err(Error::new(
            Code::InputInvalid,
            "/target",
            "target entity ID is required",
        ));
    };
    if !cx.scene().entities.contains_key(&target) {
        return Err(Error::new(
            Code::CameraTargetNotFound,
            "/target",
            format!("camera target entity {} does not exist", quoted(&target)),
        )
        .hint("create the target entity before calling game.set_camera"));
    }
    if !input.distance.is_finite() || input.distance <= 0.0 || input.distance > MAX_CAMERA_DISTANCE
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/distance",
            format!("distance must be in (0, {MAX_CAMERA_DISTANCE}]"),
        ));
    }
    if !input.height.is_finite() || input.height.abs() > MAX_CAMERA_HEIGHT {
        return Err(Error::new(
            Code::InputInvalid,
            "/height",
            format!("height must be finite within +-{MAX_CAMERA_HEIGHT}"),
        ));
    }
    if !input.smoothing.is_finite() || input.smoothing <= 0.0 || input.smoothing > 1.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/smoothing",
            "smoothing must be in (0.0, 1.0]",
        ));
    }
    if !input.clip_radius.is_finite()
        || !(0.0..=MAX_CAMERA_CLIP_RADIUS).contains(&input.clip_radius)
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/clip_radius",
            format!("clip_radius must be in 0..={MAX_CAMERA_CLIP_RADIUS}"),
        ));
    }
    if !input.eye_height.is_finite() || !(0.0..=MAX_CHARACTER_SIZE).contains(&input.eye_height) {
        return Err(Error::new(
            Code::InputInvalid,
            "/eye_height",
            format!("eye_height must be in 0..={MAX_CHARACTER_SIZE}"),
        ));
    }
    if !input.pitch_min_degrees.is_finite()
        || !input.pitch_max_degrees.is_finite()
        || input.pitch_min_degrees < -MAX_CAMERA_PITCH_ABS
        || input.pitch_max_degrees > MAX_CAMERA_PITCH_ABS
        || input.pitch_min_degrees > input.pitch_max_degrees
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/pitch_min_degrees",
            format!(
                "pitch bounds must satisfy -{MAX_CAMERA_PITCH_ABS} <= min <= max <= {MAX_CAMERA_PITCH_ABS}"
            ),
        ));
    }
    if !input.pitch_degrees.is_finite()
        || !input.yaw_degrees.is_finite()
        || input.yaw_degrees.abs() > MAX_VALUE
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/pitch_degrees",
            "pitch_degrees and yaw_degrees must be finite",
        ));
    }
    if !input.pitch_speed_degrees.is_finite()
        || !(0.0..=MAX_LOOK_SPEED).contains(&input.pitch_speed_degrees)
        || !input.yaw_speed_degrees.is_finite()
        || !(0.0..=MAX_LOOK_SPEED).contains(&input.yaw_speed_degrees)
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/pitch_speed_degrees",
            format!("look speeds must be in 0..={MAX_LOOK_SPEED}"),
        ));
    }
    let rig = CameraRigComponent {
        target: target.clone(),
        mode: input.mode,
        distance: input.distance,
        height: input.height,
        smoothing: input.smoothing,
        clip_radius: input.clip_radius,
        eye_height: input.eye_height,
        pitch_degrees: input
            .pitch_degrees
            .clamp(input.pitch_min_degrees, input.pitch_max_degrees),
        pitch_min_degrees: input.pitch_min_degrees,
        pitch_max_degrees: input.pitch_max_degrees,
        yaw_degrees: input.yaw_degrees,
        pitch_speed_degrees: input.pitch_speed_degrees,
        yaw_speed_degrees: input.yaw_speed_degrees,
    };
    cx.scene_mut()
        .game
        .components
        .entry(input.camera.clone())
        .or_default()
        .camera_rig = Some(rig);
    Ok(SetCameraOutput {
        camera: input.camera,
        target: Some(target),
        mode: input.mode,
        removed: false,
    })
}

// ---- game.set_trigger ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTriggerInput {
    /// Entity ID that carries the trigger volume.
    entity: String,
    /// Shape kind: `box` or `sphere`.
    #[serde(default)]
    shape: Option<String>,
    /// Box extents `[x, y, z]` in metres (required for `box`).
    size: Option<[f64; 3]>,
    /// Sphere radius in metres (required for `sphere`).
    radius: Option<f64>,
    /// Event shorthand (`"goal"` -> `goal.enter` / `goal.exit`; `"goal.reached"` -> `on_enter = goal.reached`).
    emit: Option<String>,
    /// Explicit event name emitted on entry (boundary-inclusive).
    on_enter: Option<String>,
    /// Explicit event name emitted on exit.
    on_exit: Option<String>,
    /// Remove the trigger component when true.
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct SetTriggerOutput {
    entity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    shape: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_enter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_exit: Option<String>,
    removed: bool,
}

fn game_set_trigger(cx: &mut EditContext, input: SetTriggerInput) -> Result<SetTriggerOutput> {
    if !cx.scene().entities.contains_key(&input.entity) {
        return Err(Error::new(
            Code::EntityNotFound,
            "/entity",
            format!("entity {} does not exist", quoted(&input.entity)),
        ));
    }
    if input.remove {
        if let Some(comps) = cx.scene_mut().game.components.get_mut(&input.entity) {
            comps.trigger = None;
        }
        cleanup_entity_components(cx, &input.entity);
        return Ok(SetTriggerOutput {
            entity: input.entity,
            shape: None,
            on_enter: None,
            on_exit: None,
            removed: true,
        });
    }
    let shape_name = input.shape.as_deref().unwrap_or("");
    let shape = match shape_name {
        "box" => {
            let Some(size) = input.size else {
                return Err(Error::new(
                    Code::TriggerInvalidShape,
                    "/size",
                    "box trigger requires size [x, y, z]",
                ));
            };
            if input.radius.is_some()
                || !size
                    .iter()
                    .all(|v| v.is_finite() && *v > 0.0 && *v <= MAX_TRIGGER_EXTENT)
            {
                return Err(Error::new(
                    Code::TriggerInvalidShape,
                    "/size",
                    format!("box trigger size values must be finite in (0, {MAX_TRIGGER_EXTENT}]"),
                ));
            }
            TriggerShape::Box { size }
        }
        "sphere" => {
            let Some(radius) = input.radius else {
                return Err(Error::new(
                    Code::TriggerInvalidShape,
                    "/radius",
                    "sphere trigger requires radius",
                ));
            };
            if input.size.is_some()
                || !radius.is_finite()
                || radius <= 0.0
                || radius > MAX_TRIGGER_EXTENT
            {
                return Err(Error::new(
                    Code::TriggerInvalidShape,
                    "/radius",
                    format!("sphere trigger radius must be finite in (0, {MAX_TRIGGER_EXTENT}]"),
                ));
            }
            TriggerShape::Sphere { radius }
        }
        other => {
            return Err(Error::new(
                Code::TriggerInvalidShape,
                "/shape",
                format!(
                    "invalid trigger shape {}; expected box or sphere",
                    quoted(other)
                ),
            )
            .hint("pass shape: \"box\" with size, or shape: \"sphere\" with radius"));
        }
    };
    if input.emit.as_deref().is_some_and(|e| e.trim().is_empty()) {
        return Err(Error::new(
            Code::InputInvalid,
            "/emit",
            "trigger event names must not be empty",
        ));
    }
    let (on_enter, on_exit) = match (input.on_enter, input.emit) {
        (Some(enter), emit) => (
            enter,
            input.on_exit.or_else(|| {
                emit.filter(|e| !e.contains('.'))
                    .map(|e| format!("{e}.exit"))
            }),
        ),
        (None, Some(emit)) if emit.contains('.') => (emit, input.on_exit),
        (None, Some(emit)) => (
            format!("{emit}.enter"),
            input.on_exit.or_else(|| Some(format!("{emit}.exit"))),
        ),
        (None, None) => {
            return Err(Error::new(
                Code::InputInvalid,
                "/emit",
                "trigger requires emit or on_enter",
            ));
        }
    };
    if on_enter.trim().is_empty() || on_exit.as_deref().is_some_and(|e| e.trim().is_empty()) {
        return Err(Error::new(
            Code::InputInvalid,
            "/emit",
            "trigger event names must not be empty",
        ));
    }
    let trigger = TriggerComponent {
        shape,
        on_enter: on_enter.clone(),
        on_exit: on_exit.clone(),
        emit: None,
    };
    cx.scene_mut()
        .game
        .components
        .entry(input.entity.clone())
        .or_default()
        .trigger = Some(trigger);
    Ok(SetTriggerOutput {
        entity: input.entity,
        shape: Some(shape_name.to_owned()),
        on_enter: Some(on_enter),
        on_exit,
        removed: false,
    })
}

// ---- game.template ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GameTemplateInput {
    /// Built-in template name (currently: `robot_course`).
    name: String,
    /// Optional path outside the project to write the bundled winning input log JSON file.
    input_log: Option<String>,
    /// Allow overwriting an existing input log file.
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct GameTemplateOutput {
    schema_version: u32,
    name: String,
    entities: usize,
    recommended_ticks: u64,
    winning_input_log: InputLog,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_log_path: Option<String>,
}

fn game_template(
    cx: &mut CreateContext,
    input: GameTemplateInput,
) -> Result<(Scene, GameTemplateOutput)> {
    let tpl = build_template(&input.name)?;
    for asset_bytes in tpl.assets {
        cx.add_asset(asset_bytes)?;
    }
    let input_log_path = if cx.is_dry_run() {
        None
    } else if let Some(path) = &input.input_log {
        write_input_log(Path::new(path), &tpl.winning_input_log, input.overwrite)?;
        Some(path.clone())
    } else {
        None
    };
    let output = GameTemplateOutput {
        schema_version: formora_core::project::SCHEMA_VERSION,
        name: tpl.name,
        entities: tpl.scene.entities.len(),
        recommended_ticks: tpl.recommended_ticks,
        winning_input_log: tpl.winning_input_log,
        input_log_path,
    };
    Ok((tpl.scene, output))
}

// ---- play.query_sight ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlayQuerySightInput {
    /// Observer entity ID.
    from: String,
    /// Target entity ID.
    to: String,
    /// Tick index to evaluate geometry at (0..=1,000,000). Defaults to 0.
    #[serde(default)]
    at_tick: u64,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to a JSON input log file.
    input_log: Option<String>,
    /// Optional vertical eye offset in metres added to both endpoints. Defaults to 0.0.
    #[serde(default)]
    eye_height: f64,
}

#[derive(Serialize, JsonSchema)]
struct PlayQuerySightOutput {
    from: String,
    to: String,
    at_tick: u64,
    distance: f64,
    visible: bool,
    start: [f64; 3],
    end: [f64; 3],
}

fn play_query_sight(
    cx: &mut QueryContext,
    input: PlayQuerySightInput,
) -> Result<PlayQuerySightOutput> {
    if !input.eye_height.is_finite() || input.eye_height.abs() > MAX_CHARACTER_SIZE {
        return Err(Error::new(
            Code::InputInvalid,
            "/eye_height",
            format!("eye_height must be finite within +-{MAX_CHARACTER_SIZE}"),
        ));
    }
    let scene = cx.scene()?;
    if !scene.entities.contains_key(&input.from) {
        return Err(Error::new(
            Code::EntityNotFound,
            "/from",
            format!("entity {} does not exist", quoted(&input.from)),
        ));
    }
    if !scene.entities.contains_key(&input.to) {
        return Err(Error::new(
            Code::EntityNotFound,
            "/to",
            format!("entity {} does not exist", quoted(&input.to)),
        ));
    }
    let mut runtime = Runtime::from_scene(scene, input.tick_rate, input.seed, input.at_tick)?;
    let navmesh = crate::nav_ai_ops::load_navmesh_asset(scene, |id| cx.asset(id))?;
    runtime.attach_ai(scene, navmesh);
    let events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    validate_input_events(runtime.input_map(), &events, "/input_log")?;
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    let use_sys = sys.has_active_components()
        || runtime.has_spatial()
        || runtime.has_ai()
        || events
            .iter()
            .any(|e| e.action == "emit_event" || e.action == "ui.press");
    if input.at_tick > 0 {
        if use_sys {
            let _ = sys.run_ticks(&mut runtime, input.at_tick, &events)?;
        } else {
            let _ = runtime.run(input.at_tick, &events)?;
        }
    }
    let from_pos = runtime.entities()[&input.from].position;
    let to_pos = runtime.entities()[&input.to].position;
    let start = [from_pos[0], from_pos[1], from_pos[2] + input.eye_height];
    let end = [to_pos[0], to_pos[1], to_pos[2] + input.eye_height];
    let dx = end[0] - start[0];
    let dy = end[1] - start[1];
    let dz = end[2] - start[2];
    let distance = libm::sqrt(dx * dx + dy * dy + dz * dz);
    let occluders =
        runtime
            .spatial()
            .build_occluders(scene, runtime.entities(), &input.from, &input.to)?;
    let blocked = occluders.blocks(start.map(|v| v as f32), end.map(|v| v as f32));
    Ok(PlayQuerySightOutput {
        from: input.from,
        to: input.to,
        at_tick: runtime.completed_ticks(),
        distance,
        visible: !blocked,
        start,
        end,
    })
}

// ---- audio.render ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioRenderInput {
    /// Number of fixed ticks to simulate and render (0..=1,000,000).
    ticks: u64,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to a JSON input log file.
    input_log: Option<String>,
    /// Optional listener entity ID (defaults to active_camera, or origin facing +X).
    listener: Option<String>,
    /// Output WAV sample format: `pcm16` (default) or `float32`.
    #[serde(default)]
    format: formora_audio::wav::WavOutputFormat,
    /// Output WAV file path (must be outside the project folder).
    output: String,
    /// Allow overwriting an existing WAV file. Defaults to false.
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct AudioRenderOutput {
    output: String,
    sha256: String,
    sample_rate: u32,
    channels: u16,
    format: formora_audio::wav::WavOutputFormat,
    frames: usize,
    duration_seconds: f64,
    peak_dbfs: f64,
    rms_dbfs: f64,
    clipped_samples: u64,
    events_triggered: usize,
    voices_stolen: usize,
    completed_ticks: u64,
}

fn audio_render(cx: &mut ExternalContext, input: AudioRenderInput) -> Result<AudioRenderOutput> {
    let scene = cx.scene()?;
    let output_path = Path::new(&input.output);
    if cx.is_in_project(output_path) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "audio output path must be outside the project folder",
        )
        .hint("choose a path outside --project"));
    }
    if output_path.exists() && !input.overwrite {
        return Err(Error::new(
            Code::IoOutputExists,
            "/output",
            format!(
                "output file {} already exists",
                quoted(&output_path.to_string_lossy())
            ),
        )
        .hint("pass overwrite: true to replace the existing file"));
    }
    if let Some(lid) = &input.listener {
        if !scene.entities.contains_key(lid) {
            return Err(Error::new(
                Code::EntityNotFound,
                "/listener",
                format!("listener entity {} does not exist", quoted(lid)),
            ));
        }
    }

    let mut runtime = Runtime::from_scene(scene, input.tick_rate, input.seed, input.ticks)?;
    let events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    crate::replay::validate_input_order(&events, "/input_log")?;
    validate_input_events(runtime.input_map(), &events, "/input_log")?;

    // Check output WAV size budget before allocating simulation buffers.
    let est_frames = libm::round(
        (input.ticks as f64) * f64::from(formora_core::audio::OUTPUT_SAMPLE_RATE)
            / f64::from(input.tick_rate),
    ) as u64;
    let est_bytes = 44u64
        .saturating_add(est_frames.saturating_mul(input.format.bytes_per_stereo_frame() as u64));
    if est_bytes > formora_core::audio::MAX_AUDIO_FILE_BYTES {
        return Err(Error::new(
            Code::AudioTooLarge,
            "/ticks",
            format!(
                "requested render ({est_frames} frames, ~{est_bytes} bytes) exceeds 256 MiB output limit"
            ),
        )
        .hint("reduce --ticks or use --format pcm16"));
    }

    // Validate bus hierarchy early.
    for bus_id in scene.audio.buses.keys() {
        let _ = formora_audio::mixer::effective_bus_gain(&scene.audio, bus_id)?;
    }

    // Load and decode project sound assets referenced by audio bindings.
    let mut sounds = BTreeMap::new();
    for (sound_id, meta) in &scene.audio.sounds {
        let asset_id: AssetId = meta.asset.parse()?;
        let raw = cx.asset(&asset_id)?;
        let decoded = formora_audio::wav::decode_wav(&raw, &format!("/audio/sounds/{sound_id}"))?;
        sounds.insert(sound_id.clone(), decoded);
    }

    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;

    let listener_id = input.listener.as_deref().or(scene.active_camera.as_deref());
    let mut listener_by_tick: Vec<formora_audio::mixer::ListenerPose> =
        Vec::with_capacity(input.ticks as usize);
    let mut triggered: Vec<formora_audio::mixer::TriggeredSound> = Vec::new();
    let mut cursor = 0_usize;
    let mut seen_events = 0_usize;

    for _ in 0..input.ticks {
        let pose = listener_id
            .and_then(|id| runtime.entities().get(id))
            .map_or_else(formora_audio::mixer::ListenerPose::default, |ent| {
                formora_audio::mixer::ListenerPose {
                    position: ent.position,
                    rotation: ent.rotation,
                }
            });
        listener_by_tick.push(pose);
        if runtime.ended().is_some() {
            continue;
        }
        let current_tick = runtime.completed_ticks();
        while cursor < events.len() && events[cursor].tick < current_tick {
            cursor += 1;
        }
        let start = cursor;
        while cursor < events.len() && events[cursor].tick == current_tick {
            cursor += 1;
        }
        let slice = &events[start..cursor];
        runtime.step_tick_with(slice, &mut sys);
        if let Some(err) = sys.take_error() {
            return Err(err);
        }
        let all_events = sys.events();
        if all_events.len() > seen_events {
            for ev in &all_events[seen_events..] {
                let source_position = ev
                    .entity
                    .as_deref()
                    .and_then(|eid| runtime.entities().get(eid))
                    .map(|ent| ent.position);
                triggered.push(formora_audio::mixer::TriggeredSound {
                    tick: ev.tick,
                    seq: ev.seq,
                    event_name: ev.name.clone(),
                    source_position,
                });
            }
            seen_events = all_events.len();
        }
    }

    let mixed = formora_audio::mixer::mix_events(
        &scene.audio,
        &sounds,
        &triggered,
        &listener_by_tick,
        input.ticks,
        input.tick_rate,
        input.format,
    )?;

    if input.format == formora_audio::wav::WavOutputFormat::Pcm16 && mixed.clipped_samples > 0 {
        cx.warn(Warning {
            code: Code::AudioClipped,
            path: "/output".into(),
            message: format!(
                "{} sample(s) exceeded 0 dBFS and were clamped when writing pcm16",
                mixed.clipped_samples
            ),
        });
    }

    formora_audio::wav::write_file_atomic(output_path, &mixed.wav_bytes, input.overwrite)?;

    Ok(AudioRenderOutput {
        output: input.output,
        sha256: mixed.sha256,
        sample_rate: formora_core::audio::OUTPUT_SAMPLE_RATE,
        channels: formora_core::audio::OUTPUT_CHANNELS,
        format: input.format,
        frames: mixed.frames,
        duration_seconds: mixed.duration_seconds,
        peak_dbfs: mixed.peak_dbfs,
        rms_dbfs: mixed.rms_dbfs,
        clipped_samples: mixed.clipped_samples,
        events_triggered: mixed.events_triggered,
        voices_stolen: mixed.voices_stolen,
        completed_ticks: runtime.completed_ticks(),
    })
}

// ---- ui.set / ui.layout / ui.render ----

fn register_ui(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let hud_doc = || {
        json!({
            "id": "hud",
            "root": {
                "id": "root_panel",
                "kind": "panel",
                "width": 200,
                "height": 60
            }
        })
    };
    for operation in [
        Operation::edit(
            "ui.set",
            "Create or replace a declarative UI document in game.ui_documents",
            ui_set,
        )
        .example(hud_doc()),
        Operation::query(
            "ui.layout",
            "Evaluate UI node rectangles, visibility, and bound text at a resolution and tick",
            ui_layout,
        )
        .example_after(
            [("ui.set", hud_doc())],
            json!({"id": "hud", "width": 1280, "height": 720}),
        ),
        Operation::external(
            "ui.render",
            "Render a UI document offscreen on the CPU to an 8-bit RGBA PNG file",
            ui_render,
        )
        .example_after(
            [("ui.set", hud_doc())],
            json!({"id": "hud", "width": 320, "height": 180, "output": "hud.png"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UiSetInput {
    /// UI document ID (`1..=128` of `[A-Za-z0-9_-]`).
    id: String,
    /// Root node of the UI tree (depth 1). Pass `null` or `remove: true` to remove the document.
    root: Option<UiNode>,
    /// When true, removes the UI document.
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct UiSetOutput {
    /// UI document ID.
    id: String,
    /// Total node count in the stored document (0 when removed).
    node_count: usize,
    /// True if the document was removed.
    removed: bool,
}

fn ui_set(cx: &mut EditContext, input: UiSetInput) -> Result<UiSetOutput> {
    check_new_id("/id", &input.id)?;
    if input.remove || input.root.is_none() {
        cx.scene_mut().game.ui_documents.remove(&input.id);
        return Ok(UiSetOutput {
            id: input.id,
            node_count: 0,
            removed: true,
        });
    }
    let root = input.root.expect("checked above");
    let doc = UiDocument { root };
    let existing = cx.scene().game.ui_documents.contains_key(&input.id);
    if !existing && cx.scene().game.ui_documents.len() >= MAX_UI_DOCUMENTS {
        return Err(Error::new(
            Code::LimitExceeded,
            "/id",
            format!("at most {MAX_UI_DOCUMENTS} UI documents allowed"),
        ));
    }
    let node_count = validate_ui_document(
        &doc,
        &cx.scene().game.rules.variables,
        &cx.scene().images,
        "",
    )?;
    cx.scene_mut()
        .game
        .ui_documents
        .insert(input.id.clone(), doc);
    Ok(UiSetOutput {
        id: input.id,
        node_count,
        removed: false,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UiLayoutInput {
    /// UI document ID to evaluate.
    id: String,
    /// Viewport width in pixels (`1..=8192`).
    width: u32,
    /// Viewport height in pixels (`1..=8192`).
    height: u32,
    /// Simulation tick at which variables are evaluated (`0..=1,000,000`). Defaults to 0.
    #[serde(default)]
    at_tick: u64,
    /// Fixed tick rate in Hz (`1..=240`). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to a JSON input log file.
    input_log: Option<String>,
    /// Optional path to a local `.ttf` font file for glyph metrics and coverage.
    font: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UiRenderInput {
    /// UI document ID to render.
    id: String,
    /// Output image width in pixels (`1..=8192`).
    width: u32,
    /// Output image height in pixels (`1..=8192`).
    height: u32,
    /// Output PNG file path (must be outside the project folder).
    output: String,
    /// Allow overwriting an existing output PNG. Defaults to false.
    #[serde(default)]
    overwrite: bool,
    /// Simulation tick at which variables are evaluated (`0..=1,000,000`). Defaults to 0.
    #[serde(default)]
    at_tick: u64,
    /// Fixed tick rate in Hz (`1..=240`). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to a JSON input log file.
    input_log: Option<String>,
    /// Optional path to a local `.ttf` font file for text rendering.
    font: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct UiRenderOutput {
    /// UI document ID.
    id: String,
    /// Rendered image width in pixels.
    width: u32,
    /// Rendered image height in pixels.
    height: u32,
    /// Simulation tick represented by the render.
    at_tick: u64,
    /// Output PNG path written.
    output: String,
    /// Byte length of the encoded PNG file.
    bytes: usize,
    /// Number of nodes in the rendered document.
    node_count: usize,
}

fn load_optional_ttf(font_path: Option<&str>) -> Result<Option<TtfFont>> {
    let Some(path_str) = font_path else {
        return Ok(None);
    };
    let path = Path::new(path_str);
    let file = std::fs::File::open(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/font",
            format!("cannot open font file {}: {e}", quoted(path_str)),
        )
    })?;
    let mut bytes = Vec::new();
    file.take((crate::ttf::MAX_TTF_BYTES as u64) + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/font",
                format!("cannot read font file {}: {e}", quoted(path_str)),
            )
        })?;
    Ok(Some(TtfFont::parse(bytes)?))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_ui_variables(
    scene: &Scene,
    tick_rate: u32,
    seed: u64,
    at_tick: u64,
    input_log: Option<&str>,
    load_asset: impl Fn(&AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<BTreeMap<String, GameValue>> {
    let mut runtime = Runtime::from_scene(scene, tick_rate, seed, at_tick)?;
    let events = match input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    validate_input_events(runtime.input_map(), &events, "/input_log")?;
    let script_assets = load_script_assets(scene, load_asset)?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    let use_sys = sys.has_active_components()
        || runtime.has_spatial()
        || runtime.has_ai()
        || events
            .iter()
            .any(|e| e.action == "emit_event" || e.action == "ui.press");
    if use_sys {
        let _ = sys.run_ticks(&mut runtime, at_tick, &events)?;
    } else {
        let _ = runtime.run(at_tick, &events)?;
    }
    let state = runtime.query_state(None, 0, 0);
    Ok(state.variables)
}

fn missing_glyph_warning(doc_id: &str, missing: &[char]) -> Option<Warning> {
    if missing.is_empty() {
        return None;
    }
    let chars: Vec<String> = missing.iter().map(|c| c.to_string()).collect();
    Some(Warning {
        code: Code::UiMissingGlyph,
        path: format!("/{doc_id}"),
        message: format!("missing glyphs in active UI font: {}", chars.join(", ")),
    })
}

fn ui_layout(cx: &mut QueryContext, input: UiLayoutInput) -> Result<UiLayoutResult> {
    check_ui_viewport(input.width, input.height)?;
    let scene = cx.scene()?;
    let doc = scene.game.ui_documents.get(&input.id).ok_or_else(|| {
        Error::new(
            Code::UiUnknownNode,
            "/id",
            format!("UI document {} does not exist", quoted(&input.id)),
        )
        .hint("create it with ui.set first")
    })?;
    let ttf = load_optional_ttf(input.font.as_deref())?;
    let variables = evaluate_ui_variables(
        scene,
        input.tick_rate,
        input.seed,
        input.at_tick,
        input.input_log.as_deref(),
        |id| cx.asset(id),
    )?;
    let result = compute_layout(
        &input.id,
        doc,
        input.width,
        input.height,
        input.at_tick,
        &variables,
        ttf.as_ref(),
    )?;
    if let Some(warning) = missing_glyph_warning(&input.id, &result.missing_glyphs) {
        cx.warn(warning);
    }
    Ok(result)
}

fn collect_image_ids(node: &UiNode, out: &mut BTreeSet<String>) {
    if let Some(id) = &node.image {
        out.insert(id.clone());
    }
    for child in &node.children {
        collect_image_ids(child, out);
    }
}

fn write_bytes_atomic(path: &Path, bytes: &[u8], overwrite: bool, field: &str) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            field,
            "output path must not be empty",
        ));
    }
    if path.exists() && !overwrite {
        return Err(Error::new(
            Code::InputInvalid,
            field,
            format!("output file already exists: {}", path.display()),
        )
        .hint("pass overwrite: true or choose a new path"));
    }
    if path.is_dir() {
        return Err(Error::new(
            Code::InputInvalid,
            field,
            format!("output path is a directory: {}", path.display()),
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(|e| {
            Error::new(
                Code::InputInvalid,
                field,
                format!("cannot create directory {}: {e}", parent.display()),
            )
        })?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| Error::new(Code::InputInvalid, field, "output path needs a filename"))?
        .to_string_lossy();
    let tmp = parent.join(format!(".{name}.formora-{}.tmp", std::process::id()));
    let res = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        std::io::Write::write_all(&mut file, bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::new(
            Code::InputInvalid,
            field,
            format!("failed writing {}: {e}", path.display()),
        ));
    }
    Ok(())
}

fn ui_render(cx: &mut ExternalContext, input: UiRenderInput) -> Result<UiRenderOutput> {
    check_ui_viewport(input.width, input.height)?;
    let out_path = Path::new(&input.output);
    if cx.is_in_project(out_path) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "UI render output path must be outside the project folder",
        )
        .hint("choose a path outside --project"));
    }
    if out_path.exists() && !input.overwrite {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            format!("output file already exists: {}", out_path.display()),
        )
        .hint("pass overwrite: true or choose a new path"));
    }
    let scene = cx.scene()?;
    let doc = scene.game.ui_documents.get(&input.id).ok_or_else(|| {
        Error::new(
            Code::UiUnknownNode,
            "/id",
            format!("UI document {} does not exist", quoted(&input.id)),
        )
        .hint("create it with ui.set first")
    })?;
    let ttf = load_optional_ttf(input.font.as_deref())?;
    let mut img_ids = BTreeSet::new();
    collect_image_ids(&doc.root, &mut img_ids);
    let mut decoded_images = BTreeMap::new();
    for img_id in img_ids {
        let Some(meta) = scene.images.get(&img_id) else {
            return Err(Error::new(
                Code::PaintImageNotFound,
                "",
                format!("UI image asset {} does not exist", quoted(&img_id)),
            ));
        };
        let bytes = cx.asset(&meta.asset.id())?;
        let (w, h, pixels) = decode_rgba8_png(&bytes, &format!("/images/{img_id}"))?;
        decoded_images.insert(
            img_id,
            DecodedImage {
                width: w,
                height: h,
                pixels,
            },
        );
    }
    let variables = evaluate_ui_variables(
        scene,
        input.tick_rate,
        input.seed,
        input.at_tick,
        input.input_log.as_deref(),
        |id| cx.asset(id),
    )?;
    let (layout, png_bytes) = render_ui_png(
        &input.id,
        doc,
        input.width,
        input.height,
        input.at_tick,
        &variables,
        &decoded_images,
        ttf.as_ref(),
    )?;
    write_bytes_atomic(out_path, &png_bytes, input.overwrite, "/output")?;
    if let Some(warning) = missing_glyph_warning(&input.id, &layout.missing_glyphs) {
        cx.warn(warning);
    }
    Ok(UiRenderOutput {
        id: input.id,
        width: input.width,
        height: input.height,
        at_tick: input.at_tick,
        output: input.output,
        bytes: png_bytes.len(),
        node_count: layout.nodes.len(),
    })
}
