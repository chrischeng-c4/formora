//! World placement of entities. Runtime, preview, picking and queries all use this module.
//!
//! Matrices act on column vectors: a point `p` in an entity goes to `matrix * p` in the world.
use crate::scene::{Entity, Result, Scene, SceneError, Transform};
use glam::{DMat3, DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de};
use std::collections::BTreeMap;
use std::fmt;

/// The number of ancestors an entity can have. A saved chain this long is a mistake,
/// and the limit keeps the cost of one query predictable.
pub const MAX_PARENT_DEPTH: usize = 1024;

/// The first letter names the axis that turns first. All axes are fixed parent axes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EulerOrder {
    #[default]
    Xyz,
    Xzy,
    Yxz,
    Yzx,
    Zxy,
    Zyx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RotationMode {
    Xyz,
    Xzy,
    Yxz,
    Yzx,
    Zxy,
    Zyx,
    Quaternion,
    AxisAngle,
}

/// Every stored rotation channel. Only the channel of `mode` turns the entity.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Channels {
    pub mode: RotationMode,
    pub euler: [f64; 3],
    /// W/X/Y/Z order. The length has no effect.
    pub quaternion_wxyz: [f64; 4],
    /// Angle in radians, then the X/Y/Z axis. The axis length has no effect.
    pub axis_angle: [f64; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RotationAngles {
    Euler {
        /// Radians about X, Y and Z, whatever the order.
        angles: [f64; 3],
        #[serde(default)]
        order: EulerOrder,
    },
    AxisAngle {
        axis: [f64; 3],
        radians: f64,
    },
    Channels {
        channels: Channels,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum TransformRotation {
    /// Unit quaternion, x/y/z/w order.
    Quaternion([f64; 4]),
    Authored(RotationAngles),
}

// A derived untagged enum only reports that no form matched. This names the wrong field.
impl<'de> Deserialize<'de> for TransformRotation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = TransformRotation;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a rotation: an x/y/z/w quaternion array or an object with a kind")
            }
            fn visit_seq<A: de::SeqAccess<'de>>(
                self,
                access: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                Deserialize::deserialize(de::value::SeqAccessDeserializer::new(access))
                    .map(TransformRotation::Quaternion)
            }
            fn visit_map<A: de::MapAccess<'de>>(
                self,
                access: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                Deserialize::deserialize(de::value::MapAccessDeserializer::new(access))
                    .map(TransformRotation::Authored)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

impl From<[f64; 4]> for TransformRotation {
    fn from(quaternion: [f64; 4]) -> Self {
        Self::Quaternion(quaternion)
    }
}

impl Default for TransformRotation {
    fn default() -> Self {
        Self::Quaternion([0., 0., 0., 1.])
    }
}

fn unit(v: DVec3) -> Option<DVec3> {
    let largest = v.abs().max_element();
    // Divide first: the square of a large or small component can leave the f64 range.
    (largest > 0.).then(|| (v / largest).normalize())
}

fn from_wxyz([w, x, y, z]: [f64; 4]) -> DQuat {
    let largest = [w, x, y, z].map(f64::abs).into_iter().fold(0., f64::max);
    if largest == 0. {
        return DQuat::IDENTITY;
    }
    DQuat::from_array([x, y, z, w].map(|n| n / largest)).normalize()
}

fn from_axis_angle(axis: [f64; 3], radians: f64) -> DQuat {
    unit(axis.into()).map_or(DQuat::IDENTITY, |axis| {
        DQuat::from_axis_angle(axis, radians)
    })
}

pub(crate) fn from_euler(angles: [f64; 3], order: EulerOrder) -> DQuat {
    // Not the functions of the system: an operation saves the result, and they differ
    // between platforms in the last digit.
    let [(sin_x, cos_x), (sin_y, cos_y), (sin_z, cos_z)] =
        angles.map(|angle| libm::sincos(angle * 0.5));
    let x = DQuat::from_xyzw(sin_x, 0.0, 0.0, cos_x);
    let y = DQuat::from_xyzw(0.0, sin_y, 0.0, cos_y);
    let z = DQuat::from_xyzw(0.0, 0.0, sin_z, cos_z);
    // The rightmost factor acts first.
    match order {
        EulerOrder::Xyz => z * y * x,
        EulerOrder::Xzy => y * z * x,
        EulerOrder::Yxz => z * x * y,
        EulerOrder::Yzx => x * z * y,
        EulerOrder::Zxy => y * x * z,
        EulerOrder::Zyx => x * y * z,
    }
    .normalize()
}

impl RotationMode {
    fn euler_order(self) -> Option<EulerOrder> {
        Some(match self {
            Self::Xyz => EulerOrder::Xyz,
            Self::Xzy => EulerOrder::Xzy,
            Self::Yxz => EulerOrder::Yxz,
            Self::Yzx => EulerOrder::Yzx,
            Self::Zxy => EulerOrder::Zxy,
            Self::Zyx => EulerOrder::Zyx,
            Self::Quaternion | Self::AxisAngle => return None,
        })
    }
}

impl TransformRotation {
    fn valid(&self) -> bool {
        let finite = |values: &[f64]| values.iter().all(|n| n.is_finite());
        match self {
            Self::Quaternion(q) => {
                finite(q) && (q.iter().map(|n| n * n).sum::<f64>() - 1.0).abs() <= 1e-6
            }
            Self::Authored(RotationAngles::Euler { angles, .. }) => finite(angles),
            Self::Authored(RotationAngles::AxisAngle { axis, radians }) => {
                finite(axis) && radians.is_finite() && axis.iter().any(|n| *n != 0.)
            }
            Self::Authored(RotationAngles::Channels { channels: c }) => {
                finite(&c.euler) && finite(&c.quaternion_wxyz) && finite(&c.axis_angle)
            }
        }
    }

    /// The rotation as a unit quaternion, whatever form is stored.
    /// A channel without a direction (all zero) is no rotation.
    pub fn quaternion(&self) -> DQuat {
        match *self {
            Self::Quaternion(q) => DQuat::from_array(q).normalize(),
            Self::Authored(RotationAngles::Euler { angles, order }) => from_euler(angles, order),
            Self::Authored(RotationAngles::AxisAngle { axis, radians }) => {
                from_axis_angle(axis, radians)
            }
            Self::Authored(RotationAngles::Channels { channels: c }) => match c.mode {
                RotationMode::Quaternion => from_wxyz(c.quaternion_wxyz),
                RotationMode::AxisAngle => {
                    let [radians, x, y, z] = c.axis_angle;
                    from_axis_angle([x, y, z], radians)
                }
                mode => from_euler(c.euler, mode.euler_order().expect("Euler mode")),
            },
        }
    }

    /// Delta channels use the mode of the rotation that they extend.
    fn delta(&self, delta: &Delta) -> DQuat {
        let mode = match self {
            Self::Quaternion(_) => RotationMode::Quaternion,
            Self::Authored(RotationAngles::Euler { order, .. }) => {
                return from_euler(delta.euler, *order);
            }
            Self::Authored(RotationAngles::AxisAngle { .. }) => RotationMode::AxisAngle,
            Self::Authored(RotationAngles::Channels { channels }) => channels.mode,
        };
        match mode {
            RotationMode::Quaternion => from_wxyz(delta.quaternion_wxyz),
            // The format stores no axis-angle delta.
            RotationMode::AxisAngle => DQuat::IDENTITY,
            mode => from_euler(delta.euler, mode.euler_order().expect("Euler mode")),
        }
    }
}

/// The precision that the source program used. Formora keeps the value and always
/// calculates in f64.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Precision {
    F32,
    #[default]
    F64,
}

