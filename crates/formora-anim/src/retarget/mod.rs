//! Animation retargeting and root-motion extraction/removal (`#164`, `0.4-06`).
//! See `docs/retargeting.md`.
pub mod apply;
pub mod mapping;
pub mod root_motion;

use self::apply::{apply_retarget, missing_map_err};
use self::mapping::build_retarget_map;
use self::root_motion::{
    RootMotionAxes, RootMotionRemoveMode, extract_root_motion, remove_root_motion,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{EditContext, Operation, RegistrationError, Registry, Result};
use formora_core::retarget::ChainMapping;
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// Registers `retarget.map_set`, `retarget.apply`, `anim.root_motion_extract`, and
/// `anim.root_motion_remove`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let rig_a = || {
        (
            "rig.template",
            json!({"kind": "biped", "rig": "hero", "mesh": "hero_mesh", "height": 1.8}),
        )
    };
    let rig_b = || {
        (
            "rig.template",
            json!({"kind": "biped", "rig": "giant", "mesh": "giant_mesh", "height": 3.6}),
        )
    };
    let walk = || {
        (
            "anim.action_create",
            json!({"action": "walk", "fps": 30, "start": 0.0, "end": 1.0, "loop": true}),
        )
    };
    let map = || {
        (
            "retarget.map_set",
            json!({"map": "a_to_b", "source": "hero", "target": "giant", "auto": true}),
        )
    };
    let walk_rm = || {
        (
            "anim.root_motion_extract",
            json!({"action": "walk", "rig": "hero", "axes": "xy,yaw", "new_action": "walk_rm"}),
        )
    };

    for op in [
        Operation::edit(
            "retarget.map_set",
            "Create or replace a bone and chain retarget map between two rigs (auto or explicit)",
            map_set_op,
        )
        .example_after([rig_a(), rig_b()], map().1),
        Operation::edit(
            "retarget.apply",
            "Retarget an animation action onto a target rig using a saved retarget map",
            apply_op,
        )
        .example_after(
            [rig_a(), rig_b(), walk(), map()],
            json!({
                "map": "a_to_b",
                "action": "walk",
                "new_action": "giant_walk",
                "foot_lock": true
            }),
        ),
        Operation::edit(
            "anim.root_motion_extract",
            "Extract hips horizontal translation and yaw onto the root bone into a new action",
            root_motion_extract_op,
        )
        .example_after([rig_a(), walk()], walk_rm().1),
        Operation::edit(
            "anim.root_motion_remove",
            "Discard root motion (in_place) or merge it back onto hips (merge_to_hips) into a new action",
            root_motion_remove_op,
        )
        .example_after(
            [rig_a(), walk(), walk_rm()],
            json!({
                "action": "walk_rm",
                "rig": "hero",
                "mode": "in_place",
                "new_action": "walk_ip"
            }),
        ),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

// ---- retarget.map_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MapSetInput {
    /// Retarget map ID (`1..=128` ASCII ID chars).
    map: String,
    /// Existing source rig ID.
    source: String,
    /// Existing target rig ID.
    target: String,
    /// Automatically match bones by normalized name and hierarchy. Defaults to `false`.
    #[serde(default)]
    auto: bool,
    /// Optional explicit source-bone -> target-bone overrides.
    #[serde(default)]
    bones: BTreeMap<String, String>,
    /// Optional explicit chain overrides (`hips`, `left_leg`, `right_leg`, `spine`, etc.).
    #[serde(default)]
    chains: BTreeMap<String, ChainMapping>,
    /// Optional explicit root bone name on the source rig.
    #[serde(default)]
    source_root: Option<String>,
    /// Optional explicit root bone name on the target rig.
    #[serde(default)]
    target_root: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct MapSetResult {
    map: String,
    source: String,
    target: String,
    bones: BTreeMap<String, String>,
    chains: BTreeMap<String, ChainMapping>,
    unmapped: Vec<String>,
}

fn map_set_op(cx: &mut EditContext, input: MapSetInput) -> Result<MapSetResult> {
    check_new_id("/map", &input.map)?;
    let (src_rig, dst_rig) = {
        let scene = cx.scene();
        let src = scene
            .rigs
            .get(&input.source)
            .ok_or_else(|| {
                Error::new(
                    Code::RigNotFound,
                    "/source",
                    format!("there is no rig {}", quoted(&input.source)),
                )
            })?
            .clone();
        let dst = scene
            .rigs
            .get(&input.target)
            .ok_or_else(|| {
                Error::new(
                    Code::RigNotFound,
                    "/target",
                    format!("there is no rig {}", quoted(&input.target)),
                )
            })?
            .clone();
        (src, dst)
    };

    let map = build_retarget_map(
        &input.source,
        &src_rig,
        &input.target,
        &dst_rig,
        input.auto,
        input.bones,
        input.chains,
        input.source_root,
        input.target_root,
    )?;

    let result = MapSetResult {
        map: input.map.clone(),
        source: map.source.clone(),
        target: map.target.clone(),
        bones: map.bones.clone(),
        chains: map.chains.clone(),
        unmapped: map.unmapped.clone(),
    };
    cx.scene_mut().retarget_maps.insert(input.map, map);
    Ok(result)
}

// ---- retarget.apply ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ApplyInput {
    /// Existing retarget map ID.
    map: String,
    /// Existing source action ID.
    action: String,
    /// ID for the new retargeted action (must not already exist).
    new_action: String,
    /// Lock feet to ground anchors during contact event intervals. Defaults to `false`.
    #[serde(default)]
    foot_lock: bool,
}

