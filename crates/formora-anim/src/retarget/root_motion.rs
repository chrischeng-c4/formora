//! Root motion extraction (`anim.root_motion_extract`) and removal (`anim.root_motion_remove`).
//! Works strictly in world space so arbitrary rig rest orientations (including Z-up bipeds)
//! preserve exact world transforms on round-trip. See `docs/retargeting.md`.
use super::mapping::canonical_key;
use crate::blending::foot_lock::compute_world_matrices;
use crate::blending::nla::sample_action_bone_poses;
use formora_core::anim::{
    Action, Channel, Extrapolation, Interpolation, Keyframe, MAX_KEYS_PER_CHANNEL, PropertyTarget,
    parse_target,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::motion::{Rig, RigData};
use glam::{DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Enabled world-space root-motion extraction/removal axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootMotionAxes {
    pub x: bool,
    pub y: bool,
    pub z: bool,
    pub yaw: bool,
}

impl Default for RootMotionAxes {
    fn default() -> Self {
        Self {
            x: true,
            y: true,
            z: false,
            yaw: true,
        }
    }
}

impl RootMotionAxes {
    /// Parses a comma-separated string or list of axis tokens (`x`, `y`, `z`, `xy`, `xz`, `yz`,
    /// `xyz`, `yaw`).
    pub fn parse(tokens: &[String]) -> Result<Self, Error> {
        if tokens.is_empty() {
            return Err(Error::new(
                Code::InputInvalid,
                "/axes",
                "axes must contain at least one token (x, y, z, xy, xz, yz, xyz, or yaw)",
            ));
        }
        let mut axes = Self {
            x: false,
            y: false,
            z: false,
            yaw: false,
        };
        for raw in tokens {
            let tok = raw.trim().to_ascii_lowercase();
            if tok.is_empty() {
                continue;
            }
            match tok.as_str() {
                "x" => axes.x = true,
                "y" => axes.y = true,
                "z" => axes.z = true,
                "xy" => {
                    axes.x = true;
                    axes.y = true;
                }
                "xz" => {
                    axes.x = true;
                    axes.z = true;
                }
                "yz" => {
                    axes.y = true;
                    axes.z = true;
                }
                "xyz" => {
                    axes.x = true;
                    axes.y = true;
                    axes.z = true;
                }
                "yaw" => axes.yaw = true,
                other => {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/axes",
                        format!("unknown root motion axis token {}", quoted(other)),
                    )
                    .hint("use combinations of x, y, z, xy, xz, yz, xyz, and yaw"));
                }
            }
        }
        if !axes.x && !axes.y && !axes.z && !axes.yaw {
            return Err(Error::new(
                Code::InputInvalid,
                "/axes",
                "axes must enable at least one of x, y, z, or yaw",
            ));
        }
        Ok(axes)
    }

    pub fn to_labels(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.x {
            out.push("x");
        }
        if self.y {
            out.push("y");
        }
        if self.z {
            out.push("z");
        }
        if self.yaw {
            out.push("yaw");
        }
        out
    }
}

/// Mode for `anim.root_motion_remove`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RootMotionRemoveMode {
    /// Discard root motion on enabled axes so the animation plays in place.
    InPlace,
    /// Merge root motion back onto the hips bone, preserving all bone world positions.
    MergeToHips,
}

/// Summary returned by root-motion extract/remove operations.
pub struct RootMotionSummary {
    pub action: Action,
    pub root_bone: String,
    pub hips_bone: String,
    pub channel_count: usize,
}

/// Swing-twist decomposition extracting pure world-`+Z` yaw quaternion from a rotation delta.
fn twist_world_z(q: DQuat) -> DQuat {
    let q = q.normalize();
    let len_sq = q.z * q.z + q.w * q.w;
    if len_sq <= 1e-24 {
        return DQuat::IDENTITY;
    }
    let inv = 1.0 / libm::sqrt(len_sq);
    DQuat::from_xyzw(0.0, 0.0, q.z * inv, q.w * inv)
}

fn world_rot(mat: DMat4) -> DQuat {
    let (_, r, _) = mat.to_scale_rotation_translation();
    r.normalize()
}

fn resolve_root_and_hips(rig_id: &str, rig: &RigData) -> Result<(String, String), Error> {
    if !rig.bones.contains_key("root") {
        return Err(Error::new(
            Code::AnimRootMissing,
            "/rig",
            format!("rig {} does not have a \"root\" bone", quoted(rig_id)),
        )
        .hint("add a \"root\" bone to the rig before extracting or removing root motion"));
    }
    let hips = rig
        .bones
        .keys()
        .find(|n| n.as_str() == "hips")
        .or_else(|| rig.bones.keys().find(|n| canonical_key(n) == "hips"))
        .cloned()
        .ok_or_else(|| {
            Error::new(
                Code::RigBoneNotFound,
                "/rig",
                format!("rig {} does not have a hips bone", quoted(rig_id)),
            )
        })?;
    Ok(("root".to_owned(), hips))
}

