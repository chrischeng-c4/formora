//! Local skeletal poses, skinning palettes, authored rigs, and cyclic gait paths.
//! See `docs/rig.md`.
use crate::error::{Code, Error, quoted};
use crate::scene::{self, Scene, fail, valid_id, valid_vertex_group_id};
use glam::{DMat3, DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum number of bones allowed in a single authored rig.
pub const MAX_BONES_PER_RIG: usize = 1024;
/// Maximum number of vertices allowed on a bound mesh.
pub const MAX_SKIN_VERTICES: usize = 1_000_000;
/// Minimum bone length in metres.
pub const MIN_BONE_LENGTH: f64 = 1e-9;
/// Tolerance for detecting non-uniform bone scale in dual quaternion skinning.
pub const UNIFORM_SCALE_EPS: f64 = 1e-6;

/// A local transform. Rotation is a quaternion in x, y, z, w order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalPose {
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

impl LocalPose {
    /// Blend two valid poses on the shortest rotation arc, with a factor in 0..=1.
    /// Panics for invalid poses or factors. Use `try_interpolate` for untrusted data.
    pub fn interpolate(self, other: Self, t: f32) -> Self {
        self.try_interpolate(other, t)
            .expect("invalid local pose blend")
    }

    pub fn try_interpolate(self, other: Self, t: f32) -> Result<Self, String> {
        if !(0.0..=1.0).contains(&t) {
            return Err("pose blend factor must be in 0..=1".into());
        }
        let (position, rotation, scale) = self.components()?;
        let (other_position, other_rotation, other_scale) = other.components()?;
        let t = f64::from(t);
        Ok(Self {
            position: position
                .lerp(other_position, t)
                .to_array()
                .map(|v| v as f32),
            rotation: rotation
                .slerp(other_rotation, t)
                .normalize()
                .to_array()
                .map(|v| v as f32),
            scale: scale.lerp(other_scale, t).to_array().map(|v| v as f32),
        })
    }

    /// Converts this local pose into an `f64` affine transform matrix.
    pub fn to_dmat4(self) -> Result<DMat4, String> {
        let (position, rotation, scale) = self.components()?;
        Ok(DMat4::from_scale_rotation_translation(
            scale, rotation, position,
        ))
    }

    fn components(self) -> Result<(DVec3, DQuat, DVec3), String> {
        let position = DVec3::from_array(self.position.map(f64::from));
        let rotation = DQuat::from_array(self.rotation.map(f64::from));
        let scale = DVec3::from_array(self.scale.map(f64::from));
        if !position.is_finite()
            || !rotation.is_finite()
            || !scale.is_finite()
            || rotation.length_squared() == 0.0
        {
            return Err("local pose must have finite components and a nonzero rotation".into());
        }
        Ok((position, rotation.normalize(), scale))
    }
}

/// Unit dual quaternion for rigid (plus optional uniform scale) skinning (Kavan et al. 2007/2008).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DualQuat {
    pub real: DQuat,
    pub dual: DQuat,
    pub scale: f64,
}

impl DualQuat {
    /// Identity dual quaternion.
    pub const IDENTITY: Self = Self {
        real: DQuat::IDENTITY,
        dual: DQuat::from_xyzw(0.0, 0.0, 0.0, 0.0),
        scale: 1.0,
    };

    /// Constructs a dual quaternion from a unit rotation `real`, translation `t`, and uniform `scale`.
    pub fn from_trs(real: DQuat, translation: DVec3, scale: f64) -> Self {
        let real = real.normalize();
        let tq = DQuat::from_xyzw(translation.x, translation.y, translation.z, 0.0);
        let dual = tq * real * 0.5;
        Self { real, dual, scale }
    }

    /// Extracts a dual quaternion from an affine `DMat4`, rejecting non-uniform scale with
    /// `rig.scale_unsupported`.
    pub fn from_matrix_checked(matrix: DMat4, bone_label: &str) -> Result<Self, Error> {
        let c0 = matrix.x_axis.truncate();
        let c1 = matrix.y_axis.truncate();
        let c2 = matrix.z_axis.truncate();
        let sx = c0.length();
        let sy = c1.length();
        let sz = c2.length();
        if ![sx, sy, sz].iter().all(|v| v.is_finite()) || sx <= 1e-12 || sy <= 1e-12 || sz <= 1e-12
        {
            return Err(Error::new(
                Code::RigScaleUnsupported,
                "/method",
                format!(
                    "bone {} has zero or non-finite scale under dual_quaternion skinning",
                    quoted(bone_label)
                ),
            ));
        }
        let max_diff = (sx - sy).abs().max((sy - sz).abs()).max((sx - sz).abs());
        let ref_scale = sx.max(sy).max(sz).max(1.0);
        if max_diff > UNIFORM_SCALE_EPS * ref_scale {
            return Err(Error::new(
                Code::RigScaleUnsupported,
                "/method",
                format!(
                    "bone {} has non-uniform scale [{sx:.6}, {sy:.6}, {sz:.6}] unsupported by dual_quaternion skinning",
                    quoted(bone_label)
                ),
            )
            .hint("use uniform scale or switch skinning method to linear"));
        }
        let scale = (sx + sy + sz) / 3.0;
        let a0 = c0 / sx;
        let a1 = c1 / sy;
        let a2 = c2 / sz;
        if a0.dot(a1).abs() > 1e-4 || a1.dot(a2).abs() > 1e-4 || a2.dot(a0).abs() > 1e-4 {
            return Err(Error::new(
                Code::RigScaleUnsupported,
                "/method",
                format!(
                    "bone {} has sheared axes unsupported by dual_quaternion skinning",
                    quoted(bone_label)
                ),
            )
            .hint("remove shear or switch skinning method to linear"));
        }
        let rot_mat = DMat3::from_cols(a0, a1, a2);
        if !rot_mat.determinant().is_finite() || rot_mat.determinant() <= 0.0 {
            return Err(Error::new(
                Code::RigScaleUnsupported,
                "/method",
                format!(
                    "bone {} has negative/reflected scale unsupported by dual_quaternion skinning",
                    quoted(bone_label)
                ),
            )
            .hint("use positive uniform scale or switch skinning method to linear"));
        }
        let real = DQuat::from_mat3(&rot_mat).normalize();
        let translation = matrix.w_axis.truncate();
        Ok(Self::from_trs(real, translation, scale))
    }

