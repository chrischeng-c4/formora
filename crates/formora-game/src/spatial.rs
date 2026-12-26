//! Coordinate adapter and deterministic spatial runtime for characters, doors,
//! triggers, cameras (follow + first-person), melee strikes, and line-of-sight queries.
//!
//! # Coordinate Convention (`f32` planar <-> `f64` world)
//! - World space is right-handed **Z-up** in metres (`f64`): `[X, Y, Z]`.
//! - Planar space in [`crate::planar`] and [`crate::strike`] is **`f32` `(x, along)`**:
//!   - `planar[0]` (`x`) maps to world **`X`**.
//!   - `planar[1]` (`along`) maps to world **`Y`**.
//!   - Planar `angle` (CCW radians) maps to yaw around **`+Z`** (`0` faces `+X`).
//!   - Planar `height` extends along **`+Z`** from `0.0` to `height`.
//! - Narrowing `f64 -> f32` uses `as f32`; widening `f32 -> f64` uses `as f64` with
//!   `-0.0` normalized to `0.0`. World `Z` is never altered by planar `slide`/`clip`.
use crate::occluders::Occluders;
use crate::planar::{self, Barrier, Hinge};
use crate::replay::InputEvent;
use crate::runtime::EntityRuntimeState;
use crate::strike::{ArcStrike, Target};
use formora_core::error::{Code, Error};
use formora_core::game::{
    CameraMode, CameraRigComponent, CharacterComponent, InputMap, MeleeComponent, TriggerComponent,
    TriggerShape, normalize_f64,
};
use formora_core::operation::Result;
use formora_core::scene::{Door, EntityKind, Geometry, Scene};
use formora_core::transforms::{decompose, world_matrices_validated};
use formora_mesh::surfaces::Surfaces;
use glam::{DMat4, DQuat, DVec3};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

const FLOOR_EPSILON: f64 = 1e-6;
const DEG_TO_RAD: f64 = std::f64::consts::PI / 180.0;
const RAD_TO_DEG: f64 = 180.0 / std::f64::consts::PI;

/// Built-in engine input actions that remain valid even when `game.input_map` is defined.
pub const LEGACY_INPUT_ACTIONS: [&str; 6] = [
    "set_velocity",
    "add_velocity",
    "set_variable",
    "add_variable",
    "emit_event",
    "ui.press",
];

/// Converts world `[X, Y, Z]` (`f64`) to planar `[x, along]` (`f32`).
#[inline]
pub fn world_xy_to_planar(pos: [f64; 3]) -> [f32; 2] {
    [pos[0] as f32, pos[1] as f32]
}

/// Converts planar `[x, along]` (`f32`) back to world `[X, Y]` (`f64`), normalizing `-0.0`.
#[inline]
pub fn planar_to_world_xy(p: [f32; 2]) -> [f64; 2] {
    [
        normalize_f64(f64::from(p[0])),
        normalize_f64(f64::from(p[1])),
    ]
}

/// Extracts yaw angle in radians around `+Z` from a unit quaternion `[x, y, z, w]`.
pub fn yaw_from_quat(q: [f64; 4]) -> f64 {
    let [x, y, z, w] = q;
    let siny_cosp = 2.0 * (w * z + x * y);
    let cosy_cosp = 1.0 - 2.0 * (y * y + z * z);
    normalize_f64(libm::atan2(siny_cosp, cosy_cosp))
}

/// Wraps an angle in radians into `(-PI, PI]`.
pub fn normalize_angle_rad(mut angle: f64) -> f64 {
    let tau = 2.0 * std::f64::consts::PI;
    while angle > std::f64::consts::PI {
        angle -= tau;
    }
    while angle <= -std::f64::consts::PI {
        angle += tau;
    }
    normalize_f64(angle)
}

/// Wraps an angle in degrees into `(-180.0, 180.0]`.
pub fn normalize_angle_deg(mut deg: f64) -> f64 {
    while deg > 180.0 {
        deg -= 360.0;
    }
    while deg <= -180.0 {
        deg += 360.0;
    }
    normalize_f64(deg)
}

/// Builds a right-handed Z-up unit quaternion `[x, y, z, w]` from yaw and pitch in degrees.
/// At `yaw = 0, pitch = 0`, forward faces `+X` and up is `+Z`.
pub fn quat_from_yaw_pitch(yaw_deg: f64, pitch_deg: f64) -> [f64; 4] {
    let hy = 0.5 * yaw_deg * DEG_TO_RAD;
    let hp = 0.5 * pitch_deg * DEG_TO_RAD;
    let (sy, cy) = libm::sincos(hy);
    let (sp, cp) = libm::sincos(hp);
    // Compose yaw around +Z with pitch around local +Y (positive pitch looks upward toward +Z).
    let q = DQuat::from_xyzw(-sy * sp, cy * sp, sy * cp, cy * cp).normalize();
    q.to_array().map(normalize_f64)
}

