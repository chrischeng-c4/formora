//! Kinematic capsule character controller (`character.set`, `character.simulate`).
//! See `docs/character.md`.
use crate::operations::build_world_desc;
use crate::{Filter, Hit, Settings, Shape, World};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::physics::{
    CharacterConfig, DEFAULT_CHARACTER_HEIGHT, DEFAULT_CHARACTER_RADIUS, DEFAULT_FPS,
    DEFAULT_GRAVITY, DEFAULT_MAX_SLOPE_DEGREES, DEFAULT_STEP_HEIGHT, MAX_SIMULATE_FRAMES,
    MAX_VALUE, MIN_POSITIVE,
};
use formora_core::transforms::decompose;
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::f64::consts::PI;

const SKIN_WIDTH: f64 = 0.001;
const MAX_SLIDE_ITERS: usize = 4;
const IDENTITY_ROT: [f64; 4] = [0.0, 0.0, 0.0, 1.0];

fn default_radius() -> f64 {
    DEFAULT_CHARACTER_RADIUS
}

fn default_height() -> f64 {
    DEFAULT_CHARACTER_HEIGHT
}

fn default_max_slope_degrees() -> f64 {
    DEFAULT_MAX_SLOPE_DEGREES
}

fn default_step_height() -> f64 {
    DEFAULT_STEP_HEIGHT
}

fn default_fps() -> f64 {
    DEFAULT_FPS
}

fn default_zero_f64() -> f64 {
    0.0
}

/// Registers `character.set` and `character.simulate`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let hero = || ("scene.create", json!({"id": "hero", "kind": "empty"}));
    for operation in [
        Operation::edit(
            "character.set",
            "Configure or remove a kinematic capsule character controller on an entity",
            character_set,
        )
        .example_after(
            [hero()],
            json!({
                "entity": "hero",
                "radius": 0.35,
                "height": 1.8,
                "max_slope_degrees": 45.0,
                "step_height": 0.35
            }),
        ),
        Operation::query(
            "character.simulate",
            "Simulate kinematic capsule movement over N frames without modifying the project",
            character_simulate,
        )
        .example_after(
            [
                hero(),
                (
                    "character.set",
                    json!({"entity": "hero", "radius": 0.35, "height": 1.8}),
                ),
            ],
            json!({
                "entity": "hero",
                "frames": 10,
                "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 5.0}]
            }),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CharacterSetInput {
    /// Target entity ID.
    entity: String,
    /// Remove the character controller from the entity.
    #[serde(default)]
    remove: bool,
    /// Capsule radius in metres (default 0.35).
    #[serde(default = "default_radius")]
    radius: f64,
    /// Total capsule height in metres including both hemisphere caps (default 1.8).
    #[serde(default = "default_height")]
    height: f64,
    /// Maximum walkable slope angle in degrees (default 45.0, range 0.0..=89.9).
    #[serde(default = "default_max_slope_degrees")]
    max_slope_degrees: f64,
    /// Maximum auto-step obstacle height in metres (default 0.35, range 0.0..=height).
    #[serde(default = "default_step_height")]
    step_height: f64,
    /// Gravity vector in m/s^2 (default [0, 0, -9.81]).
    gravity: Option<[f64; 3]>,
}

#[derive(Serialize, JsonSchema)]
struct CharacterSetOutput {
    entity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<CharacterConfig>,
}

fn invalid_capsule(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::CharacterInvalidCapsule, path, message)
}

fn invalid_input(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::CharacterInvalidInput, path, message)
}