    /// Flips sign so `real` lies in the same hemisphere as `reference`.
    pub fn aligned_to(self, reference: DQuat) -> Self {
        if self.real.dot(reference) < 0.0 {
            Self {
                real: -self.real,
                dual: -self.dual,
                scale: self.scale,
            }
        } else {
            self
        }
    }

    /// Normalizes a blended dual quaternion `(b_real, b_dual, s_blend)`.
    pub fn normalize(self) -> Self {
        let len = self.real.length();
        if !len.is_finite() || len <= 1e-15 {
            return Self::IDENTITY;
        }
        let inv = 1.0 / len;
        let real = self.real * inv;
        let mut dual = self.dual * inv;
        // Enforce exact Plücker orthogonality dot(real, dual) == 0.
        let dot = real.dot(dual);
        dual = DQuat::from_xyzw(
            dual.x - dot * real.x,
            dual.y - dot * real.y,
            dual.z - dot * real.z,
            dual.w - dot * real.w,
        );
        Self {
            real,
            dual,
            scale: self.scale,
        }
    }

    /// Transforms a 3D point by this normalized dual quaternion (with optional uniform scale).
    pub fn transform_point(self, point: DVec3) -> DVec3 {
        let tq = self.dual * self.real.conjugate();
        let translation = DVec3::new(2.0 * tq.x, 2.0 * tq.y, 2.0 * tq.z);
        self.real.mul_vec3(point * self.scale) + translation
    }
}

/// Immutable hierarchy and inverse bind transforms, reusable by many characters.
#[derive(Debug, Clone)]
pub struct Rig {
    parents: Vec<Option<usize>>,
    order: Vec<usize>,
    joints: Vec<(usize, DMat4)>,
    rest_worlds: Vec<DMat4>,
    rest_locals: Vec<DMat4>,
}

impl Rig {
    /// Parents index the local pose array. Roots have no parent. Joints index nodes
    /// and retain their input order in the skinning result. Matrices are column-major.
    pub fn new(
        parents: Vec<Option<usize>>,
        joints: Vec<(usize, [[f32; 4]; 4])>,
    ) -> Result<Self, String> {
        let order = topo_order(&parents)?;
        let joints = joints
            .into_iter()
            .map(|(node, inverse)| {
                if node >= parents.len() {
                    return Err("joint node is out of bounds".into());
                }
                let matrix =
                    DMat4::from_cols_array_2d(&inverse.map(|column| column.map(f64::from)));
                if !matrix.is_finite()
                    || matrix.x_axis.w != 0.0
                    || matrix.y_axis.w != 0.0
                    || matrix.z_axis.w != 0.0
                    || matrix.w_axis.w != 1.0
                    || matrix.determinant() == 0.0
                {
                    return Err("inverse bind must be a finite, invertible affine matrix".into());
                }
                Ok((node, matrix))
            })
            .collect::<Result<_, String>>()?;
        let count = parents.len();
        Ok(Self {
            parents,
            order,
            joints,
            rest_worlds: vec![DMat4::IDENTITY; count],
            rest_locals: vec![DMat4::IDENTITY; count],
        })
    }

