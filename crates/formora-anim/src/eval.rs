//! Deterministic evaluation of actions and drivers in canonical 0.4 order:
//! action / blending -> driver -> (constraint & IK -> shape key -> skinning in later issues).
use crate::curve::{sample_channel, sample_quaternion};
use crate::driver::{eval_expression, parse_expression, topological_order};
use formora_core::anim::{
    AnimRotationMode, Channel, PropertyTarget, check_rotation_mode_conflict, parse_target,
    read_target_value,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::scene::Scene;
use std::collections::{BTreeMap, BTreeSet};

/// Evaluates an optional action and all scene drivers at `time` (seconds).
/// Returns sampled property values keyed by canonical JSON Pointer.
pub fn sample_scene(
    scene: &Scene,
    action_id: Option<&str>,
    time: f64,
) -> Result<BTreeMap<String, f64>, Error> {
    if !time.is_finite() {
        return Err(Error::new(
            Code::AnimValueNotFinite,
            "/time",
            "sample time must be finite",
        ));
    }
    let mut values = BTreeMap::new();

    // Stage 1: action channels (shortest-arc normalized for quaternion groups).
    if let Some(id) = action_id {
        let action = scene.actions.get(id).ok_or_else(|| {
            Error::new(
                Code::AnimActionNotFound,
                "/action",
                format!("there is no action {}", quoted(id)),
            )
            .hint("create it with anim.action_create")
        })?;
        // Guard against any mixed rotation channels.
        let mut seen: Vec<&str> = Vec::new();
        for ptr in action.channels.keys() {
            if let Some(target) = parse_target(ptr) {
                check_rotation_mode_conflict(id, seen.iter().copied(), &target, "/action")?;
            }
            seen.push(ptr.as_str());
        }

        let mut quat_groups: BTreeMap<String, [Option<&Channel>; 4]> = BTreeMap::new();
        let mut bone_quat_groups: BTreeMap<(String, String), [Option<&Channel>; 4]> =
            BTreeMap::new();
        for (ptr, channel) in &action.channels {
            match parse_target(ptr) {
                Some(PropertyTarget::EntityRotationQuat { id: eid, component }) => {
                    let entry = quat_groups.entry(eid).or_insert([None; 4]);
                    entry[component] = Some(channel);
                    continue;
                }
                Some(PropertyTarget::RigBoneRotationQuat {
                    rig,
                    bone,
                    component,
                }) => {
                    let entry = bone_quat_groups.entry((rig, bone)).or_insert([None; 4]);
                    entry[component] = Some(channel);
                    continue;
                }
                _ => {}
            }
            if let Some(val) = sample_channel(channel, time)? {
                values.insert(ptr.clone(), val);
            }
        }
        for (eid, channels) in quat_groups {
            let resting = scene
                .entities
                .get(&eid)
                .map(|e| e.transform.rotation.quaternion().to_array())
                .ok_or_else(|| {
                    Error::new(
                        Code::AnimTargetNotFound,
                        "/action",
                        format!("entity {} does not exist", quoted(&eid)),
                    )
                })?;
            let q = sample_quaternion(channels, resting, time)?;
            for (comp, value) in q.into_iter().enumerate() {
                values.insert(format!("/entities/{eid}/rotation/{comp}"), value);
            }
        }
        for ((rig_id, bone_name), channels) in bone_quat_groups {
            let rig_data = scene.rigs.get(&rig_id).ok_or_else(|| {
                Error::new(
                    Code::AnimTargetNotFound,
                    "/action",
                    format!("rig {} does not exist", quoted(&rig_id)),
                )
            })?;
            if !rig_data.bones.contains_key(&bone_name) {
                return Err(Error::new(
                    Code::AnimTargetNotFound,
                    "/action",
                    format!(
                        "bone {} does not exist in rig {}",
                        quoted(&bone_name),
                        quoted(&rig_id)
                    ),
                ));
            }
            let resting = rig_data
                .pose
                .get(&bone_name)
                .map_or([0.0, 0.0, 0.0, 1.0], |p| p.rotation);
            let q = sample_quaternion(channels, resting, time)?;
            for (comp, value) in q.into_iter().enumerate() {
                values.insert(
                    format!("/rigs/{rig_id}/bones/{bone_name}/rotation/{comp}"),
                    value,
                );
            }
        }
    }

    // Stage 2: drivers in deterministic topological order.
    let order = topological_order(&scene.drivers)?;
    for target_ptr in order {
        let driver = &scene.drivers[&target_ptr];
        let allowed: BTreeSet<String> = driver.variables.keys().cloned().collect();
        let expr = parse_expression(&driver.expression, "/expression", Some(&allowed))?;
        let mut var_values = BTreeMap::new();
        for (var_name, var_ptr) in &driver.variables {
            let val = if let Some(&animated) = values.get(var_ptr) {
                animated
            } else {
                let target = parse_target(var_ptr).ok_or_else(|| {
                    Error::new(
                        Code::AnimTargetNotFound,
                        "/variables",
                        format!("invalid target {}", quoted(var_ptr)),
                    )
                })?;
                read_target_value(scene, "/variables", &target)?
            };
            var_values.insert(var_name.clone(), val);
        }
        let result = eval_expression(&expr, &var_values, &target_ptr)?;
        values.insert(target_ptr, result);
    }

    Ok(values)
}

/// Checks whether an action contains a rotation mode for the given entity.
pub fn action_rotation_mode(
    action_channels: &BTreeMap<String, Channel>,
    entity_id: &str,
) -> Option<AnimRotationMode> {
    for ptr in action_channels.keys() {
        if let Some((id, mode)) =
            parse_target(ptr).and_then(|t| t.rotation_mode().map(|(i, m)| (i.to_owned(), m)))
        {
            if id == entity_id {
                return Some(mode);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::anim::{Action, Driver, Extrapolation, Interpolation, Keyframe};
    use formora_core::scene::{Entity, EntityKind, Transform};

    fn scene_with_cube() -> Scene {
        let mut scene = Scene::default();
        scene.entities.insert(
            "cube".into(),
            Entity {
                name: "cube".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        scene.entities.insert(
            "target".into(),
            Entity {
                name: "target".into(),
                parent: None,
                transform: Transform {
                    translation: [2.0, 0.0, 0.0],
                    ..Transform::default()
                },
                content: EntityKind::Empty,
            },
        );
        scene
    }

    #[test]
    fn samples_action_quaternion_and_drivers_in_order() {
        let mut scene = scene_with_cube();
        let mut channels = BTreeMap::new();
        channels.insert(
            "/entities/cube/translation/0".into(),
            Channel {
                extrapolation: Extrapolation::Hold,
                keys: vec![
                    Keyframe {
                        time: 0.0,
                        value: 0.0,
                        interpolation: Interpolation::Linear,
                        in_tangent: None,
                        out_tangent: None,
                    },
                    Keyframe {
                        time: 1.0,
                        value: 4.0,
                        interpolation: Interpolation::Linear,
                        in_tangent: None,
                        out_tangent: None,
                    },
                ],
            },
        );
        channels.insert(
            "/entities/cube/rotation/3".into(),
            Channel {
                extrapolation: Extrapolation::Hold,
                keys: vec![
                    Keyframe {
                        time: 0.0,
                        value: 1.0,
                        interpolation: Interpolation::Linear,
                        in_tangent: None,
                        out_tangent: None,
                    },
                    Keyframe {
                        time: 1.0,
                        value: -1.0,
                        interpolation: Interpolation::Linear,
                        in_tangent: None,
                        out_tangent: None,
                    },
                ],
            },
        );
        assert_eq!(
            action_rotation_mode(&channels, "cube"),
            Some(AnimRotationMode::Quaternion)
        );
        assert_eq!(action_rotation_mode(&channels, "other"), None);

        scene.actions.insert(
            "move".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                channels,
                events: Vec::new(),
            },
        );
        // Driver reads animated x (2.0 at t=0.5) AND resting target x (2.0).
        scene.drivers.insert(
            "/entities/target/translation/2".into(),
            Driver {
                expression: "x + rest".into(),
                variables: BTreeMap::from([
                    ("x".into(), "/entities/cube/translation/0".into()),
                    ("rest".into(), "/entities/target/translation/0".into()),
                ]),
            },
        );

        let vals = sample_scene(&scene, Some("move"), 0.5).unwrap();
        assert!((vals["/entities/cube/translation/0"] - 2.0).abs() < 1e-12);
        // All 4 normalized quaternion components must be emitted when any quaternion channel exists.
        for c in 0..4 {
            assert!(
                vals.contains_key(&format!("/entities/cube/rotation/{c}")),
                "missing /entities/cube/rotation/{c}"
            );
        }
        assert!((vals["/entities/cube/rotation/3"].abs() - 1.0).abs() < 1e-12);
        assert!((vals["/entities/target/translation/2"] - 4.0).abs() < 1e-12);
    }

    #[test]
    fn sample_scene_error_paths() {
        let mut scene = scene_with_cube();
        assert_eq!(
            sample_scene(&scene, None, f64::NAN).unwrap_err().code,
            Code::AnimValueNotFinite
        );
        assert_eq!(
            sample_scene(&scene, Some("missing"), 0.0).unwrap_err().code,
            Code::AnimActionNotFound
        );
        // Missing entity for quaternion channel.
        scene.actions.insert(
            "bad_quat".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                channels: BTreeMap::from([(
                    "/entities/ghost/rotation/3".into(),
                    Channel::default(),
                )]),
                events: Vec::new(),
            },
        );
        assert_eq!(
            sample_scene(&scene, Some("bad_quat"), 0.0)
                .unwrap_err()
                .code,
            Code::AnimTargetNotFound
        );
        // Invalid variable target pointer inside driver.
        scene.drivers.insert(
            "/entities/target/translation/0".into(),
            Driver {
                expression: "bad".into(),
                variables: BTreeMap::from([("bad".into(), "/invalid/pointer".into())]),
            },
        );
        assert_eq!(
            sample_scene(&scene, None, 0.0).unwrap_err().code,
            Code::AnimTargetNotFound
        );

        // Bone quaternion sampling (valid, missing bone, and missing rig).
        let mut s2 = Scene::default();
        s2.rigs.insert(
            "hero".into(),
            formora_core::motion::RigData {
                bones: BTreeMap::from([(
                    "arm.L".into(),
                    formora_core::motion::Bone {
                        parent: None,
                        head: [0.0, 0.0, 0.0],
                        tail: [0.0, 0.0, 1.0],
                        roll: 0.0,
                    },
                )]),
                pose: BTreeMap::new(),
            },
        );
        s2.actions.insert(
            "q_ok".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                channels: BTreeMap::from([(
                    "/rigs/hero/bones/arm.L/rotation/3".into(),
                    Channel {
                        extrapolation: Extrapolation::Hold,
                        keys: vec![
                            Keyframe {
                                time: 0.0,
                                value: 1.0,
                                interpolation: Interpolation::Linear,
                                in_tangent: None,
                                out_tangent: None,
                            },
                            Keyframe {
                                time: 1.0,
                                value: -1.0,
                                interpolation: Interpolation::Linear,
                                in_tangent: None,
                                out_tangent: None,
                            },
                        ],
                    },
                )]),
                events: Vec::new(),
            },
        );
        let vals = sample_scene(&s2, Some("q_ok"), 0.5).unwrap();
        assert!((vals["/rigs/hero/bones/arm.L/rotation/3"].abs() - 1.0).abs() < 1e-12);

        s2.actions.insert(
            "q_no_bone".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                channels: BTreeMap::from([(
                    "/rigs/hero/bones/missing/rotation/3".into(),
                    Channel::default(),
                )]),
                events: Vec::new(),
            },
        );
        assert_eq!(
            sample_scene(&s2, Some("q_no_bone"), 0.0).unwrap_err().code,
            Code::AnimTargetNotFound
        );
        s2.actions.insert(
            "q_no_rig".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                channels: BTreeMap::from([(
                    "/rigs/ghost/bones/arm.L/rotation/3".into(),
                    Channel::default(),
                )]),
                events: Vec::new(),
            },
        );
        assert_eq!(
            sample_scene(&s2, Some("q_no_rig"), 0.0).unwrap_err().code,
            Code::AnimTargetNotFound
        );
    }
}
