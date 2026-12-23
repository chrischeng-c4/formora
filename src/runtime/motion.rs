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