    /// Builds an `f64` authoring `Rig` from named bones, returning `(rig, sorted_bone_names)`.
    /// Enforces `MAX_BONES_PER_RIG`, zero-length bone checks, missing parent checks, and cycle detection.
    pub fn from_bones(bones: &BTreeMap<String, Bone>) -> Result<(Self, Vec<String>), Error> {
        if bones.len() > MAX_BONES_PER_RIG {
            return Err(Error::new(
                Code::RigLimitExceeded,
                "/bones",
                format!(
                    "rig has {} bones, exceeding limit of {MAX_BONES_PER_RIG}",
                    bones.len()
                ),
            ));
        }
        let names: Vec<String> = bones.keys().cloned().collect();
        let index: BTreeMap<&str, usize> = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.as_str(), i))
            .collect();
        let mut parents = Vec::with_capacity(names.len());
        let mut rest_worlds = Vec::with_capacity(names.len());
        for name in &names {
            let bone = &bones[name];
            if !valid_vertex_group_id(name) {
                return Err(Error::new(
                    Code::RigInvalidValue,
                    format!("/bones/{name}"),
                    format!("bone name {} is invalid", quoted(name)),
                )
                .hint("use 1 to 128 of A-Z a-z 0-9 _ - ."));
            }
            let parent_idx = match &bone.parent {
                None => None,
                Some(p) => {
                    let &idx = index.get(p.as_str()).ok_or_else(|| {
                        Error::new(
                            Code::RigBoneNotFound,
                            format!("/bones/{name}/parent"),
                            format!(
                                "bone {} references missing parent {}",
                                quoted(name),
                                quoted(p)
                            ),
                        )
                    })?;
                    Some(idx)
                }
            };
            parents.push(parent_idx);
            rest_worlds.push(bone.rest_world_matrix(&format!("/bones/{name}"))?);
        }
        let order = topo_order(&parents).map_err(|msg| {
            let code = if msg.contains("cycle") {
                Code::RigParentCycle
            } else {
                Code::RigBoneNotFound
            };
            Error::new(code, "/parent", msg)
        })?;
        let mut rest_locals = vec![DMat4::IDENTITY; names.len()];
        let mut joints = Vec::with_capacity(names.len());
        for &node in &order {
            let inv = rest_worlds[node].inverse();
            if !inv.is_finite() {
                return Err(Error::new(
                    Code::RigInvalidValue,
                    format!("/bones/{}", names[node]),
                    format!(
                        "bone {} inverse bind matrix is not finite",
                        quoted(&names[node])
                    ),
                )
                .hint("reduce bone coordinate magnitude"));
            }
            let local = match parents[node] {
                None => rest_worlds[node],
                Some(p) => rest_worlds[p].inverse() * rest_worlds[node],
            };
            if !local.is_finite() {
                return Err(Error::new(
                    Code::RigInvalidValue,
                    format!("/bones/{}", names[node]),
                    format!(
                        "bone {} rest local matrix is not finite",
                        quoted(&names[node])
                    ),
                )
                .hint("reduce bone coordinate magnitude"));
            }
            rest_locals[node] = local;
            joints.push((node, inv));
        }
        Ok((
            Self {
                parents,
                order,
                joints,
                rest_worlds,
                rest_locals,
            },
            names,
        ))
    }

    /// Topological parent-before-child node ordering.
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// Rest world transform matrices (`W_rest[b]`) indexed by node.
    pub fn rest_world_matrices(&self) -> &[DMat4] {
        &self.rest_worlds
    }

    /// Rest local transform matrices (`L_rest[b]`) indexed by node.
    pub fn rest_local_matrices(&self) -> &[DMat4] {
        &self.rest_locals
    }

    /// Computes `f64` posed world matrices from per-node local delta matrices (`L_pose[b]`).
    pub fn posed_world_matrices_f64(&self, local_deltas: &[DMat4]) -> Result<Vec<DMat4>, Error> {
        if local_deltas.len() != self.parents.len() {
            return Err(Error::new(
                Code::RigInvalidValue,
                "/bones",
                "local pose count does not match rig bone count",
            ));
        }
        let mut world = vec![DMat4::IDENTITY; local_deltas.len()];
        for &node in &self.order {
            let eff = self.rest_locals[node] * local_deltas[node];
            world[node] = self.parents[node].map_or(eff, |parent| world[parent] * eff);
            if !world[node].is_finite() {
                return Err(Error::new(
                    Code::RigInvalidValue,
                    "/bones",
                    "bone pose exceeds finite transform range",
                ));
            }
        }
        Ok(world)
    }

    /// Computes `f64` skinning matrix palette (`W_pose[b] * inverse_bind[b]`) in joint order.
    pub fn skin_palette_f64(
        &self,
        local_deltas: &[DMat4],
        inverse_bind_override: Option<&[DMat4]>,
    ) -> Result<Vec<DMat4>, Error> {
        let world = self.posed_world_matrices_f64(local_deltas)?;
        let mut out = Vec::with_capacity(self.joints.len());
        for (ji, &(node, default_inv)) in self.joints.iter().enumerate() {
            let inv = inverse_bind_override.map_or(default_inv, |ovr| ovr[ji]);
            let mat = world[node] * inv;
            if !mat.is_finite() {
                return Err(Error::new(
                    Code::RigInvalidValue,
                    "/bones",
                    "skin matrix is not finite",
                ));
            }
            out.push(mat);
        }
        Ok(out)
    }

    /// Computes `f64` dual quaternion palette from skinning matrices, checking uniform scale.
    pub fn skin_dual_quats_f64(
        &self,
        skin_matrices: &[DMat4],
        bone_names: &[String],
    ) -> Result<Vec<DualQuat>, Error> {
        let mut out = Vec::with_capacity(skin_matrices.len());
        for (i, mat) in skin_matrices.iter().enumerate() {
            let label = bone_names.get(i).map_or("?", String::as_str);
            out.push(DualQuat::from_matrix_checked(*mat, label)?);
        }
        Ok(out)
    }

    /// Build a new joint palette (`world_pose * inverse_bind`) for one character.
    /// Node poses can appear in any order, including before their parents.
    pub fn skin(&self, locals: &[LocalPose]) -> Result<Vec<[[f32; 4]; 4]>, String> {
        if locals.len() != self.parents.len() {
            return Err("local pose count does not match rig node count".into());
        }
        let mut world = vec![DMat4::IDENTITY; locals.len()];
        for &node in &self.order {
            let local = locals[node].to_dmat4()?;
            world[node] = self.parents[node].map_or(local, |parent| world[parent] * local);
            if !world[node].is_finite() {
                return Err("pose exceeds world transform range".into());
            }
        }
        self.joints
            .iter()
            .map(|&(node, inverse)| {
                let palette = (world[node] * inverse)
                    .to_cols_array_2d()
                    .map(|column| column.map(|v| v as f32));
                if palette.iter().flatten().any(|v| !v.is_finite()) {
                    return Err("skin matrix exceeds f32 range".into());
                }
                Ok(palette)
            })
            .collect()
    }
}