#[derive(Serialize, JsonSchema)]
struct ApplyResult {
    map: String,
    action: String,
    new_action: String,
    source_rig: String,
    target_rig: String,
    leg_length_ratio: f64,
    foot_lock: bool,
    channel_count: usize,
    key_count: usize,
}

fn ensure_new_action(cx: &EditContext, new_action: &str) -> Result<()> {
    check_new_id("/new_action", new_action)?;
    if cx.scene().actions.contains_key(new_action) {
        return Err(Error::new(
            Code::AnimActionExists,
            "/new_action",
            format!("action {} already exists", quoted(new_action)),
        ));
    }
    Ok(())
}

fn apply_op(cx: &mut EditContext, input: ApplyInput) -> Result<ApplyResult> {
    ensure_new_action(cx, &input.new_action)?;
    let (map, src_rig, dst_rig, action) = {
        let scene = cx.scene();
        let map = scene
            .retarget_maps
            .get(&input.map)
            .ok_or_else(|| missing_map_err(&input.map))?
            .clone();
        let action = scene
            .actions
            .get(&input.action)
            .ok_or_else(|| {
                Error::new(
                    Code::AnimActionNotFound,
                    "/action",
                    format!("there is no action {}", quoted(&input.action)),
                )
            })?
            .clone();
        let src_rig = scene
            .rigs
            .get(&map.source)
            .ok_or_else(|| {
                Error::new(
                    Code::RigNotFound,
                    "/map/source",
                    format!("there is no rig {}", quoted(&map.source)),
                )
            })?
            .clone();
        let dst_rig = scene
            .rigs
            .get(&map.target)
            .ok_or_else(|| {
                Error::new(
                    Code::RigNotFound,
                    "/map/target",
                    format!("there is no rig {}", quoted(&map.target)),
                )
            })?
            .clone();
        (map, src_rig, dst_rig, action)
    };

    let summary = apply_retarget(&map, &src_rig, &dst_rig, &action, input.foot_lock)?;
    cx.scene_mut()
        .actions
        .insert(input.new_action.clone(), summary.action);

    Ok(ApplyResult {
        map: input.map,
        action: input.action,
        new_action: input.new_action,
        source_rig: map.source,
        target_rig: map.target,
        leg_length_ratio: summary.leg_length_ratio,
        foot_lock: input.foot_lock,
        channel_count: summary.channel_count,
        key_count: summary.key_count,
    })
}

// ---- anim.root_motion_extract / anim.root_motion_remove ----

/// Comma-separated axis list (e.g. `"xy,yaw"`) or JSON array of axis tokens.
#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
enum AxesArg {
    Csv(String),
    List(Vec<String>),
}

impl Default for AxesArg {
    fn default() -> Self {
        Self::Csv("xy,yaw".into())
    }
}

