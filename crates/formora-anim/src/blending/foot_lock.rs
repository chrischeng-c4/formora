//! Contact-interval foot locking via `0.4-03` IK (`solve_two_bone_ik` / `solve_fabrik`)
//! and horizontal foot-slide measurement. See `docs/anim-blending.md#foot-lock`.
use crate::constraints::{solve_fabrik, solve_two_bone_ik};
use formora_core::anim::Action;
use formora_core::anim_graph::FootLockFoot;
use formora_core::error::{Code, Error, quoted};
use formora_core::motion::{BonePose, Rig, RigData};
use formora_core::scene::Scene;
use glam::{DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;

/// Runtime anchor tracking state for one foot during simulation.
#[derive(Debug, Clone, Default)]
pub struct FootLockState {
    pub locked: bool,
    pub anchor: Option<DVec3>,
    pub elapsed_in_contact: f64,
    pub release_elapsed: f64,
}

/// Checks whether `event_name` is active using a linearly blended normalized cyclic contact window
/// across weighted actions (`(action_id, action_time, weight)`).
///
/// Merges wrap-around pairs touching `act.end` and `act.start` (e.g. `contact.R` `[0.5, 1.0]` +
/// `[0.0, 0.1]` -> `start = 0.5, len = 0.6`), blends `norm_start` on the unit circle, and blends
/// `norm_len = sum(w_i * norm_len_i)`. Falls back to `in_contact_weight >= 0.5` only if an action
/// has multiple non-wrapping disjoint intervals in a single cycle.
pub fn blended_contact_active(
    scene: &Scene,
    active_actions: &[(String, f64, f64)],
    event_name: &str,
) -> bool {
    let mut weight_sum = 0.0_f64;
    let mut u_cos = 0.0_f64;
    let mut u_sin = 0.0_f64;
    let mut start_cos = 0.0_f64;
    let mut start_sin = 0.0_f64;
    let mut len_sum = 0.0_f64;
    let mut fallback_needed = false;
    let mut fallback_in_contact = 0.0_f64;

    for (act_id, act_t, w) in active_actions {
        if *w <= 0.0 {
            continue;
        }
        let Some(act) = scene.actions.get(act_id) else {
            continue;
        };
        let dur = act.end - act.start;
        if dur <= 1e-12 {
            continue;
        }
        let u = ((*act_t - act.start) / dur).rem_euclid(1.0);
        let tau = 2.0 * std::f64::consts::PI;
        let matching: Vec<(f64, f64)> = act
            .events
            .iter()
            .filter(|ev| ev.name == event_name)
            .map(|ev| {
                let f = ((ev.from - act.start) / dur).clamp(0.0, 1.0);
                let t = ((ev.to - act.start) / dur).clamp(0.0, 1.0);
                (f, t)
            })
            .collect();

        if matching.iter().any(|&(f, t)| u >= f && u <= t) {
            fallback_in_contact += *w;
        }

        let cyclic_window = match matching.as_slice() {
            [] => Some((0.0, 0.0)),
            &[(f, t)] => Some((f, (t - f).max(0.0))),
            &[(f0, t0), (f1, t1)] => {
                // Merge wrap-around pair touching 0.0 and 1.0.
                let (lo, hi) = if f0 <= f1 {
                    ((f0, t0), (f1, t1))
                } else {
                    ((f1, t1), (f0, t0))
                };
                if lo.0 <= 1e-6 && hi.1 >= 1.0 - 1e-6 {
                    Some((hi.0, ((1.0 - hi.0) + lo.1).clamp(0.0, 1.0)))
                } else {
                    None
                }
            }
            _ => None,
        };

        let Some((norm_start, norm_len)) = cyclic_window else {
            fallback_needed = true;
            continue;
        };

        weight_sum += *w;
        u_cos += *w * libm::cos(u * tau);
        u_sin += *w * libm::sin(u * tau);
        if norm_len > 0.0 {
            start_cos += *w * libm::cos(norm_start * tau);
            start_sin += *w * libm::sin(norm_start * tau);
        }
        len_sum += *w * norm_len;
    }

    if fallback_needed {
        return fallback_in_contact >= 0.5;
    }
    if weight_sum <= 1e-12 || len_sum <= 1e-12 {
        return false;
    }
    let tau = 2.0 * std::f64::consts::PI;
    let avg_u = libm::atan2(u_sin, u_cos).rem_euclid(tau) / tau;
    let avg_start = libm::atan2(start_sin, start_cos).rem_euclid(tau) / tau;
    let blended_len = len_sum / weight_sum;
    let d = (avg_u - avg_start).rem_euclid(1.0);
    d <= blended_len + 1e-9 || d >= 1.0 - 1e-9
}

/// Checks whether `event_name` is active on `action` at `action_time` (seconds).
/// Returns `Some((elapsed_since_from, remaining_until_to))` when inside an interval.
pub fn active_contact_interval(
    action: &Action,
    event_name: &str,
    action_time: f64,
) -> Option<(f64, f64)> {
    for ev in &action.events {
        if ev.name == event_name && action_time >= ev.from && action_time <= ev.to {
            return Some((action_time - ev.from, ev.to - action_time));
        }
    }
    None
}

/// Computes the world-space matrices and head positions for every bone in `rig` given local poses.
pub fn compute_world_matrices(
    rig_data: &RigData,
    compiled: &Rig,
    names: &[String],
    poses: &BTreeMap<String, BonePose>,
) -> Vec<DMat4> {
    let local_matrices: Vec<DMat4> = names
        .iter()
        .map(|name| {
            let pose = poses.get(name).cloned().unwrap_or_default();
            DMat4::from_scale_rotation_translation(
                DVec3::from_array(pose.scale),
                DQuat::from_array(pose.rotation).normalize(),
                DVec3::from_array(pose.translation),
            )
        })
        .collect();
    let _ = rig_data;
    compiled
        .posed_world_matrices_f64(&local_matrices)
        .unwrap_or_else(|_| compiled.rest_world_matrices().to_vec())
}

/// Infers a rig's rest horizontal forward unit vector from `foot.L` / `foot.R` (`tail - head`),
/// defaulting to `[0.0, -1.0]` when feet point toward `-Y` (Formora biped), else `[0.0, 1.0]`.
pub fn infer_rig_forward(rig_data: &RigData) -> [f64; 2] {
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    for name in ["foot.L", "foot.R"] {
        if let Some(bone) = rig_data.bones.get(name) {
            sum_x += bone.tail[0] - bone.head[0];
            sum_y += bone.tail[1] - bone.head[1];
        }
    }
    let len = libm::hypot(sum_x, sum_y);
    if len > 1e-6 {
        [sum_x / len, sum_y / len]
    } else {
        [0.0, 1.0]
    }
}

/// Infers an action's unit horizontal locomotion forward direction from planted-foot motion
/// during contact event intervals (`normalize_xy(foot_world(ev.from) - foot_world(ev.to))`).
/// Falls back to [`infer_rig_forward`] if no usable contact foot displacement exists.
pub fn infer_action_forward(
    rig_data: &RigData,
    compiled: &Rig,
    names: &[String],
    name_to_idx: &BTreeMap<String, usize>,
    action: &Action,
    rig_id: &str,
) -> [f64; 2] {
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut count = 0usize;

    for ev in &action.events {
        let Some(suffix) = ev.name.strip_prefix("contact") else {
            continue;
        };
        let foot_name = format!("foot{suffix}");
        let Some(&foot_idx) = name_to_idx.get(&foot_name) else {
            continue;
        };
        if ev.to <= ev.from {
            continue;
        }
        let Ok(poses_from) =
            crate::blending::nla::sample_action_bone_poses(action, rig_id, rig_data, ev.from)
        else {
            continue;
        };
        let Ok(poses_to) =
            crate::blending::nla::sample_action_bone_poses(action, rig_id, rig_data, ev.to)
        else {
            continue;
        };
        let w_from = compute_world_matrices(rig_data, compiled, names, &poses_from);
        let w_to = compute_world_matrices(rig_data, compiled, names, &poses_to);
        let p_from = w_from[foot_idx].w_axis.truncate();
        let p_to = w_to[foot_idx].w_axis.truncate();
        let dx = p_from.x - p_to.x;
        let dy = p_from.y - p_to.y;
        let len = libm::hypot(dx, dy);
        if len > 1e-4 {
            sum_x += dx / len;
            sum_y += dy / len;
            count += 1;
        }
    }

    if count > 0 {
        let len = libm::hypot(sum_x, sum_y);
        if len > 1e-6 {
            return [sum_x / len, sum_y / len];
        }
    }
    infer_rig_forward(rig_data)
}

/// Computes the total leg chain length for a foot lock entry.
pub fn foot_chain_length(rig_data: &RigData, foot: &FootLockFoot) -> Option<(String, f64)> {
    let foot_bone = rig_data.bones.get(&foot.bone)?;
    let mut cursor = foot_bone.parent.clone();
    let mut chain = Vec::with_capacity(foot.chain_length);
    while chain.len() < foot.chain_length {
        let name = cursor?;
        let bone = rig_data.bones.get(&name)?;
        chain.push(name);
        cursor = bone.parent.clone();
    }
    if chain.len() < 2 {
        return None;
    }
    let mut total = 0.0_f64;
    for name in &chain {
        let b = rig_data.bones.get(name)?;
        total += (DVec3::from_array(b.tail) - DVec3::from_array(b.head)).length();
    }
    let top_bone = chain.last().cloned()?;
    Some((top_bone, total))
}

/// Lowers `hips` in world `-Z` by the minimal delta needed so `dist(hip, anchor) <= 0.99 * leg_reach`
/// whenever `d_xy < 0.98 * leg_reach`.
pub fn compute_hips_reach_drop(
    rig_data: &RigData,
    compiled: &Rig,
    names: &[String],
    name_to_idx: &BTreeMap<String, usize>,
    poses: &BTreeMap<String, BonePose>,
    locked_anchors: &[(FootLockFoot, DVec3)],
) -> Option<(String, f64)> {
    let worlds = compute_world_matrices(rig_data, compiled, names, poses);
    let mut max_drop = 0.0_f64;
    let mut target_hips: Option<String> = None;

    for (foot, anchor) in locked_anchors {
        let Some((top_bone, leg_reach)) = foot_chain_length(rig_data, foot) else {
            continue;
        };
        let Some(&top_idx) = name_to_idx.get(&top_bone) else {
            continue;
        };
        let hip_pos = worlds[top_idx].w_axis.truncate();
        let dx = hip_pos.x - anchor.x;
        let dy = hip_pos.y - anchor.y;
        let dz = hip_pos.z - anchor.z;
        let d_xy = libm::hypot(dx, dy);
        let d_3d = libm::sqrt(dx * dx + dy * dy + dz * dz);
        let max_reach = 0.99 * leg_reach;
        if d_3d > max_reach && d_xy < 0.995 * leg_reach && dz > 0.0 {
            let dz_max = libm::sqrt((max_reach * max_reach - d_xy * d_xy).max(0.0));
            let drop = dz - dz_max;
            if drop > max_drop {
                max_drop = drop;
                let parent = rig_data.bones.get(&top_bone).and_then(|b| b.parent.clone());
                if parent.is_some() {
                    target_hips = parent;
                }
            }
        }
    }

    target_hips
        .map(|h| (h, max_drop))
        .filter(|(_, d)| *d > 1e-6)
}

/// Applies `foot_lock` IK to hold `foot.bone`'s world head position at `anchor` using the
/// parent leg chain (`chain_length` bones ending at `parent(foot.bone)`).
/// Updates `poses` in place so the returned world pose matches the locked foot target.
#[allow(clippy::too_many_arguments)]
pub fn apply_foot_lock_ik(
    rig_data: &RigData,
    compiled: &Rig,
    names: &[String],
    name_to_idx: &BTreeMap<String, usize>,
    poses: &mut BTreeMap<String, BonePose>,
    foot: &FootLockFoot,
    anchor: DVec3,
    lock_weight: f64,
) -> Option<()> {
    let w = lock_weight.clamp(0.0, 1.0);
    if w <= 0.0 {
        return None;
    }
    let foot_bone = rig_data.bones.get(&foot.bone)?;
    let eff_name = foot_bone.parent.clone()?;

    // Walk up chain_length bones starting from eff_name (e.g. [thigh.L, shin.L]).
    let mut chain = Vec::with_capacity(foot.chain_length);
    let mut cursor = Some(eff_name);
    while chain.len() < foot.chain_length {
        let name = cursor?;
        let bone = rig_data.bones.get(&name)?;
        chain.push(name);
        cursor = bone.parent.clone();
    }
    chain.reverse();
    if chain.len() < 2 {
        return None;
    }

    let worlds = compute_world_matrices(rig_data, compiled, names, poses);
    let mut joints = Vec::with_capacity(chain.len() + 1);
    for name in &chain {
        let idx = *name_to_idx.get(name)?;
        joints.push(worlds[idx].w_axis.truncate());
    }
    let eff_idx = *name_to_idx.get(&chain[chain.len() - 1])?;
    let eff_bone = rig_data.bones.get(&chain[chain.len() - 1])?;
    let eff_len = (DVec3::from_array(eff_bone.tail) - DVec3::from_array(eff_bone.head)).length();
    let eff_tail = worlds[eff_idx].transform_point3(DVec3::new(0.0, eff_len, 0.0));
    joints.push(eff_tail);

    let pole = foot.pole.map(DVec3::from_array).or_else(|| {
        // Stable bend plane hint aligned with locomotion forward direction (falling back to rig forward).
        let fwd = infer_rig_forward(rig_data);
        let hip = joints[0];
        let hint = hip + DVec3::new(fwd[0], fwd[1], 0.0);
        Some(hint)
    });
    let solved = if chain.len() == 2 {
        solve_two_bone_ik(joints[0], joints[1], joints[2], anchor, pole, 0.0)
    } else {
        let lengths: Vec<f64> = joints.windows(2).map(|w| (w[1] - w[0]).length()).collect();
        solve_fabrik(&joints, &lengths, anchor, pole, 1e-5, 32)
    };

    // Map solved joint positions back to local rotation deltas for each bone in the chain,
    // recomputing each bone's current world direction after its parent has been rotated.
    for (i, bone_name) in chain.iter().enumerate() {
        let cur_worlds = compute_world_matrices(rig_data, compiled, names, poses);
        let idx = *name_to_idx.get(bone_name)?;
        let bone_world = cur_worlds[idx];
        let bone_def = rig_data.bones.get(bone_name)?;
        let bone_len =
            (DVec3::from_array(bone_def.tail) - DVec3::from_array(bone_def.head)).length();
        let cur_head = bone_world.w_axis.truncate();
        let cur_tail = bone_world.transform_point3(DVec3::new(0.0, bone_len, 0.0));
        let old_dir = (cur_tail - cur_head).normalize_or(DVec3::Y);
        let new_dir = (solved.joints[i + 1] - solved.joints[i]).normalize_or(old_dir);
        let world_delta = DQuat::from_rotation_arc(old_dir, new_dir);
        let (_, bone_world_rot, _) = bone_world.to_scale_rotation_translation();
        let target_world_rot = (world_delta * bone_world_rot).normalize();
        let target_aligned = if bone_world_rot.dot(target_world_rot) < 0.0 {
            -target_world_rot
        } else {
            target_world_rot
        };
        let blended_world_rot = bone_world_rot.slerp(target_aligned, w).normalize();
        let local_rot_delta = (bone_world_rot.inverse() * blended_world_rot).normalize();
        if let Some(pose) = poses.get_mut(bone_name) {
            let cur_q = DQuat::from_array(pose.rotation).normalize();
            pose.rotation = (cur_q * local_rot_delta).normalize().to_array();
        }
    }

    Some(())
}

/// Foot-slide measurement report for one foot bone.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct FootSlideEntry {
    /// Foot bone name.
    pub bone: String,
    /// Maximum horizontal (XY) displacement during any contact interval (metres).
    pub max_slide: f64,
    /// Number of contact intervals checked.
    pub intervals: usize,
    /// Whether `max_slide <= max`.
    pub passed: bool,
}

