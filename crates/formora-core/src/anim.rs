//! Animation authoring model: actions, channels, keyframes, drivers and property targets.
//! See `docs/animation.md`.
use crate::error::{Code, Error, quoted};
use crate::scene::{self, EntityKind, Scene, fail, valid_id, valid_vertex_group_id};
use crate::transforms::{EulerOrder, RotationAngles, RotationMode, TransformRotation};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum keyframes allowed in one channel.
pub const MAX_KEYS_PER_CHANNEL: usize = 100_000;
/// Default frames per second (used for display, baking and export).
pub const DEFAULT_FPS: f64 = 30.0;
/// Minimum allowed frames per second.
pub const MIN_FPS: f64 = 1.0;
/// Maximum allowed frames per second.
pub const MAX_FPS: f64 = 240.0;
/// Maximum characters allowed in a driver expression.
pub const MAX_EXPRESSION_CHARS: usize = 1024;
/// Maximum parenthesis and call nesting depth in a driver expression.
pub const MAX_EXPRESSION_DEPTH: usize = 32;

pub fn default_fps() -> f64 {
    DEFAULT_FPS
}

/// Interpolation mode for the segment starting at a keyframe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Interpolation {
    /// Hold the left keyframe value until the next keyframe.
    Constant,
    /// Linearly interpolate between adjacent keyframes.
    Linear,
    /// 2D cubic Bezier interpolation using `[dt, dv]` tangents.
    #[default]
    Bezier,
}

/// Evaluation rule outside a channel's `[first_time, last_time]` range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Extrapolation {
    /// Clamp to the first or last keyframe value.
    #[default]
    Hold,
    /// Repeat the channel periodically.
    Cycle,
    /// Repeat the channel periodically, adding the net change per period.
    CycleOffset,
}

/// One authored keyframe on a scalar animation channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Keyframe {
    /// Time in seconds (finite `f64`).
    pub time: f64,
    /// Property value at `time` (finite `f64`).
    pub value: f64,
    /// Interpolation mode for the segment leaving this keyframe. Defaults to `bezier`.
    #[serde(default)]
    pub interpolation: Interpolation,
    /// Incoming Bezier handle offset `[dt, dv]` before this keyframe. `dt` is clamped to `[0, segment_dt]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_tangent: Option<[f64; 2]>,
    /// Outgoing Bezier handle offset `[dt, dv]` after this keyframe. `dt` is clamped to `[0, segment_dt]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_tangent: Option<[f64; 2]>,
}

/// A sorted sequence of keyframes targeting one numeric property pointer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    /// Extrapolation mode outside the keyframe time range. Defaults to `hold`.
    #[serde(default)]
    pub extrapolation: Extrapolation,
    /// Keyframes sorted strictly ascending by `time`.
    pub keys: Vec<Keyframe>,
}

/// A named event or interval on an action (e.g. foot contact `contact.L` from `0.0` to `0.6`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionEvent {
    /// Event name (e.g. `contact.L`).
    pub name: String,
    /// Interval start time in seconds (finite `f64`).
    pub from: f64,
    /// Interval end time in seconds (finite `f64`, `>= from`).
    pub to: f64,
}

/// A named clip of property animation channels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// Frames per second for display, baking and export (`1..=240`, default `30`).
    #[serde(default = "default_fps")]
    pub fps: f64,
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds (`>= start`).
    pub end: f64,
    /// Whether playback wraps from `end` back to `start`.
    #[serde(rename = "loop", default)]
    pub loop_playback: bool,
    /// Animation channels keyed by canonical JSON Pointer target.
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub channels: BTreeMap<String, Channel>,
    /// Named event intervals on this action. Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<ActionEvent>,
}

/// An expression-based driver computing one numeric property from named target variables.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Driver {
    /// Safe arithmetic expression (max 1024 chars, nesting depth 32).
    pub expression: String,
    /// Mapping from variable name to numeric property target JSON Pointer.
    #[serde(default, deserialize_with = "crate::scene::unique_map")]
    pub variables: BTreeMap<String, String>,
}

/// Rotation channel representation on an entity within an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimRotationMode {
    Quaternion,
    EulerDegrees,
}

/// Parsed numeric property target pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyTarget {
    EntityTranslation {
        id: String,
        axis: usize,
    },
    EntityScale {
        id: String,
        axis: usize,
    },
    EntityRotationQuat {
        id: String,
        component: usize,
    },
    EntityRotationEulerDegrees {
        id: String,
        axis: usize,
    },
    LightIntensity {
        id: String,
    },
    LightColor {
        id: String,
        axis: usize,
    },
    CameraFovYRadians {
        id: String,
    },
    CameraOrthographicScale {
        id: String,
    },
    CameraNear {
        id: String,
    },
    CameraFar {
        id: String,
    },
    CameraFocalMm {
        id: String,
    },
    CameraFocusDistanceM {
        id: String,
    },
    MaterialBaseColor {
        id: String,
        component: usize,
    },
    MaterialRoughness {
        id: String,
    },
    MaterialMetallic {
        id: String,
    },
    ShapeKeyValue {
        mesh: String,
        key: String,
    },
    RigBoneTranslation {
        rig: String,
        bone: String,
        axis: usize,
    },
    RigBoneScale {
        rig: String,
        bone: String,
        axis: usize,
    },
    RigBoneRotationQuat {
        rig: String,
        bone: String,
        component: usize,
    },
    RigBoneRotationEulerDegrees {
        rig: String,
        bone: String,
        axis: usize,
    },
    ConstraintInfluence {
        id: String,
    },
}

fn parse_index(segment: &str, len: usize) -> Option<usize> {
    if segment.len() != 1 {
        return None;
    }
    let idx = segment.as_bytes()[0].checked_sub(b'0')? as usize;
    (idx < len).then_some(idx)
}