impl Precision {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A second set of channels on top of the normal ones: translations add, scales
/// multiply, and the delta rotation turns the result of the normal rotation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Delta {
    pub translation: [f64; 3],
    /// Used when the normal rotation is an Euler rotation, in the same order.
    pub euler: [f64; 3],
    /// Used when the normal rotation is a quaternion. W/X/Y/Z order, any length.
    pub quaternion_wxyz: [f64; 4],
    pub scale: [f64; 3],
}

impl Default for Delta {
    fn default() -> Self {
        Self {
            translation: [0.; 3],
            euler: [0.; 3],
            quaternion_wxyz: [1., 0., 0., 0.],
            scale: [1.; 3],
        }
    }
}

impl Delta {
    fn values(&self) -> impl Iterator<Item = f64> {
        let Self {
            translation,
            euler,
            quaternion_wxyz,
            scale,
        } = *self;
        translation
            .into_iter()
            .chain(euler)
            .chain(quaternion_wxyz)
            .chain(scale)
    }

    /// Compares bits, so that an authored negative zero is still saved.
    pub fn is_identity(&self) -> bool {
        self.values()
            .map(f64::to_bits)
            .eq(Self::default().values().map(f64::to_bits))
    }
}

impl Transform {
    /// The rotation that the transform gives, with its delta.
    pub(crate) fn turn(&self) -> DQuat {
        let turn = self.rotation.quaternion();
        if self.delta.is_identity() {
            return turn;
        }
        (self.rotation.delta(&self.delta) * turn).normalize()
    }
}

