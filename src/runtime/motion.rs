//! Local skeletal poses and independent skinning palettes.
use glam::{DMat4, DQuat, DVec3};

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

/// Immutable hierarchy and inverse bind transforms, reusable by many characters.
#[derive(Debug, Clone)]
pub struct Rig {
    parents: Vec<Option<usize>>,
    order: Vec<usize>,
    joints: Vec<(usize, DMat4)>,
}

impl Rig {
    /// Parents index the local pose array. Roots have no parent. Joints index nodes
    /// and retain their input order in the skinning result. Matrices are column-major.
    pub fn new(
        parents: Vec<Option<usize>>,
        joints: Vec<(usize, [[f32; 4]; 4])>,
    ) -> Result<Self, String> {
        let mut order = Vec::with_capacity(parents.len());
        let mut state = vec![0; parents.len()];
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
        Ok(Self {
            parents,
            order,
            joints,
        })
    }

    /// Build a new joint palette (`world_pose * inverse_bind`) for one character.
    /// Node poses can appear in any order, including before their parents.
    pub fn skin(&self, locals: &[LocalPose]) -> Result<Vec<[[f32; 4]; 4]>, String> {
        if locals.len() != self.parents.len() {
            return Err("local pose count does not match rig node count".into());
        }
        let mut world = vec![DMat4::IDENTITY; locals.len()];
        for &node in &self.order {
            let (position, rotation, scale) = locals[node].components()?;
            let local = DMat4::from_scale_rotation_translation(scale, rotation, position);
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
