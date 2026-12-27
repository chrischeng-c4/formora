//! Non-linear animation (NLA) track and strip evaluation.
//! Supports `replace` and `additive` blend modes, `blend_in`/`blend_out`, `repeat`, `scale`,
//! `influence`, and bone masks. See `docs/anim-blending.md#nla-tracks-and-strips`.
use crate::curve::{sample_channel, sample_quaternion};
use formora_core::anim::{Action, Channel, PropertyTarget, parse_target};
use formora_core::anim_graph::{NlaBlendMode, NlaStrip};
use formora_core::error::{Code, Error, quoted};
use formora_core::motion::{BonePose, RigData, euler_degrees_to_quat};
use formora_core::scene::Scene;
use glam::{DQuat, DVec3};
use std::collections::{BTreeMap, BTreeSet};

/// Blends two `BonePose` values by weight `w` in `[0, 1]` using shortest-arc quaternion slerp.
pub fn blend_pose(a: &BonePose, b: &BonePose, w: f64) -> BonePose {
    let w = w.clamp(0.0, 1.0);
    let ta = DVec3::from_array(a.translation);
    let tb = DVec3::from_array(b.translation);
    let sa = DVec3::from_array(a.scale);
    let sb = DVec3::from_array(b.scale);
    let qa = DQuat::from_array(a.rotation).normalize();
    let qb = DQuat::from_array(b.rotation).normalize();
    let qb_aligned = if qa.dot(qb) < 0.0 { -qb } else { qb };
    BonePose {
        translation: ta.lerp(tb, w).to_array(),
        rotation: qa.slerp(qb_aligned, w).normalize().to_array(),
        scale: sa.lerp(sb, w).to_array(),
    }
}

/// Applies an additive pose delta (`strip` relative to `reference`) onto `current`, scaled by `w`.
pub fn apply_additive(
    current: &BonePose,
    strip: &BonePose,
    reference: &BonePose,
    w: f64,
) -> BonePose {
    let w = w.clamp(0.0, 1.0);
    let ct = DVec3::from_array(current.translation);
    let st = DVec3::from_array(strip.translation);
    let rt = DVec3::from_array(reference.translation);

    let cq = DQuat::from_array(current.rotation).normalize();
    let sq = DQuat::from_array(strip.rotation).normalize();
    let rq = DQuat::from_array(reference.rotation).normalize();
    let delta_q = (rq.inverse() * sq).normalize();
    let delta_aligned = if delta_q.w < 0.0 { -delta_q } else { delta_q };
    let weighted_delta = DQuat::IDENTITY.slerp(delta_aligned, w).normalize();

    let mut scale = current.scale;
    for (i, s) in scale.iter_mut().enumerate() {
        if libm::fabs(reference.scale[i]) > 1e-12 {
            let ratio = strip.scale[i] / reference.scale[i];
            *s = current.scale[i] * (1.0 + (ratio - 1.0) * w);
        }
    }

    BonePose {
        translation: (ct + (st - rt) * w).to_array(),
        rotation: (cq * weighted_delta).normalize().to_array(),
        scale,
    }
}

/// Computes an NLA strip's effective blend weight and local action time at `global_time`.
/// Returns `None` when `global_time` lies outside `[strip.start, strip.start + duration]`.
pub fn strip_weight_and_time(
    strip: &NlaStrip,
    action: &Action,
    global_time: f64,
) -> Option<(f64, f64)> {
    let base_dur = (action.end - action.start).max(0.0);
    let total_dur = base_dur * strip.repeat * strip.scale;
    if global_time < strip.start || global_time > strip.start + total_dur {
        return None;
    }
    let elapsed = global_time - strip.start;
    let remaining = total_dur - elapsed;
    let mut w = strip.influence.clamp(0.0, 1.0);
    if strip.blend_in > 0.0 && elapsed < strip.blend_in {
        w *= (elapsed / strip.blend_in).clamp(0.0, 1.0);
    }
    if strip.blend_out > 0.0 && remaining < strip.blend_out {
        w *= (remaining / strip.blend_out).clamp(0.0, 1.0);
    }
    let action_time = if base_dur <= 1e-12 {
        action.start
    } else {
        let local = (elapsed / strip.scale).rem_euclid(base_dur);
        action.start + local
    };
    Some((w, action_time))
}