/// The matrix of one transform, without its parents: scale, then rotation, then translation.
pub fn local_matrix(transform: &Transform) -> Result<DMat4> {
    let Transform {
        translation,
        rotation,
        scale,
        precision: _,
        delta,
    } = transform;
    if !rotation.valid() || !delta.values().all(f64::is_finite) {
        return Err(SceneError(
            "rotation needs finite values, and a unit quaternion or a nonzero axis".into(),
        ));
    }
    let matrix = DMat4::from_scale_rotation_translation(
        DVec3::from_array(*scale) * DVec3::from_array(delta.scale),
        transform.turn(),
        DVec3::from_array(*translation) + DVec3::from_array(delta.translation),
    );
    if !matrix.is_finite() {
        return Err(SceneError(
            "translation and scale must be finite and in range".into(),
        ));
    }
    Ok(matrix)
}

/// Translation, rotation and scale that give `matrix`, if any do. A shear is lost, so compare
/// the matrix of the result. A scale takes the sign that `like` has on its axis, unless the
/// matrix needs a mirror that `like` does not have.
pub fn decompose(matrix: DMat4, like: DVec3) -> (DVec3, DQuat, DVec3) {
    let columns = [matrix.x_axis, matrix.y_axis, matrix.z_axis].map(|c| c.truncate());
    let like = like.to_array();
    let direction = |i: usize| columns[i] * if like[i] < 0.0 { -1.0 } else { 1.0 };
    // The longest column gives the most exact direction, so it comes first.
    let mut order = [0, 1, 2];
    order.sort_by(|&a, &b| {
        let size = |i: usize| columns[i].abs().max_element();
        size(b).total_cmp(&size(a))
    });
    let [first, second, third] = order;
    let mut axes = [DVec3::X, DVec3::Y, DVec3::Z];
    if let Some(a) = unit(direction(first)) {
        let v = direction(second) / columns[first].abs().max_element();
        let across = v - a * v.dot(a);
        // Less than rounding leaves: a column without a direction of its own.
        let b = if across.length() > 1e-12 {
            across.normalize()
        } else {
            a.any_orthonormal_vector()
        };
        (axes[first], axes[second], axes[third]) = (a, b, a.cross(b));
        // A rotation is right-handed, so a mirror goes into the scale of the last axis.
        if DMat3::from_cols(axes[0], axes[1], axes[2]).determinant() < 0.0 {
            axes[third] = -axes[third];
        }
    }
    let [x, y, z] = axes;
    let rotation = DQuat::from_mat3(&DMat3::from_cols(x, y, z)).normalize();
    let scale = std::array::from_fn(|i| columns[i].dot(axes[i]));
    (matrix.w_axis.truncate(), rotation, DVec3::from_array(scale))
}

/// Every entity ID, parents before their children.
pub(crate) fn parents_first(entities: &BTreeMap<String, Entity>) -> Result<Vec<&str>> {
    if entities.values().all(|e| e.parent.is_none()) {
        return Ok(entities.keys().map(String::as_str).collect());
    }
    let mut depths: BTreeMap<&str, usize> = BTreeMap::new();
    let mut order = Vec::with_capacity(entities.len());
    for (id, entity) in entities {
        if depths.contains_key(id.as_str()) {
            continue;
        }
        let mut path = vec![id.as_str()];
        let mut entity = entity;
        let first_depth = loop {
            let Some(parent) = entity.parent.as_deref() else {
                break 0;
            };
            if let Some(depth) = depths.get(parent) {
                break depth + 1;
            }
            entity = entities.get(parent).ok_or_else(|| {
                SceneError(format!(
                    "missing parent of {}: {parent}",
                    path[path.len() - 1]
                ))
            })?;
            path.push(parent);
            if path.len() > entities.len() {
                return Err(SceneError(format!("parent cycle: {id}")));
            }
        };
        for (step, id) in path.into_iter().rev().enumerate() {
            let depth = first_depth + step;
            if depth > MAX_PARENT_DEPTH {
                return Err(SceneError(format!(
                    "parent depth of {id} is more than {MAX_PARENT_DEPTH}"
                )));
            }
            depths.insert(id, depth);
            order.push(id);
        }
    }
    Ok(order)
}