/// Parses a JSON Pointer into a supported numeric property target.
pub fn parse_target(pointer: &str) -> Option<PropertyTarget> {
    let rest = pointer.strip_prefix('/')?;
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        ["entities", id, "translation", axis] if valid_id(id) => {
            Some(PropertyTarget::EntityTranslation {
                id: (*id).to_owned(),
                axis: parse_index(axis, 3)?,
            })
        }
        ["entities", id, "scale", axis] if valid_id(id) => Some(PropertyTarget::EntityScale {
            id: (*id).to_owned(),
            axis: parse_index(axis, 3)?,
        }),
        ["entities", id, "rotation", comp] if valid_id(id) => {
            Some(PropertyTarget::EntityRotationQuat {
                id: (*id).to_owned(),
                component: parse_index(comp, 4)?,
            })
        }
        ["entities", id, "rotation_euler_degrees", axis] if valid_id(id) => {
            Some(PropertyTarget::EntityRotationEulerDegrees {
                id: (*id).to_owned(),
                axis: parse_index(axis, 3)?,
            })
        }
        ["entities", id, "intensity"] if valid_id(id) => Some(PropertyTarget::LightIntensity {
            id: (*id).to_owned(),
        }),
        ["entities", id, "color", axis] if valid_id(id) => Some(PropertyTarget::LightColor {
            id: (*id).to_owned(),
            axis: parse_index(axis, 3)?,
        }),
        ["entities", id, "fov_y_radians"] if valid_id(id) => {
            Some(PropertyTarget::CameraFovYRadians {
                id: (*id).to_owned(),
            })
        }
        ["entities", id, "orthographic_scale"] if valid_id(id) => {
            Some(PropertyTarget::CameraOrthographicScale {
                id: (*id).to_owned(),
            })
        }
        ["entities", id, "near"] if valid_id(id) => Some(PropertyTarget::CameraNear {
            id: (*id).to_owned(),
        }),
        ["entities", id, "far"] if valid_id(id) => Some(PropertyTarget::CameraFar {
            id: (*id).to_owned(),
        }),
        ["entities", id, "focal_mm"] if valid_id(id) => Some(PropertyTarget::CameraFocalMm {
            id: (*id).to_owned(),
        }),
        ["entities", id, "focus_distance_m"] if valid_id(id) => {
            Some(PropertyTarget::CameraFocusDistanceM {
                id: (*id).to_owned(),
            })
        }
        ["materials", id, "base_color", comp] if valid_id(id) => {
            Some(PropertyTarget::MaterialBaseColor {
                id: (*id).to_owned(),
                component: parse_index(comp, 4)?,
            })
        }
        ["materials", id, "roughness"] if valid_id(id) => Some(PropertyTarget::MaterialRoughness {
            id: (*id).to_owned(),
        }),
        ["materials", id, "metallic"] if valid_id(id) => Some(PropertyTarget::MaterialMetallic {
            id: (*id).to_owned(),
        }),
        ["shape_keys", mesh, "keys", key, "value"] if valid_id(mesh) && valid_id(key) => {
            Some(PropertyTarget::ShapeKeyValue {
                mesh: (*mesh).to_owned(),
                key: (*key).to_owned(),
            })
        }
        ["rigs", rig, "bones", bone, "translation", axis]
            if valid_id(rig) && valid_vertex_group_id(bone) =>
        {
            Some(PropertyTarget::RigBoneTranslation {
                rig: (*rig).to_owned(),
                bone: (*bone).to_owned(),
                axis: parse_index(axis, 3)?,
            })
        }
        ["rigs", rig, "bones", bone, "scale", axis]
            if valid_id(rig) && valid_vertex_group_id(bone) =>
        {
            Some(PropertyTarget::RigBoneScale {
                rig: (*rig).to_owned(),
                bone: (*bone).to_owned(),
                axis: parse_index(axis, 3)?,
            })
        }
        ["rigs", rig, "bones", bone, "rotation", comp]
            if valid_id(rig) && valid_vertex_group_id(bone) =>
        {
            Some(PropertyTarget::RigBoneRotationQuat {
                rig: (*rig).to_owned(),
                bone: (*bone).to_owned(),
                component: parse_index(comp, 4)?,
            })
        }
        ["rigs", rig, "bones", bone, "rotation_euler_degrees", axis]
            if valid_id(rig) && valid_vertex_group_id(bone) =>
        {
            Some(PropertyTarget::RigBoneRotationEulerDegrees {
                rig: (*rig).to_owned(),
                bone: (*bone).to_owned(),
                axis: parse_index(axis, 3)?,
            })
        }
        ["constraints", id, "influence"] if valid_id(id) => {
            Some(PropertyTarget::ConstraintInfluence {
                id: (*id).to_owned(),
            })
        }
        _ => None,
    }
}

impl PropertyTarget {
    /// Canonical JSON Pointer string for this target.
    pub fn pointer(&self) -> String {
        match self {
            Self::EntityTranslation { id, axis } => format!("/entities/{id}/translation/{axis}"),
            Self::EntityScale { id, axis } => format!("/entities/{id}/scale/{axis}"),
            Self::EntityRotationQuat { id, component } => {
                format!("/entities/{id}/rotation/{component}")
            }
            Self::EntityRotationEulerDegrees { id, axis } => {
                format!("/entities/{id}/rotation_euler_degrees/{axis}")
            }
            Self::LightIntensity { id } => format!("/entities/{id}/intensity"),
            Self::LightColor { id, axis } => format!("/entities/{id}/color/{axis}"),
            Self::CameraFovYRadians { id } => format!("/entities/{id}/fov_y_radians"),
            Self::CameraOrthographicScale { id } => format!("/entities/{id}/orthographic_scale"),
            Self::CameraNear { id } => format!("/entities/{id}/near"),
            Self::CameraFar { id } => format!("/entities/{id}/far"),
            Self::CameraFocalMm { id } => format!("/entities/{id}/focal_mm"),
            Self::CameraFocusDistanceM { id } => format!("/entities/{id}/focus_distance_m"),
            Self::MaterialBaseColor { id, component } => {
                format!("/materials/{id}/base_color/{component}")
            }
            Self::MaterialRoughness { id } => format!("/materials/{id}/roughness"),
            Self::MaterialMetallic { id } => format!("/materials/{id}/metallic"),
            Self::ShapeKeyValue { mesh, key } => format!("/shape_keys/{mesh}/keys/{key}/value"),
            Self::RigBoneTranslation { rig, bone, axis } => {
                format!("/rigs/{rig}/bones/{bone}/translation/{axis}")
            }
            Self::RigBoneScale { rig, bone, axis } => {
                format!("/rigs/{rig}/bones/{bone}/scale/{axis}")
            }
            Self::RigBoneRotationQuat {
                rig,
                bone,
                component,
            } => format!("/rigs/{rig}/bones/{bone}/rotation/{component}"),
            Self::RigBoneRotationEulerDegrees { rig, bone, axis } => {
                format!("/rigs/{rig}/bones/{bone}/rotation_euler_degrees/{axis}")
            }
            Self::ConstraintInfluence { id } => format!("/constraints/{id}/influence"),
        }
    }

    pub fn entity_id(&self) -> Option<&str> {
        match self {
            Self::EntityTranslation { id, .. }
            | Self::EntityScale { id, .. }
            | Self::EntityRotationQuat { id, .. }
            | Self::EntityRotationEulerDegrees { id, .. }
            | Self::LightIntensity { id }
            | Self::LightColor { id, .. }
            | Self::CameraFovYRadians { id }
            | Self::CameraOrthographicScale { id }
            | Self::CameraNear { id }
            | Self::CameraFar { id }
            | Self::CameraFocalMm { id }
            | Self::CameraFocusDistanceM { id } => Some(id),
            Self::MaterialBaseColor { .. }
            | Self::MaterialRoughness { .. }
            | Self::MaterialMetallic { .. }
            | Self::ShapeKeyValue { .. }
            | Self::RigBoneTranslation { .. }
            | Self::RigBoneScale { .. }
            | Self::RigBoneRotationQuat { .. }
            | Self::RigBoneRotationEulerDegrees { .. }
            | Self::ConstraintInfluence { .. } => None,
        }
    }

