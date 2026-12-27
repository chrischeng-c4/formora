//! Deterministic sequence evaluation: rational time, shots, bound actions, camera rigs, and FOV.
//! Uses `libm` and pure `f64` math for platform-identical results.
use formora_anim::curve::{sample_channel, sample_quaternion};
use formora_core::anim::{Channel, PropertyTarget, parse_target};
use formora_core::error::{Code, Error, quoted};
use formora_core::postfx::DEFAULT_SENSOR_WIDTH_MM;
use formora_core::scene::{EntityKind, Scene};
use formora_core::sequence::{ActionBinding, CameraShake, SequenceDoc, rational_seconds};
use formora_core::transforms::world_matrices_validated;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;

/// Evaluated state of a sequence at one integer frame.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SequenceEvaluation {
    /// Evaluated sequence ID.
    pub sequence: String,
    /// Zero-based integer frame index.
    pub frame: u64,
    /// Exact rational time in seconds (`frame * fps_den / fps_num`, GCD-reduced).
    pub seconds: f64,
    /// Active child shot source sequence ID, when the frame falls inside a shot clip.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shot: Option<String>,
    /// Active camera entity ID at this frame.
    pub camera: Option<String>,
    /// Camera world transform as a 4x4 row-major affine matrix.
    pub world_matrix: Option<[[f64; 4]; 4]>,
    /// Camera world position `[x, y, z]` in metres.
    pub position: Option<[f64; 3]>,
    /// Normalized camera forward direction vector (camera local `-Z`) in world space.
    pub forward: Option<[f64; 3]>,
    /// Physical focal length in millimetres when set via `camera.set` or a bound action.
    pub focal_mm: Option<f64>,
    /// Physical focus distance in metres when set via `camera.set` or a bound action.
    pub focus_distance_m: Option<f64>,
    /// Vertical field of view in radians.
    pub vertical_fov_radians: Option<f64>,
    /// Vertical field of view in degrees.
    pub vertical_fov_degrees: Option<f64>,
    /// Evaluated property values from bound actions, keyed by canonical JSON Pointer.
    pub action_values: BTreeMap<String, f64>,
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn hash_to_unit_01(h: u64) -> f64 {
    ((h >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

/// Pure stateless deterministic camera shake offset in metres, strictly bounded by
/// `[-amplitude_m, +amplitude_m]` per axis.
pub fn eval_shake(shake: &CameraShake, seconds: f64) -> [f64; 3] {
    if shake.amplitude_m == 0.0 || shake.frequency_hz == 0.0 {
        return [0.0; 3];
    }
    let tau = 2.0 * std::f64::consts::PI;
    std::array::from_fn(|axis| {
        let h1 = splitmix64(shake.seed ^ ((axis as u64 + 1).wrapping_mul(0x517c_c1b7_2722_0a95)));
        let h2 = splitmix64(h1 ^ 0x9e37_79b9_7f4a_7c15);
        let phase1 = hash_to_unit_01(h1) * tau;
        let phase2 = hash_to_unit_01(h2) * tau;
        let s1 = libm::sin(tau * shake.frequency_hz * seconds + phase1);
        let s2 = libm::sin(tau * shake.frequency_hz * 1.732_050_807_568_877_2 * seconds + phase2);
        let combined = (0.65 * s1 + 0.35 * s2).clamp(-1.0, 1.0);
        combined * shake.amplitude_m
    })
}

/// Linearly interpolates along a polyline path at normalized parameter `u` in `[0, 1]`.
pub fn sample_path(points: &[[f64; 3]], u: f64) -> Option<[f64; 3]> {
    if points.is_empty() {
        return None;
    }
    if points.len() == 1 {
        return Some(points[0]);
    }
    let clamped = u.clamp(0.0, 1.0);
    let max_seg = (points.len() - 1) as f64;
    let scaled = clamped * max_seg;
    let idx = (scaled as usize).min(points.len() - 2);
    let t = (scaled - idx as f64).clamp(0.0, 1.0);
    let a = points[idx];
    let b = points[idx + 1];
    Some([
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ])
}

fn vec_sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn vec_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn vec_cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn vec_normalize(v: [f64; 3]) -> Option<[f64; 3]> {
    let len_sq = vec_dot(v, v);
    if !len_sq.is_finite() || len_sq <= 1e-24 {
        return None;
    }
    let inv = 1.0 / libm::sqrt(len_sq);
    Some([v[0] * inv, v[1] * inv, v[2] * inv])
}

/// Computes right-handed orthonormal camera basis columns `[right, up, back]` such that
/// local `-Z` (`-back`) aligns with `normalize(target_pos - cam_pos)` under Z-up convention.
fn look_at_basis(cam_pos: [f64; 3], target_pos: [f64; 3]) -> Option<[[f64; 3]; 3]> {
    let forward = vec_normalize(vec_sub(target_pos, cam_pos))?;
    let world_up = if libm::fabs(forward[2]) > 0.999 {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let right = vec_normalize(vec_cross(forward, world_up))?;
    let up = vec_cross(right, forward);
    let back = [-forward[0], -forward[1], -forward[2]];
    Some([right, up, back])
}

fn quat_normalize(q: [f64; 4]) -> [f64; 4] {
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !len_sq.is_finite() || len_sq <= 1e-24 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let inv = 1.0 / libm::sqrt(len_sq);
    [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
}

fn quat_mul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Converts XYZ Euler degrees to a unit quaternion (`Rz * Ry * Rx`, matching `transforms::from_euler`).
fn euler_xyz_degrees_to_quat(deg: [f64; 3]) -> [f64; 4] {
    let to_half_rad = std::f64::consts::PI / 360.0;
    let (sx, cx) = libm::sincos(deg[0] * to_half_rad);
    let (sy, cy) = libm::sincos(deg[1] * to_half_rad);
    let (sz, cz) = libm::sincos(deg[2] * to_half_rad);
    let qx = [sx, 0.0, 0.0, cx];
    let qy = [0.0, sy, 0.0, cy];
    let qz = [0.0, 0.0, sz, cz];
    quat_normalize(quat_mul(quat_mul(qz, qy), qx))
}

fn quat_to_basis(q: [f64; 4]) -> [[f64; 3]; 3] {
    let [x, y, z, w] = quat_normalize(q);
    let x2 = x + x;
    let y2 = y + y;
    let z2 = z + z;
    let xx = x * x2;
    let xy = x * y2;
    let xz = x * z2;
    let yy = y * y2;
    let yz = y * z2;
    let zz = z * z2;
    let wx = w * x2;
    let wy = w * y2;
    let wz = w * z2;
    [
        [1.0 - (yy + zz), xy + wz, xz - wy],
        [xy - wz, 1.0 - (xx + zz), yz + wx],
        [xz + wy, yz - wx, 1.0 - (xx + yy)],
    ]
}

fn mat4_from_cols(c: [f64; 16]) -> [[f64; 4]; 4] {
    [
        [c[0], c[4], c[8], c[12]],
        [c[1], c[5], c[9], c[13]],
        [c[2], c[6], c[10], c[14]],
        [c[3], c[7], c[11], c[15]],
    ]
}

fn mat4_mul(a: [[f64; 4]; 4], b: [[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = [[0.0; 4]; 4];
    for (r, out_row) in out.iter_mut().enumerate() {
        for (c, cell) in out_row.iter_mut().enumerate() {
            *cell = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c] + a[r][3] * b[3][c];
        }
    }
    out
}

fn local_mat4_from_trs(t: [f64; 3], q: [f64; 4], s: [f64; 3]) -> [[f64; 4]; 4] {
    let basis = quat_to_basis(q);
    [
        [
            basis[0][0] * s[0],
            basis[1][0] * s[1],
            basis[2][0] * s[2],
            t[0],
        ],
        [
            basis[0][1] * s[0],
            basis[1][1] * s[1],
            basis[2][1] * s[2],
            t[1],
        ],
        [
            basis[0][2] * s[0],
            basis[1][2] * s[1],
            basis[2][2] * s[2],
            t[2],
        ],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn remap_channel_ptr(ptr: &str, target_override: Option<&str>) -> String {
    let Some(new_id) = target_override else {
        return ptr.to_owned();
    };
    match parse_target(ptr) {
        Some(target) if target.entity_id().is_some() => target.with_entity_id(new_id).pointer(),
        _ => ptr.to_owned(),
    }
}

fn eval_binding_at_seconds(
    scene: &Scene,
    seq: &SequenceDoc,
    binding: &ActionBinding,
    frame: u64,
    sub_frame_offset: f64,
    out: &mut BTreeMap<String, f64>,
) -> Result<(), Error> {
    let eff_pos = (frame as f64) + sub_frame_offset;
    if eff_pos < (binding.at as f64) {
        return Ok(());
    }
    let action = scene.actions.get(&binding.action).ok_or_else(|| {
        Error::new(
            Code::AnimActionNotFound,
            "/action",
            format!("action {} does not exist", quoted(&binding.action)),
        )
        .hint("create it with anim.action_create")
    })?;
    let base_dt = if frame >= binding.at {
        rational_seconds(frame - binding.at, seq.fps_num, seq.fps_den)
    } else {
        (eff_pos - binding.at as f64) * (seq.fps_den as f64 / seq.fps_num as f64)
    };
    let mut local_seconds = if frame >= binding.at {
        base_dt + sub_frame_offset * (seq.fps_den as f64 / seq.fps_num as f64)
    } else {
        base_dt.max(0.0)
    };
    if action.loop_playback && action.end > action.start {
        let span = action.end - action.start;
        let offset = libm::fmod(local_seconds - action.start, span);
        local_seconds = action.start + if offset < 0.0 { offset + span } else { offset };
    }

    let mut quat_groups: BTreeMap<String, [Option<&Channel>; 4]> = BTreeMap::new();
    for (raw_ptr, channel) in &action.channels {
        let effective_ptr = remap_channel_ptr(raw_ptr, binding.target.as_deref());
        if let Some(PropertyTarget::EntityRotationQuat { id, component }) =
            parse_target(&effective_ptr)
        {
            let entry = quat_groups.entry(id).or_insert([None; 4]);
            entry[component] = Some(channel);
            continue;
        }
        if let Some(val) = sample_channel(channel, local_seconds)? {
            out.insert(effective_ptr, val);
        }
    }
    for (eid, channels) in quat_groups {
        let resting = scene.entities.get(&eid).map_or([0.0, 0.0, 0.0, 1.0], |e| {
            e.transform.rotation.quaternion().to_array()
        });
        let q = sample_quaternion(channels, resting, local_seconds)?;
        for (c, value) in q.into_iter().enumerate() {
            out.insert(format!("/entities/{eid}/rotation/{c}"), value);
        }
    }
    Ok(())
}

fn entity_world_position(
    scene: &Scene,
    base_worlds: &BTreeMap<String, [[f64; 4]; 4]>,
    action_values: &BTreeMap<String, f64>,
    entity_id: &str,
) -> Option<[f64; 3]> {
    if !scene.entities.contains_key(entity_id) {
        return None;
    }
    let has_tr = (0..3).any(|a| {
        action_values.contains_key(&format!("/entities/{entity_id}/translation/{a}"))
            || action_values.contains_key(&format!("/entities/{entity_id}/scale/{a}"))
            || action_values
                .contains_key(&format!("/entities/{entity_id}/rotation_euler_degrees/{a}"))
    }) || (0..4)
        .any(|c| action_values.contains_key(&format!("/entities/{entity_id}/rotation/{c}")));

    if !has_tr {
        let m = base_worlds.get(entity_id)?;
        return Some([m[0][3], m[1][3], m[2][3]]);
    }
    let m = entity_world_matrix(scene, base_worlds, action_values, entity_id)?;
    Some([m[0][3], m[1][3], m[2][3]])
}

fn entity_world_matrix(
    scene: &Scene,
    base_worlds: &BTreeMap<String, [[f64; 4]; 4]>,
    action_values: &BTreeMap<String, f64>,
    entity_id: &str,
) -> Option<[[f64; 4]; 4]> {
    let entity = scene.entities.get(entity_id)?;
    let mut t = entity.transform.translation;
    let mut s = entity.transform.scale;
    for axis in 0..3 {
        if let Some(&v) = action_values.get(&format!("/entities/{entity_id}/translation/{axis}")) {
            t[axis] = v;
        }
        if let Some(&v) = action_values.get(&format!("/entities/{entity_id}/scale/{axis}")) {
            s[axis] = v;
        }
    }
    let has_quat =
        (0..4).any(|c| action_values.contains_key(&format!("/entities/{entity_id}/rotation/{c}")));
    let has_euler = (0..3).any(|a| {
        action_values.contains_key(&format!("/entities/{entity_id}/rotation_euler_degrees/{a}"))
    });
    let q = if has_quat {
        let mut rq = entity.transform.rotation.quaternion().to_array();
        for (c, slot) in rq.iter_mut().enumerate() {
            if let Some(&v) = action_values.get(&format!("/entities/{entity_id}/rotation/{c}")) {
                *slot = v;
            }
        }
        quat_normalize(rq)
    } else if has_euler {
        let mut deg = [0.0; 3];
        for (a, slot) in deg.iter_mut().enumerate() {
            if let Some(&v) =
                action_values.get(&format!("/entities/{entity_id}/rotation_euler_degrees/{a}"))
            {
                *slot = v;
            } else if let Some(target) = formora_core::anim::parse_target(&format!(
                "/entities/{entity_id}/rotation_euler_degrees/{a}"
            )) {
                if let Ok(rest) = formora_core::anim::read_target_value(scene, "", &target) {
                    *slot = rest;
                }
            }
        }
        euler_xyz_degrees_to_quat(deg)
    } else {
        entity.transform.rotation.quaternion().to_array()
    };

    let local = local_mat4_from_trs(t, q, s);
    match entity.parent.as_deref() {
        Some(parent) => base_worlds.get(parent).map(|pm| mat4_mul(*pm, local)),
        None => Some(local),
    }
}

/// Evaluates a sequence at zero-based integer `frame` with display `aspect` (`width / height`).
pub fn evaluate_sequence(
    scene: &Scene,
    sequence_id: &str,
    frame: u64,
    aspect: f64,
) -> Result<SequenceEvaluation, Error> {
    evaluate_sequence_at_offset(scene, sequence_id, frame, 0.0, aspect)
}

/// Evaluates a sequence at fractional frame `frame + sub_frame_offset` for shutter motion blur.
pub fn evaluate_sequence_at_offset(
    scene: &Scene,
    sequence_id: &str,
    frame: u64,
    sub_frame_offset: f64,
    aspect: f64,
) -> Result<SequenceEvaluation, Error> {
    if !aspect.is_finite() || aspect <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/aspect",
            "aspect must be finite and greater than 0",
        ));
    }
    let root_seq = scene.sequences.get(sequence_id).ok_or_else(|| {
        Error::new(
            Code::SequenceNotFound,
            "/sequence",
            format!("sequence {} does not exist", quoted(sequence_id)),
        )
        .hint("create it with sequence.create")
    })?;
    if frame >= root_seq.frames {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            "/frame",
            format!(
                "frame {frame} is outside sequence {} range 0..{}",
                quoted(sequence_id),
                root_seq.frames
            ),
        )
        .hint("pass a frame strictly less than the sequence length"));
    }

    let seconds = rational_seconds(frame, root_seq.fps_num, root_seq.fps_den)
        + sub_frame_offset * (root_seq.fps_den as f64 / root_seq.fps_num as f64);

    // Determine whether a 1-level child shot is active at `frame`.
    let active_shot = root_seq
        .shots
        .iter()
        .rev()
        .find(|s| frame >= s.at && s.at.checked_add(s.frames).is_some_and(|end| frame < end));

    let (eff_seq, eff_frame, shot_id) = match active_shot {
        Some(shot) => {
            let child = scene.sequences.get(&shot.source).ok_or_else(|| {
                Error::new(
                    Code::SequenceNotFound,
                    "/source",
                    format!(
                        "shot source sequence {} does not exist",
                        quoted(&shot.source)
                    ),
                )
            })?;
            let child_frame = shot
                .source_start
                .checked_add(frame - shot.at)
                .ok_or_else(|| {
                    Error::new(
                        Code::SequenceInvalidRange,
                        "/frame",
                        "shot source frame calculation overflowed",
                    )
                })?;
            if child_frame >= child.frames {
                return Err(Error::new(
                    Code::SequenceInvalidRange,
                    "/frame",
                    format!(
                        "shot frame {child_frame} is outside child sequence {} range 0..{}",
                        quoted(&shot.source),
                        child.frames
                    ),
                ));
            }
            (child, child_frame, Some(shot.source.clone()))
        }
        None => (root_seq, frame, None),
    };

    // Evaluate bound actions on the effective sequence.
    let mut action_values = BTreeMap::new();
    for binding in &eff_seq.action_bindings {
        eval_binding_at_seconds(
            scene,
            eff_seq,
            binding,
            eff_frame,
            sub_frame_offset,
            &mut action_values,
        )?;
    }

    // Active camera is the latest cut with `cut.frame <= eff_frame`.
    let active_camera = eff_seq
        .cuts
        .iter()
        .rev()
        .find(|cut| cut.frame <= eff_frame)
        .map(|cut| cut.camera.clone());

    let Some(cam_id) = active_camera else {
        return Ok(SequenceEvaluation {
            sequence: sequence_id.to_owned(),
            frame,
            seconds,
            shot: shot_id,
            camera: None,
            world_matrix: None,
            position: None,
            forward: None,
            focal_mm: None,
            focus_distance_m: None,
            vertical_fov_radians: None,
            vertical_fov_degrees: None,
            action_values,
        });
    };

    let cam_entity = scene.entities.get(&cam_id).ok_or_else(|| {
        Error::new(
            Code::CameraNotFound,
            "/camera",
            format!("camera entity {} does not exist", quoted(&cam_id)),
        )
    })?;
    let EntityKind::Camera {
        vertical_fov_degrees: base_fov_deg,
        ..
    } = cam_entity.content
    else {
        return Err(Error::new(
            Code::CameraNotFound,
            "/camera",
            format!("entity {} is not a camera", quoted(&cam_id)),
        ));
    };

    let raw_worlds =
        world_matrices_validated(scene).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
    let base_worlds: BTreeMap<String, [[f64; 4]; 4]> = raw_worlds
        .into_iter()
        .map(|(k, m)| (k, mat4_from_cols(m.to_cols_array())))
        .collect();

    let mut world = entity_world_matrix(scene, &base_worlds, &action_values, &cam_id)
        .ok_or_else(|| Error::new(Code::CameraNotFound, "/camera", "missing camera transform"))?;

    let mut position = [world[0][3], world[1][3], world[2][3]];

    if let Some(rig) = eff_seq.camera_rigs.get(&cam_id) {
        if rig.path_points.len() >= 2 {
            let denom = eff_seq.frames.saturating_sub(1).max(1) as f64;
            let u = (eff_frame as f64 + sub_frame_offset) / denom;
            if let Some(pt) = sample_path(&rig.path_points, u) {
                position = pt;
            }
        }
        if let Some(shake) = &rig.shake {
            let offset = eval_shake(shake, seconds);
            position[0] += offset[0];
            position[1] += offset[1];
            position[2] += offset[2];
        }
        world[0][3] = position[0];
        world[1][3] = position[1];
        world[2][3] = position[2];
        if let Some(target_id) = &rig.look_at {
            if let Some(target_pos) =
                entity_world_position(scene, &base_worlds, &action_values, target_id)
            {
                if let Some([right, up, back]) = look_at_basis(position, target_pos) {
                    world[0][0] = right[0];
                    world[1][0] = right[1];
                    world[2][0] = right[2];
                    world[0][1] = up[0];
                    world[1][1] = up[1];
                    world[2][1] = up[2];
                    world[0][2] = back[0];
                    world[1][2] = back[1];
                    world[2][2] = back[2];
                }
            }
        }
    }

    // Camera local forward is -Z (negated third column of world matrix).
    let forward =
        vec_normalize([-world[0][2], -world[1][2], -world[2][2]]).unwrap_or([0.0, 0.0, -1.0]);

    let lens = scene.camera_lens.get(&cam_id);
    let focal_mm = action_values
        .get(&format!("/entities/{cam_id}/focal_mm"))
        .copied()
        .or_else(|| lens.map(|l| l.focal_mm));
    let focus_distance_m = action_values
        .get(&format!("/entities/{cam_id}/focus_distance_m"))
        .copied()
        .or_else(|| lens.map(|l| l.focus_m));

    let (vertical_fov_radians, vertical_fov_degrees) = if let Some(focal) = focal_mm {
        if !focal.is_finite() || focal <= 0.0 {
            return Err(Error::new(
                Code::SequenceInvalidRange,
                "/focal_mm",
                format!("evaluated focal_mm must be finite and > 0, got {focal}"),
            ));
        }
        let sensor_width = lens.map_or(DEFAULT_SENSOR_WIDTH_MM, |l| l.sensor_width_mm);
        let sensor_height = sensor_width / aspect;
        let fov_rad = 2.0 * libm::atan(sensor_height / (2.0 * focal));
        let fov_deg = fov_rad * (180.0 / std::f64::consts::PI);
        (fov_rad, fov_deg)
    } else if let Some(&fov_rad) = action_values.get(&format!("/entities/{cam_id}/fov_y_radians")) {
        (fov_rad, fov_rad * (180.0 / std::f64::consts::PI))
    } else {
        (base_fov_deg * (std::f64::consts::PI / 180.0), base_fov_deg)
    };

    Ok(SequenceEvaluation {
        sequence: sequence_id.to_owned(),
        frame,
        seconds,
        shot: shot_id,
        camera: Some(cam_id),
        world_matrix: Some(world),
        position: Some(position),
        forward: Some(forward),
        focal_mm,
        focus_distance_m,
        vertical_fov_radians: Some(vertical_fov_radians),
        vertical_fov_degrees: Some(vertical_fov_degrees),
        action_values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rational_seconds_ntsc_is_exact() {
        assert_eq!(rational_seconds(30_000, 30_000, 1001), 1001.0);
        assert_eq!(rational_seconds(0, 24, 1), 0.0);
        assert_eq!(rational_seconds(12, 24, 1), 0.5);
    }

    #[test]
    fn shake_is_bounded_and_stateless() {
        let shake = CameraShake {
            amplitude_m: 0.05,
            frequency_hz: 3.0,
            seed: 42,
        };
        let a = eval_shake(&shake, 1.25);
        let b = eval_shake(&shake, 0.1);
        let a2 = eval_shake(&shake, 1.25);
        assert_eq!(a, a2);
        assert_ne!(a, b);
        for v in a.into_iter().chain(b) {
            assert!(v.abs() <= shake.amplitude_m, "shake {v} out of bounds");
        }
        assert_eq!(
            eval_shake(
                &CameraShake {
                    amplitude_m: 0.0,
                    frequency_hz: 3.0,
                    seed: 42
                },
                1.0
            ),
            [0.0; 3]
        );
    }

    #[test]
    fn look_at_basis_points_negative_z_at_target() {
        let cam = [5.0, -3.0, 3.0];
        let tgt = [0.0, 0.0, 0.5];
        let [right, up, back] = look_at_basis(cam, tgt).unwrap();
        let fwd = [-back[0], -back[1], -back[2]];
        let expected = vec_normalize(vec_sub(tgt, cam)).unwrap();
        let dot = vec_dot(fwd, expected).clamp(-1.0, 1.0);
        assert!(libm::acos(dot) < 1e-12);
        // Right-handed basis determinant == +1.
        let det = vec_dot(right, vec_cross(up, back));
        assert!((det - 1.0).abs() < 1e-12);
    }
}