fn validate_capsule_config(cfg: &CharacterConfig) -> Result<()> {
    if !cfg.radius.is_finite() || cfg.radius < MIN_POSITIVE || cfg.radius > MAX_VALUE {
        return Err(invalid_capsule(
            "/radius",
            "radius must be finite and between 1e-6 and 1e9 metres",
        ));
    }
    if !cfg.height.is_finite() || cfg.height < 2.0 * cfg.radius || cfg.height > MAX_VALUE {
        return Err(invalid_capsule(
            "/height",
            format!(
                "capsule total height ({}) must be finite and at least 2 * radius ({})",
                cfg.height,
                2.0 * cfg.radius
            ),
        ));
    }
    if !cfg.max_slope_degrees.is_finite() || !(0.0..=89.9).contains(&cfg.max_slope_degrees) {
        return Err(invalid_capsule(
            "/max_slope_degrees",
            "max_slope_degrees must be finite and between 0 and 89.9",
        ));
    }
    if !cfg.step_height.is_finite() || cfg.step_height < 0.0 || cfg.step_height > cfg.height {
        return Err(invalid_capsule(
            "/step_height",
            "step_height must be finite and between 0 and capsule height",
        ));
    }
    if !cfg
        .gravity
        .iter()
        .all(|v| v.is_finite() && v.abs() <= MAX_VALUE)
    {
        return Err(invalid_capsule(
            "/gravity",
            "gravity components must be finite and within [-1e9, 1e9]",
        ));
    }
    Ok(())
}

fn character_set(cx: &mut EditContext, input: CharacterSetInput) -> Result<CharacterSetOutput> {
    let scene = cx.scene_mut();
    if !scene.entities.contains_key(&input.entity) {
        return Err(Error::new(
            Code::PhysicsEntityNotFound,
            "/entity",
            format!("entity {} does not exist", quoted(&input.entity)),
        ));
    }
    if input.remove {
        scene.characters.remove(&input.entity);
        return Ok(CharacterSetOutput {
            entity: input.entity,
            config: None,
        });
    }
    let config = CharacterConfig {
        radius: input.radius,
        height: input.height,
        max_slope_degrees: input.max_slope_degrees,
        step_height: input.step_height,
        gravity: input.gravity.unwrap_or(DEFAULT_GRAVITY),
    };
    validate_capsule_config(&config)?;
    scene
        .characters
        .insert(input.entity.clone(), config.clone());
    Ok(CharacterSetOutput {
        entity: input.entity,
        config: Some(config),
    })
}

/// One frame-indexed character input event.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CharacterInputEvent {
    /// Simulation frame index (strictly increasing across the list).
    pub frame: u64,
    /// Horizontal move direction `[dx, dy]` (latched until next input specifying `move`).
    #[serde(rename = "move")]
    pub move_dir: Option<[f64; 2]>,
    /// Horizontal movement speed in m/s (latched until next input specifying `speed`).
    pub speed: Option<f64>,
    /// Upward jump impulse speed in m/s applied on this frame when grounded.
    #[serde(default = "default_zero_f64")]
    pub jump_speed: f64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CharacterSimulateInput {
    /// Entity ID configured with `character.set`.
    entity: String,
    /// Number of fixed frames to simulate (0 to 100000).
    frames: u64,
    /// Strictly frame-ordered movement/jump inputs.
    #[serde(default)]
    inputs: Vec<CharacterInputEvent>,
    /// Simulation frame rate in Hz (default 60.0, range 1.0..=1000.0).
    #[serde(default = "default_fps")]
    fps: f64,
    /// Optional start position override `[x, y, z]` (foot point). Defaults to entity world pose.
    start_position: Option<[f64; 3]>,
}

/// Per-frame character trajectory entry.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct CharacterFrameState {
    pub frame: u64,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub grounded: bool,
}

/// Collision event recorded during kinematic character simulation.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct CharacterCollisionEvent {
    pub frame: u64,
    pub body: String,
    pub point: [f64; 3],
    pub normal: [f64; 3],
    pub stepped: bool,
}

#[derive(Serialize, JsonSchema)]
struct CharacterSimulateOutput {
    entity: String,
    frames: Vec<CharacterFrameState>,
    events: Vec<CharacterCollisionEvent>,
}