fn collect_times(action: &Action, rig_id: &str, affected: &BTreeSet<String>) -> Vec<f64> {
    let mut times = vec![action.start, action.end];
    let mut has_bezier = false;
    for (ptr, ch) in &action.channels {
        if let Some(target) = parse_target(ptr) {
            let matches = match target {
                PropertyTarget::RigBoneTranslation { rig, bone, .. }
                | PropertyTarget::RigBoneScale { rig, bone, .. }
                | PropertyTarget::RigBoneRotationQuat { rig, bone, .. }
                | PropertyTarget::RigBoneRotationEulerDegrees { rig, bone, .. } => {
                    rig == rig_id && affected.contains(&bone)
                }
                _ => false,
            };
            if matches {
                for k in &ch.keys {
                    times.push(k.time);
                    if k.interpolation == Interpolation::Bezier {
                        has_bezier = true;
                    }
                }
            }
        }
    }
    if has_bezier {
        let fps = if action.fps > 0.0 { action.fps } else { 30.0 };
        let dur = (action.end - action.start).max(0.0);
        let steps = (libm::ceil(dur * fps) as usize).min(MAX_KEYS_PER_CHANNEL.saturating_sub(2));
        for i in 0..=steps {
            times.push(action.start + dur * (i as f64 / steps.max(1) as f64));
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

/// Removes existing translation & rotation channels for `bones` on `rig_id` to prevent mode conflicts.
fn clone_channels_excluding(
    source: &BTreeMap<String, Channel>,
    rig_id: &str,
    bones: &BTreeSet<String>,
) -> BTreeMap<String, Channel> {
    source
        .iter()
        .filter(|(ptr, _)| match parse_target(ptr) {
            Some(PropertyTarget::RigBoneTranslation { rig, bone, .. })
            | Some(PropertyTarget::RigBoneRotationQuat { rig, bone, .. })
            | Some(PropertyTarget::RigBoneRotationEulerDegrees { rig, bone, .. }) => {
                !(rig == rig_id && bones.contains(&bone))
            }
            _ => true,
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn push_key(
    channels: &mut BTreeMap<String, Channel>,
    ptr: String,
    time: f64,
    value: f64,
    extrapolation: Extrapolation,
    cap: usize,
) {
    channels
        .entry(ptr)
        .or_insert_with(|| Channel {
            extrapolation,
            keys: Vec::with_capacity(cap),
        })
        .keys
        .push(Keyframe {
            time,
            value,
            interpolation: Interpolation::Linear,
            in_tangent: None,
            out_tangent: None,
        });
}

/// Extracts hips translation/yaw on `axes` onto the `root` bone, keeping all bone world transforms
/// unchanged and setting `Extrapolation::CycleOffset` on extracted `root` translation channels for
/// looping actions.
pub fn extract_root_motion(
    rig_id: &str,
    rig: &RigData,
    action: &Action,
    axes: RootMotionAxes,
) -> Result<RootMotionSummary, Error> {
    let (root_bone, hips_bone) = resolve_root_and_hips(rig_id, rig)?;
    let (compiled, names) = Rig::from_bones(&rig.bones)?;
    let name_to_idx: BTreeMap<String, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();
    let rest_worlds = compiled.rest_world_matrices();
    let rest_locals = compiled.rest_local_matrices();

    let root_idx = name_to_idx[&root_bone];
    let hips_idx = name_to_idx[&hips_bone];

    // Direct children of `root` (includes `hips` on standard biped rigs).
    let root_children: Vec<String> = rig
        .bones
        .iter()
        .filter(|(_, b)| b.parent.as_deref() == Some(root_bone.as_str()))
        .map(|(n, _)| n.clone())
        .collect();

    let mut replaced_bones: BTreeSet<String> = BTreeSet::new();
    replaced_bones.insert(root_bone.clone());
    replaced_bones.insert(hips_bone.clone());
    for c in &root_children {
        replaced_bones.insert(c.clone());
    }

    let times = collect_times(action, rig_id, &replaced_bones);
    let mut channels = clone_channels_excluding(&action.channels, rig_id, &replaced_bones);
    let mut prev_quats: BTreeMap<String, DQuat> = BTreeMap::new();

    let root_trans_extrap = if action.loop_playback {
        Extrapolation::CycleOffset
    } else {
        Extrapolation::Hold
    };
    let loop_extrap = if action.loop_playback {
        Extrapolation::Cycle
    } else {
        Extrapolation::Hold
    };

    for &t in &times {
        let orig_poses = sample_action_bone_poses(action, rig_id, rig, t)?;
        let orig_worlds = compute_world_matrices(rig, &compiled, &names, &orig_poses);

        let t_root_orig = orig_worlds[root_idx].w_axis.truncate();
        let r_root_orig = world_rot(orig_worlds[root_idx]);
        let s_root_orig = DVec3::from_array(orig_poses[&root_bone].scale);

        let t_hips_orig = orig_worlds[hips_idx].w_axis.truncate();
        let r_hips_orig = world_rot(orig_worlds[hips_idx]);
        let t_hips_rest = rest_worlds[hips_idx].w_axis.truncate();
        let r_hips_rest = world_rot(rest_worlds[hips_idx]);

        let dh = t_hips_orig - t_hips_rest;
        let t_root_new = DVec3::new(
            if axes.x {
                t_root_orig.x + dh.x
            } else {
                t_root_orig.x
            },
            if axes.y {
                t_root_orig.y + dh.y
            } else {
                t_root_orig.y
            },
            if axes.z {
                t_root_orig.z + dh.z
            } else {
                t_root_orig.z
            },
        );
        let r_root_new = if axes.yaw {
            let q_hips_delta = (r_hips_orig * r_hips_rest.inverse()).normalize();
            let q_yaw = twist_world_z(q_hips_delta);
            (q_yaw * r_root_orig).normalize()
        } else {
            r_root_orig
        };

        let root_parent_w = rig.bones[&root_bone]
            .parent
            .as_deref()
            .map_or(DMat4::IDENTITY, |p| orig_worlds[name_to_idx[p]]);
        let root_base = root_parent_w * rest_locals[root_idx];
        let root_new_w =
            DMat4::from_scale_rotation_translation(s_root_orig, r_root_new, t_root_new);
        let root_local_m = root_base.inverse() * root_new_w;
        let (_, root_local_q, root_local_t) = root_local_m.to_scale_rotation_translation();
        let mut root_q = root_local_q.normalize();
        if let Some(&pq) = prev_quats.get(&root_bone) {
            if pq.dot(root_q) < 0.0 {
                root_q = -root_q;
            }
        }
        prev_quats.insert(root_bone.clone(), root_q);

        for (a, &val) in root_local_t.to_array().iter().enumerate() {
            push_key(
                &mut channels,
                format!("/rigs/{rig_id}/bones/{root_bone}/translation/{a}"),
                t,
                val,
                root_trans_extrap,
                times.len(),
            );
        }
        for (c, &val) in root_q.to_array().iter().enumerate() {
            push_key(
                &mut channels,
                format!("/rigs/{rig_id}/bones/{root_bone}/rotation/{c}"),
                t,
                val,
                loop_extrap,
                times.len(),
            );
        }

        // Keep every direct child of `root` (including `hips`) at its exact original world transform.
        for child in &root_children {
            let c_idx = name_to_idx[child];
            let c_base = root_new_w * rest_locals[c_idx];
            let c_local_m = c_base.inverse() * orig_worlds[c_idx];
            let (_, c_local_q, c_local_t) = c_local_m.to_scale_rotation_translation();
            let mut c_q = c_local_q.normalize();
            if let Some(&pq) = prev_quats.get(child) {
                if pq.dot(c_q) < 0.0 {
                    c_q = -c_q;
                }
            }
            prev_quats.insert(child.clone(), c_q);
            for (a, &val) in c_local_t.to_array().iter().enumerate() {
                push_key(
                    &mut channels,
                    format!("/rigs/{rig_id}/bones/{child}/translation/{a}"),
                    t,
                    val,
                    loop_extrap,
                    times.len(),
                );
            }
            for (c, &val) in c_q.to_array().iter().enumerate() {
                push_key(
                    &mut channels,
                    format!("/rigs/{rig_id}/bones/{child}/rotation/{c}"),
                    t,
                    val,
                    loop_extrap,
                    times.len(),
                );
            }
        }
    }

    let channel_count = channels.len();
    Ok(RootMotionSummary {
        action: Action {
            fps: action.fps,
            start: action.start,
            end: action.end,
            loop_playback: action.loop_playback,
            channels,
            events: action.events.clone(),
        },
        root_bone,
        hips_bone,
        channel_count,
    })
}

/// Removes root motion on `axes` either by discarding it (`in_place`) or merging it back onto
/// `hips` (`merge_to_hips`), preserving all bone world positions when merging.
pub fn remove_root_motion(
    rig_id: &str,
    rig: &RigData,
    action: &Action,
    mode: RootMotionRemoveMode,
    axes: RootMotionAxes,
) -> Result<RootMotionSummary, Error> {
    let (root_bone, hips_bone) = resolve_root_and_hips(rig_id, rig)?;
    let (compiled, names) = Rig::from_bones(&rig.bones)?;
    let name_to_idx: BTreeMap<String, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();
    let rest_worlds = compiled.rest_world_matrices();
    let rest_locals = compiled.rest_local_matrices();

    let root_idx = name_to_idx[&root_bone];
    let root_children: Vec<String> = if mode == RootMotionRemoveMode::MergeToHips {
        rig.bones
            .iter()
            .filter(|(_, b)| b.parent.as_deref() == Some(root_bone.as_str()))
            .map(|(n, _)| n.clone())
            .collect()
    } else {
        Vec::new()
    };

    let mut replaced_bones: BTreeSet<String> = BTreeSet::new();
    replaced_bones.insert(root_bone.clone());
    for c in &root_children {
        replaced_bones.insert(c.clone());
    }

    let times = collect_times(action, rig_id, &replaced_bones);
    let mut channels = clone_channels_excluding(&action.channels, rig_id, &replaced_bones);
    let mut prev_quats: BTreeMap<String, DQuat> = BTreeMap::new();
    let extrap = if action.loop_playback {
        Extrapolation::Cycle
    } else {
        Extrapolation::Hold
    };

    for &t in &times {
        let orig_poses = sample_action_bone_poses(action, rig_id, rig, t)?;
        let orig_worlds = compute_world_matrices(rig, &compiled, &names, &orig_poses);

        let t_root_orig = orig_worlds[root_idx].w_axis.truncate();
        let r_root_orig = world_rot(orig_worlds[root_idx]);
        let s_root_orig = DVec3::from_array(orig_poses[&root_bone].scale);
        let t_root_rest = rest_worlds[root_idx].w_axis.truncate();
        let r_root_rest = world_rot(rest_worlds[root_idx]);

        let t_root_new = DVec3::new(
            if axes.x { t_root_rest.x } else { t_root_orig.x },
            if axes.y { t_root_rest.y } else { t_root_orig.y },
            if axes.z { t_root_rest.z } else { t_root_orig.z },
        );
        let r_root_new = if axes.yaw {
            let q_delta = (r_root_orig * r_root_rest.inverse()).normalize();
            let q_yaw = twist_world_z(q_delta);
            (q_yaw.inverse() * r_root_orig).normalize()
        } else {
            r_root_orig
        };

        let root_parent_w = rig.bones[&root_bone]
            .parent
            .as_deref()
            .map_or(DMat4::IDENTITY, |p| orig_worlds[name_to_idx[p]]);
        let root_base = root_parent_w * rest_locals[root_idx];
        let root_new_w =
            DMat4::from_scale_rotation_translation(s_root_orig, r_root_new, t_root_new);
        let root_local_m = root_base.inverse() * root_new_w;
        let (_, root_local_q, root_local_t) = root_local_m.to_scale_rotation_translation();
        let mut root_q = root_local_q.normalize();
        if let Some(&pq) = prev_quats.get(&root_bone) {
            if pq.dot(root_q) < 0.0 {
                root_q = -root_q;
            }
        }
        prev_quats.insert(root_bone.clone(), root_q);

        for (a, &val) in root_local_t.to_array().iter().enumerate() {
            push_key(
                &mut channels,
                format!("/rigs/{rig_id}/bones/{root_bone}/translation/{a}"),
                t,
                val,
                extrap,
                times.len(),
            );
        }
        for (c, &val) in root_q.to_array().iter().enumerate() {
            push_key(
                &mut channels,
                format!("/rigs/{rig_id}/bones/{root_bone}/rotation/{c}"),
                t,
                val,
                extrap,
                times.len(),
            );
        }

        for child in &root_children {
            let c_idx = name_to_idx[child];
            let c_base = root_new_w * rest_locals[c_idx];
            let c_local_m = c_base.inverse() * orig_worlds[c_idx];
            let (_, c_local_q, c_local_t) = c_local_m.to_scale_rotation_translation();
            let mut c_q = c_local_q.normalize();
            if let Some(&pq) = prev_quats.get(child) {
                if pq.dot(c_q) < 0.0 {
                    c_q = -c_q;
                }
            }
            prev_quats.insert(child.clone(), c_q);
            for (a, &val) in c_local_t.to_array().iter().enumerate() {
                push_key(
                    &mut channels,
                    format!("/rigs/{rig_id}/bones/{child}/translation/{a}"),
                    t,
                    val,
                    extrap,
                    times.len(),
                );
            }
            for (c, &val) in c_q.to_array().iter().enumerate() {
                push_key(
                    &mut channels,
                    format!("/rigs/{rig_id}/bones/{child}/rotation/{c}"),
                    t,
                    val,
                    extrap,
                    times.len(),
                );
            }
        }
    }

    let channel_count = channels.len();
    Ok(RootMotionSummary {
        action: Action {
            fps: action.fps,
            start: action.start,
            end: action.end,
            loop_playback: action.loop_playback,
            channels,
            events: action.events.clone(),
        },
        root_bone,
        hips_bone,
        channel_count,
    })
}