impl AxesArg {
    fn parse(self) -> Result<RootMotionAxes> {
        let tokens: Vec<String> = match self {
            Self::Csv(s) => s.split(',').map(|x| x.trim().to_owned()).collect(),
            Self::List(v) => v,
        };
        RootMotionAxes::parse(&tokens)
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RootMotionExtractInput {
    /// Existing source action ID.
    action: String,
    /// Existing rig ID containing a `root` bone.
    rig: String,
    /// Axes to extract (`x`, `y`, `z`, `xy`, `xz`, `yz`, `xyz`, `yaw`). Defaults to `"xy,yaw"`.
    #[serde(default)]
    axes: AxesArg,
    /// ID for the new action (must not already exist).
    new_action: String,
}

#[derive(Serialize, JsonSchema)]
struct RootMotionExtractResult {
    action: String,
    new_action: String,
    rig: String,
    axes: Vec<&'static str>,
    root_bone: String,
    hips_bone: String,
    loop_playback: bool,
    channel_count: usize,
}

fn root_motion_extract_op(
    cx: &mut EditContext,
    input: RootMotionExtractInput,
) -> Result<RootMotionExtractResult> {
    ensure_new_action(cx, &input.new_action)?;
    let axes = input.axes.parse()?;
    let (rig_data, action) = {
        let scene = cx.scene();
        let rig = scene
            .rigs
            .get(&input.rig)
            .ok_or_else(|| {
                Error::new(
                    Code::RigNotFound,
                    "/rig",
                    format!("there is no rig {}", quoted(&input.rig)),
                )
            })?
            .clone();
        let action = scene
            .actions
            .get(&input.action)
            .ok_or_else(|| {
                Error::new(
                    Code::AnimActionNotFound,
                    "/action",
                    format!("there is no action {}", quoted(&input.action)),
                )
            })?
            .clone();
        (rig, action)
    };
    let loop_playback = action.loop_playback;
    let summary = extract_root_motion(&input.rig, &rig_data, &action, axes)?;
    cx.scene_mut()
        .actions
        .insert(input.new_action.clone(), summary.action);
    Ok(RootMotionExtractResult {
        action: input.action,
        new_action: input.new_action,
        rig: input.rig,
        axes: axes.to_labels(),
        root_bone: summary.root_bone,
        hips_bone: summary.hips_bone,
        loop_playback,
        channel_count: summary.channel_count,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RootMotionRemoveInput {
    /// Existing source action ID.
    action: String,
    /// Existing rig ID containing a `root` bone.
    rig: String,
    /// Removal mode: `in_place` (discard root motion) or `merge_to_hips` (transfer back to hips).
    mode: RootMotionRemoveMode,
    /// Axes to remove/merge. Defaults to `"xy,yaw"`.
    #[serde(default)]
    axes: AxesArg,
    /// ID for the new action (must not already exist).
    new_action: String,
}

#[derive(Serialize, JsonSchema)]
struct RootMotionRemoveResult {
    action: String,
    new_action: String,
    rig: String,
    mode: RootMotionRemoveMode,
    axes: Vec<&'static str>,
    root_bone: String,
    hips_bone: String,
    channel_count: usize,
}

fn root_motion_remove_op(
    cx: &mut EditContext,
    input: RootMotionRemoveInput,
) -> Result<RootMotionRemoveResult> {
    ensure_new_action(cx, &input.new_action)?;
    let axes = input.axes.parse()?;
    let (rig_data, action) = {
        let scene = cx.scene();
        let rig = scene
            .rigs
            .get(&input.rig)
            .ok_or_else(|| {
                Error::new(
                    Code::RigNotFound,
                    "/rig",
                    format!("there is no rig {}", quoted(&input.rig)),
                )
            })?
            .clone();
        let action = scene
            .actions
            .get(&input.action)
            .ok_or_else(|| {
                Error::new(
                    Code::AnimActionNotFound,
                    "/action",
                    format!("there is no action {}", quoted(&input.action)),
                )
            })?
            .clone();
        (rig, action)
    };
    let summary = remove_root_motion(&input.rig, &rig_data, &action, input.mode, axes)?;
    cx.scene_mut()
        .actions
        .insert(input.new_action.clone(), summary.action);
    Ok(RootMotionRemoveResult {
        action: input.action,
        new_action: input.new_action,
        rig: input.rig,
        mode: input.mode,
        axes: axes.to_labels(),
        root_bone: summary.root_bone,
        hips_bone: summary.hips_bone,
        channel_count: summary.channel_count,
    })
}