    pub fn material_id(&self) -> Option<&str> {
        match self {
            Self::MaterialBaseColor { id, .. }
            | Self::MaterialRoughness { id }
            | Self::MaterialMetallic { id } => Some(id),
            _ => None,
        }
    }

    pub fn mesh_id(&self) -> Option<&str> {
        match self {
            Self::ShapeKeyValue { mesh, .. } => Some(mesh),
            _ => None,
        }
    }

    pub fn rig_bone_rotation_mode(&self) -> Option<(&str, &str, AnimRotationMode)> {
        match self {
            Self::RigBoneRotationQuat { rig, bone, .. } => {
                Some((rig, bone, AnimRotationMode::Quaternion))
            }
            Self::RigBoneRotationEulerDegrees { rig, bone, .. } => {
                Some((rig, bone, AnimRotationMode::EulerDegrees))
            }
            _ => None,
        }
    }

    pub fn rotation_mode(&self) -> Option<(&str, AnimRotationMode)> {
        match self {
            Self::EntityRotationQuat { id, .. } => Some((id, AnimRotationMode::Quaternion)),
            Self::EntityRotationEulerDegrees { id, .. } => {
                Some((id, AnimRotationMode::EulerDegrees))
            }
            _ => None,
        }
    }

    pub fn with_entity_id(&self, new_id: &str) -> Self {
        let id = new_id.to_owned();
        match self {
            Self::EntityTranslation { axis, .. } => Self::EntityTranslation { id, axis: *axis },
            Self::EntityScale { axis, .. } => Self::EntityScale { id, axis: *axis },
            Self::EntityRotationQuat { component, .. } => Self::EntityRotationQuat {
                id,
                component: *component,
            },
            Self::EntityRotationEulerDegrees { axis, .. } => {
                Self::EntityRotationEulerDegrees { id, axis: *axis }
            }
            Self::LightIntensity { .. } => Self::LightIntensity { id },
            Self::LightColor { axis, .. } => Self::LightColor { id, axis: *axis },
            Self::CameraFovYRadians { .. } => Self::CameraFovYRadians { id },
            Self::CameraOrthographicScale { .. } => Self::CameraOrthographicScale { id },
            Self::CameraNear { .. } => Self::CameraNear { id },
            Self::CameraFar { .. } => Self::CameraFar { id },
            Self::CameraFocalMm { .. } => Self::CameraFocalMm { id },
            Self::CameraFocusDistanceM { .. } => Self::CameraFocusDistanceM { id },
            other => other.clone(),
        }
    }

    pub fn with_material_id(&self, new_id: &str) -> Self {
        let id = new_id.to_owned();
        match self {
            Self::MaterialBaseColor { component, .. } => Self::MaterialBaseColor {
                id,
                component: *component,
            },
            Self::MaterialRoughness { .. } => Self::MaterialRoughness { id },
            Self::MaterialMetallic { .. } => Self::MaterialMetallic { id },
            other => other.clone(),
        }
    }

    pub fn with_mesh_id(&self, new_id: &str) -> Self {
        match self {
            Self::ShapeKeyValue { key, .. } => Self::ShapeKeyValue {
                mesh: new_id.to_owned(),
                key: key.clone(),
            },
            other => other.clone(),
        }
    }
}

fn target_not_found(path: &str, pointer: &str, reason: &str) -> Error {
    Error::new(
        Code::AnimTargetNotFound,
        path,
        format!("animation target {}: {reason}", quoted(pointer)),
    )
    .hint("use a valid JSON Pointer to an existing entity, light, camera, material or shape key property")
}

/// Parses `pointer` and verifies the target entity/material and property kind exist in `scene`.
pub fn resolve_target(scene: &Scene, path: &str, pointer: &str) -> Result<PropertyTarget, Error> {
    let target = parse_target(pointer)
        .ok_or_else(|| target_not_found(path, pointer, "not a supported numeric property"))?;
    read_target_value(scene, path, &target)?;
    Ok(target)
}

/// Converts a unit quaternion `(x, y, z, w)` to fixed-axis XYZ Euler angles in radians,
/// matching `transforms::from_euler` (`Rz * Ry * Rx`).
fn quat_to_euler_xyz_radians([x, y, z, w]: [f64; 4]) -> [f64; 3] {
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
    [rx, ry, rz]
}

fn rotation_euler_degrees(rotation: &TransformRotation, axis: usize) -> f64 {
    let rad = match rotation {
        TransformRotation::Authored(RotationAngles::Euler {
            angles,
            order: EulerOrder::Xyz,
        }) => angles[axis],
        TransformRotation::Authored(RotationAngles::Channels { channels })
            if channels.mode == RotationMode::Xyz =>
        {
            channels.euler[axis]
        }
        other => quat_to_euler_xyz_radians(other.quaternion().to_array())[axis],
    };
    rad * (180.0 / std::f64::consts::PI)
}