fn topo_order(parents: &[Option<usize>]) -> Result<Vec<usize>, String> {
    let mut order = Vec::with_capacity(parents.len());
    let mut state = vec![0_u8; parents.len()];
    for node in 0..parents.len() {
        let mut chain = Vec::new();
        let mut next = Some(node);
        while let Some(index) = next {
            let visit = state.get_mut(index).ok_or("parent node is out of bounds")?;
            match *visit {
                1 => return Err("rig parent cycle".into()),
                2 => break,
                _ => {
                    *visit = 1;
                    chain.push(index);
                    next = parents[index];
                }
            }
        }
        for index in chain.into_iter().rev() {
            state[index] = 2;
            order.push(index);
        }
    }
    Ok(order)
}

/// Cyclic foot path relative to the moving body, with a constant-speed stance.
/// Each foot can use a different profile and phase offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gait {
    /// Signed body travel over one full cycle, in metres.
    pub stride: f32,
    /// Fraction of the cycle spent on the ground, strictly between 0 and 1.
    pub stance: f32,
    /// Maximum clearance above the contact surface, in metres.
    pub lift: f32,
    /// Toe-up pitch at heel strike, in radians.
    pub heel_pitch: f32,
    /// Positive magnitude of toe-down pitch at toe-off, in radians.
    pub toe_pitch: f32,
    /// Constant forward shift of the foot path relative to the body, in metres.
    pub forward_offset: f32,
}

/// Contact anchor for one foot. The axes are anatomical (forward and up).
/// A rig can apply its own ankle height and heel/toe pivot geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FootSample {
    /// Positive in the body's forward direction, in metres.
    pub forward: f32,
    /// Clearance above the contact surface, in metres.
    pub lift: f32,
    /// Positive for toes up, negative for toes down, in radians.
    pub pitch: f32,
    /// Smooth support envelope in 0..=1, zero during swing. The caller
    /// combines the independent feet to transfer body weight.
    pub support: f32,
    /// True from heel strike (inclusive) to toe-off (exclusive).
    pub planted: bool,
}

impl Gait {
    /// Sample a periodic path. One cycle is one complete stride of this foot.
    /// The phase offset is also in cycles (e.g. 0.5 for the opposite foot).
    /// During stance, forward changes by exactly -stride per cycle, in real
    /// arithmetic. Thus the world anchor stays still when the body follows
    /// the same travel. All numeric channels have continuous first derivatives,
    /// including at heel strike and toe-off. Pitch describes a rotation about
    /// the contact geometry; the caller maps it to its own skeleton.
    ///
    /// Negative stride reverses travel. Zero stride allows in-place stepping;
    /// use zero lift and pitch for a still foot. Pitch magnitudes must be in
    /// 0..=pi/2, lift nonnegative, and every input finite. Returns None for
    /// invalid inputs or a forward position outside the f32 range.
    pub fn sample(self, cycle: f32, phase_offset: f32) -> Option<FootSample> {
        if !self.stride.is_finite()
            || !self.forward_offset.is_finite()
            || !self.lift.is_finite()
            || self.lift < 0.0
            || !cycle.is_finite()
            || !phase_offset.is_finite()
            || !(0.0 < self.stance && self.stance < 1.0)
            || !(0.0..=std::f32::consts::FRAC_PI_2).contains(&self.heel_pitch)
            || !(0.0..=std::f32::consts::FRAC_PI_2).contains(&self.toe_pitch)
        {
            return None;
        }
        // Reduce separately so a fractional foot offset survives even a
        // cycle count too large to carry a fraction in f32. Using f64 also
        // avoids overflow in otherwise finite stride and offset arithmetic.
        let phase = (f64::from(cycle) % 1.0 + f64::from(phase_offset) % 1.0).rem_euclid(1.0);
        let phase = if phase == 1.0 { 0.0 } else { phase };
        let stance = f64::from(self.stance);
        let heel = f64::from(self.heel_pitch);
        let toe = f64::from(self.toe_pitch);
        let planted = phase < stance;
        let (along, lift, pitch, support) = if planted {
            let t = phase / stance;
            let loading = gait_smooth(t * 4.0);
            let unloading = gait_smooth((1.0 - t) * 4.0);
            (
                stance * 0.5 - phase,
                0.0,
                heel * (1.0 - loading) - toe * (1.0 - unloading),
                loading * unloading,
            )
        } else {
            let swing = 1.0 - stance;
            let t = (phase - stance) / swing;
            // This cubic has the same endpoint slope as stance. The foot
            // must continue moving backward briefly after toe-off and before
            // heel strike to meet a stationary world contact at the same velocity.
            let along = gait_smooth(t) - swing * t - stance * 0.5;
            let arc = 4.0 * t * (1.0 - t);
            let pitch = heel * gait_smooth(2.0 * t - 1.0) - toe * gait_smooth(1.0 - 2.0 * t);
            (along, f64::from(self.lift) * arc * arc, pitch, 0.0)
        };
        let forward = f64::from(self.forward_offset) + f64::from(self.stride) * along;
        if forward.abs() > f64::from(f32::MAX) {
            return None;
        }
        Some(FootSample {
            forward: forward as f32,
            lift: lift as f32,
            pitch: pitch as f32,
            support: support as f32,
            planted,
        })
    }
}