/// Samples all bone local poses from a single `Action` at `time` (seconds).
pub fn sample_action_bone_poses(
    action: &Action,
    rig_id: &str,
    rig_data: &RigData,
    time: f64,
) -> Result<BTreeMap<String, BonePose>, Error> {
    let mut poses: BTreeMap<String, BonePose> = rig_data
        .bones
        .keys()
        .map(|name| (name.clone(), BonePose::default()))
        .collect();
    let mut quat_groups: BTreeMap<String, [Option<&Channel>; 4]> = BTreeMap::new();
    let mut euler_groups: BTreeMap<String, [Option<&Channel>; 3]> = BTreeMap::new();

    for (ptr, channel) in &action.channels {
        let Some(target) = parse_target(ptr) else {
            continue;
        };
        match target {
            PropertyTarget::RigBoneTranslation { rig, bone, axis } if rig == rig_id => {
                if let Some(val) = sample_channel(channel, time)? {
                    if let Some(pose) = poses.get_mut(&bone) {
                        pose.translation[axis] = val;
                    }
                }
            }
            PropertyTarget::RigBoneScale { rig, bone, axis } if rig == rig_id => {
                if let Some(val) = sample_channel(channel, time)? {
                    if let Some(pose) = poses.get_mut(&bone) {
                        pose.scale[axis] = val;
                    }
                }
            }
            PropertyTarget::RigBoneRotationQuat {
                rig,
                bone,
                component,
            } if rig == rig_id => {
                quat_groups.entry(bone).or_insert([None; 4])[component] = Some(channel);
            }
            PropertyTarget::RigBoneRotationEulerDegrees { rig, bone, axis } if rig == rig_id => {
                euler_groups.entry(bone).or_insert([None; 3])[axis] = Some(channel);
            }
            _ => {}
        }
    }

    for (bone, channels) in quat_groups {
        let q = sample_quaternion(channels, [0.0, 0.0, 0.0, 1.0], time)?;
        if let Some(pose) = poses.get_mut(&bone) {
            pose.rotation = q;
        }
    }
    for (bone, channels) in euler_groups {
        let mut deg = [0.0_f64; 3];
        for (axis, ch) in channels.into_iter().enumerate() {
            if let Some(channel) = ch {
                if let Some(val) = sample_channel(channel, time)? {
                    deg[axis] = val;
                }
            }
        }
        if let Some(pose) = poses.get_mut(&bone) {
            pose.rotation = euler_degrees_to_quat(deg).to_array();
        }
    }

    Ok(poses)
}

/// Evaluates all NLA tracks on `rig_id` at `time` (seconds).
pub fn evaluate_nla(
    scene: &Scene,
    rig_id: &str,
    time: f64,
) -> Result<BTreeMap<String, BonePose>, Error> {
    let rig_data = scene.rigs.get(rig_id).ok_or_else(|| {
        Error::new(
            Code::RigNotFound,
            "/rig",
            format!("there is no rig {}", quoted(rig_id)),
        )
    })?;
    let mut poses: BTreeMap<String, BonePose> = rig_data
        .bones
        .keys()
        .map(|name| (name.clone(), BonePose::default()))
        .collect();

    let Some(tracks) = scene.nla_tracks.get(rig_id) else {
        return Ok(poses);
    };

    for track in tracks {
        if track.muted {
            continue;
        }
        for strip in &track.strips {
            let action = scene.actions.get(&strip.action).ok_or_else(|| {
                Error::new(
                    Code::AnimActionNotFound,
                    "/action",
                    format!("there is no action {}", quoted(&strip.action)),
                )
            })?;
            let Some((w, action_time)) = strip_weight_and_time(strip, action, time) else {
                continue;
            };
            if w <= 0.0 {
                continue;
            }
            let mask: Option<BTreeSet<&str>> =
                (!strip.mask.is_empty()).then(|| strip.mask.iter().map(String::as_str).collect());
            let strip_poses = sample_action_bone_poses(action, rig_id, rig_data, action_time)?;
            let ref_poses = if strip.blend_mode == NlaBlendMode::Additive {
                Some(sample_action_bone_poses(
                    action,
                    rig_id,
                    rig_data,
                    action.start,
                )?)
            } else {
                None
            };

            for (bone, strip_pose) in strip_poses {
                if let Some(m) = &mask {
                    if !m.contains(bone.as_str()) {
                        continue;
                    }
                }
                if let Some(cur) = poses.get_mut(&bone) {
                    *cur = match strip.blend_mode {
                        NlaBlendMode::Replace => blend_pose(cur, &strip_pose, w),
                        NlaBlendMode::Additive => {
                            let reference = ref_poses
                                .as_ref()
                                .and_then(|r| r.get(&bone))
                                .cloned()
                                .unwrap_or_default();
                            apply_additive(cur, &strip_pose, &reference, w)
                        }
                    };
                }
            }
        }
    }

    Ok(poses)
}