/// Reads the current resting value of a parsed property target from `scene`.
pub fn read_target_value(scene: &Scene, path: &str, target: &PropertyTarget) -> Result<f64, Error> {
    let ptr = target.pointer();
    match target {
        PropertyTarget::EntityTranslation { id, axis } => scene
            .entities
            .get(id)
            .map(|e| e.transform.translation[*axis])
            .ok_or_else(|| target_not_found(path, &ptr, "entity does not exist")),
        PropertyTarget::EntityScale { id, axis } => scene
            .entities
            .get(id)
            .map(|e| e.transform.scale[*axis])
            .ok_or_else(|| target_not_found(path, &ptr, "entity does not exist")),
        PropertyTarget::EntityRotationQuat { id, component } => scene
            .entities
            .get(id)
            .map(|e| e.transform.rotation.quaternion().to_array()[*component])
            .ok_or_else(|| target_not_found(path, &ptr, "entity does not exist")),
        PropertyTarget::EntityRotationEulerDegrees { id, axis } => scene
            .entities
            .get(id)
            .map(|e| rotation_euler_degrees(&e.transform.rotation, *axis))
            .ok_or_else(|| target_not_found(path, &ptr, "entity does not exist")),
        PropertyTarget::LightIntensity { id } => match scene.entities.get(id).map(|e| &e.content) {
            Some(EntityKind::Light { intensity, .. }) => Ok(*intensity),
            Some(_) => Err(target_not_found(path, &ptr, "entity is not a light")),
            None => Err(target_not_found(path, &ptr, "entity does not exist")),
        },
        PropertyTarget::LightColor { id, axis } => {
            match scene.entities.get(id).map(|e| &e.content) {
                Some(EntityKind::Light { color, .. }) => Ok(color[*axis]),
                Some(_) => Err(target_not_found(path, &ptr, "entity is not a light")),
                None => Err(target_not_found(path, &ptr, "entity does not exist")),
            }
        }
        PropertyTarget::CameraFovYRadians { id } => {
            match scene.entities.get(id).map(|e| &e.content) {
                Some(EntityKind::Camera {
                    vertical_fov_degrees,
                    ..
                }) => Ok(vertical_fov_degrees * (std::f64::consts::PI / 180.0)),
                Some(_) => Err(target_not_found(path, &ptr, "entity is not a camera")),
                None => Err(target_not_found(path, &ptr, "entity does not exist")),
            }
        }
        PropertyTarget::CameraOrthographicScale { id } => {
            match scene.entities.get(id).map(|e| &e.content) {
                Some(EntityKind::Camera { .. }) => Ok(1.0),
                Some(_) => Err(target_not_found(path, &ptr, "entity is not a camera")),
                None => Err(target_not_found(path, &ptr, "entity does not exist")),
            }
        }
        PropertyTarget::CameraNear { id } => match scene.entities.get(id).map(|e| &e.content) {
            Some(EntityKind::Camera { near, .. }) => Ok(*near),
            Some(_) => Err(target_not_found(path, &ptr, "entity is not a camera")),
            None => Err(target_not_found(path, &ptr, "entity does not exist")),
        },
        PropertyTarget::CameraFar { id } => match scene.entities.get(id).map(|e| &e.content) {
            Some(EntityKind::Camera { far, .. }) => Ok(*far),
            Some(_) => Err(target_not_found(path, &ptr, "entity is not a camera")),
            None => Err(target_not_found(path, &ptr, "entity does not exist")),
        },
        PropertyTarget::CameraFocalMm { id } => match scene.entities.get(id).map(|e| &e.content) {
            Some(EntityKind::Camera { .. }) => {
                Ok(scene.camera_lens.get(id).map_or(50.0, |lens| lens.focal_mm))
            }
            Some(_) => Err(target_not_found(path, &ptr, "entity is not a camera")),
            None => Err(target_not_found(path, &ptr, "entity does not exist")),
        },
        PropertyTarget::CameraFocusDistanceM { id } => {
            match scene.entities.get(id).map(|e| &e.content) {
                Some(EntityKind::Camera { .. }) => {
                    Ok(scene.camera_lens.get(id).map_or(10.0, |lens| lens.focus_m))
                }
                Some(_) => Err(target_not_found(path, &ptr, "entity is not a camera")),
                None => Err(target_not_found(path, &ptr, "entity does not exist")),
            }
        }
        PropertyTarget::MaterialBaseColor { id, component } => scene
            .materials
            .get(id)
            .map(|m| m.base_color[*component])
            .ok_or_else(|| target_not_found(path, &ptr, "material does not exist")),
        PropertyTarget::MaterialRoughness { id } => scene
            .materials
            .get(id)
            .map(|m| m.roughness)
            .ok_or_else(|| target_not_found(path, &ptr, "material does not exist")),
        PropertyTarget::MaterialMetallic { id } => scene
            .materials
            .get(id)
            .map(|m| m.metallic)
            .ok_or_else(|| target_not_found(path, &ptr, "material does not exist")),
        PropertyTarget::ShapeKeyValue { mesh, key } => scene
            .shape_keys
            .get(mesh)
            .and_then(|m| m.keys.get(key))
            .map(|k| k.value)
            .ok_or_else(|| target_not_found(path, &ptr, "shape key does not exist")),
        PropertyTarget::RigBoneTranslation { rig, bone, axis } => {
            let rig_data = scene
                .rigs
                .get(rig)
                .ok_or_else(|| target_not_found(path, &ptr, "rig does not exist"))?;
            if !rig_data.bones.contains_key(bone) {
                return Err(target_not_found(path, &ptr, "bone does not exist"));
            }
            Ok(rig_data
                .pose
                .get(bone)
                .map_or(0.0, |p| p.translation[*axis]))
        }
        PropertyTarget::RigBoneScale { rig, bone, axis } => {
            let rig_data = scene
                .rigs
                .get(rig)
                .ok_or_else(|| target_not_found(path, &ptr, "rig does not exist"))?;
            if !rig_data.bones.contains_key(bone) {
                return Err(target_not_found(path, &ptr, "bone does not exist"));
            }
            Ok(rig_data.pose.get(bone).map_or(1.0, |p| p.scale[*axis]))
        }
        PropertyTarget::RigBoneRotationQuat {
            rig,
            bone,
            component,
        } => {
            let rig_data = scene
                .rigs
                .get(rig)
                .ok_or_else(|| target_not_found(path, &ptr, "rig does not exist"))?;
            if !rig_data.bones.contains_key(bone) {
                return Err(target_not_found(path, &ptr, "bone does not exist"));
            }
            let rot = rig_data
                .pose
                .get(bone)
                .map_or([0.0, 0.0, 0.0, 1.0], |p| p.rotation);
            Ok(rot[*component])
        }
        PropertyTarget::RigBoneRotationEulerDegrees { rig, bone, axis } => {
            let rig_data = scene
                .rigs
                .get(rig)
                .ok_or_else(|| target_not_found(path, &ptr, "rig does not exist"))?;
            if !rig_data.bones.contains_key(bone) {
                return Err(target_not_found(path, &ptr, "bone does not exist"));
            }
            let rot = rig_data
                .pose
                .get(bone)
                .map_or([0.0, 0.0, 0.0, 1.0], |p| p.rotation);
            Ok(crate::motion::quat_to_euler_degrees(rot)[*axis])
        }
        PropertyTarget::ConstraintInfluence { id } => scene
            .constraints
            .get(id)
            .map(|c| c.influence)
            .ok_or_else(|| target_not_found(path, &ptr, "constraint does not exist")),
    }
}