fn gait_smooth(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---- f64 authored rig & skin binding data model ----

/// One authored bone in a rig, in right-handed Z-up metres and radians.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Bone {
    /// Optional parent bone name within the same rig.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Bone head position `[x, y, z]` in rig-local metres.
    pub head: [f64; 3],
    /// Bone tail position `[x, y, z]` in rig-local metres.
    pub tail: [f64; 3],
    /// Roll angle around the bone's `+Y` axis, in radians.
    #[serde(default)]
    pub roll: f64,
}

impl Bone {
    /// Bone length `|tail - head|` in metres.
    pub fn length(&self) -> f64 {
        let d = DVec3::from_array(self.tail) - DVec3::from_array(self.head);
        libm::sqrt(d.x * d.x + d.y * d.y + d.z * d.z)
    }

    /// Computes the orthonormal rest world matrix `W_rest` (`+Y` along `tail - head`).
    pub fn rest_world_matrix(&self, path: &str) -> Result<DMat4, Error> {
        if !self.head.iter().all(|v| v.is_finite())
            || !self.tail.iter().all(|v| v.is_finite())
            || !self.roll.is_finite()
        {
            return Err(Error::new(
                Code::RigBoneZeroLength,
                path,
                "bone head, tail, and roll must be finite",
            ));
        }
        let head = DVec3::from_array(self.head);
        let tail = DVec3::from_array(self.tail);
        let delta = tail - head;
        let len = libm::sqrt(delta.x * delta.x + delta.y * delta.y + delta.z * delta.z);
        if !len.is_finite() || len <= MIN_BONE_LENGTH {
            return Err(Error::new(
                Code::RigBoneZeroLength,
                path,
                format!("bone length {len} must be greater than {MIN_BONE_LENGTH} m"),
            )
            .hint("set head and tail to distinct positions"));
        }
        let y = delta / len;
        let hint = if libm::fabs(y.y) < 0.999 {
            DVec3::new(0.0, -1.0, 0.0)
        } else {
            DVec3::new(0.0, 0.0, 1.0)
        };
        let x0 = y.cross(hint).normalize();
        let z0 = x0.cross(y).normalize();
        let c = libm::cos(self.roll);
        let s = libm::sin(self.roll);
        let x = x0 * c + z0 * s;
        let z = -x0 * s + z0 * c;
        Ok(DMat4::from_cols(
            x.extend(0.0),
            y.extend(0.0),
            z.extend(0.0),
            head.extend(1.0),
        ))
    }
}

fn default_rotation() -> [f64; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

fn default_scale() -> [f64; 3] {
    [1.0, 1.0, 1.0]
}

/// Authored local FK pose delta for one bone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BonePose {
    /// Local translation offset `[x, y, z]` in metres.
    #[serde(default)]
    pub translation: [f64; 3],
    /// Local unit quaternion `[x, y, z, w]`.
    #[serde(default = "default_rotation")]
    pub rotation: [f64; 4],
    /// Local scale factor `[sx, sy, sz]`.
    #[serde(default = "default_scale")]
    pub scale: [f64; 3],
}

impl Default for BonePose {
    fn default() -> Self {
        Self {
            translation: [0.0; 3],
            rotation: default_rotation(),
            scale: default_scale(),
        }
    }
}

impl BonePose {
    /// Returns true if this pose is the exact rest identity.
    pub fn is_identity(&self) -> bool {
        self.translation == [0.0; 3]
            && self.rotation == [0.0, 0.0, 0.0, 1.0]
            && self.scale == [1.0, 1.0, 1.0]
    }

    /// Converts this `f64` pose delta to a `DMat4`.
    pub fn local_matrix(&self) -> Result<DMat4, Error> {
        let t = DVec3::from_array(self.translation);
        let q = DQuat::from_array(self.rotation);
        let s = DVec3::from_array(self.scale);
        if !t.is_finite() || !q.is_finite() || !s.is_finite() || q.length_squared() <= 1e-24 {
            return Err(Error::new(
                Code::RigInvalidValue,
                "/bones",
                "bone pose must have finite translation, scale, and nonzero rotation",
            ));
        }
        Ok(DMat4::from_scale_rotation_translation(s, q.normalize(), t))
    }
}

/// Authored skeleton definition and current FK pose stored in `Scene::rigs`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RigData {
    /// Bones keyed by bone name in deterministic sorted order.
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub bones: BTreeMap<String, Bone>,
    /// Current local FK pose overrides keyed by bone name. Omitted when empty (rest pose).
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub pose: BTreeMap<String, BonePose>,
}

/// Skinning algorithm stored on a [`SkinBinding`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkinMethod {
    /// Linear blend skinning (default).
    #[default]
    Linear,
    /// Dual quaternion skinning (Kavan et al. 2007/2008).
    DualQuaternion,
}

/// Binding connecting a mesh asset to a rig. Weights live canonically in `weight:<bone>` layers
/// on the mesh asset itself — no second copy is stored here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkinBinding {
    /// Rig ID in `Scene::rigs`.
    pub rig: String,
    /// Skinning deformation algorithm (`linear` or `dual_quaternion`).
    #[serde(default)]
    pub method: SkinMethod,
    /// Vertex count of the mesh at bind time.
    pub vertex_count: u32,
    /// Deterministic `FORTOPO\0` topology digest of the mesh at bind time.
    pub topology_sha256: String,
    /// Column-major `f64` inverse-bind matrices keyed by bone name.
    #[serde(default, deserialize_with = "crate::scene::unique_map")]
    pub inverse_bind: BTreeMap<String, [[f64; 4]; 4]>,
}