/// Computes a deterministic look-at orientation quaternion `[x, y, z, w]` (Z-up, `+X` forward).
pub fn look_at_quat(eye: [f64; 3], target: [f64; 3]) -> [f64; 4] {
    let dx = target[0] - eye[0];
    let dy = target[1] - eye[1];
    let dz = target[2] - eye[2];
    let horiz = libm::sqrt(dx * dx + dy * dy);
    if horiz <= 1e-12 && dz.abs() <= 1e-12 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let yaw_deg = libm::atan2(dy, dx) * RAD_TO_DEG;
    let pitch_deg = libm::atan2(dz, horiz) * RAD_TO_DEG;
    quat_from_yaw_pitch(yaw_deg, pitch_deg)
}

/// Validates ordered input events against an optional [`InputMap`].
/// When `input_map` is `None`, legacy actions remain accepted for #175/#176 compatibility.
pub fn validate_input_events(
    input_map: Option<&InputMap>,
    events: &[InputEvent],
    path: &str,
) -> Result<()> {
    let Some(map) = input_map else {
        return Ok(());
    };
    for (idx, event) in events.iter().enumerate() {
        if LEGACY_INPUT_ACTIONS.contains(&event.action.as_str()) {
            continue;
        }
        if !map.contains(&event.action) {
            return Err(Error::new(
                Code::InputUnknownAction,
                format!("{path}/events/{idx}/action"),
                format!("unknown input action {:?}", event.action),
            )
            .hint("define this action or axis with input.set_map"));
        }
        if let Some(raw) = &event.value {
            if let Some(num) = raw.as_f64() {
                if !num.is_finite() || !(-1.0..=1.0).contains(&num) {
                    return Err(Error::new(
                        Code::InputValueOutOfRange,
                        format!("{path}/events/{idx}/value"),
                        format!(
                            "input value {num} for {:?} is outside -1.0..=1.0",
                            event.action
                        ),
                    )
                    .hint("provide a value in -1.0..=1.0"));
                }
            } else if raw.as_bool().is_none() {
                return Err(Error::new(
                    Code::InputValueOutOfRange,
                    format!("{path}/events/{idx}/value"),
                    format!(
                        "input value for {:?} must be a number in -1.0..=1.0 or a boolean",
                        event.action
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Extracts a normalized numeric input value in `-1.0..=1.0`.
pub fn input_event_scalar(event: &InputEvent) -> f64 {
    match &event.value {
        None => 1.0,
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) => 0.0,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(_) => 0.0,
    }
}

/// Static obstacle metadata extracted from `Scene` entities.
#[derive(Debug, Clone)]
struct StaticObstacle {
    entity_id: String,
    half_extents: [f64; 2],
    xy_center_offset: [f64; 2],
    z_half: f64,
    z_center_offset: f64,
}

/// Runtime state for a hinged door driven by [`planar::Hinge::panel`].
#[derive(Debug, Clone)]
pub struct DoorRuntime {
    pub door_id: String,
    pub entity_id: String,
    pub hinge: Hinge,
    pub closed_rotation: [f64; 4],
    pub open_rotation: [f64; 4],
    pub duration_seconds: f64,
    pub openness: f64,
    pub target_open: bool,
}

impl DoorRuntime {
    fn from_scene_door(
        door_id: &str,
        door: &Door,
        pos: [f64; 3],
        size: [f64; 3],
        scale: [f64; 3],
    ) -> Self {
        let sx = (size[0] * scale[0]).abs();
        let sy = (size[1] * scale[1]).abs();
        let sz = (size[2] * scale[2]).abs();
        let (length, thickness, closed_axis_offset) = if sx >= sy {
            (sx, sy, 0.0)
        } else {
            (sy, sx, std::f64::consts::FRAC_PI_2)
        };
        let closed_yaw = yaw_from_quat(door.closed_rotation) + closed_axis_offset;
        let open_yaw = yaw_from_quat(door.open_rotation) + closed_axis_offset;
        let swing = normalize_angle_rad(open_yaw - closed_yaw);
        let (sin, cos) = libm::sincos(closed_yaw);
        let half_len = length * 0.5;
        let pivot = [
            (pos[0] - cos * half_len) as f32,
            (pos[1] - sin * half_len) as f32,
        ];
        let top_z = (pos[2] + sz * 0.5).max(0.0);
        Self {
            door_id: door_id.to_owned(),
            entity_id: door.entity.clone(),
            hinge: Hinge {
                pivot,
                length: length as f32,
                thickness: thickness as f32,
                height: top_z as f32,
                closed: closed_yaw as f32,
                swing: swing as f32,
            },
            closed_rotation: door.closed_rotation,
            open_rotation: door.open_rotation,
            duration_seconds: door.duration_seconds,
            openness: door.progress.clamp(0.0, 1.0),
            target_open: door.target_open,
        }
    }

    pub fn step(&mut self, dt: f64) {
        let target = if self.target_open { 1.0 } else { 0.0 };
        if self.duration_seconds <= 0.0 {
            self.openness = target;
            return;
        }
        let step = dt / self.duration_seconds;
        if self.openness < target {
            self.openness = (self.openness + step).min(target);
        } else if self.openness > target {
            self.openness = (self.openness - step).max(target);
        }
    }

    pub fn current_rotation(&self) -> [f64; 4] {
        let a = DQuat::from_xyzw(
            self.closed_rotation[0],
            self.closed_rotation[1],
            self.closed_rotation[2],
            self.closed_rotation[3],
        )
        .normalize();
        let mut b = DQuat::from_xyzw(
            self.open_rotation[0],
            self.open_rotation[1],
            self.open_rotation[2],
            self.open_rotation[3],
        )
        .normalize();
        if a.dot(b) < 0.0 {
            b = -b;
        }
        let q = a.slerp(b, self.openness).normalize();
        q.to_array().map(normalize_f64)
    }

    pub fn panel(&self) -> Barrier {
        self.hinge.panel(self.openness as f32)
    }
}

/// Runtime state for a camera rig (`follow` or `first_person`).
#[derive(Debug, Clone)]
pub struct CameraRigRuntime {
    pub camera_id: String,
    pub spec: CameraRigComponent,
    pub yaw_degrees: f64,
    pub pitch_degrees: f64,
}

impl CameraRigRuntime {
    fn new(camera_id: String, spec: CameraRigComponent) -> Self {
        let pitch = spec
            .pitch_degrees
            .clamp(spec.pitch_min_degrees, spec.pitch_max_degrees);
        Self {
            camera_id,
            yaw_degrees: normalize_angle_deg(spec.yaw_degrees),
            pitch_degrees: normalize_f64(pitch),
            spec,
        }
    }

    pub fn snapshot(&self, entity: Option<&EntityRuntimeState>) -> Value {
        let (pos, rot) = entity.map_or(([0.0; 3], [0.0, 0.0, 0.0, 1.0]), |e| {
            (e.position, e.rotation)
        });
        json!({
            "mode": self.spec.mode,
            "target": self.spec.target,
            "position": pos,
            "rotation": rot,
            "yaw_degrees": normalize_f64(self.yaw_degrees),
            "pitch_degrees": normalize_f64(self.pitch_degrees),
        })
    }
}

/// Emitted spatial event queued into the FIFO event system.
#[derive(Debug, Clone)]
pub struct PendingSpatialEvent {
    pub name: String,
    pub entity: Option<String>,
    pub payload: Value,
}

/// Deterministic spatial runtime state for characters, doors, triggers, cameras, melee, and input map.
#[derive(Debug, Clone)]
pub struct SpatialRuntime {
    pub input_map: Option<InputMap>,
    pub axis_values: BTreeMap<String, f64>,
    pub characters: BTreeMap<String, CharacterComponent>,
    pub melee: BTreeMap<String, MeleeComponent>,
    pub triggers: BTreeMap<String, TriggerComponent>,
    pub cameras: BTreeMap<String, CameraRigRuntime>,
    pub doors: BTreeMap<String, DoorRuntime>,
    obstacles: Vec<StaticObstacle>,
    trigger_inside: BTreeMap<(String, String), bool>,
    ever_moved: BTreeSet<String>,
    dynamic_entities: BTreeSet<String>,
    pending_attacks: Vec<String>,
    entity_scales: BTreeMap<String, [f64; 3]>,
    active: bool,
}

impl SpatialRuntime {
    /// Initializes spatial state from `scene` and validates that no character starts overlapping an obstacle.
    pub fn from_scene(
        scene: &Scene,
        entities: &BTreeMap<String, EntityRuntimeState>,
    ) -> Result<Self> {
        let world =
            world_matrices_validated(scene).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
        let mut characters = BTreeMap::new();
        let mut melee = BTreeMap::new();
        let mut triggers = BTreeMap::new();
        let mut cameras = BTreeMap::new();
        let mut dynamic_entities = BTreeSet::new();
        let mut entity_scales = BTreeMap::new();

        for (id, entity) in &scene.entities {
            let scale_hint = DVec3::from_array(entity.transform.scale)
                * DVec3::from_array(entity.transform.delta.scale);
            let (_, _, scale) = decompose(world[id], scale_hint);
            entity_scales.insert(id.clone(), scale.to_array());

            if let Some(comps) = scene.game.components.get(id) {
                if let Some(ch) = &comps.character {
                    characters.insert(id.clone(), ch.clone());
                    dynamic_entities.insert(id.clone());
                }
                if comps.velocity.is_some() {
                    dynamic_entities.insert(id.clone());
                }
                if let Some(m) = &comps.melee {
                    melee.insert(id.clone(), m.clone());
                }
                if let Some(tr) = &comps.trigger {
                    triggers.insert(id.clone(), tr.clone());
                }
                if let Some(rig) = &comps.camera_rig {
                    cameras.insert(id.clone(), CameraRigRuntime::new(id.clone(), rig.clone()));
                }
            }
        }

        let door_entity_ids: BTreeSet<String> =
            scene.doors.values().map(|d| d.entity.clone()).collect();
        let mut doors = BTreeMap::new();
        for (door_id, door) in &scene.doors {
            if let Some(ent) = scene.entities.get(&door.entity) {
                let size = match &ent.content {
                    EntityKind::Mesh {
                        geometry: Geometry::Cube { size },
                        ..
                    } => *size,
                    EntityKind::Mesh {
                        geometry: Geometry::Plane { size },
                        ..
                    } => [size[0], size[1], 0.0],
                    _ => continue,
                };
                let pos = entities.get(&door.entity).map_or([0.0; 3], |e| e.position);
                let scale = entity_scales
                    .get(&door.entity)
                    .copied()
                    .unwrap_or([1.0, 1.0, 1.0]);
                doors.insert(
                    door_id.clone(),
                    DoorRuntime::from_scene_door(door_id, door, pos, size, scale),
                );
            }
        }

        let mut obstacles = Vec::new();
        for (id, ent) in &scene.entities {
            if characters.contains_key(id)
                || triggers.contains_key(id)
                || door_entity_ids.contains(id)
            {
                continue;
            }
            let EntityKind::Mesh { geometry, .. } = &ent.content else {
                continue;
            };
            let scale = entity_scales.get(id).copied().unwrap_or([1.0, 1.0, 1.0]);
            match geometry {
                Geometry::Cube { size } => {
                    obstacles.push(StaticObstacle {
                        entity_id: id.clone(),
                        half_extents: [
                            (size[0] * scale[0]).abs() * 0.5,
                            (size[1] * scale[1]).abs() * 0.5,
                        ],
                        xy_center_offset: [0.0, 0.0],
                        z_half: (size[2] * scale[2]).abs() * 0.5,
                        z_center_offset: 0.0,
                    });
                }
                Geometry::Plane { size } => {
                    obstacles.push(StaticObstacle {
                        entity_id: id.clone(),
                        half_extents: [
                            (size[0] * scale[0]).abs() * 0.5,
                            (size[1] * scale[1]).abs() * 0.5,
                        ],
                        xy_center_offset: [0.0, 0.0],
                        z_half: 0.0,
                        z_center_offset: 0.0,
                    });
                }
                Geometry::Asset { .. } => {
                    let mut surfaces = Surfaces::new(scene);
                    if let Ok(tris) = surfaces.triangles(geometry) {
                        let mut min = DVec3::splat(f64::INFINITY);
                        let mut max = DVec3::splat(f64::NEG_INFINITY);
                        for tri in tris.iter() {
                            for p in tri.points {
                                let sp = p * DVec3::from_array(scale);
                                min = min.min(sp);
                                max = max.max(sp);
                            }
                        }
                        if min.is_finite() && max.is_finite() {
                            let half = (max - min) * 0.5;
                            let center = (min + max) * 0.5;
                            obstacles.push(StaticObstacle {
                                entity_id: id.clone(),
                                half_extents: [half.x, half.y],
                                xy_center_offset: [center.x, center.y],
                                z_half: half.z,
                                z_center_offset: center.z,
                            });
                        }
                    }
                }
            }
        }

        let input_map = scene.game.input_map.clone();
        let active = input_map.is_some()
            || !characters.is_empty()
            || !melee.is_empty()
            || !triggers.is_empty()
            || !cameras.is_empty()
            || !doors.is_empty();

        let mut rt = Self {
            input_map,
            axis_values: BTreeMap::new(),
            characters,
            melee,
            triggers,
            cameras,
            doors,
            obstacles,
            trigger_inside: BTreeMap::new(),
            ever_moved: BTreeSet::new(),
            dynamic_entities,
            pending_attacks: Vec::new(),
            entity_scales,
            active,
        };

        // Validate that no character starts overlapping an obstacle at tick 0.
        for (char_id, ch) in &rt.characters {
            let Some(state) = entities.get(char_id) else {
                continue;
            };
            let z_base = state.position[2];
            let z_top = z_base + ch.height;
            let barriers = rt.barriers_for_span(entities, char_id, z_base, z_top);
            let p = world_xy_to_planar(state.position);
            if !planar::free(&barriers, p, ch.radius as f32, ch.height as f32) {
                return Err(Error::new(
                    Code::CharacterStartBlocked,
                    "",
                    format!("character {char_id:?} starts overlapping a solid obstacle"),
                )
                .hint("move the character or obstacle so tick 0 has clearance"));
            }
        }

        // Seed initial trigger occupancy so tick 0 does not emit spurious enter events
        // for entities already starting inside a volume.
        for (trigger_id, trigger) in &rt.triggers {
            let Some(trig_state) = entities.get(trigger_id) else {
                continue;
            };
            for (other_id, other_state) in entities {
                if other_id == trigger_id || !rt.is_trigger_candidate(other_id, other_state) {
                    continue;
                }
                let inside = point_in_trigger(trigger, trig_state, other_state.position);
                rt.trigger_inside
                    .insert((trigger_id.clone(), other_id.clone()), inside);
            }
        }

        Ok(rt)
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn has_character(&self, entity_id: &str) -> bool {
        self.characters.contains_key(entity_id)
    }

    fn is_trigger_candidate(&self, entity_id: &str, state: &EntityRuntimeState) -> bool {
        self.dynamic_entities.contains(entity_id)
            || self.ever_moved.contains(entity_id)
            || state.linear_velocity != [0.0, 0.0, 0.0]
    }

    /// Builds height-filtered `planar::Barrier` list for the vertical span `[z_base, z_top]`.
    pub fn barriers_for_span(
        &self,
        entities: &BTreeMap<String, EntityRuntimeState>,
        exclude: &str,
        z_base: f64,
        z_top: f64,
    ) -> Vec<Barrier> {
        let mut out = Vec::with_capacity(self.obstacles.len() + self.doors.len());
        for obs in &self.obstacles {
            if obs.entity_id == exclude {
                continue;
            }
            let Some(state) = entities.get(&obs.entity_id) else {
                continue;
            };
            let cz = state.position[2] + obs.z_center_offset;
            let min_z = cz - obs.z_half;
            let max_z = cz + obs.z_half;
            if max_z <= z_base + FLOOR_EPSILON || min_z >= z_top {
                continue;
            }
            let angle = yaw_from_quat(state.rotation);
            let (sin, cos) = libm::sincos(angle);
            let ox = obs.xy_center_offset[0] * cos - obs.xy_center_offset[1] * sin;
            let oy = obs.xy_center_offset[0] * sin + obs.xy_center_offset[1] * cos;
            out.push(Barrier {
                center: [
                    (state.position[0] + ox) as f32,
                    (state.position[1] + oy) as f32,
                ],
                half: [obs.half_extents[0] as f32, obs.half_extents[1] as f32],
                angle: angle as f32,
                height: max_z.max(z_top) as f32,
            });
        }
        for door in self.doors.values() {
            if door.entity_id == exclude {
                continue;
            }
            let panel = door.panel();
            if f64::from(panel.height) <= z_base + FLOOR_EPSILON {
                continue;
            }
            out.push(Barrier {
                height: (f64::from(panel.height)).max(z_top) as f32,
                ..panel
            });
        }
        out
    }

    /// Applies mapped action/axis inputs for the current tick.
    pub fn apply_mapped_inputs(
        &mut self,
        inputs: &[InputEvent],
        tick: u64,
        entities: &mut BTreeMap<String, EntityRuntimeState>,
    ) {
        let default_player = self.characters.keys().next().cloned();
        for event in inputs {
            if LEGACY_INPUT_ACTIONS.contains(&event.action.as_str()) {
                continue;
            }
            let Some(map) = &self.input_map else {
                continue;
            };
            if !map.contains(&event.action) {
                continue;
            }
            let val = input_event_scalar(event);
            self.axis_values.insert(event.action.clone(), val);
            match event.action.as_str() {
                "move_forward" | "move_x" => {
                    let target = event.entity.clone().or_else(|| default_player.clone());
                    if let Some(eid) = target {
                        let speed = self
                            .characters
                            .get(&eid)
                            .map_or(formora_core::game::DEFAULT_MOVE_SPEED, |c| c.speed);
                        if let Some(st) = entities.get_mut(&eid) {
                            let mut vel = st.linear_velocity;
                            vel[0] = val * speed;
                            st.set_linear_velocity(vel, tick);
                            self.ever_moved.insert(eid);
                        }
                    }
                }
                "move_right" | "move_y" => {
                    let target = event.entity.clone().or_else(|| default_player.clone());
                    if let Some(eid) = target {
                        let speed = self
                            .characters
                            .get(&eid)
                            .map_or(formora_core::game::DEFAULT_MOVE_SPEED, |c| c.speed);
                        let sign = if event.action == "move_right" {
                            -1.0
                        } else {
                            1.0
                        };
                        if let Some(st) = entities.get_mut(&eid) {
                            let mut vel = st.linear_velocity;
                            vel[1] = sign * val * speed;
                            st.set_linear_velocity(vel, tick);
                            self.ever_moved.insert(eid);
                        }
                    }
                }
                "attack" | "strike" if val > 0.0 => {
                    let target = event.entity.clone().or_else(|| default_player.clone());
                    if let Some(eid) = target {
                        self.pending_attacks.push(eid);
                    }
                }
                _ => {}
            }
        }
    }

    /// Handles a door event (`door.open` / `door.close`) targeting a door ID or entity ID.
    pub fn handle_event(&mut self, name: &str, entity: Option<&str>) {
        match name {
            "door.open" => {
                for door in self.doors.values_mut() {
                    if entity.is_none()
                        || entity == Some(door.door_id.as_str())
                        || entity == Some(door.entity_id.as_str())
                    {
                        door.target_open = true;
                    }
                }
            }
            "door.close" => {
                for door in self.doors.values_mut() {
                    if entity.is_none()
                        || entity == Some(door.door_id.as_str())
                        || entity == Some(door.entity_id.as_str())
                    {
                        door.target_open = false;
                    }
                }
            }
            _ => {}
        }
    }

    /// Advances all hinged doors by one fixed tick and updates their entity rotations.
    pub fn step_doors(
        &mut self,
        tick_rate: u32,
        entities: &mut BTreeMap<String, EntityRuntimeState>,
    ) {
        let dt = 1.0 / f64::from(tick_rate);
        for door in self.doors.values_mut() {
            door.step(dt);
            if let Some(st) = entities.get_mut(&door.entity_id) {
                st.rotation = door.current_rotation();
            }
        }
    }

    /// Slides a single character entity horizontally via `planar::slide`.
    pub fn move_character(
        &self,
        char_id: &str,
        entities: &BTreeMap<String, EntityRuntimeState>,
        current_pos: [f64; 3],
        displacement: [f64; 3],
    ) -> [f64; 3] {
        let Some(ch) = self.characters.get(char_id) else {
            return [
                normalize_f64(current_pos[0] + displacement[0]),
                normalize_f64(current_pos[1] + displacement[1]),
                normalize_f64(current_pos[2] + displacement[2]),
            ];
        };
        let z_base = current_pos[2];
        let z_top = z_base + ch.height;
        let barriers = self.barriers_for_span(entities, char_id, z_base, z_top);
        let start = world_xy_to_planar(current_pos);
        let delta = [displacement[0] as f32, displacement[1] as f32];
        let moved = planar::slide(&barriers, start, delta, ch.radius as f32, ch.height as f32);
        let [nx, ny] = planar_to_world_xy(moved);
        let nz = normalize_f64(current_pos[2] + displacement[2]);
        [nx, ny, nz]
    }

    /// Evaluates trigger volumes (boundary-inclusive, edge-triggered) and melee attacks.
    pub fn step_triggers_and_combat(
        &mut self,
        entities: &BTreeMap<String, EntityRuntimeState>,
    ) -> Vec<PendingSpatialEvent> {
        let mut emitted = Vec::new();

        // Mark any entity with nonzero velocity as moved so it participates in triggers.
        for (id, st) in entities {
            if st.linear_velocity != [0.0, 0.0, 0.0] {
                self.ever_moved.insert(id.clone());
            }
        }

        // Triggers (sorted by trigger ID, then entity ID).
        for (trigger_id, trigger) in &self.triggers {
            let Some(trig_state) = entities.get(trigger_id) else {
                continue;
            };
            for (other_id, other_state) in entities {
                if other_id == trigger_id || !self.is_trigger_candidate(other_id, other_state) {
                    continue;
                }
                let key = (trigger_id.clone(), other_id.clone());
                let was_inside = self.trigger_inside.get(&key).copied().unwrap_or(false);
                let is_inside = point_in_trigger(trigger, trig_state, other_state.position);
                if is_inside != was_inside {
                    self.trigger_inside.insert(key, is_inside);
                    if is_inside {
                        emitted.push(PendingSpatialEvent {
                            name: trigger.on_enter.clone(),
                            entity: Some(trigger_id.clone()),
                            payload: json!({
                                "trigger": trigger_id,
                                "entity": other_id,
                            }),
                        });
                    } else if let Some(exit_name) = &trigger.on_exit {
                        emitted.push(PendingSpatialEvent {
                            name: exit_name.clone(),
                            entity: Some(trigger_id.clone()),
                            payload: json!({
                                "trigger": trigger_id,
                                "entity": other_id,
                            }),
                        });
                    }
                }
            }
        }

        // Pending melee attacks using `strike::ArcStrike`.
        let attacks = std::mem::take(&mut self.pending_attacks);
        for attacker_id in attacks {
            let Some(spec) = self.melee.get(&attacker_id) else {
                continue;
            };
            let Some(attacker) = entities.get(&attacker_id) else {
                continue;
            };
            let yaw = yaw_from_quat(attacker.rotation);
            let (sy, cy) = libm::sincos(yaw);
            let z_base = attacker.position[2];
            let barriers =
                self.barriers_for_span(entities, &attacker_id, z_base, z_base + spec.height);
            let mut target_ids: Vec<String> = Vec::new();
            let mut targets: Vec<Target> = Vec::new();
            for (tid, tstate) in entities {
                if tid == &attacker_id {
                    continue;
                }
                let Some(ch) = self.characters.get(tid) else {
                    continue;
                };
                let idx = target_ids.len();
                target_ids.push(tid.clone());
                targets.push(Target {
                    id: idx,
                    center: world_xy_to_planar(tstate.position),
                    radius: ch.radius as f32,
                });
            }
            let strike = ArcStrike {
                origin: world_xy_to_planar(attacker.position),
                forward: [cy as f32, sy as f32],
                reach: spec.reach as f32,
                half_angle: (spec.half_angle_degrees * DEG_TO_RAD) as f32,
                height: (z_base + spec.height) as f32,
            };
            if let Some(hit_idx) = strike.first_hit(&barriers, &targets) {
                let target_id = &target_ids[hit_idx];
                emitted.push(PendingSpatialEvent {
                    name: "strike.hit".to_owned(),
                    entity: Some(attacker_id.clone()),
                    payload: json!({
                        "attacker": attacker_id,
                        "target": target_id,
                    }),
                });
            } else {
                emitted.push(PendingSpatialEvent {
                    name: "strike.miss".to_owned(),
                    entity: Some(attacker_id.clone()),
                    payload: json!({
                        "attacker": attacker_id,
                    }),
                });
            }
        }

        emitted
    }

    /// Updates all camera rigs (`follow` with `planar::clip` + fixed smoothing, and `first_person`
    /// locked strictly to `target + eye_height` with clamped pitch and zero lag/clipping).
    pub fn step_cameras(
        &mut self,
        tick_rate: u32,
        entities: &mut BTreeMap<String, EntityRuntimeState>,
    ) {
        let look_pitch = self.axis_values.get("look_pitch").copied().unwrap_or(0.0);
        let look_yaw = self.axis_values.get("look_yaw").copied().unwrap_or(0.0);
        let dt = 1.0 / f64::from(tick_rate);

        let camera_ids: Vec<String> = self.cameras.keys().cloned().collect();
        for cam_id in camera_ids {
            let (target_id, mode, distance, height, smoothing, clip_radius, eye_height) = {
                let rig = &self.cameras[&cam_id];
                (
                    rig.spec.target.clone(),
                    rig.spec.mode,
                    rig.spec.distance,
                    rig.spec.height,
                    rig.spec.smoothing,
                    rig.spec.clip_radius,
                    rig.spec.eye_height,
                )
            };
            let Some((target_pos, target_rot)) =
                entities.get(&target_id).map(|e| (e.position, e.rotation))
            else {
                continue;
            };
            let Some(current_cam_pos) = entities.get(&cam_id).map(|e| e.position) else {
                continue;
            };

            match mode {
                CameraMode::FirstPerson => {
                    let rig = self.cameras.get_mut(&cam_id).expect("camera exists");
                    rig.pitch_degrees = normalize_f64(
                        (rig.pitch_degrees + look_pitch * rig.spec.pitch_speed_degrees * dt)
                            .clamp(rig.spec.pitch_min_degrees, rig.spec.pitch_max_degrees),
                    );
                    rig.yaw_degrees = normalize_angle_deg(
                        rig.yaw_degrees + look_yaw * rig.spec.yaw_speed_degrees * dt,
                    );
                    let pos = [
                        normalize_f64(target_pos[0]),
                        normalize_f64(target_pos[1]),
                        normalize_f64(target_pos[2] + eye_height),
                    ];
                    let rot = quat_from_yaw_pitch(rig.yaw_degrees, rig.pitch_degrees);
                    if let Some(cam_state) = entities.get_mut(&cam_id) {
                        cam_state.position = pos;
                        cam_state.rotation = rot;
                        cam_state.set_linear_velocity([0.0; 3], 0);
                    }
                }
                CameraMode::Follow => {
                    let yaw = yaw_from_quat(target_rot);
                    let (sy, cy) = libm::sincos(yaw);
                    let desired_xy = [target_pos[0] - cy * distance, target_pos[1] - sy * distance];
                    let cam_z = normalize_f64(target_pos[2] + height);
                    let barriers =
                        self.barriers_for_span(entities, &target_id, cam_z - 0.1, cam_z + 0.1);
                    let target_p = world_xy_to_planar(target_pos);
                    let desired_p = [desired_xy[0] as f32, desired_xy[1] as f32];
                    let clipped_p = planar::clip(
                        &barriers,
                        target_p,
                        desired_p,
                        clip_radius as f32,
                        cam_z as f32,
                    );
                    let [clipped_x, clipped_y] = planar_to_world_xy(clipped_p);
                    let smooth_x =
                        current_cam_pos[0] + (clipped_x - current_cam_pos[0]) * smoothing;
                    let smooth_y =
                        current_cam_pos[1] + (clipped_y - current_cam_pos[1]) * smoothing;
                    let smooth_z = current_cam_pos[2] + (cam_z - current_cam_pos[2]) * smoothing;
                    // Re-clip the smoothed candidate so the camera can never enter or cross a wall.
                    let final_p = planar::clip(
                        &barriers,
                        target_p,
                        [smooth_x as f32, smooth_y as f32],
                        clip_radius as f32,
                        cam_z as f32,
                    );
                    let [fx, fy] = planar_to_world_xy(final_p);
                    let pos = [fx, fy, normalize_f64(smooth_z)];
                    let rot = look_at_quat(pos, target_pos);
                    if let Some(cam_state) = entities.get_mut(&cam_id) {
                        cam_state.position = pos;
                        cam_state.rotation = rot;
                        cam_state.set_linear_velocity([0.0; 3], 0);
                    }
                    if let Some(rig) = self.cameras.get_mut(&cam_id) {
                        rig.yaw_degrees = yaw_from_quat(rot) * RAD_TO_DEG;
                    }
                }
            }
        }
    }

    /// Merges spatial snapshots (`cameras`, `doors`, `input`) into `out` when present.
    pub fn insert_snapshots(
        &self,
        entities: &BTreeMap<String, EntityRuntimeState>,
        out: &mut BTreeMap<String, Value>,
    ) {
        if !self.cameras.is_empty() {
            let mut map = Map::new();
            for (id, rig) in &self.cameras {
                map.insert(id.clone(), rig.snapshot(entities.get(id)));
            }
            out.insert("cameras".to_owned(), Value::Object(map));
        }
        if !self.doors.is_empty() {
            let mut map = Map::new();
            for (id, door) in &self.doors {
                map.insert(
                    id.clone(),
                    json!({
                        "entity": door.entity_id,
                        "openness": normalize_f64(door.openness),
                        "target_open": door.target_open,
                    }),
                );
            }
            out.insert("doors".to_owned(), Value::Object(map));
        }
        if !self.axis_values.is_empty() {
            let mut map = Map::new();
            for (k, v) in &self.axis_values {
                map.insert(k.clone(), json!(normalize_f64(*v)));
            }
            out.insert("input".to_owned(), Value::Object(map));
        }
    }

    /// Builds world-space [`Occluders`] at the current runtime state for `play.query_sight`.
    pub fn build_occluders(
        &self,
        scene: &Scene,
        entities: &BTreeMap<String, EntityRuntimeState>,
        exclude_from: &str,
        exclude_to: &str,
    ) -> Result<Occluders> {
        let mut surfaces = Surfaces::new(scene);
        let mut triangles: Vec<[[f32; 3]; 3]> = Vec::new();
        for (id, entity) in &scene.entities {
            if id == exclude_from || id == exclude_to || self.triggers.contains_key(id) {
                continue;
            }
            let EntityKind::Mesh { geometry, .. } = &entity.content else {
                continue;
            };
            let Some(state) = entities.get(id) else {
                continue;
            };
            let scale = self
                .entity_scales
                .get(id)
                .copied()
                .unwrap_or([1.0, 1.0, 1.0]);
            let matrix = DMat4::from_scale_rotation_translation(
                DVec3::from_array(scale),
                DQuat::from_xyzw(
                    state.rotation[0],
                    state.rotation[1],
                    state.rotation[2],
                    state.rotation[3],
                )
                .normalize(),
                DVec3::from_array(state.position),
            );
            let tris = surfaces
                .triangles(geometry)
                .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
            for tri in tris.iter() {
                let pts = tri
                    .points
                    .map(|p| matrix.transform_point3(p).to_array().map(|v| v as f32));
                triangles.push(pts);
            }
        }
        Occluders::from_triangles(triangles).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))
    }

    /// Captures mutable spatial runtime state for deterministic `.fsave` serialization.
    pub fn save_state(&self) -> SpatialSaveState {
        let mut doors = BTreeMap::new();
        for (id, door) in &self.doors {
            doors.insert(
                id.clone(),
                DoorSaveState {
                    openness: normalize_f64(door.openness),
                    target_open: door.target_open,
                },
            );
        }
        let mut cameras = BTreeMap::new();
        for (id, cam) in &self.cameras {
            cameras.insert(
                id.clone(),
                CameraSaveState {
                    yaw_degrees: normalize_f64(cam.yaw_degrees),
                    pitch_degrees: normalize_f64(cam.pitch_degrees),
                },
            );
        }
        let trigger_inside = self
            .trigger_inside
            .iter()
            .map(|((trig, ent), inside)| (trig.clone(), ent.clone(), *inside))
            .collect();
        SpatialSaveState {
            axis_values: self
                .axis_values
                .iter()
                .map(|(k, v)| (k.clone(), normalize_f64(*v)))
                .collect(),
            doors,
            cameras,
            trigger_inside,
            ever_moved: self.ever_moved.clone(),
            pending_attacks: self.pending_attacks.clone(),
        }
    }

    /// Restores mutable spatial runtime state from a `.fsave` snapshot.
    pub fn restore_state(&mut self, state: &SpatialSaveState) {
        self.axis_values = state
            .axis_values
            .iter()
            .map(|(k, v)| (k.clone(), normalize_f64(*v)))
            .collect();
        for (id, saved) in &state.doors {
            if let Some(door) = self.doors.get_mut(id) {
                door.openness = saved.openness.clamp(0.0, 1.0);
                door.target_open = saved.target_open;
            }
        }
        for (id, saved) in &state.cameras {
            if let Some(cam) = self.cameras.get_mut(id) {
                cam.yaw_degrees = normalize_f64(saved.yaw_degrees);
                cam.pitch_degrees = normalize_f64(saved.pitch_degrees);
            }
        }
        self.trigger_inside.clear();
        for (trig, ent, inside) in &state.trigger_inside {
            self.trigger_inside
                .insert((trig.clone(), ent.clone()), *inside);
        }
        self.ever_moved = state.ever_moved.clone();
        self.pending_attacks = state.pending_attacks.clone();
    }
}

/// Serializable state of one hinged door.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DoorSaveState {
    pub openness: f64,
    pub target_open: bool,
}

/// Serializable state of one camera rig.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CameraSaveState {
    pub yaw_degrees: f64,
    pub pitch_degrees: f64,
}

/// Serializable mutable state of [`SpatialRuntime`].
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpatialSaveState {
    #[serde(default)]
    pub axis_values: BTreeMap<String, f64>,
    #[serde(default)]
    pub doors: BTreeMap<String, DoorSaveState>,
    #[serde(default)]
    pub cameras: BTreeMap<String, CameraSaveState>,
    #[serde(default)]
    pub trigger_inside: Vec<(String, String, bool)>,
    #[serde(default)]
    pub ever_moved: BTreeSet<String>,
    #[serde(default)]
    pub pending_attacks: Vec<String>,
}

/// Boundary-inclusive point-in-trigger test (world `f64`).
pub fn point_in_trigger(
    trigger: &TriggerComponent,
    trigger_entity: &EntityRuntimeState,
    point: [f64; 3],
) -> bool {
    let delta = DVec3::from_array(point) - DVec3::from_array(trigger_entity.position);
    match trigger.shape {
        TriggerShape::Sphere { radius } => delta.length_squared() <= radius * radius,
        TriggerShape::Box { size } => {
            let rot = DQuat::from_xyzw(
                trigger_entity.rotation[0],
                trigger_entity.rotation[1],
                trigger_entity.rotation[2],
                trigger_entity.rotation[3],
            )
            .normalize();
            let local = rot.inverse() * delta;
            local.x.abs() <= size[0] * 0.5
                && local.y.abs() <= size[1] * 0.5
                && local.z.abs() <= size[2] * 0.5
        }
    }
}