/// `object_context` is kept as raw JSON, but this one value moves the entity:
/// without it, a child from an older scene would appear in the wrong place.
fn parent_inverse(scene: &Scene, id: &str) -> Result<Option<DMat4>> {
    let Some(value) = scene
        .object_context
        .as_ref()
        .and_then(|context| context.get("states")?.get(id)?.get("parent_inverse"))
        .filter(|value| !value.is_null())
    else {
        return Ok(None);
    };
    serde_json::from_value::<[[f64; 4]; 4]>(value.clone())
        .ok()
        .map(|rows| DMat4::from_cols_array_2d(&rows).transpose())
        .filter(|m| m.is_finite() && (m.row(3) - glam::DVec4::W).abs().max_element() <= 1e-6)
        .map(Some)
        .ok_or_else(|| {
            SceneError(format!(
                "parent_inverse of {id} must be four rows of a finite affine matrix"
            ))
        })
}

pub(crate) fn parent_inverse_check(scene: &Scene, id: &str) -> Result<()> {
    parent_inverse(scene, id).map(drop)
}

/// Checks that need no world matrix, for `Scene::validate`.
pub(crate) fn validate(scene: &Scene) -> Result<()> {
    parents_first(&scene.entities)?;
    for (id, entity) in &scene.entities {
        local_matrix(&entity.transform)
            .map_err(|e| SceneError(format!("invalid transform: {id}: {e}")))?;
        parent_inverse(scene, id)?;
    }
    Ok(())
}

/// The matrix of an entity below its parent: its transform, then `parent_inverse`.
/// Without a parent it is the world matrix.
#[doc(hidden)]
pub fn relative_matrix(scene: &Scene, id: &str) -> Result<DMat4> {
    let entity = &scene.entities[id];
    let matrix = local_matrix(&entity.transform)?;
    Ok(match &entity.parent {
        Some(_) => parent_inverse(scene, id)?.map_or(matrix, |inverse| inverse * matrix),
        None => matrix,
    })
}

/// The world matrix of every entity, including all parents.
pub fn world_matrices(scene: &Scene) -> Result<BTreeMap<String, DMat4>> {
    scene.validate()?;
    world_matrices_validated(scene)
}

/// [`world_matrices`] for a scene that is known to be valid.
#[doc(hidden)]
pub fn world_matrices_validated(scene: &Scene) -> Result<BTreeMap<String, DMat4>> {
    let mut result = BTreeMap::new();
    for id in parents_first(&scene.entities)? {
        let mut matrix = relative_matrix(scene, id)?;
        if let Some(parent) = &scene.entities[id].parent {
            matrix = result[parent] * matrix;
        }
        if !matrix.is_finite() {
            return Err(SceneError(format!("transform exceeds runtime range: {id}")));
        }
        result.insert(id.to_owned(), matrix);
    }
    Ok(result)
}

pub fn world_matrix(scene: &Scene, id: &str) -> Result<DMat4> {
    world_matrices(scene)?
        .remove(id)
        .ok_or_else(|| SceneError(format!("unknown entity: {id}")))
}

/// Minimum absolute determinant before an affine transform is considered singular.
pub const SINGULAR_DET_EPS: f64 = 1e-15;

/// Named coordinate space for object and mesh transforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NamedSpace {
    /// World coordinate axes (identity basis).
    World,
    /// Orthonormalized axes of the entity's world transform.
    Local,
    /// Orthonormalized axes of the parent entity's world transform.
    Parent,
    /// Orthonormal basis aligned with the average normal of selected elements.
    Normal,
}

/// Custom right-handed orthonormal coordinate basis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomBasis {
    pub x: [f64; 3],
    pub y: [f64; 3],
    pub z: [f64; 3],
}

/// Coordinate space accepted by `scene.set_transform` and `mesh.transform`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TransformSpace {
    /// Named space: `world`, `local`, `parent`, or `normal`.
    Named(NamedSpace),
    /// Custom right-handed orthonormal basis `{ x, y, z }`.
    Custom(CustomBasis),
}