fn validate_inputs(inputs: &[CharacterInputEvent]) -> Result<()> {
    for (i, ev) in inputs.iter().enumerate() {
        if i > 0 && ev.frame <= inputs[i - 1].frame {
            return Err(invalid_input(
                format!("/inputs/{i}/frame"),
                format!(
                    "input frames must be strictly increasing (got {} after {})",
                    ev.frame,
                    inputs[i - 1].frame
                ),
            ));
        }
        if let Some(m) = ev.move_dir {
            if !m.iter().all(|v| v.is_finite() && v.abs() <= MAX_VALUE) {
                return Err(invalid_input(
                    format!("/inputs/{i}/move"),
                    "move direction must contain finite values",
                ));
            }
        }
        if let Some(s) = ev.speed {
            if !s.is_finite() || !(0.0..=MAX_VALUE).contains(&s) {
                return Err(invalid_input(
                    format!("/inputs/{i}/speed"),
                    "speed must be finite and non-negative",
                ));
            }
        }
        if !ev.jump_speed.is_finite() || !(0.0..=MAX_VALUE).contains(&ev.jump_speed) {
            return Err(invalid_input(
                format!("/inputs/{i}/jump_speed"),
                "jump_speed must be finite and non-negative",
            ));
        }
    }
    Ok(())
}

fn capsule_shape(cfg: &CharacterConfig, radius_inset: f64) -> Shape {
    let radius = (cfg.radius - radius_inset).max(MIN_POSITIVE);
    let half_height = (0.5 * cfg.height - cfg.radius).max(MIN_POSITIVE);
    Shape::Capsule {
        radius,
        half_height,
    }
}

fn capsule_center(foot_pos: DVec3, cfg: &CharacterConfig) -> [f64; 3] {
    [foot_pos.x, foot_pos.y, foot_pos.z + 0.5 * cfg.height]
}

fn sweep_capsule(
    world: &World,
    shape: &Shape,
    cfg: &CharacterConfig,
    filter: &Filter,
    foot_pos: DVec3,
    delta: DVec3,
) -> Result<Option<Hit>> {
    if delta.length_squared() <= 1e-18 {
        return Ok(None);
    }
    let from = capsule_center(foot_pos, cfg);
    let to = capsule_center(foot_pos + delta, cfg);
    Ok(world.shapecast(shape, IDENTITY_ROT, from, to, filter)?)
}

