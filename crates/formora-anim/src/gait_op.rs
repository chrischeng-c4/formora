//! Cyclic two-leg gait generation (`anim.gait_generate`) exposing `formora_core::motion::Gait`
//! and `Rig` on the CLI using the analytical 2-bone IK solver (`solve_two_bone_ik`).
//! See `docs/gltf-anim-gait.md`.
use crate::constraints::solve_two_bone_ik;
use formora_core::anim::{
    Action, ActionEvent, Channel, Extrapolation, Interpolation, Keyframe, MAX_FPS, MIN_FPS,
    default_fps,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::motion::{Gait, Rig};
use formora_core::operation::{
    EditContext, Operation, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::check_new_id;
use glam::{DMat3, DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

fn default_samples() -> usize {
    30
}

fn default_phase_offset_r() -> f64 {
    0.5
}

fn default_forward_offset() -> f64 {
    0.0
}

fn default_heel_pitch_degrees() -> f64 {
    15.0
}

fn default_toe_pitch_degrees() -> f64 {
    25.0
}

fn gait_invalid(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::AnimGaitInvalid, path, msg)
        .hint("ensure stride/forward_offset are finite, duration > 0, 0 < stance < 1, lift >= 0, and pitches are in 0..=90 degrees")
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GaitGenerateInput {
    /// Existing rig ID (must contain thigh.L/R, shin.L/R, foot.L/R).
    rig: String,
    /// Action ID to create (or replace when overwrite is true).
    #[schemars(length(min = 1, max = 128))]
    action: String,
    /// Signed forward travel per cycle in metres.
    stride: f64,
    /// Duration of one full cycle in seconds (> 0).
    duration: f64,
    /// Fraction of the cycle each foot stays planted on the ground, strictly in (0, 1).
    stance: f64,
    /// Maximum foot swing clearance above ground in metres (>= 0).
    lift: f64,
    /// Toe-up pitch magnitude at heel strike in degrees (0..=90, default 15).
    #[serde(default = "default_heel_pitch_degrees")]
    heel_pitch_degrees: f64,
    /// Toe-down pitch magnitude at toe-off in degrees (0..=90, default 25).
    #[serde(default = "default_toe_pitch_degrees")]
    toe_pitch_degrees: f64,
    /// Optional constant forward offset relative to the hips in metres.
    #[serde(default = "default_forward_offset")]
    forward_offset: f64,
    /// Phase offset in cycles for the right foot (default 0.5).
    #[serde(default = "default_phase_offset_r")]
    phase_offset_r: f64,
    /// Number of keyframe intervals across [0, duration] (4..=240, default 30).
    #[serde(default = "default_samples")]
    samples: usize,
    /// Action playback FPS metadata (1..=240, default 30).
    #[serde(default = "default_fps")]
    fps: f64,
    /// Replace an existing action with the same ID.
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct GaitGenerateResult {
    rig: String,
    action: String,
    duration: f64,
    samples: usize,
    hips_drop_z: f64,
    events: usize,
    channels: usize,
}

/// Registers `anim.gait_generate`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let rig = || {
        (
            "rig.template",
            json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
        )
    };
    registry.add(
        Operation::edit(
            "anim.gait_generate",
            "Generate a cyclic two-leg locomotion action and contact events from Gait and 2-bone IK",
            gait_generate_op,
        )
        .example_after(
            [rig()],
            json!({
                "rig": "hero",
                "action": "walk",
                "stride": 1.4,
                "duration": 1.0,
                "stance": 0.6,
                "lift": 0.12,
                "heel_pitch_degrees": 15.0,
                "toe_pitch_degrees": 25.0
            }),
        ),
    )
}

fn contact_events(name: &str, phase_offset: f64, stance: f64, duration: f64) -> Vec<ActionEvent> {
    let start = phase_offset.rem_euclid(1.0);
    let end = start + stance;
    if end <= 1.0 {
        vec![ActionEvent {
            name: name.to_owned(),
            from: start * duration,
            to: end * duration,
        }]
    } else {
        vec![
            ActionEvent {
                name: name.to_owned(),
                from: start * duration,
                to: duration,
            },
            ActionEvent {
                name: name.to_owned(),
                from: 0.0,
                to: (end - 1.0) * duration,
            },
        ]
    }
}

/// Computes the exact local delta quaternion rotating a bone's rest +Y direction to `new_world_dir`
/// while preserving roll cleanly around the swing axis.
fn solve_bone_local_delta(
    parent_world: DMat4,
    rest_local: DMat4,
    new_world_dir: DVec3,
    fallback_axis: DVec3,
) -> DQuat {
    let fk_world = parent_world * rest_local;
    let old_dir = fk_world.y_axis.truncate().normalize_or(DVec3::Z);
    let target_dir = new_world_dir.normalize_or(old_dir);
    let dot = old_dir.dot(target_dir).clamp(-1.0, 1.0);
    let swing = if dot >= 1.0 - 1e-14 {
        DQuat::IDENTITY
    } else if dot <= -1.0 + 1e-12 {
        let proj = fallback_axis - old_dir * fallback_axis.dot(old_dir);
        let axis = if proj.length_squared() > 1e-18 {
            proj.normalize()
        } else {
            DVec3::X
        };
        DQuat::from_axis_angle(axis, std::f64::consts::PI)
    } else {
        DQuat::from_rotation_arc(old_dir, target_dir)
    };
    let fk_rot = DQuat::from_mat3(&DMat3::from_cols(
        fk_world.x_axis.truncate().normalize_or(DVec3::X),
        fk_world.y_axis.truncate().normalize_or(DVec3::Y),
        fk_world.z_axis.truncate().normalize_or(DVec3::Z),
    ))
    .normalize();
    let new_world_rot = (swing * fk_rot).normalize();
    let target_local = fk_world.inverse() * DMat4::from_quat(new_world_rot);
    DQuat::from_mat3(&DMat3::from_cols(
        target_local.x_axis.truncate().normalize_or(DVec3::X),
        target_local.y_axis.truncate().normalize_or(DVec3::Y),
        target_local.z_axis.truncate().normalize_or(DVec3::Z),
    ))
    .normalize()
}

fn push_quat_keys(
    channels: &mut BTreeMap<String, Channel>,
    rig: &str,
    bone: &str,
    samples: &[(f64, DQuat)],
) {
    let mut aligned: Vec<(f64, [f64; 4])> = Vec::with_capacity(samples.len());
    let mut prev: Option<DQuat> = None;
    for &(t, q) in samples {
        let mut qn = q.normalize();
        if let Some(p) = prev {
            if p.dot(qn) < 0.0 {
                qn = -qn;
            }
        }
        prev = Some(qn);
        aligned.push((t, qn.to_array()));
    }
    for comp in 0..4 {
        let keys = aligned
            .iter()
            .map(|&(t, arr)| Keyframe {
                time: t,
                value: if arr[comp] == 0.0 { 0.0 } else { arr[comp] },
                interpolation: Interpolation::Linear,
                in_tangent: None,
                out_tangent: None,
            })
            .collect();
        channels.insert(
            format!("/rigs/{rig}/bones/{bone}/rotation/{comp}"),
            Channel {
                extrapolation: Extrapolation::Cycle,
                keys,
            },
        );
    }
}

fn gait_generate_op(cx: &mut EditContext, input: GaitGenerateInput) -> Result<GaitGenerateResult> {
    check_new_id("/action", &input.action)?;
    if !input.duration.is_finite() || input.duration <= 0.0 {
        return Err(gait_invalid("/duration", "duration must be finite and > 0"));
    }
    if !input.fps.is_finite() || !(MIN_FPS..=MAX_FPS).contains(&input.fps) {
        return Err(gait_invalid(
            "/fps",
            format!("fps must be finite and in {MIN_FPS}..={MAX_FPS}"),
        ));
    }
    if !input.phase_offset_r.is_finite() {
        return Err(gait_invalid(
            "/phase_offset_r",
            "phase_offset_r must be finite",
        ));
    }
    if !(4..=240).contains(&input.samples) {
        return Err(gait_invalid("/samples", "samples must be in 4..=240"));
    }
    if !input.heel_pitch_degrees.is_finite() || !(0.0..=90.0).contains(&input.heel_pitch_degrees) {
        return Err(gait_invalid(
            "/heel_pitch_degrees",
            "heel_pitch_degrees must be finite and in 0..=90",
        ));
    }
    if !input.toe_pitch_degrees.is_finite() || !(0.0..=90.0).contains(&input.toe_pitch_degrees) {
        return Err(gait_invalid(
            "/toe_pitch_degrees",
            "toe_pitch_degrees must be finite and in 0..=90",
        ));
    }
    if !input.stride.is_finite()
        || !input.forward_offset.is_finite()
        || !input.lift.is_finite()
        || input.lift < 0.0
        || input.stance <= 0.0
        || input.stance >= 1.0
    {
        return Err(gait_invalid(
            "/stance",
            "invalid gait parameters: stance must be strictly between 0 and 1 and lift >= 0",
        ));
    }

    let deg_to_rad = std::f64::consts::PI / 180.0;
    let gait = Gait {
        stride: input.stride as f32,
        stance: input.stance as f32,
        lift: input.lift as f32,
        heel_pitch: (input.heel_pitch_degrees * deg_to_rad) as f32,
        toe_pitch: (input.toe_pitch_degrees * deg_to_rad) as f32,
        forward_offset: input.forward_offset as f32,
    };
    if gait.sample(0.0, 0.0).is_none() {
        return Err(gait_invalid(
            "",
            "gait parameters rejected by Gait::sample validation",
        ));
    }

    let rig_data = cx.scene().rigs.get(&input.rig).cloned().ok_or_else(|| {
        Error::new(
            Code::RigNotFound,
            "/rig",
            format!("rig {} does not exist", quoted(&input.rig)),
        )
    })?;
    if !input.overwrite && cx.scene().actions.contains_key(&input.action) {
        return Err(Error::new(
            Code::AnimActionExists,
            "/action",
            format!("action {} already exists", quoted(&input.action)),
        )
        .hint("pass overwrite: true to replace it"));
    }

    for req in ["thigh.L", "shin.L", "foot.L", "thigh.R", "shin.R", "foot.R"] {
        if !rig_data.bones.contains_key(req) {
            return Err(Error::new(
                Code::RigBoneNotFound,
                "/rig",
                format!(
                    "rig {} is missing required biped leg bone {}",
                    quoted(&input.rig),
                    quoted(req)
                ),
            ));
        }
    }

    let (compiled, names) = Rig::from_bones(&rig_data.bones)?;
    let idx: BTreeMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let rest_worlds = compiled.rest_world_matrices();
    let rest_locals = compiled.rest_local_matrices();

    // Forward direction in Formora's biped template is -Y (feet point toward -Y).
    let fwd = DVec3::new(0.0, -1.0, 0.0);
    let side_pairs = [
        ("thigh.L", "shin.L", "foot.L", 0.0_f64),
        ("thigh.R", "shin.R", "foot.R", input.phase_offset_r),
    ];

    // Compute a constant pelvis (hips) Z drop so stance targets for normal strides are reachable
    // without locking the knees straight. Cap the drop so extreme strides still warn `anim.ik_unreachable`.
    let thigh_l_i = idx["thigh.L"];
    let shin_l_i = idx["shin.L"];
    let foot_l_i = idx["foot.L"];
    let hip_rest = rest_worlds[thigh_l_i].w_axis.truncate();
    let knee_rest = rest_worlds[shin_l_i].w_axis.truncate();
    let ankle_rest = rest_worlds[foot_l_i].w_axis.truncate();
    let l1 = (knee_rest - hip_rest).length();
    let l2 = (ankle_rest - knee_rest).length();
    let reach = l1 + l2;
    let dz_rest = (hip_rest.z - ankle_rest.z).abs();
    let safe_reach = reach * 0.98;
    let has_hips = idx.contains_key("hips");
    let hips_drop_z = if has_hips {
        let mut min_drop = 0.0_f64;
        for si in 0..input.samples {
            let cycle = (si as f64 / input.samples as f64) as f32;
            if let Some(sample) = gait.sample(cycle, 0.0) {
                let dx = f64::from(sample.forward).abs();
                let dz_target = (dz_rest - f64::from(sample.lift)).max(0.0);
                let needed_dz = if dx < safe_reach {
                    libm::sqrt((safe_reach * safe_reach - dx * dx).max(0.0))
                } else {
                    0.0
                };
                if dx * dx + dz_target * dz_target > safe_reach * safe_reach {
                    let drop = (f64::from(sample.lift) + needed_dz - dz_rest).min(0.0);
                    if drop < min_drop {
                        min_drop = drop;
                    }
                }
            }
        }
        min_drop.max(-0.45 * reach)
    } else {
        0.0
    };

    let hips_shift = DVec3::new(0.0, 0.0, hips_drop_z);
    let mut channels: BTreeMap<String, Channel> = BTreeMap::new();
    let mut unreachable_warned = false;

    if has_hips && hips_drop_z != 0.0 {
        // Transform hips world translation delta into hips rest-local frame.
        let hips_i = idx["hips"];
        let hips_parent_i = rig_data.bones["hips"]
            .parent
            .as_deref()
            .and_then(|p| idx.get(p).copied());
        let hips_rest_local = rest_locals[hips_i];
        let parent_world = hips_parent_i.map_or(DMat4::IDENTITY, |pi| rest_worlds[pi]);
        let desired_world_head = rest_worlds[hips_i].w_axis.truncate() + hips_shift;
        let local_t = (parent_world * hips_rest_local)
            .inverse()
            .transform_point3(desired_world_head);
        let t_arr = local_t.to_array();
        for (axis, &val) in t_arr.iter().enumerate() {
            let v = if val == 0.0 { 0.0 } else { val };
            channels.insert(
                format!("/rigs/{}/bones/hips/translation/{axis}", input.rig),
                Channel {
                    extrapolation: Extrapolation::Cycle,
                    keys: vec![
                        Keyframe {
                            time: 0.0,
                            value: v,
                            interpolation: Interpolation::Linear,
                            in_tangent: None,
                            out_tangent: None,
                        },
                        Keyframe {
                            time: input.duration,
                            value: v,
                            interpolation: Interpolation::Linear,
                            in_tangent: None,
                            out_tangent: None,
                        },
                    ],
                },
            );
        }
    }

    for &(thigh_name, shin_name, foot_name, phase_off) in &side_pairs {
        let thigh_i = idx[thigh_name];
        let shin_i = idx[shin_name];
        let foot_i = idx[foot_name];

        let hip_w = rest_worlds[thigh_i].w_axis.truncate() + hips_shift;
        let knee_w = rest_worlds[shin_i].w_axis.truncate() + hips_shift;
        let ankle_w = rest_worlds[foot_i].w_axis.truncate() + hips_shift;
        let ankle_ground = rest_worlds[foot_i].w_axis.truncate();
        let pole = hip_w + fwd * 1.0;

        let thigh_parent_world = rig_data.bones[thigh_name]
            .parent
            .as_deref()
            .and_then(|p| idx.get(p).copied())
            .map_or(DMat4::IDENTITY, |pi| {
                let mut m = rest_worlds[pi];
                if has_hips {
                    m.w_axis += hips_shift.extend(0.0);
                }
                m
            });

        let mut thigh_keys = Vec::with_capacity(input.samples + 1);
        let mut shin_keys = Vec::with_capacity(input.samples + 1);
        let mut foot_keys = Vec::with_capacity(input.samples + 1);

        // Compute sample 0 first and reuse identically at t = duration for exact loop closure.
        let mut first_pose: Option<(DQuat, DQuat, DQuat)> = None;
        for si in 0..=input.samples {
            let t = input.duration * (si as f64 / input.samples as f64);
            let (thigh_q, shin_q, foot_q) = if si == input.samples {
                first_pose.ok_or_else(|| gait_invalid("", "missing initial gait pose sample"))?
            } else {
                let cycle = (si as f64 / input.samples as f64) as f32;
                let sample = gait
                    .sample(cycle, phase_off as f32)
                    .ok_or_else(|| gait_invalid("", "gait sample failed"))?;
                let target = ankle_ground
                    + fwd * f64::from(sample.forward)
                    + DVec3::new(0.0, 0.0, f64::from(sample.lift));
                let solved = solve_two_bone_ik(hip_w, knee_w, ankle_w, target, Some(pole), 0.0);
                if solved.unreachable_distance.is_some() && !unreachable_warned {
                    unreachable_warned = true;
                    cx.warn(Warning {
                        code: Code::AnimIkUnreachable,
                        path: "/stride".into(),
                        message: format!(
                            "leg {foot_name} target exceeds reach by {:.4} m; leg straightened toward target",
                            solved.unreachable_distance.unwrap_or(0.0)
                        ),
                    });
                }
                let s_knee = solved.joints[1];
                let s_ankle = solved.joints[2];

                let t_dir = s_knee - hip_w;
                let t_q = solve_bone_local_delta(
                    thigh_parent_world,
                    rest_locals[thigh_i],
                    t_dir,
                    DVec3::X,
                );
                let thigh_world_posed =
                    thigh_parent_world * rest_locals[thigh_i] * DMat4::from_quat(t_q);

                let s_dir = s_ankle - s_knee;
                let s_q =
                    solve_bone_local_delta(thigh_world_posed, rest_locals[shin_i], s_dir, DVec3::X);

                // Pitch foot around rig's lateral +X axis (positive = toes up for -Y forward).
                let f_q = DQuat::from_rotation_x(-f64::from(sample.pitch)).normalize();
                if si == 0 {
                    first_pose = Some((t_q, s_q, f_q));
                }
                (t_q, s_q, f_q)
            };
            thigh_keys.push((t, thigh_q));
            shin_keys.push((t, shin_q));
            foot_keys.push((t, foot_q));
        }

        push_quat_keys(&mut channels, &input.rig, thigh_name, &thigh_keys);
        push_quat_keys(&mut channels, &input.rig, shin_name, &shin_keys);
        push_quat_keys(&mut channels, &input.rig, foot_name, &foot_keys);
    }

    let mut events = contact_events("contact.L", 0.0, input.stance, input.duration);
    events.extend(contact_events(
        "contact.R",
        input.phase_offset_r,
        input.stance,
        input.duration,
    ));
    let event_count = events.len();
    let channel_count = channels.len();

    cx.scene_mut().actions.insert(
        input.action.clone(),
        Action {
            fps: input.fps,
            start: 0.0,
            end: input.duration,
            loop_playback: true,
            channels,
            events,
        },
    );

    Ok(GaitGenerateResult {
        rig: input.rig,
        action: input.action,
        duration: input.duration,
        samples: input.samples,
        hips_drop_z,
        events: event_count,
        channels: channel_count,
    })
}