/// Validates a custom right-handed orthonormal basis and returns its 3x3 column matrix.
pub fn custom_basis_mat3(basis: &CustomBasis) -> std::result::Result<DMat3, String> {
    let x = DVec3::from_array(basis.x);
    let y = DVec3::from_array(basis.y);
    let z = DVec3::from_array(basis.z);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return Err("custom basis vectors must be finite".into());
    }
    let tol = 1e-6;
    if (x.length() - 1.0).abs() > tol
        || (y.length() - 1.0).abs() > tol
        || (z.length() - 1.0).abs() > tol
    {
        return Err("custom basis vectors must have unit length".into());
    }
    if x.dot(y).abs() > tol || x.dot(z).abs() > tol || y.dot(z).abs() > tol {
        return Err("custom basis vectors must be mutually orthogonal".into());
    }
    let mat = DMat3::from_cols(x, y, z);
    if mat.determinant() <= 0.0 {
        return Err("custom basis must be right-handed (determinant > 0)".into());
    }
    Ok(mat)
}

/// Returns `true` if the upper-left 3x3 of `matrix` is singular or non-finite.
pub fn is_singular(matrix: DMat4) -> bool {
    if !matrix.is_finite() {
        return true;
    }
    let m3 = DMat3::from_cols(
        matrix.x_axis.truncate(),
        matrix.y_axis.truncate(),
        matrix.z_axis.truncate(),
    );
    m3.determinant().abs() <= SINGULAR_DET_EPS
}

/// Inverts an affine matrix, returning `None` if it is singular or non-finite.
pub fn invert_affine(matrix: DMat4) -> Option<DMat4> {
    if is_singular(matrix) {
        return None;
    }
    let inv = matrix.inverse();
    inv.is_finite().then_some(inv)
}

/// Extracts an orthonormal right-handed 3x3 basis from a non-singular transform matrix.
/// Returns `None` if the matrix is singular.
pub fn orthonormal_basis_from_mat4(matrix: DMat4) -> Option<DMat3> {
    if is_singular(matrix) {
        return None;
    }
    let x = matrix.x_axis.truncate().normalize();
    let y_raw = matrix.y_axis.truncate();
    let y_proj = y_raw - x * y_raw.dot(x);
    let y = unit(y_proj)?;
    let z = unit(x.cross(y))?;
    let basis = DMat3::from_cols(x, y, z);
    basis.is_finite().then_some(basis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decomposed_parts_give_the_matrix_again_also_with_mirrors_and_flat_axes() {
        let rotations = [
            DQuat::IDENTITY,
            DQuat::from_xyzw(0.5, -0.5, 0.5, 0.5),
            DQuat::from_xyzw(0.3, -0.1, 0.7, 0.2).normalize(),
        ];
        let scales = [
            [2.0, 2.0, 2.0],
            [0.001, 3.0, 700.0],
            [-1.0, 2.0, 3.0],
            [-1.0, -2.0, -3.0],
            [0.0, 1.0, 2.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, -4.0],
            [0.0, 0.0, 0.0],
        ];
        let translation = DVec3::new(1.0, -2.0, 3.0);
        for rotation in rotations {
            for scale in scales.map(DVec3::from_array) {
                let matrix = DMat4::from_scale_rotation_translation(scale, rotation, translation);
                // The signs of `like` are kept when they can be, and it may also be wrong.
                for like in [scale, DVec3::ONE, -DVec3::ONE] {
                    let (t, r, s) = decompose(matrix, like);
                    let again = DMat4::from_scale_rotation_translation(s, r, t);
                    let error = (again - matrix).to_cols_array().map(f64::abs);
                    let largest = error.into_iter().fold(0.0, f64::max);
                    let limit = 1e-12 * scale.abs().max_element().max(1.0);
                    assert!(largest <= limit, "{rotation} {scale} {like}: {largest}");
                }
            }
        }
    }

    #[test]
    fn a_shear_does_not_come_back_from_its_parts() {
        let matrix = DMat4::from_cols_array(&[
            1.0, 0.0, 0.0, 0.0, 0.5, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ]);
        let (t, r, s) = decompose(matrix, DVec3::ONE);
        let again = DMat4::from_scale_rotation_translation(s, r, t);
        assert!(!again.abs_diff_eq(matrix, 0.1), "{again}");
    }
}
