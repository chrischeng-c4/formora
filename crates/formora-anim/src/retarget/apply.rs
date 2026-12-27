//! World-space animation retargeting with T/A-pose rest alignment, arc-length chain rotation
//! distribution, leg-length-ratio hip scaling, IK foot tracking, and contact `foot_lock`.
//! See `docs/retargeting.md#retargeting-algorithm-retargetapply`.
use super::mapping::{leg_chain_length, validate_rig_rest_pose};
use crate::blending::foot_lock::compute_world_matrices;
use crate::blending::nla::sample_action_bone_poses;
use crate::constraints::{solve_fabrik, solve_two_bone_ik};
use formora_core::anim::{
    Action, Channel, Extrapolation, Interpolation, Keyframe, MAX_KEYS_PER_CHANNEL,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::motion::{BonePose, RigData};
use formora_core::retarget::{MIN_RETARGET_LEG_LENGTH, RetargetMap};
use glam::{DMat4, DQuat, DVec3};
use std::collections::{BTreeMap, BTreeSet};

/// Summary returned by [`apply_retarget`].
pub struct ApplySummary {
    pub action: Action,
    pub leg_length_ratio: f64,
    pub channel_count: usize,
    pub key_count: usize,
}

/// Converts a unit quaternion to its shortest-arc rotation vector (`axis * angle_rad`).
fn quat_to_rotvec(q: DQuat) -> DVec3 {
    let q = if q.w < 0.0 {
        -q.normalize()
    } else {
        q.normalize()
    };
    let v = DVec3::new(q.x, q.y, q.z);
    let sin_half = v.length();
    if sin_half <= 1e-12 {
        return DVec3::ZERO;
    }
    let angle = 2.0 * libm::atan2(sin_half, q.w.clamp(-1.0, 1.0));
    v * (angle / sin_half)
}

/// Converts a rotation vector (`axis * angle_rad`) to a unit quaternion.
fn rotvec_to_quat(rv: DVec3) -> DQuat {
    let angle = rv.length();
    if angle <= 1e-12 {
        return DQuat::IDENTITY;
    }
    let axis = rv / angle;
    DQuat::from_axis_angle(axis, angle).normalize()
}

/// Computes normalized cumulative arc-length intervals `[u0, u1]` covering `[0.0, 1.0]` for a chain.
fn normalized_intervals(rig: &RigData, chain: &[String]) -> Vec<(f64, f64)> {
    let lengths: Vec<f64> = chain
        .iter()
        .map(|name| {
            rig.bones.get(name).map_or(1.0, |b| {
                let d = DVec3::from_array(b.tail) - DVec3::from_array(b.head);
                d.length().max(1e-6)
            })
        })
        .collect();
    let total: f64 = lengths.iter().sum();
    let mut acc = 0.0_f64;
    lengths
        .into_iter()
        .map(|l| {
            let u0 = acc / total;
            acc += l;
            let u1 = acc / total;
            (u0, u1)
        })
        .collect()
}

/// Extracts the orthonormal rest world rotation of a bone matrix.
fn world_rot(mat: DMat4) -> DQuat {
    let (_, rot, _) = mat.to_scale_rotation_translation();
    rot.normalize()
}

/// Computes the world-space `+Y` direction vector of a bone matrix.
fn world_y_dir(mat: DMat4) -> DVec3 {
    mat.transform_vector3(DVec3::Y).normalize_or(DVec3::Y)
}

/// Collects sorted, deduplicated sample timestamps for retargeting `action`.
fn collect_sample_times(action: &Action, dense_for_lock: bool) -> Vec<f64> {
    let mut times = vec![action.start, action.end];
    let mut has_bezier = false;
    for ch in action.channels.values() {
        for k in &ch.keys {
            times.push(k.time);
            if k.interpolation == Interpolation::Bezier {
                has_bezier = true;
            }
        }
    }
    if has_bezier || dense_for_lock {
        let fps = if action.fps > 0.0 { action.fps } else { 30.0 };
        let dur = (action.end - action.start).max(0.0);
        let steps = (libm::ceil(dur * fps) as usize).min(MAX_KEYS_PER_CHANNEL.saturating_sub(2));
        for i in 0..=steps {
            let t = action.start + dur * (i as f64 / steps.max(1) as f64);
            times.push(t);
        }
    }
    times.sort_by(f64::total_cmp);
    let mut dedup: Vec<f64> = Vec::with_capacity(times.len());
    for t in times {
        if dedup.last().is_none_or(|&prev| (t - prev).abs() > 1e-9) {
            dedup.push(t);
        }
    }
    dedup
}

/// Checks if any contact event matching `foot_bone` is active on `action` at time `t`.
fn foot_contact_event_name(action: &Action, foot_bone: &str, t: f64) -> Option<String> {
    let suffix = foot_bone.strip_prefix("foot").unwrap_or(foot_bone);
    let expected = format!("contact{suffix}");
    let alt = format!("contact.{foot_bone}");
    for ev in &action.events {
        if (ev.name == expected || ev.name == foot_bone || ev.name == alt)
            && t >= ev.from
            && t <= ev.to
        {
            return Some(ev.name.clone());
        }
    }
    None
}

/// Applies `map` to retarget `action` from `src_rig` onto `dst_rig`, producing a new [`Action`].
pub fn apply_retarget(
    map: &RetargetMap,
    src_rig: &RigData,
    dst_rig: &RigData,
    action: &Action,
    foot_lock: bool,
) -> Result<ApplySummary, Error> {
    let (src_compiled, src_names) = validate_rig_rest_pose(&map.source, src_rig, "/map/source")?;
    let (dst_compiled, dst_names) = validate_rig_rest_pose(&map.target, dst_rig, "/map/target")?;

    let src_idx: BTreeMap<String, usize> = src_names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();
    let dst_idx: BTreeMap<String, usize> = dst_names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();

    let src_rest = src_compiled.rest_world_matrices();
    let dst_rest = dst_compiled.rest_world_matrices();
    let dst_rest_locals = dst_compiled.rest_local_matrices();

    // Reverse lookup: target bone -> source bone (for 1-to-1 mapped bones).
    let mut dst_to_src: BTreeMap<String, String> = BTreeMap::new();
    for (s, t) in &map.bones {
        dst_to_src.insert(t.clone(), s.clone());
    }

    // Compute leg-length ratio k = L_target / L_source.
    let src_left_len = leg_chain_length(src_rig, &map.chains["left_leg"].source);
    let src_right_len = leg_chain_length(src_rig, &map.chains["right_leg"].source);
    let dst_left_len = leg_chain_length(dst_rig, &map.chains["left_leg"].target);
    let dst_right_len = leg_chain_length(dst_rig, &map.chains["right_leg"].target);
    let src_leg_len = 0.5 * (src_left_len + src_right_len);
    let dst_leg_len = 0.5 * (dst_left_len + dst_right_len);
    if !src_leg_len.is_finite()
        || src_leg_len <= MIN_RETARGET_LEG_LENGTH
        || !dst_leg_len.is_finite()
        || dst_leg_len <= MIN_RETARGET_LEG_LENGTH
    {
        return Err(Error::new(
            Code::RetargetRestPoseInvalid,
            "/map",
            "average rest leg length must be finite and positive on both rigs",
        ));
    }
    let ratio = dst_leg_len / src_leg_len;

    let hips_src = map.chains["hips"].source[0].clone();
    let hips_dst = map.chains["hips"].target[0].clone();
    let hips_src_idx = src_idx[&hips_src];
    let hips_dst_idx = dst_idx[&hips_dst];

    // Identify chains with differing bone counts for arc-length rotation distribution.
    let diff_chains: Vec<(&String, &Vec<String>, &Vec<String>)> = map
        .chains
        .iter()
        .filter(|(_, c)| {
            c.source.len() != c.target.len() && !c.source.is_empty() && !c.target.is_empty()
        })
        .map(|(name, c)| (name, &c.source, &c.target))
        .collect();

    // Identify leg IK descriptors `(leg_chain_dst, foot_src, foot_dst)`.
    struct LegIkSpec {
        chain_dst: Vec<String>,
        foot_src: Option<String>,
        foot_dst: Option<String>,
    }
    let mut leg_specs: Vec<LegIkSpec> = Vec::new();
    for (leg_key, foot_key) in [("left_leg", "left_foot"), ("right_leg", "right_foot")] {
        if let Some(leg_chain) = map.chains.get(leg_key) {
            let mut chain_dst = leg_chain.target.clone();
            // Exclude trailing foot bone from the leg IK chain if user included it.
            if chain_dst.len() >= 3
                && chain_dst.last().is_some_and(|last| {
                    let last_c = super::mapping::normalize_bone_name(last).0;
                    last_c == "foot" || last_c == "toe"
                })
            {
                chain_dst.pop();
            }
            let foot_pair = map
                .chains
                .get(foot_key)
                .and_then(|fc| Some((fc.source.first()?.clone(), fc.target.first()?.clone())));
            leg_specs.push(LegIkSpec {
                chain_dst,
                foot_src: foot_pair.as_ref().map(|(s, _)| s.clone()),
                foot_dst: foot_pair.as_ref().map(|(_, t)| t.clone()),
            });
        }
    }

    let dense = foot_lock && !action.events.is_empty();
    let sample_times = collect_sample_times(action, dense);
    if sample_times.len() > MAX_KEYS_PER_CHANNEL {
        return Err(Error::new(
            Code::AnimLimitExceeded,
            "/action",
            format!(
                "retarget output requires {} samples, exceeding limit of {MAX_KEYS_PER_CHANNEL}",
                sample_times.len()
            ),
        ));
    }

    // State for contact foot locking across consecutive timestamps: (foot_dst -> (event_name, anchor)).
    let mut lock_anchors: BTreeMap<String, (String, DVec3)> = BTreeMap::new();
    // Track previous quaternion per target bone for shortest-arc hemisphere continuity.
    let mut prev_quats: BTreeMap<String, DQuat> = BTreeMap::new();

    let mut channels: BTreeMap<String, Channel> = BTreeMap::new();
    let mut push_key = |ptr: String, time: f64, value: f64| {
        let extrap = if action.loop_playback {
            Extrapolation::Cycle
        } else {
            Extrapolation::Hold
        };
        channels
            .entry(ptr)
            .or_insert_with(|| Channel {
                extrapolation: extrap,
                keys: Vec::with_capacity(sample_times.len()),
            })
            .keys
            .push(Keyframe {
                time,
                value,
                interpolation: Interpolation::Linear,
                in_tangent: None,
                out_tangent: None,
            });
    };

    for &t in &sample_times {
        let src_poses = sample_action_bone_poses(action, &map.source, src_rig, t)?;
        let src_worlds = compute_world_matrices(src_rig, &src_compiled, &src_names, &src_poses);

        // World-space rotation delta from rest for every source bone.
        let mut src_deltas: BTreeMap<&str, DQuat> = BTreeMap::new();
        for (i, s_name) in src_names.iter().enumerate() {
            let r_pose = world_rot(src_worlds[i]);
            let r_rest = world_rot(src_rest[i]);
            src_deltas.insert(s_name.as_str(), (r_pose * r_rest.inverse()).normalize());
        }

        // Pre-compute arc-length distributed deltas for chains of differing bone counts.
        let mut chain_override_rot: BTreeMap<String, (DQuat, String)> = BTreeMap::new();
        for (_cname, s_chain, t_chain) in &diff_chains {
            let parent_delta = src_rig
                .bones
                .get(&s_chain[0])
                .and_then(|b| b.parent.as_deref())
                .and_then(|p| src_deltas.get(p).copied())
                .unwrap_or(DQuat::IDENTITY);
            let s_intervals = normalized_intervals(src_rig, s_chain);
            let t_intervals = normalized_intervals(dst_rig, t_chain);

            let mut inc_s_rotvecs: Vec<DVec3> = Vec::with_capacity(s_chain.len());
            let mut prev_d = parent_delta;
            for s_bone in *s_chain {
                let d_cur = src_deltas[s_bone.as_str()];
                let inc = (d_cur * prev_d.inverse()).normalize();
                inc_s_rotvecs.push(quat_to_rotvec(inc));
                prev_d = d_cur;
            }

            let mut cur_d = parent_delta;
            for (j, t_bone) in t_chain.iter().enumerate() {
                let (v0, v1) = t_intervals[j];
                let mut rv = DVec3::ZERO;
                for (i, &(u0, u1)) in s_intervals.iter().enumerate() {
                    let s_span = (u1 - u0).max(1e-12);
                    let overlap = (u1.min(v1) - u0.max(v0)).max(0.0);
                    if overlap > 0.0 {
                        rv += inc_s_rotvecs[i] * (overlap / s_span);
                    }
                }
                let inc_t = rotvec_to_quat(rv);
                cur_d = (inc_t * cur_d).normalize();
                let mid = 0.5 * (v0 + v1);
                let ref_s_idx = s_intervals
                    .iter()
                    .position(|&(u0, u1)| mid >= u0 && mid <= u1)
                    .unwrap_or(s_chain.len() - 1);
                chain_override_rot.insert(t_bone.clone(), (cur_d, s_chain[ref_s_idx].clone()));
            }
        }

        let mut dst_poses: BTreeMap<String, BonePose> = dst_names
            .iter()
            .map(|n| (n.clone(), BonePose::default()))
            .collect();
        let mut dst_worlds = dst_rest.to_vec();

        // Walk target rig topologically (parents before children).
        for &idx in dst_compiled.order() {
            let t_name = &dst_names[idx];
            let parent_world = dst_rig.bones[t_name]
                .parent
                .as_deref()
                .map_or(DMat4::IDENTITY, |p| dst_worlds[dst_idx[p]]);
            let base = parent_world * dst_rest_locals[idx];
            let (_, base_rot, _) = base.to_scale_rotation_translation();
            let base_rot = base_rot.normalize();

            let r_rest_t = world_rot(dst_rest[idx]);
            let y_rest_t = world_y_dir(dst_rest[idx]);

            let target_world_rot = if let Some((delta_t, ref_s)) = chain_override_rot.get(t_name) {
                let y_rest_s = world_y_dir(src_rest[src_idx[ref_s]]);
                let q_align = DQuat::from_rotation_arc(y_rest_t, y_rest_s);
                (*delta_t * q_align * r_rest_t).normalize()
            } else if let Some(s_name) = dst_to_src.get(t_name) {
                let s_i = src_idx[s_name];
                let delta_s = src_deltas[s_name.as_str()];
                let y_rest_s = world_y_dir(src_rest[s_i]);
                let q_align = DQuat::from_rotation_arc(y_rest_t, y_rest_s);
                (delta_s * q_align * r_rest_t).normalize()
            } else {
                base_rot
            };

            let q_local = (base_rot.inverse() * target_world_rot).normalize();

            // World-space translation scaling for hips and optional root bone.
            let t_local = if idx == hips_dst_idx {
                let delta_hip_s = src_worlds[hips_src_idx].w_axis.truncate()
                    - src_rest[hips_src_idx].w_axis.truncate();
                let desired_hip_w = dst_rest[hips_dst_idx].w_axis.truncate() + delta_hip_s * ratio;
                base.inverse().transform_point3(desired_hip_w)
            } else if map.target_root.as_deref() == Some(t_name.as_str()) {
                if let Some(s_root) = map.source_root.as_deref() {
                    let s_r_idx = src_idx[s_root];
                    let delta_root_s =
                        src_worlds[s_r_idx].w_axis.truncate() - src_rest[s_r_idx].w_axis.truncate();
                    let desired_root_w = dst_rest[idx].w_axis.truncate() + delta_root_s * ratio;
                    base.inverse().transform_point3(desired_root_w)
                } else {
                    DVec3::ZERO
                }
            } else {
                DVec3::ZERO
            };

            dst_poses.insert(
                t_name.clone(),
                BonePose {
                    translation: t_local.to_array(),
                    rotation: q_local.to_array(),
                    scale: [1.0, 1.0, 1.0],
                },
            );
            dst_worlds[idx] = base * DMat4::from_rotation_translation(q_local, t_local);
        }

        // IK foot tracking & optional contact-interval foot_lock.
        let mut active_locks: Vec<(&LegIkSpec, DVec3)> = Vec::new();
        for leg in &leg_specs {
            let (Some(foot_s), Some(foot_t)) = (&leg.foot_src, &leg.foot_dst) else {
                continue;
            };
            if leg.chain_dst.len() < 2 {
                continue;
            }
            let foot_s_idx = src_idx[foot_s];
            let foot_t_idx = dst_idx[foot_t];
            let foot_delta_s =
                src_worlds[foot_s_idx].w_axis.truncate() - src_rest[foot_s_idx].w_axis.truncate();
            let desired_foot = dst_rest[foot_t_idx].w_axis.truncate() + foot_delta_s * ratio;

            let target_pos = if foot_lock {
                if let Some(ev_name) = foot_contact_event_name(action, foot_t, t) {
                    let anchor = match lock_anchors.get(foot_t) {
                        Some((active_ev, pos)) if active_ev == &ev_name => *pos,
                        _ => {
                            let p = dst_worlds[foot_t_idx].w_axis.truncate();
                            lock_anchors.insert(foot_t.clone(), (ev_name, p));
                            p
                        }
                    };
                    active_locks.push((leg, anchor));
                    anchor
                } else {
                    lock_anchors.remove(foot_t);
                    desired_foot
                }
            } else {
                desired_foot
            };

            // If foot_lock is active and anchor exceeds leg reach, shift hips minimally to keep foot locked.
            if foot_lock && lock_anchors.contains_key(foot_t) {
                let hip_joint_idx = dst_idx[&leg.chain_dst[0]];
                let hip_joint_pos = dst_worlds[hip_joint_idx].w_axis.truncate();
                let max_reach: f64 = leg
                    .chain_dst
                    .iter()
                    .map(|n| {
                        let b = &dst_rig.bones[n];
                        (DVec3::from_array(b.tail) - DVec3::from_array(b.head)).length()
                    })
                    .sum::<f64>()
                    - 1e-4;
                let to_anchor = target_pos - hip_joint_pos;
                let dist = to_anchor.length();
                if max_reach > 1e-6 && dist > max_reach {
                    let shift = to_anchor * ((dist - max_reach) / dist);
                    let cur_hip_w = dst_worlds[hips_dst_idx].w_axis.truncate();
                    let new_hip_w = cur_hip_w + shift;
                    let hip_parent_w = dst_rig.bones[&hips_dst]
                        .parent
                        .as_deref()
                        .map_or(DMat4::IDENTITY, |p| dst_worlds[dst_idx[p]]);
                    let hip_base = hip_parent_w * dst_rest_locals[hips_dst_idx];
                    if let Some(hp) = dst_poses.get_mut(&hips_dst) {
                        hp.translation = hip_base.inverse().transform_point3(new_hip_w).to_array();
                    }
                    dst_worlds =
                        compute_world_matrices(dst_rig, &dst_compiled, &dst_names, &dst_poses);
                }
            }

            let cur_foot_pos = dst_worlds[foot_t_idx].w_axis.truncate();
            if (cur_foot_pos - target_pos).length() <= 1e-9 {
                continue;
            }
            let saved_foot_world_rot = world_rot(dst_worlds[foot_t_idx]);

            // Build joint positions `[hip_joint, knee, ..., foot_pos]`.
            let mut joints = Vec::with_capacity(leg.chain_dst.len() + 1);
            for bone_name in &leg.chain_dst {
                joints.push(dst_worlds[dst_idx[bone_name]].w_axis.truncate());
            }
            let Some(eff_bone_name) = leg.chain_dst.last() else {
                continue;
            };
            let eff_bone = &dst_rig.bones[eff_bone_name];
            let eff_len =
                (DVec3::from_array(eff_bone.tail) - DVec3::from_array(eff_bone.head)).length();
            let eff_tail =
                dst_worlds[dst_idx[eff_bone_name]].transform_point3(DVec3::new(0.0, eff_len, 0.0));
            joints.push(eff_tail);

            let pole = Some(joints[1]);
            let solved = if leg.chain_dst.len() == 2 {
                solve_two_bone_ik(joints[0], joints[1], joints[2], target_pos, pole, 0.0)
            } else {
                let lengths: Vec<f64> = joints.windows(2).map(|w| (w[1] - w[0]).length()).collect();
                solve_fabrik(&joints, &lengths, target_pos, pole, 1e-5, 64)
            };

            for (i, bone_name) in leg.chain_dst.iter().enumerate() {
                let cur_worlds =
                    compute_world_matrices(dst_rig, &dst_compiled, &dst_names, &dst_poses);
                let b_idx = dst_idx[bone_name];
                let b_world = cur_worlds[b_idx];
                let b_def = &dst_rig.bones[bone_name];
                let b_len =
                    (DVec3::from_array(b_def.tail) - DVec3::from_array(b_def.head)).length();
                let cur_head = b_world.w_axis.truncate();
                let cur_tail = b_world.transform_point3(DVec3::new(0.0, b_len, 0.0));
                let old_dir = (cur_tail - cur_head).normalize_or(DVec3::Y);
                let new_dir = (solved.joints[i + 1] - solved.joints[i]).normalize_or(old_dir);
                let w_delta = DQuat::from_rotation_arc(old_dir, new_dir);
                let r_b = world_rot(b_world);
                let new_r_b = (w_delta * r_b).normalize();
                let local_delta = (r_b.inverse() * new_r_b).normalize();
                if let Some(pose) = dst_poses.get_mut(bone_name) {
                    let cur_q = DQuat::from_array(pose.rotation).normalize();
                    pose.rotation = (cur_q * local_delta).normalize().to_array();
                }
            }

            // Recompute worlds and preserve retargeted foot world orientation.
            dst_worlds = compute_world_matrices(dst_rig, &dst_compiled, &dst_names, &dst_poses);
            let foot_parent_w = dst_rig.bones[foot_t]
                .parent
                .as_deref()
                .map_or(DMat4::IDENTITY, |p| dst_worlds[dst_idx[p]]);
            let foot_base_rot = world_rot(foot_parent_w * dst_rest_locals[foot_t_idx]);
            let foot_q = (foot_base_rot.inverse() * saved_foot_world_rot).normalize();
            if let Some(fp) = dst_poses.get_mut(foot_t) {
                fp.rotation = foot_q.to_array();
            }
            dst_worlds = compute_world_matrices(dst_rig, &dst_compiled, &dst_names, &dst_poses);
        }

        // Write channels with shortest-arc hemisphere alignment for every target bone.
        let mut touched_bones: BTreeSet<&str> = BTreeSet::new();
        for t_name in dst_to_src.keys() {
            touched_bones.insert(t_name.as_str());
        }
        for t_name in chain_override_rot.keys() {
            touched_bones.insert(t_name.as_str());
        }
        for (leg, _) in &active_locks {
            for b in &leg.chain_dst {
                touched_bones.insert(b.as_str());
            }
        }
        touched_bones.insert(hips_dst.as_str());
        if let Some(r) = &map.target_root {
            touched_bones.insert(r.as_str());
        }

        for bone_name in &dst_names {
            let pose = &dst_poses[bone_name];
            let mut q = DQuat::from_array(pose.rotation).normalize();
            if let Some(&pq) = prev_quats.get(bone_name) {
                if pq.dot(q) < 0.0 {
                    q = -q;
                }
            }
            prev_quats.insert(bone_name.clone(), q);

            let write_rot = touched_bones.contains(bone_name.as_str());
            let write_trans =
                bone_name == &hips_dst || map.target_root.as_deref() == Some(bone_name.as_str());

            if write_rot {
                let qa = q.to_array();
                for (comp, &val) in qa.iter().enumerate() {
                    push_key(
                        format!("/rigs/{}/bones/{bone_name}/rotation/{comp}", map.target),
                        t,
                        val,
                    );
                }
            }
            if write_trans {
                for (axis, &val) in pose.translation.iter().enumerate() {
                    push_key(
                        format!("/rigs/{}/bones/{bone_name}/translation/{axis}", map.target),
                        t,
                        val,
                    );
                }
            }
        }
    }

    let mut events = action.events.clone();
    events.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.from.total_cmp(&b.from))
            .then_with(|| a.to.total_cmp(&b.to))
    });

    let channel_count = channels.len();
    let key_count: usize = channels.values().map(|c| c.keys.len()).sum();

    Ok(ApplySummary {
        action: Action {
            fps: action.fps,
            start: action.start,
            end: action.end,
            loop_playback: action.loop_playback,
            channels,
            events,
        },
        leg_length_ratio: ratio,
        channel_count,
        key_count,
    })
}

/// Checks if a map's source/target rigs match a given error context.
pub fn missing_map_err(map_id: &str) -> Error {
    Error::new(
        Code::RetargetMapNotFound,
        "/map",
        format!("there is no retarget map {}", quoted(map_id)),
    )
}