/// Converts fixed-axis XYZ Euler angles (degrees) into a unit quaternion `[x, y, z, w]`,
/// matching `transforms::from_euler` (`Rz * Ry * Rx`).
pub fn euler_degrees_to_quat(deg: [f64; 3]) -> DQuat {
    let rad = deg.map(|d| d * (std::f64::consts::PI / 180.0));
    let qx = DQuat::from_rotation_x(rad[0]);
    let qy = DQuat::from_rotation_y(rad[1]);
    let qz = DQuat::from_rotation_z(rad[2]);
    (qz * qy * qx).normalize()
}

/// Converts a unit quaternion `[x, y, z, w]` to fixed-axis XYZ Euler angles in degrees.
pub fn quat_to_euler_degrees([x, y, z, w]: [f64; 4]) -> [f64; 3] {
    let sinr_cosp = 2.0 * (w * x + y * z);
    let cosr_cosp = 1.0 - 2.0 * (x * x + y * y);
    let rx = libm::atan2(sinr_cosp, cosr_cosp);
    let sinp = 2.0 * (w * y - z * x);
    let ry = if libm::fabs(sinp) >= 1.0 {
        libm::copysign(std::f64::consts::FRAC_PI_2, sinp)
    } else {
        libm::asin(sinp)
    };
    let siny_cosp = 2.0 * (w * z + x * y);
    let cosy_cosp = 1.0 - 2.0 * (y * y + z * z);
    let rz = libm::atan2(siny_cosp, cosy_cosp);
    let scale = 180.0 / std::f64::consts::PI;
    [rx * scale, ry * scale, rz * scale]
}

/// Validates a single authored rig inside `Scene::validate` / `delta::validate`.
pub(crate) fn validate_rig(rig_id: &str, rig_data: &RigData) -> scene::Result<()> {
    if !valid_id(rig_id) {
        return fail(format!("invalid rig ID: {rig_id}"));
    }
    let (_compiled, _names) = Rig::from_bones(&rig_data.bones)
        .map_err(|e| scene::SceneError(format!("rig {rig_id}: {}", e.message)))?;
    for (bone_name, pose) in &rig_data.pose {
        if !rig_data.bones.contains_key(bone_name) {
            return fail(format!(
                "rig {rig_id}: pose references missing bone {bone_name}"
            ));
        }
        pose.local_matrix().map_err(|e| {
            scene::SceneError(format!("rig {rig_id}/pose/{bone_name}: {}", e.message))
        })?;
    }
    Ok(())
}

/// Validates a single skin binding inside `Scene::validate` / `delta::validate`.
///
/// Intentionally does NOT reject stale topology so projects remain inspectable and repairable
/// via `rig.bind` or `rig.validate` (exit code 2).
pub(crate) fn validate_binding(
    scene: &Scene,
    mesh_id: &str,
    binding: &SkinBinding,
) -> scene::Result<()> {
    if !scene.mesh_assets.contains_key(mesh_id) {
        return fail(format!(
            "skin_bindings refers to missing mesh asset: {mesh_id}"
        ));
    }
    if !scene.rigs.contains_key(&binding.rig) {
        return fail(format!(
            "skin_bindings/{mesh_id} refers to missing rig: {}",
            binding.rig
        ));
    }
    if binding.topology_sha256.len() != 64
        || !binding
            .topology_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return fail(format!(
            "skin_bindings/{mesh_id}: topology_sha256 must be 64 lowercase hex chars"
        ));
    }
    if (binding.vertex_count as usize) > MAX_SKIN_VERTICES {
        return fail(format!(
            "skin_bindings/{mesh_id}: vertex_count exceeds {MAX_SKIN_VERTICES}"
        ));
    }
    for (bone, cols) in &binding.inverse_bind {
        if !valid_vertex_group_id(bone) {
            return fail(format!("skin_bindings/{mesh_id}: invalid bone name {bone}"));
        }
        let mat = DMat4::from_cols_array_2d(cols);
        if !mat.is_finite() || mat.determinant() == 0.0 {
            return fail(format!(
                "skin_bindings/{mesh_id}: inverse_bind for {bone} must be finite and invertible"
            ));
        }
    }
    Ok(())
}

/// Validates all `rigs` and `skin_bindings` on `scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (rig_id, rig_data) in &scene.rigs {
        validate_rig(rig_id, rig_data)?;
    }
    for (mesh_id, binding) in &scene.skin_bindings {
        validate_binding(scene, mesh_id, binding)?;
    }
    Ok(())
}