/// Simulates a kinematic capsule character controller deterministically against `world`.
pub fn simulate_character(
    world: &World,
    cfg: &CharacterConfig,
    start_pos: [f64; 3],
    frames: u64,
    fps: f64,
    inputs: &[CharacterInputEvent],
    exclude_entity: &str,
) -> Result<(Vec<CharacterFrameState>, Vec<CharacterCollisionEvent>)> {
    validate_capsule_config(cfg)?;
    validate_inputs(inputs)?;
    if frames > MAX_SIMULATE_FRAMES {
        return Err(Error::new(
            Code::PhysicsLimitExceeded,
            "/frames",
            format!("frames {frames} exceeds limit of {MAX_SIMULATE_FRAMES}"),
        ));
    }
    if !fps.is_finite() || !(1.0..=1000.0).contains(&fps) {
        return Err(invalid_input("/fps", "fps must be between 1 and 1000"));
    }
    if !start_pos
        .iter()
        .all(|v| v.is_finite() && v.abs() <= MAX_VALUE)
    {
        return Err(invalid_input(
            "/start_position",
            "start_position must contain finite values",
        ));
    }

    let filter = Filter {
        mask: u32::MAX,
        exclude: vec![exclude_entity.to_owned()],
        sensors: false,
    };
    let shape = capsule_shape(cfg, 0.0);
    let overlap_shape = capsule_shape(cfg, SKIN_WIDTH * 1.5);
    let mut pos = DVec3::from_array(start_pos);

    // Check start overlap against solid colliders (slightly inset to ignore flush resting contact).
    let start_center = capsule_center(pos, cfg);
    let overlapping = world.overlap(&overlap_shape, start_center, IDENTITY_ROT, &filter)?;
    if !overlapping.is_empty() {
        return Err(Error::new(
            Code::CharacterStartBlocked,
            "/entity",
            format!(
                "character overlaps solid obstacle(s): {}",
                overlapping.join(", ")
            ),
        ));
    }

    let dt = 1.0 / fps;
    let cos_max_slope = libm::cos(cfg.max_slope_degrees * PI / 180.0);
    let gravity = DVec3::from_array(cfg.gravity);

    // Determine initial grounded state with a short downward probe.
    let mut grounded = false;
    let mut vel = DVec3::ZERO;
    if let Some(hit) = sweep_capsule(
        world,
        &shape,
        cfg,
        &filter,
        pos + DVec3::new(0.0, 0.0, SKIN_WIDTH),
        DVec3::new(0.0, 0.0, -(SKIN_WIDTH * 4.0)),
    )? {
        if hit.normal[2] >= cos_max_slope - 1e-6 {
            grounded = true;
            pos.z = pos.z + SKIN_WIDTH - (hit.distance - SKIN_WIDTH).max(0.0);
        }
    }

    let mut cur_move = [0.0f64; 2];
    let mut cur_speed = 0.0f64;
    let mut input_idx = 0usize;

    let mut out_frames = Vec::with_capacity(frames.min(10_000) as usize);
    let mut events = Vec::new();

    for frame in 0..frames {
        let mut jump_speed = 0.0f64;
        while input_idx < inputs.len() && inputs[input_idx].frame <= frame {
            let ev = &inputs[input_idx];
            if let Some(m) = ev.move_dir {
                cur_move = m;
            }
            if let Some(s) = ev.speed {
                cur_speed = s;
            }
            if ev.frame == frame && ev.jump_speed > 0.0 {
                jump_speed = ev.jump_speed;
            }
            input_idx += 1;
        }

        // Compute desired horizontal velocity.
        let mut move_vec = DVec3::new(cur_move[0], cur_move[1], 0.0);
        let move_len = move_vec.length();
        if move_len > 1.0 {
            move_vec /= move_len;
        }
        let wish_horiz = move_vec * cur_speed;
        vel.x = wish_horiz.x;
        vel.y = wish_horiz.y;

        let jumped = jump_speed > 0.0 && grounded;
        if jumped {
            vel.z = jump_speed;
            grounded = false;
        }

        // 1. Horizontal sweep-and-slide with auto-step & slope projection.
        let mut horiz_rem = DVec3::new(vel.x * dt, vel.y * dt, 0.0);
        let mut walked_up_slope = false;
        let was_grounded = grounded;

        for _ in 0..MAX_SLIDE_ITERS {
            let rem_len = horiz_rem.length();
            if rem_len <= 1e-9 {
                break;
            }
            let dir = horiz_rem / rem_len;
            let Some(hit) = sweep_capsule(world, &shape, cfg, &filter, pos, horiz_rem)? else {
                pos += horiz_rem;
                break;
            };

            let normal = DVec3::from_array(hit.normal).normalize_or_zero();
            let travel = (hit.distance - SKIN_WIDTH).max(0.0);
            pos += dir * travel;
            let leftover = (rem_len - travel).max(0.0);
            let is_walkable = normal.z >= cos_max_slope - 1e-6 && normal.z > 0.0;

            if is_walkable {
                // Project remaining motion onto walkable slope plane while preserving speed.
                let mut rem = dir * leftover;
                let into = rem.dot(normal);
                if into < 0.0 {
                    rem -= normal * into;
                    let proj_len = rem.length();
                    if proj_len > 1e-9 {
                        rem *= leftover / proj_len;
                    }
                }
                walked_up_slope = true;
                events.push(CharacterCollisionEvent {
                    frame,
                    body: hit.id,
                    point: hit.point,
                    normal: hit.normal,
                    stepped: false,
                });
                horiz_rem = rem;
                continue;
            }

            // Steep obstacle: attempt auto-step if grounded and step_height > 0.
            let mut stepped = false;
            if was_grounded && !jumped && cfg.step_height > 0.0 {
                let step_target = try_auto_step(
                    world,
                    &shape,
                    cfg,
                    &filter,
                    pos,
                    dir * leftover,
                    cos_max_slope,
                )?;
                if let Some((new_pos, land_hit)) = step_target {
                    pos = new_pos;
                    grounded = true;
                    walked_up_slope = true;
                    stepped = true;
                    events.push(CharacterCollisionEvent {
                        frame,
                        body: land_hit.id,
                        point: land_hit.point,
                        normal: land_hit.normal,
                        stepped: true,
                    });
                    horiz_rem = DVec3::ZERO;
                }
            }

            if !stepped {
                events.push(CharacterCollisionEvent {
                    frame,
                    body: hit.id,
                    point: hit.point,
                    normal: hit.normal,
                    stepped: false,
                });
                // Slide along steep plane without allowing upward climb.
                let mut rem = dir * leftover;
                let into = rem.dot(normal);
                if into < 0.0 {
                    rem -= normal * into;
                }
                if rem.z > 0.0 {
                    rem.z = 0.0;
                }
                horiz_rem = rem;
            }
        }

        // 2. Vertical kinematics: exact parabola integration for analytical jump apex.
        if !grounded || jumped {
            let dz = vel.z * dt + 0.5 * gravity.z * dt * dt;
            let next_vz = vel.z + gravity.z * dt;
            let vert = DVec3::new(0.0, 0.0, dz);
            if let Some(hit) = sweep_capsule(world, &shape, cfg, &filter, pos, vert)? {
                let normal = DVec3::from_array(hit.normal).normalize_or_zero();
                let dir_z = if dz >= 0.0 { 1.0 } else { -1.0 };
                let travel = (hit.distance - SKIN_WIDTH).max(0.0);
                pos.z += dir_z * travel;
                if dz < 0.0 {
                    if normal.z >= cos_max_slope - 1e-6 && normal.z > 0.0 {
                        grounded = true;
                        vel.z = 0.0;
                    } else {
                        // Slide down steep slope under gravity.
                        grounded = false;
                        vel.z = next_vz;
                        let g_slide = gravity - normal * gravity.dot(normal);
                        let slide_step = g_slide * dt * dt * 0.5;
                        if slide_step.z < 0.0 {
                            let s_hit =
                                sweep_capsule(world, &shape, cfg, &filter, pos, slide_step)?;
                            if let Some(sh) = s_hit {
                                let slen = slide_step.length();
                                if slen > 1e-9 {
                                    pos +=
                                        (slide_step / slen) * (sh.distance - SKIN_WIDTH).max(0.0);
                                }
                            } else {
                                pos += slide_step;
                            }
                        }
                    }
                } else {
                    // Ceiling hit.
                    vel.z = 0.0;
                }
                events.push(CharacterCollisionEvent {
                    frame,
                    body: hit.id,
                    point: hit.point,
                    normal: hit.normal,
                    stepped: false,
                });
            } else {
                pos.z += dz;
                vel.z = next_vz;
            }
        } else {
            // Grounded stick / snap-down so walking on flat ground or slopes keeps grounded==true.
            let max_drop = if walked_up_slope {
                cfg.step_height.max(0.15)
            } else {
                let tan_slope = libm::tan(cfg.max_slope_degrees * PI / 180.0);
                (wish_horiz.length() * dt * tan_slope + 0.05).max(cfg.step_height * 0.25)
            };
            let probe = DVec3::new(0.0, 0.0, -max_drop);
            if let Some(hit) = sweep_capsule(world, &shape, cfg, &filter, pos, probe)? {
                let normal = DVec3::from_array(hit.normal).normalize_or_zero();
                if normal.z >= cos_max_slope - 1e-6 && normal.z > 0.0 {
                    pos.z -= (hit.distance - SKIN_WIDTH).max(0.0);
                    grounded = true;
                    vel.z = 0.0;
                } else {
                    // Standing on steep surface: lose ground contact.
                    grounded = false;
                }
            } else {
                grounded = false;
            }
        }

        out_frames.push(CharacterFrameState {
            frame,
            position: pos.to_array(),
            velocity: vel.to_array(),
            grounded,
        });
    }

    Ok((out_frames, events))
}