/// Rejects mixing quaternion and Euler rotation channels on the same entity in one action.
pub fn check_rotation_mode_conflict<'a>(
    action_id: &str,
    existing_targets: impl IntoIterator<Item = &'a str>,
    candidate: &PropertyTarget,
    path: &str,
) -> Result<(), Error> {
    if let Some((rig, bone, mode)) = candidate.rig_bone_rotation_mode() {
        for existing in existing_targets {
            if let Some(parsed) = parse_target(existing) {
                if let Some((other_rig, other_bone, other_mode)) = parsed.rig_bone_rotation_mode() {
                    if other_rig == rig && other_bone == bone && other_mode != mode {
                        let message = format!(
                            "action {} mixes rotation and rotation_euler_degrees on bone {}/{}",
                            quoted(action_id),
                            quoted(rig),
                            quoted(bone)
                        );
                        return Err(Error::new(Code::AnimRotationModeConflict, path, message).hint(
                            "use only rotation or only rotation_euler_degrees for a bone in an action",
                        ));
                    }
                }
            }
        }
        return Ok(());
    }
    let Some((entity_id, mode)) = candidate.rotation_mode() else {
        return Ok(());
    };
    for existing in existing_targets {
        if let Some(parsed) = parse_target(existing) {
            if let Some((other_id, other_mode)) = parsed.rotation_mode() {
                if other_id == entity_id && other_mode != mode {
                    let message = format!(
                        "action {} mixes rotation and rotation_euler_degrees on entity {}",
                        quoted(action_id),
                        quoted(entity_id)
                    );
                    return Err(Error::new(Code::AnimRotationModeConflict, path, message).hint(
                        "use only rotation or only rotation_euler_degrees for an entity in an action",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Returns whether `name` is a valid driver variable identifier (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn valid_var_name(name: &str) -> bool {
    matches!(
        name.as_bytes().first(),
        Some(b'A'..=b'Z' | b'a'..=b'z' | b'_')
    ) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Validates all actions and drivers stored on `scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (action_id, action) in &scene.actions {
        if !valid_id(action_id) {
            return fail(format!("invalid action ID: {action_id}"));
        }
        if !action.fps.is_finite() || !(MIN_FPS..=MAX_FPS).contains(&action.fps) {
            return fail(format!(
                "action {action_id}: fps must be between {MIN_FPS} and {MAX_FPS}"
            ));
        }
        if !action.start.is_finite() || !action.end.is_finite() || action.start > action.end {
            return fail(format!(
                "action {action_id}: start and end must be finite with start <= end"
            ));
        }
        let mut modes: BTreeMap<String, AnimRotationMode> = BTreeMap::new();
        let mut bone_modes: BTreeMap<(String, String), AnimRotationMode> = BTreeMap::new();
        for (target_ptr, channel) in &action.channels {
            let target = resolve_target(scene, "", target_ptr)?;
            if target.pointer() != *target_ptr {
                return fail(format!(
                    "action {action_id}: non-canonical channel target {target_ptr}"
                ));
            }
            if let Some((entity_id, mode)) = target.rotation_mode() {
                if let Some(prev) = modes.insert(entity_id.to_owned(), mode) {
                    if prev != mode {
                        return fail(format!(
                            "action {action_id}: mixes rotation and rotation_euler_degrees on {entity_id}"
                        ));
                    }
                }
            }
            if let Some((rig_id, bone_name, mode)) = target.rig_bone_rotation_mode() {
                if let Some(prev) =
                    bone_modes.insert((rig_id.to_owned(), bone_name.to_owned()), mode)
                {
                    if prev != mode {
                        return fail(format!(
                            "action {action_id}: mixes rotation and rotation_euler_degrees on bone {rig_id}/{bone_name}"
                        ));
                    }
                }
            }
            if channel.keys.len() > MAX_KEYS_PER_CHANNEL {
                return fail(format!(
                    "action {action_id}: channel {target_ptr} exceeds {MAX_KEYS_PER_CHANNEL} keys"
                ));
            }
            let mut prev_time: Option<f64> = None;
            for key in &channel.keys {
                if !key.time.is_finite() || !key.value.is_finite() {
                    return fail(format!(
                        "action {action_id}: channel {target_ptr} has non-finite key"
                    ));
                }
                if let Some(prev) = prev_time {
                    if key.time <= prev {
                        return fail(format!(
                            "action {action_id}: channel {target_ptr} keys must be strictly ascending by time"
                        ));
                    }
                }
                prev_time = Some(key.time);
                for handle in [key.in_tangent, key.out_tangent].into_iter().flatten() {
                    if !handle[0].is_finite() || !handle[1].is_finite() {
                        return fail(format!(
                            "action {action_id}: channel {target_ptr} has non-finite tangent"
                        ));
                    }
                }
            }
        }
        for ev in &action.events {
            if ev.name.trim().is_empty()
                || !ev.from.is_finite()
                || !ev.to.is_finite()
                || ev.from > ev.to
            {
                return fail(format!(
                    "action {action_id}: invalid event interval '{}'",
                    ev.name
                ));
            }
        }
    }
    for (target_ptr, driver) in &scene.drivers {
        let target = resolve_target(scene, "", target_ptr)?;
        if target.pointer() != *target_ptr {
            return fail(format!("driver: non-canonical target {target_ptr}"));
        }
        if driver.expression.chars().count() > MAX_EXPRESSION_CHARS {
            return fail(format!(
                "driver {target_ptr}: expression exceeds {MAX_EXPRESSION_CHARS} characters"
            ));
        }
        for (var_name, var_ptr) in &driver.variables {
            if !valid_var_name(var_name) {
                return fail(format!(
                    "driver {target_ptr}: invalid variable name {}",
                    quoted(var_name)
                ));
            }
            let var_target = resolve_target(scene, "", var_ptr)?;
            if var_target.pointer() != *var_ptr {
                return fail(format!(
                    "driver {target_ptr}: variable {var_name} has non-canonical target {var_ptr}"
                ));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TargetKind {
    Entity,
    Material,
    Mesh,
}

fn ref_slice<'a>(ptr: &'a str, target: &PropertyTarget) -> Option<(TargetKind, &'a str)> {
    let (kind, prefix) = if target.entity_id().is_some() {
        (TargetKind::Entity, "/entities/")
    } else if target.material_id().is_some() {
        (TargetKind::Material, "/materials/")
    } else if target.mesh_id().is_some() {
        (TargetKind::Mesh, "/shape_keys/")
    } else {
        return None;
    };
    let rest = ptr.strip_prefix(prefix)?;
    Some((kind, rest.split('/').next()?))
}

/// Visits every entity, material or mesh referenced by actions and drivers.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    mut visit: impl FnMut(crate::references::Referrer<'a>, crate::references::Named, &'a str),
) {
    use crate::references::{Named, Referrer};
    let mut emit = |referrer: Referrer<'a>, ptr: &'a str| {
        if let Some(target) = parse_target(ptr) {
            if let Some((kind, slice)) = ref_slice(ptr, &target) {
                let named = match kind {
                    TargetKind::Entity => Named::Entity,
                    TargetKind::Material => Named::Material,
                    TargetKind::Mesh => Named::Mesh,
                };
                visit(referrer, named, slice);
            }
        }
    };
    for (action_id, action) in &scene.actions {
        let mut seen = BTreeSet::new();
        for target_ptr in action.channels.keys() {
            if let Some(target) = parse_target(target_ptr) {
                if let Some((kind, slice)) = ref_slice(target_ptr, &target) {
                    if seen.insert((kind, slice)) {
                        emit(Referrer::Action(action_id), target_ptr);
                    }
                }
            }
        }
    }
    for (driver_ptr, driver) in &scene.drivers {
        emit(Referrer::Driver(driver_ptr), driver_ptr);
        for var_ptr in driver.variables.values() {
            emit(Referrer::Driver(driver_ptr), var_ptr);
        }
    }
}

fn remap_pointer(pointer: &str, renames: &BTreeMap<String, String>, kind: TargetKind) -> String {
    let Some(target) = parse_target(pointer) else {
        return pointer.to_owned();
    };
    match kind {
        TargetKind::Entity => {
            if let Some(id) = target.entity_id() {
                if let Some(new_id) = renames.get(id) {
                    return target.with_entity_id(new_id).pointer();
                }
            }
        }
        TargetKind::Material => {
            if let Some(id) = target.material_id() {
                if let Some(new_id) = renames.get(id) {
                    return target.with_material_id(new_id).pointer();
                }
            }
        }
        TargetKind::Mesh => {
            if let Some(id) = target.mesh_id() {
                if let Some(new_id) = renames.get(id) {
                    return target.with_mesh_id(new_id).pointer();
                }
            }
        }
    }
    pointer.to_owned()
}

fn rename_targets(scene: &mut Scene, renames: &BTreeMap<String, String>, kind: TargetKind) {
    for action in scene.actions.values_mut() {
        let old = std::mem::take(&mut action.channels);
        for (ptr, channel) in old {
            action
                .channels
                .insert(remap_pointer(&ptr, renames, kind), channel);
        }
    }
    let old_drivers = std::mem::take(&mut scene.drivers);
    for (ptr, mut driver) in old_drivers {
        for var_ptr in driver.variables.values_mut() {
            *var_ptr = remap_pointer(var_ptr, renames, kind);
        }
        scene
            .drivers
            .insert(remap_pointer(&ptr, renames, kind), driver);
    }
}

/// Updates all action channel targets and driver pointers after entity ID renames.
pub(crate) fn rename_entity_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    rename_targets(scene, renames, TargetKind::Entity);
}

/// Updates all action channel targets and driver pointers after material ID renames.
pub(crate) fn rename_material_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    rename_targets(scene, renames, TargetKind::Material);
}

/// Updates all action channel targets and driver pointers after mesh asset ID renames.
pub(crate) fn rename_mesh_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    rename_targets(scene, renames, TargetKind::Mesh);
}

/// Copies action channels and drivers targeting duplicated entities onto the new entity IDs.
pub(crate) fn duplicate_entity_targets(scene: &mut Scene, copies: &BTreeMap<String, String>) {
    for action in scene.actions.values_mut() {
        let additions: Vec<(String, Channel)> = action
            .channels
            .iter()
            .filter_map(|(ptr, channel)| {
                let target = parse_target(ptr)?;
                let old_id = target.entity_id()?;
                let new_id = copies.get(old_id)?;
                Some((target.with_entity_id(new_id).pointer(), channel.clone()))
            })
            .collect();
        for (new_ptr, channel) in additions {
            action.channels.insert(new_ptr, channel);
        }
    }
    let additions: Vec<(String, Driver)> = scene
        .drivers
        .iter()
        .filter_map(|(ptr, driver)| {
            let target = parse_target(ptr)?;
            let old_id = target.entity_id()?;
            let new_id = copies.get(old_id)?;
            let mut new_driver = driver.clone();
            for var_ptr in new_driver.variables.values_mut() {
                *var_ptr = remap_pointer(var_ptr, copies, TargetKind::Entity);
            }
            Some((target.with_entity_id(new_id).pointer(), new_driver))
        })
        .collect();
    for (new_ptr, driver) in additions {
        scene.drivers.insert(new_ptr, driver);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Entity, Material, Transform};

    #[test]
    fn parse_and_roundtrip_all_supported_targets() {
        let pointers = [
            "/entities/cube/translation/0",
            "/entities/cube/scale/2",
            "/entities/cube/rotation/3",
            "/entities/cube/rotation_euler_degrees/1",
            "/entities/sun/intensity",
            "/entities/sun/color/2",
            "/entities/cam/fov_y_radians",
            "/entities/cam/orthographic_scale",
            "/entities/cam/near",
            "/entities/cam/far",
            "/materials/mat/base_color/3",
            "/materials/mat/roughness",
            "/materials/mat/metallic",
        ];
        for ptr in pointers {
            let parsed = parse_target(ptr).unwrap_or_else(|| panic!("failed to parse {ptr}"));
            assert_eq!(parsed.pointer(), ptr);
        }
        for bad in [
            "",
            "entities/cube/translation/0",
            "/entities/cube/translation/3",
            "/entities/cube/translation/00",
            "/entities/cube/rotation/4",
            "/entities/bad id/translation/0",
            "/materials/mat/base_color/4",
            "/entities/cube/unknown",
        ] {
            assert!(parse_target(bad).is_none(), "expected None for {bad}");
        }
    }

    #[test]
    fn read_target_values_and_euler_roundtrip() {
        let mut scene = Scene::default();
        scene.entities.insert(
            "cube".into(),
            Entity {
                name: "cube".into(),
                parent: None,
                transform: Transform {
                    translation: [1.0, 2.0, 3.0],
                    rotation: TransformRotation::Authored(RotationAngles::Euler {
                        angles: [0.1, 0.2, 0.3],
                        order: EulerOrder::Xyz,
                    }),
                    scale: [2.0, 3.0, 4.0],
                    ..Transform::default()
                },
                content: EntityKind::Empty,
            },
        );
        scene.entities.insert(
            "cam".into(),
            Entity {
                name: "cam".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Camera {
                    vertical_fov_degrees: 60.0,
                    near: 0.2,
                    far: 500.0,
                },
            },
        );
        scene.entities.insert(
            "sun".into(),
            Entity {
                name: "sun".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Light {
                    color: [1.0, 0.5, 0.25],
                    intensity: 75.0,
                },
            },
        );
        scene.materials.insert(
            "mat".into(),
            Material {
                base_color: [0.2, 0.4, 0.6, 0.8],
                roughness: 0.3,
                metallic: 0.9,
            },
        );
        let check = |ptr: &str, expected: f64| {
            let t = resolve_target(&scene, "", ptr).unwrap();
            let v = read_target_value(&scene, "", &t).unwrap();
            assert!(
                (v - expected).abs() < 1e-12,
                "{ptr}: got {v}, want {expected}"
            );
        };
        check("/entities/cube/translation/1", 2.0);
        check("/entities/cube/scale/2", 4.0);
        check(
            "/entities/cube/rotation_euler_degrees/1",
            0.2 * 180.0 / std::f64::consts::PI,
        );
        check("/entities/sun/intensity", 75.0);
        check("/entities/sun/color/2", 0.25);
        check(
            "/entities/cam/fov_y_radians",
            60.0 * std::f64::consts::PI / 180.0,
        );
        check("/entities/cam/orthographic_scale", 1.0);
        check("/entities/cam/near", 0.2);
        check("/entities/cam/far", 500.0);
        check("/materials/mat/base_color/3", 0.8);
        check("/materials/mat/roughness", 0.3);
        check("/materials/mat/metallic", 0.9);
        assert!(resolve_target(&scene, "", "/entities/cube/intensity").is_err());
        assert!(resolve_target(&scene, "", "/entities/cube/near").is_err());
        assert!(resolve_target(&scene, "", "/materials/missing/roughness").is_err());
    }

    #[test]
    fn remap_duplicate_validate_and_euler_branches() {
        use crate::scene::{Entity, Material, Transform};
        use crate::transforms::Channels;

        let mut scene = Scene::default();
        for id in ["e1", "e2"] {
            scene.entities.insert(
                id.into(),
                Entity {
                    name: id.into(),
                    parent: None,
                    transform: Transform {
                        rotation: TransformRotation::Authored(RotationAngles::Channels {
                            channels: Channels {
                                mode: RotationMode::Xyz,
                                euler: [0.0, 0.25, 0.0],
                                quaternion_wxyz: [1.0, 0.0, 0.0, 0.0],
                                axis_angle: [0.0, 1.0, 0.0, 0.0],
                            },
                        }),
                        ..Transform::default()
                    },
                    content: EntityKind::Light {
                        color: [1.0, 1.0, 1.0],
                        intensity: 10.0,
                    },
                },
            );
        }
        scene.entities.insert(
            "cam".into(),
            Entity {
                name: "cam".into(),
                parent: None,
                transform: Transform {
                    rotation: TransformRotation::Quaternion([
                        0.0,
                        0.7071067811865475,
                        0.0,
                        std::f64::consts::FRAC_1_SQRT_2,
                    ]),
                    ..Transform::default()
                },
                content: EntityKind::Camera {
                    vertical_fov_degrees: 50.0,
                    near: 0.1,
                    far: 100.0,
                },
            },
        );
        scene.materials.insert(
            "m1".into(),
            Material {
                base_color: [1.0, 0.0, 0.0, 1.0],
                roughness: 0.5,
                metallic: 0.0,
            },
        );
        // Exercise Channels XYZ and quaternion-to-Euler (including gimbal lock).
        let t_e = resolve_target(&scene, "", "/entities/e1/rotation_euler_degrees/1").unwrap();
        assert!(
            (read_target_value(&scene, "", &t_e).unwrap() - 0.25 * 180.0 / std::f64::consts::PI)
                .abs()
                < 1e-12
        );
        let t_gimbal =
            resolve_target(&scene, "", "/entities/cam/rotation_euler_degrees/1").unwrap();
        assert!((read_target_value(&scene, "", &t_gimbal).unwrap() - 90.0).abs() < 1e-6);

        // Exercise entity_id / material_id / with_entity_id / with_material_id across all variants.
        for ptr in [
            "/entities/e1/translation/0",
            "/entities/e1/scale/1",
            "/entities/e1/rotation/2",
            "/entities/e1/rotation_euler_degrees/0",
            "/entities/e1/intensity",
            "/entities/e1/color/1",
            "/entities/cam/fov_y_radians",
            "/entities/cam/orthographic_scale",
            "/entities/cam/near",
            "/entities/cam/far",
        ] {
            let t = parse_target(ptr).unwrap();
            assert!(t.entity_id().is_some());
            assert!(t.material_id().is_none());
            assert_eq!(t.with_entity_id("x").entity_id(), Some("x"));
            assert_eq!(t.with_material_id("m").pointer(), ptr);
        }
        for ptr in [
            "/materials/m1/base_color/0",
            "/materials/m1/roughness",
            "/materials/m1/metallic",
        ] {
            let t = parse_target(ptr).unwrap();
            assert!(t.material_id().is_some());
            assert!(t.entity_id().is_none());
            assert_eq!(t.with_material_id("m2").material_id(), Some("m2"));
            assert_eq!(t.with_entity_id("x").pointer(), ptr);
        }

        // Exercise missing-target error branches for camera & light.
        for missing in [
            "/entities/missing/translation/0",
            "/entities/missing/scale/0",
            "/entities/missing/rotation/0",
            "/entities/missing/rotation_euler_degrees/0",
            "/entities/missing/intensity",
            "/entities/missing/color/0",
            "/entities/missing/fov_y_radians",
            "/entities/missing/orthographic_scale",
            "/entities/missing/near",
            "/entities/missing/far",
            "/entities/cam/color/0",
            "/entities/e1/fov_y_radians",
            "/entities/e1/orthographic_scale",
            "/entities/e1/far",
            "/materials/missing/base_color/0",
            "/materials/missing/metallic",
        ] {
            assert_eq!(
                resolve_target(&scene, "", missing).unwrap_err().code,
                Code::AnimTargetNotFound,
                "{missing}"
            );
        }

        // Valid action & driver exercising rename, duplicate, visit_references and validate.
        let kf = |time: f64, value: f64| Keyframe {
            time,
            value,
            interpolation: Interpolation::Linear,
            in_tangent: None,
            out_tangent: None,
        };
        scene.actions.insert(
            "act".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                events: Vec::new(),
                channels: BTreeMap::from([
                    (
                        "/entities/e1/translation/0".into(),
                        Channel {
                            extrapolation: Extrapolation::Hold,
                            keys: vec![kf(0.0, 0.0), kf(1.0, 1.0)],
                        },
                    ),
                    (
                        "/materials/m1/roughness".into(),
                        Channel {
                            extrapolation: Extrapolation::Hold,
                            keys: vec![kf(0.0, 0.2)],
                        },
                    ),
                ]),
            },
        );
        scene.drivers.insert(
            "/entities/e2/translation/0".into(),
            Driver {
                expression: "a + m".into(),
                variables: BTreeMap::from([
                    ("a".into(), "/entities/e1/translation/0".into()),
                    ("m".into(), "/materials/m1/roughness".into()),
                ]),
            },
        );
        scene.drivers.insert(
            "/materials/m1/metallic".into(),
            Driver {
                expression: "0.5".into(),
                variables: BTreeMap::new(),
            },
        );
        validate(&scene).unwrap();
        let mut refs = Vec::new();
        visit_references(&scene, |r, _, name| {
            refs.push((r.to_string(), name.to_owned()))
        });
        assert!(refs.iter().any(|(_, n)| n == "m1"));
        assert!(refs.iter().any(|(_, n)| n == "e1"));
        assert_eq!(
            remap_pointer("/bad", &BTreeMap::new(), TargetKind::Entity),
            "/bad"
        );

        // Rig bone targets, rotation mode conflicts, and read_target_value.
        scene.rigs.insert(
            "hero".into(),
            crate::motion::RigData {
                bones: BTreeMap::from([(
                    "shin.L".into(),
                    crate::motion::Bone {
                        parent: None,
                        head: [0.0, 0.0, 0.0],
                        tail: [0.0, 0.0, 0.5],
                        roll: 0.0,
                    },
                )]),
                pose: BTreeMap::new(),
            },
        );
        for (ptr, expected) in [
            ("/rigs/hero/bones/shin.L/translation/1", 0.0),
            ("/rigs/hero/bones/shin.L/scale/2", 1.0),
            ("/rigs/hero/bones/shin.L/rotation/3", 1.0),
            ("/rigs/hero/bones/shin.L/rotation_euler_degrees/0", 0.0),
        ] {
            let t = resolve_target(&scene, "", ptr).unwrap();
            assert_eq!(t.pointer(), ptr);
            assert!((read_target_value(&scene, "", &t).unwrap() - expected).abs() < 1e-12);
        }
        let euler = parse_target("/rigs/hero/bones/shin.L/rotation_euler_degrees/0").unwrap();
        assert_eq!(
            check_rotation_mode_conflict(
                "walk",
                ["/rigs/hero/bones/shin.L/rotation/3"],
                &euler,
                "/target"
            )
            .unwrap_err()
            .code,
            Code::AnimRotationModeConflict
        );
        assert_eq!(
            resolve_target(&scene, "", "/rigs/hero/bones/missing/translation/0")
                .unwrap_err()
                .code,
            Code::AnimTargetNotFound
        );
        for missing_ptr in [
            "/rigs/hero/bones/missing/scale/0",
            "/rigs/hero/bones/missing/rotation/3",
            "/rigs/hero/bones/missing/rotation_euler_degrees/0",
        ] {
            assert_eq!(
                resolve_target(&scene, "", missing_ptr).unwrap_err().code,
                Code::AnimTargetNotFound
            );
        }
        assert_eq!(
            resolve_target(&scene, "", "/rigs/missing/bones/shin.L/scale/0")
                .unwrap_err()
                .code,
            Code::AnimTargetNotFound
        );
        assert_eq!(
            resolve_target(&scene, "", "/constraints/missing/influence")
                .unwrap_err()
                .code,
            Code::AnimTargetNotFound
        );
        let ent_euler = parse_target("/entities/e1/rotation_euler_degrees/0").unwrap();
        assert_eq!(
            check_rotation_mode_conflict(
                "walk",
                ["/entities/e1/rotation/3"],
                &ent_euler,
                "/target"
            )
            .unwrap_err()
            .code,
            Code::AnimRotationModeConflict
        );
        let mut ent_mix_bone = scene.clone();
        ent_mix_bone.actions.insert(
            "mix_ent".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                events: Vec::new(),
                channels: BTreeMap::from([
                    ("/entities/e1/rotation/3".into(), Channel::default()),
                    (
                        "/entities/e1/rotation_euler_degrees/0".into(),
                        Channel::default(),
                    ),
                ]),
            },
        );
        assert!(validate(&ent_mix_bone).is_err());
        let ent = parse_target("/entities/e1/translation/0").unwrap();
        assert_eq!(ent.with_mesh_id("other"), ent);
        assert!(ent.rig_bone_rotation_mode().is_none());

        // Validate rejects mixed quaternion/Euler rotation modes on the same rig bone.
        let mut mixed_bone = scene.clone();
        mixed_bone.actions.insert(
            "mixed_bone".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                events: Vec::new(),
                channels: BTreeMap::from([
                    (
                        "/rigs/hero/bones/shin.L/rotation/3".into(),
                        Channel::default(),
                    ),
                    (
                        "/rigs/hero/bones/shin.L/rotation_euler_degrees/0".into(),
                        Channel::default(),
                    ),
                ]),
            },
        );
        assert!(validate(&mixed_bone).is_err());

        // Validate rejects non-canonical driver target and variable target.
        let mut bad_drv = scene.clone();
        bad_drv.drivers.insert(
            "/entities/e1/translation/0".into(),
            Driver {
                expression: "1.0".into(),
                variables: BTreeMap::from([("v".into(), "/bad".into())]),
            },
        );
        assert!(validate(&bad_drv).is_err());

        // Duplicate entity targets.
        scene
            .entities
            .insert("e1_copy".into(), scene.entities["e1"].clone());
        scene
            .entities
            .insert("e2_copy".into(), scene.entities["e2"].clone());
        duplicate_entity_targets(
            &mut scene,
            &BTreeMap::from([
                ("e1".into(), "e1_copy".into()),
                ("e2".into(), "e2_copy".into()),
            ]),
        );
        assert!(
            scene.actions["act"]
                .channels
                .contains_key("/entities/e1_copy/translation/0")
        );
        assert!(
            scene
                .drivers
                .contains_key("/entities/e2_copy/translation/0")
        );

        // Rename material & entity targets.
        let m_old = scene.materials.remove("m1").unwrap();
        scene.materials.insert("m2".into(), m_old);
        rename_material_targets(&mut scene, &BTreeMap::from([("m1".into(), "m2".into())]));
        assert!(
            scene.actions["act"]
                .channels
                .contains_key("/materials/m2/roughness")
        );
        assert!(scene.drivers.contains_key("/materials/m2/metallic"));
        let e_old = scene.entities.remove("e1").unwrap();
        scene.entities.insert("e1_new".into(), e_old);
        rename_entity_targets(
            &mut scene,
            &BTreeMap::from([("e1".into(), "e1_new".into())]),
        );
        assert!(
            scene.actions["act"]
                .channels
                .contains_key("/entities/e1_new/translation/0")
        );
        validate(&scene).unwrap();

        // Exercise validate() failure branches.
        let mut bad = scene.clone();
        bad.actions.insert(
            "bad id".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                events: Vec::new(),
                channels: BTreeMap::new(),
            },
        );
        assert!(validate(&bad).is_err());

        let mut bad = scene.clone();
        bad.actions.get_mut("act").unwrap().fps = 300.0;
        assert!(validate(&bad).is_err());

        let mut bad = scene.clone();
        bad.actions.get_mut("act").unwrap().start = 2.0;
        assert!(validate(&bad).is_err());

        let mut bad = scene.clone();
        bad.actions
            .get_mut("act")
            .unwrap()
            .channels
            .insert("/entities/e1_new/rotation/3".into(), Channel::default());
        bad.actions.get_mut("act").unwrap().channels.insert(
            "/entities/e1_new/rotation_euler_degrees/0".into(),
            Channel::default(),
        );
        assert!(validate(&bad).is_err());

        let mut bad = scene.clone();
        bad.actions
            .get_mut("act")
            .unwrap()
            .channels
            .get_mut("/entities/e1_new/translation/0")
            .unwrap()
            .keys = vec![kf(1.0, 0.0), kf(0.5, 1.0)];
        assert!(validate(&bad).is_err());

        let mut bad = scene.clone();
        bad.actions
            .get_mut("act")
            .unwrap()
            .channels
            .get_mut("/entities/e1_new/translation/0")
            .unwrap()
            .keys = vec![kf(f64::NAN, 0.0)];
        assert!(validate(&bad).is_err());

        let mut bad = scene.clone();
        bad.actions
            .get_mut("act")
            .unwrap()
            .channels
            .get_mut("/entities/e1_new/translation/0")
            .unwrap()
            .keys = vec![Keyframe {
            time: 0.0,
            value: 0.0,
            interpolation: Interpolation::Bezier,
            in_tangent: Some([f64::NAN, 0.0]),
            out_tangent: None,
        }];
        assert!(validate(&bad).is_err());

        let mut bad = scene.clone();
        bad.drivers.insert(
            "/entities/e2/translation/1".into(),
            Driver {
                expression: "a".repeat(MAX_EXPRESSION_CHARS + 1),
                variables: BTreeMap::new(),
            },
        );
        assert!(validate(&bad).is_err());

        for bad_var in ["", "123bad", "a/b", "a+b"] {
            let mut bad = scene.clone();
            bad.drivers.insert(
                "/entities/e2/translation/1".into(),
                Driver {
                    expression: "1".into(),
                    variables: BTreeMap::from([(
                        bad_var.into(),
                        "/entities/e1_new/translation/0".into(),
                    )]),
                },
            );
            assert!(
                validate(&bad).is_err(),
                "expected validate err for driver var {bad_var:?}"
            );
        }
    }
}