/// Result of `anim.foot_slide`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct FootSlideResult {
    /// Rig ID.
    pub rig: String,
    /// Action ID.
    pub action: String,
    /// Threshold in metres.
    pub max: f64,
    /// Overall maximum horizontal foot slide across all checked feet (metres).
    pub max_slide: f64,
    /// Whether every checked foot passed (`max_slide <= max`).
    pub passed: bool,
    /// Per-foot measurement breakdown.
    pub feet: Vec<FootSlideEntry>,
}

/// Measures maximum horizontal (XY) foot displacement during contact event intervals of `action_id`
/// by evaluating full forward kinematics (`sample_action_bone_poses` + `compute_world_matrices`).
pub fn measure_foot_slide(
    scene: &Scene,
    rig_id: &str,
    action_id: &str,
    feet: &[String],
    max_threshold: f64,
) -> Result<FootSlideResult, Error> {
    let rig_data = scene.rigs.get(rig_id).ok_or_else(|| {
        Error::new(
            Code::RigNotFound,
            "/rig",
            format!("there is no rig {}", quoted(rig_id)),
        )
    })?;
    let action = scene.actions.get(action_id).ok_or_else(|| {
        Error::new(
            Code::AnimActionNotFound,
            "/action",
            format!("there is no action {}", quoted(action_id)),
        )
    })?;

    let (compiled, names) = Rig::from_bones(&rig_data.bones)?;
    let name_to_idx: BTreeMap<String, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();

    let mut entries = Vec::with_capacity(feet.len());
    let mut overall_max = 0.0_f64;

    for foot in feet {
        let Some(&foot_idx) = name_to_idx.get(foot) else {
            return Err(Error::new(
                Code::RigBoneNotFound,
                "/feet",
                format!(
                    "bone {} does not exist on rig {}",
                    quoted(foot),
                    quoted(rig_id)
                ),
            ));
        };

        // Find contact event intervals matching `contact.<suffix>` or containing foot name.
        let suffix = foot.strip_prefix("foot").unwrap_or(foot);
        let expected_event = format!("contact{suffix}");
        let intervals: Vec<_> = action
            .events
            .iter()
            .filter(|ev| {
                ev.name == expected_event
                    || ev.name == *foot
                    || ev.name == format!("contact.{foot}")
            })
            .collect();

        let mut foot_max = 0.0_f64;
        for ev in &intervals {
            let mut anchor: Option<[f64; 2]> = None;
            let dt = if action.fps > 0.0 {
                1.0 / action.fps
            } else {
                1.0 / 60.0
            };
            let steps = (((ev.to - ev.from) / dt).max(1.0) as usize).min(100_000);
            for s in 0..=steps {
                let t = (ev.from + (ev.to - ev.from) * (s as f64 / steps as f64)).min(ev.to);
                let poses =
                    crate::blending::nla::sample_action_bone_poses(action, rig_id, rig_data, t)?;
                let worlds = compute_world_matrices(rig_data, &compiled, &names, &poses);
                let pos = worlds[foot_idx].w_axis.truncate();
                match anchor {
                    None => anchor = Some([pos.x, pos.y]),
                    Some([ax, ay]) => {
                        let d = libm::hypot(pos.x - ax, pos.y - ay);
                        if d > foot_max {
                            foot_max = d;
                        }
                    }
                }
            }
        }

        if foot_max > overall_max {
            overall_max = foot_max;
        }
        entries.push(FootSlideEntry {
            bone: foot.clone(),
            max_slide: foot_max,
            intervals: intervals.len(),
            passed: foot_max <= max_threshold,
        });
    }

    Ok(FootSlideResult {
        rig: rig_id.to_owned(),
        action: action_id.to_owned(),
        max: max_threshold,
        max_slide: overall_max,
        passed: overall_max <= max_threshold,
        feet: entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_foot_lock_ik_pins_foot_head_to_reachable_anchor() {
        let rig_data = crate::rig::template::biped_rig(1.8).unwrap();
        let (compiled, names) = Rig::from_bones(&rig_data.bones).unwrap();
        let name_to_idx: BTreeMap<String, usize> = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i))
            .collect();
        let mut poses: BTreeMap<String, BonePose> = rig_data
            .bones
            .keys()
            .map(|n| (n.clone(), BonePose::default()))
            .collect();
        let foot = FootLockFoot {
            bone: "foot.L".into(),
            contact_event: "contact.L".into(),
            chain_length: 2,
            ease_in: 0.05,
            ease_out: 0.05,
            pole: None,
        };
        let worlds_before = compute_world_matrices(&rig_data, &compiled, &names, &poses);
        let foot_idx = name_to_idx["foot.L"];
        let rest_foot = worlds_before[foot_idx].w_axis.truncate();
        let anchor = rest_foot + DVec3::new(0.0, 0.25, 0.05);
        apply_foot_lock_ik(
            &rig_data,
            &compiled,
            &names,
            &name_to_idx,
            &mut poses,
            &foot,
            anchor,
            1.0,
        )
        .unwrap();
        let worlds_after = compute_world_matrices(&rig_data, &compiled, &names, &poses);
        let after_foot = worlds_after[foot_idx].w_axis.truncate();
        let err = (after_foot - anchor).length();
        assert!(
            err < 1e-6,
            "foot_lock IK residual {err} m: after={after_foot:?}, anchor={anchor:?}"
        );
    }

    #[test]
    fn blended_contact_active_merges_wrap_around_and_guards_ulp() {
        let mut scene = Scene::default();
        scene.actions.insert(
            "walk".into(),
            Action {
                fps: 60.0,
                start: 0.0,
                end: 1.0,
                loop_playback: true,
                channels: BTreeMap::new(),
                events: vec![
                    formora_core::anim::ActionEvent {
                        name: "contact.R".into(),
                        from: 0.5,
                        to: 1.0,
                    },
                    formora_core::anim::ActionEvent {
                        name: "contact.R".into(),
                        from: 0.0,
                        to: 0.1,
                    },
                ],
            },
        );
        scene.actions.insert(
            "run".into(),
            Action {
                fps: 60.0,
                start: 0.0,
                end: 0.7,
                loop_playback: true,
                channels: BTreeMap::new(),
                events: vec![formora_core::anim::ActionEvent {
                    name: "contact.R".into(),
                    from: 0.35,
                    to: 0.63,
                }],
            },
        );

        // At 50/50 blend, blended_len = 0.5 * 0.6 + 0.5 * 0.4 = 0.50 (start = 0.50).
        let active_50 = |u: f64| {
            let actions = vec![
                ("walk".to_owned(), u * 1.0, 0.5),
                ("run".to_owned(), u * 0.7, 0.5),
            ];
            blended_contact_active(&scene, &actions, "contact.R")
        };
        // Heel-strike boundary with 1-ULP underflow must stay active.
        assert!(active_50(0.5 - 1e-15));
        assert!(active_50(0.75));
        assert!(!active_50(0.05));

        // At 90/10 walk-heavy blend, blended_len = 0.9 * 0.6 + 0.1 * 0.4 = 0.58 (wraps past 1.0).
        let active_90 = |u: f64| {
            let actions = vec![
                ("walk".to_owned(), u * 1.0, 0.9),
                ("run".to_owned(), u * 0.7, 0.1),
            ];
            blended_contact_active(&scene, &actions, "contact.R")
        };
        assert!(active_90(0.04));
        assert!(!active_90(0.15));
    }
}