/// Attempts the classic up -> forward -> down step cast over a steep riser.
fn try_auto_step(
    world: &World,
    shape: &Shape,
    cfg: &CharacterConfig,
    filter: &Filter,
    start_pos: DVec3,
    forward_delta: DVec3,
    cos_max_slope: f64,
) -> Result<Option<(DVec3, Hit)>> {
    let fwd_len = forward_delta.length();
    if fwd_len <= 1e-9 {
        return Ok(None);
    }
    let up_vec = DVec3::new(0.0, 0.0, cfg.step_height);
    let up_dist = match sweep_capsule(world, shape, cfg, filter, start_pos, up_vec)? {
        Some(hit) => (hit.distance - SKIN_WIDTH).max(0.0),
        None => cfg.step_height,
    };
    if up_dist <= 1e-4 {
        return Ok(None);
    }
    let raised = start_pos + DVec3::new(0.0, 0.0, up_dist);
    let fwd_travel = match sweep_capsule(world, shape, cfg, filter, raised, forward_delta)? {
        Some(hit) => (hit.distance - SKIN_WIDTH).max(0.0),
        None => fwd_len,
    };
    if fwd_travel <= 1e-4 {
        return Ok(None);
    }
    let after_fwd = raised + (forward_delta / fwd_len) * fwd_travel;
    let down_vec = DVec3::new(0.0, 0.0, -(up_dist + cfg.step_height * 0.25));
    let Some(land_hit) = sweep_capsule(world, shape, cfg, filter, after_fwd, down_vec)? else {
        return Ok(None);
    };
    let land_normal = DVec3::from_array(land_hit.normal).normalize_or_zero();
    let landed = if land_normal.z >= cos_max_slope - 1e-6 {
        let p = after_fwd - DVec3::new(0.0, 0.0, (land_hit.distance - SKIN_WIDTH).max(0.0));
        let height_gain = p.z - start_pos.z;
        if height_gain > cfg.step_height + 1e-4
            || land_hit.point[2] - start_pos.z > cfg.step_height + 1e-4
        {
            return Ok(None);
        }
        p
    } else {
        // Capsule bottom hemisphere may catch a sharp horizontal step corner with a slanted normal.
        // Confirm via a vertical ray just past the contact point that the top surface is walkable
        // and within step_height.
        let fwd_dir = forward_delta / fwd_len;
        let ray_origin = [
            land_hit.point[0] + fwd_dir.x * 0.01,
            land_hit.point[1] + fwd_dir.y * 0.01,
            start_pos.z + up_dist + 0.05,
        ];
        let Some(top_hit) = world.raycast(
            ray_origin,
            [0.0, 0.0, -1.0],
            up_dist + 0.1 + cfg.step_height,
            filter,
        )?
        else {
            return Ok(None);
        };
        if top_hit.normal[2] < cos_max_slope - 1e-6 {
            return Ok(None);
        }
        let step_z = top_hit.point[2];
        let height_gain = step_z - start_pos.z;
        if height_gain <= 1e-4 || height_gain > cfg.step_height + 1e-4 {
            return Ok(None);
        }
        let candidate = DVec3::new(after_fwd.x, after_fwd.y, step_z + SKIN_WIDTH);
        let overlap = world.overlap(shape, capsule_center(candidate, cfg), IDENTITY_ROT, filter)?;
        if !overlap.is_empty() {
            return Ok(None);
        }
        candidate
    };
    Ok(Some((landed, land_hit)))
}