/// Visits mesh references held by `scene.skin_bindings`.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    mut visit: impl FnMut(crate::references::Referrer<'a>, crate::references::Named, &'a str),
) {
    use crate::references::{Named, Referrer};
    for mesh_id in scene.skin_bindings.keys() {
        visit(Referrer::SkinBinding(mesh_id), Named::Mesh, mesh_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_quat_identity_and_non_uniform_scale_error() {
        let id = DualQuat::from_matrix_checked(DMat4::IDENTITY, "root").unwrap();
        let p = id.transform_point(DVec3::new(1.0, 2.0, 3.0));
        assert!((p - DVec3::new(1.0, 2.0, 3.0)).length() < 1e-12);

        let non_uniform = DMat4::from_scale(DVec3::new(2.0, 1.0, 1.0));
        let err = DualQuat::from_matrix_checked(non_uniform, "arm").unwrap_err();
        assert_eq!(err.code, Code::RigScaleUnsupported);

        let zero_scale = DMat4::from_scale(DVec3::new(0.0, 0.0, 0.0));
        assert_eq!(
            DualQuat::from_matrix_checked(zero_scale, "arm")
                .unwrap_err()
                .code,
            Code::RigScaleUnsupported
        );
    }

    #[test]
    fn rig_from_bones_detects_cycles_zero_length_and_builds_rest_frames() {
        let mut bones = BTreeMap::new();
        bones.insert(
            "root".into(),
            Bone {
                parent: None,
                head: [0.0, 0.0, 0.0],
                tail: [0.0, 0.0, 1.0],
                roll: 0.0,
            },
        );
        bones.insert(
            "child".into(),
            Bone {
                parent: Some("root".into()),
                head: [0.0, 0.0, 1.0],
                tail: [0.0, 0.0, 2.0],
                roll: 0.0,
            },
        );
        let (rig, names) = Rig::from_bones(&bones).unwrap();
        assert_eq!(names, vec!["child", "root"]);
        let ids = vec![DMat4::IDENTITY; names.len()];
        let palette = rig.skin_palette_f64(&ids, None).unwrap();
        for mat in palette {
            let diff = (mat - DMat4::IDENTITY)
                .to_cols_array()
                .into_iter()
                .map(f64::abs)
                .fold(0.0, f64::max);
            assert!(diff < 1e-12);
        }

        // Cycle.
        bones.get_mut("root").unwrap().parent = Some("child".into());
        assert_eq!(
            Rig::from_bones(&bones).unwrap_err().code,
            Code::RigParentCycle
        );

        // Zero-length bone.
        let mut bad = BTreeMap::new();
        bad.insert(
            "z".into(),
            Bone {
                parent: None,
                head: [1.0, 1.0, 1.0],
                tail: [1.0, 1.0, 1.0],
                roll: 0.0,
            },
        );
        assert_eq!(
            Rig::from_bones(&bad).unwrap_err().code,
            Code::RigBoneZeroLength
        );
    }

    #[test]
    fn euler_quat_roundtrip_and_dual_quat_align() {
        for deg in [[0.0, 0.0, 0.0], [90.0, 0.0, 0.0], [0.0, 45.0, 30.0]] {
            let q = euler_degrees_to_quat(deg);
            let back = quat_to_euler_degrees(q.to_array());
            let q2 = euler_degrees_to_quat(back);
            assert!(q.dot(q2).abs() > 1.0 - 1e-9);
        }
        let dq1 = DualQuat::from_trs(DQuat::IDENTITY, DVec3::new(1.0, 0.0, 0.0), 1.0);
        let dq2 = DualQuat {
            real: -dq1.real,
            dual: -dq1.dual,
            scale: 1.0,
        };
        let aligned = dq2.aligned_to(dq1.real);
        assert!(aligned.real.dot(dq1.real) > 0.99);
        let norm = DualQuat {
            real: DQuat::from_xyzw(0.0, 0.0, 0.0, 0.0),
            dual: DQuat::from_xyzw(0.0, 0.0, 0.0, 0.0),
            scale: 1.0,
        }
        .normalize();
        assert_eq!(norm, DualQuat::IDENTITY);
    }

    #[test]
    fn rig_validation_and_binding_errors() {
        let mut s = Scene::default();
        s.rigs.insert(
            "r".into(),
            RigData {
                bones: BTreeMap::from([(
                    "b0".into(),
                    Bone {
                        parent: None,
                        head: [0.0, 0.0, 0.0],
                        tail: [0.0, 0.0, 1.0],
                        roll: 0.0,
                    },
                )]),
                pose: BTreeMap::new(),
            },
        );
        validate(&s).unwrap();

        let mut bad_pose = s.clone();
        bad_pose
            .rigs
            .get_mut("r")
            .unwrap()
            .pose
            .insert("missing".into(), BonePose::default());
        assert!(validate(&bad_pose).is_err());

        let mut bad_bind = s.clone();
        bad_bind.skin_bindings.insert(
            "missing_mesh".into(),
            SkinBinding {
                rig: "r".into(),
                method: SkinMethod::Linear,
                vertex_count: 1,
                topology_sha256: "0".repeat(64),
                inverse_bind: BTreeMap::new(),
            },
        );
        assert!(validate(&bad_bind).is_err());

        s.mesh_assets.insert(
            "m".into(),
            crate::mesh::MeshHandle::from(crate::mesh::MeshAsset::default()),
        );
        s.skin_bindings.insert(
            "m".into(),
            SkinBinding {
                rig: "r".into(),
                method: SkinMethod::DualQuaternion,
                vertex_count: 1,
                topology_sha256: "0".repeat(64),
                inverse_bind: BTreeMap::from([("b0".into(), DMat4::IDENTITY.to_cols_array_2d())]),
            },
        );
        validate(&s).unwrap();
        let (compiled, names) = Rig::from_bones(&s.rigs["r"].bones).unwrap();
        let skin = compiled.skin_palette_f64(&[DMat4::IDENTITY], None).unwrap();
        assert_eq!(
            compiled.skin_dual_quats_f64(&skin, &names).unwrap().len(),
            1
        );
        assert_eq!(compiled.order(), &[0]);
        assert_eq!(compiled.rest_local_matrices().len(), 1);
        assert_eq!(
            compiled.posed_world_matrices_f64(&[]).unwrap_err().code,
            Code::RigInvalidValue
        );
        assert_eq!(
            compiled
                .posed_world_matrices_f64(&[DMat4::from_scale(DVec3::splat(f64::INFINITY))])
                .unwrap_err()
                .code,
            Code::RigInvalidValue
        );
        assert_eq!(
            compiled
                .skin_palette_f64(
                    &[DMat4::IDENTITY],
                    Some(&[DMat4::from_scale(DVec3::splat(f64::NAN))]),
                )
                .unwrap_err()
                .code,
            Code::RigInvalidValue
        );

        let bad_name = BTreeMap::from([(
            "bad name".into(),
            Bone {
                parent: None,
                head: [0.0, 0.0, 0.0],
                tail: [0.0, 0.0, 1.0],
                roll: 0.0,
            },
        )]);
        assert_eq!(
            Rig::from_bones(&bad_name).unwrap_err().code,
            Code::RigInvalidValue
        );
        let bad_parent = BTreeMap::from([(
            "a".into(),
            Bone {
                parent: Some("ghost".into()),
                head: [0.0, 0.0, 0.0],
                tail: [0.0, 0.0, 1.0],
                roll: 0.0,
            },
        )]);
        assert_eq!(
            Rig::from_bones(&bad_parent).unwrap_err().code,
            Code::RigBoneNotFound
        );
        let nan_bone = Bone {
            parent: None,
            head: [f64::NAN, 0.0, 0.0],
            tail: [0.0, 0.0, 1.0],
            roll: 0.0,
        };
        assert_eq!(
            nan_bone.rest_world_matrix("/h").unwrap_err().code,
            Code::RigBoneZeroLength
        );
        let bad_pose = BonePose {
            rotation: [0.0, 0.0, 0.0, 0.0],
            ..BonePose::default()
        };
        assert_eq!(
            bad_pose.local_matrix().unwrap_err().code,
            Code::RigInvalidValue
        );

        // LocalPose & Rig::new & Gait coverage for moved runtime/motion.rs types.
        let p0 = LocalPose {
            position: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        };
        assert!(p0.to_dmat4().is_ok());
        assert_eq!(p0.interpolate(p0, 0.5), p0);
        assert!(p0.try_interpolate(p0, -0.1).is_err());
        let bad_lp = LocalPose {
            position: [0.0; 3],
            rotation: [0.0; 4],
            scale: [1.0; 3],
        };
        assert!(bad_lp.to_dmat4().is_err());
        assert!(
            Rig::new(
                vec![None],
                vec![(
                    1,
                    DMat4::IDENTITY
                        .to_cols_array_2d()
                        .map(|c| c.map(|v| v as f32))
                )]
            )
            .is_err()
        );
        assert!(Rig::new(vec![Some(0)], vec![]).is_err());
        assert!(Rig::new(vec![None], vec![(0, [[0.0; 4]; 4])]).is_err());
        let g = Gait {
            stride: 1.0,
            stance: 0.6,
            lift: 0.1,
            heel_pitch: 0.1,
            toe_pitch: 0.1,
            forward_offset: 0.0,
        };
        assert!(g.sample(0.1, 0.0).unwrap().planted);
        assert!(!g.sample(0.8, 0.0).unwrap().planted);
        assert!(g.sample(f32::NAN, 0.0).is_none());

        // Binding validation error branches.
        let mut b_hash = s.clone();
        b_hash.skin_bindings.get_mut("m").unwrap().topology_sha256 = "short".into();
        assert!(validate(&b_hash).is_err());
        let mut b_cnt = s.clone();
        b_cnt.skin_bindings.get_mut("m").unwrap().vertex_count = (MAX_SKIN_VERTICES + 1) as u32;
        assert!(validate(&b_cnt).is_err());
        let mut b_rig = s.clone();
        b_rig.skin_bindings.get_mut("m").unwrap().rig = "missing".into();
        assert!(validate(&b_rig).is_err());
        let mut b_inv = s.clone();
        b_inv
            .skin_bindings
            .get_mut("m")
            .unwrap()
            .inverse_bind
            .insert("b0".into(), DMat4::ZERO.to_cols_array_2d());
        assert!(validate(&b_inv).is_err());
        let mut b_bad_bone = s.clone();
        b_bad_bone
            .skin_bindings
            .get_mut("m")
            .unwrap()
            .inverse_bind
            .insert("bad bone".into(), DMat4::IDENTITY.to_cols_array_2d());
        assert!(validate(&b_bad_bone).is_err());

        // Sheared matrix, negative reflection scale, and overflow bone frame.
        let sheared = DMat4::from_cols(
            DVec3::new(1.0, 0.0, 0.0).extend(0.0),
            DVec3::new(0.5, 1.0, 0.0).extend(0.0),
            DVec3::new(0.0, 0.0, 1.0).extend(0.0),
            DVec3::ZERO.extend(1.0),
        );
        assert_eq!(
            DualQuat::from_matrix_checked(sheared, "sh")
                .unwrap_err()
                .code,
            Code::RigScaleUnsupported
        );
        let reflected = DMat4::from_scale(DVec3::new(-1.0, 1.0, 1.0));
        assert_eq!(
            DualQuat::from_matrix_checked(reflected, "rf")
                .unwrap_err()
                .code,
            Code::RigScaleUnsupported
        );
        let overflow_bones = BTreeMap::from([(
            "huge".into(),
            Bone {
                parent: None,
                head: [1.5e308, 1.5e308, 0.0],
                tail: [1.5e308, 1.5e308, 1.0],
                roll: std::f64::consts::FRAC_PI_4,
            },
        )]);
        assert_eq!(
            Rig::from_bones(&overflow_bones).unwrap_err().code,
            Code::RigInvalidValue
        );
    }
}