fn character_simulate(
    cx: &mut QueryContext,
    input: CharacterSimulateInput,
) -> Result<CharacterSimulateOutput> {
    if input.frames > MAX_SIMULATE_FRAMES {
        return Err(Error::new(
            Code::PhysicsLimitExceeded,
            "/frames",
            format!(
                "frames {} exceeds limit of {MAX_SIMULATE_FRAMES}",
                input.frames
            ),
        ));
    }
    if !input.fps.is_finite() || !(1.0..=1000.0).contains(&input.fps) {
        return Err(invalid_input("/fps", "fps must be between 1 and 1000"));
    }
    validate_inputs(&input.inputs)?;
    let scene = cx.scene()?;
    let cfg = scene.characters.get(&input.entity).ok_or_else(|| {
        Error::new(
            Code::PhysicsEntityNotFound,
            "/entity",
            format!(
                "entity {} has no character controller; call character.set first",
                quoted(&input.entity)
            ),
        )
    })?;
    let evaluated = cx.registry().evaluate(scene)?;
    let start_pos = if let Some(pos) = input.start_position {
        pos
    } else {
        let element = &evaluated.elements[&input.entity];
        let like = DVec3::from_array(scene.entities[&input.entity].transform.scale);
        let (pos, _, _) = decompose(element.world_matrix(), like);
        pos.to_array()
    };
    let desc = build_world_desc(
        scene,
        &evaluated,
        Settings {
            gravity: cfg.gravity,
            step_seconds: 1.0 / input.fps,
            substeps: 1,
            seed: 0,
        },
    )?;
    let world = World::new(&desc)?;
    let (frames, events) = simulate_character(
        &world,
        cfg,
        start_pos,
        input.frames,
        input.fps,
        &input.inputs,
        &input.entity,
    )?;
    Ok(CharacterSimulateOutput {
        entity: input.entity,
        frames,
        events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Body, BodyKind, Collider, Shape, WorldDesc};

    fn floor_world(extra: Vec<Body>) -> World {
        let mut bodies = vec![{
            let mut b = Body::new("floor", BodyKind::Static);
            b.position = [0.0, 0.0, -0.5];
            b.colliders = vec![Collider::new(Shape::Box {
                half_extents: [10.0, 10.0, 0.5],
            })];
            b
        }];
        bodies.extend(extra);
        World::new(&WorldDesc {
            bodies,
            ..Default::default()
        })
        .unwrap()
    }

    #[test]
    fn unit_character_input_validation_and_ledge_drop() {
        let world = floor_world(Vec::new());
        let cfg = CharacterConfig::default();

        // Non-finite move direction and start_position.
        let bad_move = vec![CharacterInputEvent {
            frame: 0,
            move_dir: Some([1e12, 0.0]),
            speed: Some(1.0),
            jump_speed: 0.0,
        }];
        assert_eq!(
            simulate_character(&world, &cfg, [0.0, 0.0, 0.0], 1, 60.0, &bad_move, "hero")
                .unwrap_err()
                .code,
            Code::CharacterInvalidInput
        );
        assert_eq!(
            simulate_character(&world, &cfg, [1e12, 0.0, 0.0], 1, 60.0, &[], "hero")
                .unwrap_err()
                .code,
            Code::CharacterInvalidInput
        );
        assert_eq!(
            simulate_character(&world, &cfg, [0.0, 0.0, 0.0], 200_000, 60.0, &[], "hero")
                .unwrap_err()
                .code,
            Code::PhysicsLimitExceeded
        );
        assert_eq!(
            simulate_character(&world, &cfg, [0.0, 0.0, 0.0], 1, 0.5, &[], "hero")
                .unwrap_err()
                .code,
            Code::CharacterInvalidInput
        );

        // Start off the edge of the floor -> grounded becomes false.
        let (frames, _) =
            simulate_character(&world, &cfg, [12.0, 0.0, 1.0], 5, 60.0, &[], "hero").unwrap();
        assert!(!frames.last().unwrap().grounded);
    }

    #[test]
    fn unit_character_steep_slope_landing_and_blocked_auto_step() {
        let angle = 60.0 * PI / 180.0;
        let rot = [0.0, libm::sin(-angle * 0.5), 0.0, libm::cos(-angle * 0.5)];
        let mut ramp = Body::new("steep_ramp", BodyKind::Static);
        ramp.position = [0.0, 0.0, 0.0];
        ramp.rotation = rot;
        ramp.colliders = vec![Collider::new(Shape::Box {
            half_extents: [3.0, 3.0, 0.25],
        })];
        let world = World::new(&WorldDesc {
            bodies: vec![ramp],
            ..Default::default()
        })
        .unwrap();
        let cfg = CharacterConfig::default();

        // Drop character onto the 60° ramp from above -> slides downward with grounded == false.
        let (frames, events) =
            simulate_character(&world, &cfg, [0.0, 0.0, 2.0], 45, 60.0, &[], "hero").unwrap();
        assert!(!events.is_empty());
        assert!(!frames.last().unwrap().grounded);

        // Try auto-step directly with zero forward_delta and with tall obstacle.
        let shape = capsule_shape(&cfg, 0.0);
        let filter = Filter::default();
        let cos_max = libm::cos(cfg.max_slope_degrees * PI / 180.0);
        assert!(
            try_auto_step(
                &world,
                &shape,
                &cfg,
                &filter,
                DVec3::ZERO,
                DVec3::ZERO,
                cos_max
            )
            .unwrap()
            .is_none()
        );

        // Low ceiling blocks stepping up (top of capsule at z=1.801 touches ceiling bottom at 1.801).
        let mut ceil = Body::new("low_ceil", BodyKind::Static);
        ceil.position = [0.0, 0.0, 1.8015 + 0.5];
        ceil.colliders = vec![Collider::new(Shape::Box {
            half_extents: [2.0, 2.0, 0.5],
        })];
        let ceil_world = floor_world(vec![ceil]);
        assert!(
            try_auto_step(
                &ceil_world,
                &shape,
                &cfg,
                &filter,
                DVec3::new(0.0, 0.0, SKIN_WIDTH),
                DVec3::new(0.2, 0.0, 0.0),
                cos_max
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn unit_character_try_auto_step_branches() {
        let cfg = CharacterConfig::default();
        let shape = capsule_shape(&cfg, 0.0);
        let filter = Filter::default();
        let cos_max = libm::cos(cfg.max_slope_degrees * PI / 180.0);

        // 1. Tall wall directly ahead stops forward cast (fwd_travel <= 1e-4).
        let mut wall = Body::new("wall", BodyKind::Static);
        wall.position = [1.0, 0.0, 1.0];
        wall.colliders = vec![Collider::new(Shape::Box {
            half_extents: [0.5, 2.0, 1.0],
        })];
        let wall_world = floor_world(vec![wall]);
        assert!(
            try_auto_step(
                &wall_world,
                &shape,
                &cfg,
                &filter,
                DVec3::new(0.149, 0.0, SKIN_WIDTH),
                DVec3::new(0.2, 0.0, 0.0),
                cos_max
            )
            .unwrap()
            .is_none()
        );

        // 2. Step wide enough that bottom hemisphere lands directly on the flat top.
        let mut step = Body::new("step", BodyKind::Static);
        step.position = [2.0, 0.0, 0.10];
        step.colliders = vec![Collider::new(Shape::Box {
            half_extents: [1.0, 2.0, 0.10],
        })];
        let step_world = floor_world(vec![step]);
        let res = try_auto_step(
            &step_world,
            &shape,
            &cfg,
            &filter,
            DVec3::new(0.649, 0.0, SKIN_WIDTH),
            DVec3::new(0.7, 0.0, 0.0),
            cos_max,
        )
        .unwrap();
        assert!(res.is_some());
        let (landed, _) = res.unwrap();
        assert!((landed.z - 0.20).abs() < 0.02);

        // 3. No floor beneath forward target -> down sweep misses.
        let empty = World::new(&WorldDesc::default()).unwrap();
        assert!(
            try_auto_step(
                &empty,
                &shape,
                &cfg,
                &filter,
                DVec3::ZERO,
                DVec3::new(0.3, 0.0, 0.0),
                cos_max
            )
            .unwrap()
            .is_none()
        );

        // 4. Steep surface below foot after spawn.
        let mut step_too_high = Body::new("step_high", BodyKind::Static);
        step_too_high.position = [2.0, 0.0, 0.20];
        step_too_high.colliders = vec![Collider::new(Shape::Box {
            half_extents: [1.0, 2.0, 0.20],
        })];
        let high_world = floor_world(vec![step_too_high]);
        let cfg_short = CharacterConfig {
            step_height: 0.30,
            ..cfg
        };
        assert!(
            try_auto_step(
                &high_world,
                &shape,
                &cfg_short,
                &filter,
                DVec3::new(0.649, 0.0, SKIN_WIDTH),
                DVec3::new(0.7, 0.0, 0.0),
                cos_max
            )
            .unwrap()
            .is_none()
        );
    }
}
