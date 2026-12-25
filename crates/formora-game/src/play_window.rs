//! Headless fixed-tick play window loop, device input mapping, visual interpolation,
//! and input log recording (#210). Zero window or GPU dependencies live in this crate.
use crate::events::EventFsmScriptSystem;
use crate::replay::{InputEvent, InputLog};
use crate::runtime::{GameOutcome, Runtime};
use formora_core::game::{
    DEFAULT_TICK_RATE, INPUT_LOG_SCHEMA_VERSION, InputBindingCodes, MAX_TICKS, normalize_f64,
};
use formora_core::operation::Result;
use formora_core::scene::Scene;
use formora_core::transforms::Delta;
use glam::{DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// Default scale converting raw mouse delta units per tick into normalized `-1.0..=1.0` axes.
pub const DEFAULT_MOUSE_SENSITIVITY: f64 = 1.0 / 20.0;
/// Maximum frame delta accepted per frame step (seconds) to avoid spiral-of-death catch-up.
pub const MAX_FRAME_DT: f64 = 0.25;
/// Sub-nanosecond epsilon preventing IEEE-754 drift from dropping a boundary tick.
const ACCUM_EPS: f64 = 1e-9;

/// Normalized device event delivered into [`PlaySession`].
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceEvent {
    KeyDown { code: String },
    KeyUp { code: String },
    MouseButtonDown { code: String },
    MouseButtonUp { code: String },
    MouseMotion { dx: f64, dy: f64 },
    GamepadButtonDown { code: String },
    GamepadButtonUp { code: String },
    GamepadAxis { code: String, value: f64 },
    FocusLost,
    FocusGained,
    Escape,
    CloseRequested,
}

/// Pure safe-Rust non-blocking gamepad input source.
/// Implementations must never panic or block the simulation loop.
pub trait GamepadSource {
    /// Polls pending gamepad events since the last call.
    fn poll(&mut self) -> Vec<DeviceEvent>;
}

/// Default no-op gamepad source when no platform gamepad reader is attached.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullGamepadSource;

impl GamepadSource for NullGamepadSource {
    fn poll(&mut self) -> Vec<DeviceEvent> {
        Vec::new()
    }
}

/// Configuration for a [`PlaySession`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayWindowConfig {
    /// Fixed simulation tick rate in Hz (`1..=240`).
    pub tick_rate: u32,
    /// Explicit PRNG seed.
    pub seed: u64,
    /// Scale factor from mouse delta per tick into normalized axis value `-1.0..=1.0`.
    pub mouse_sensitivity: f64,
    /// Maximum accepted frame delta in seconds.
    pub max_frame_dt: f64,
}

impl Default for PlayWindowConfig {
    fn default() -> Self {
        Self {
            tick_rate: DEFAULT_TICK_RATE,
            seed: 0,
            mouse_sensitivity: DEFAULT_MOUSE_SENSITIVITY,
            max_frame_dt: MAX_FRAME_DT,
        }
    }
}

/// Summary returned when `play.window` closes cleanly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlayWindowSummary {
    /// Fixed tick rate in Hz.
    pub tick_rate: u32,
    /// Total fixed simulation ticks completed.
    pub completed_ticks: u64,
    /// Simulated time in seconds (`completed_ticks / tick_rate`).
    pub time_seconds: f64,
    /// Explicit seed used for the run.
    pub seed: u64,
    /// Number of entities simulated.
    pub entity_count: usize,
    /// Number of recorded input events emitted.
    pub input_count: usize,
    /// Lowercase hex SHA-256 of the canonical final runtime state.
    pub final_state_sha256: String,
    /// End condition outcome if the game ended before the window closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<GameOutcome>,
    /// Path where the input log file was written, if `--record` was specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_to: Option<String>,
}

/// Lightweight display pose captured before and after each simulation tick for interpolation.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    position: [f64; 3],
    rotation: [f64; 4],
}

fn capture_poses(runtime: &Runtime) -> BTreeMap<String, Pose> {
    runtime
        .entities()
        .iter()
        .map(|(id, state)| {
            (
                id.clone(),
                Pose {
                    position: state.position,
                    rotation: state.rotation,
                },
            )
        })
        .collect()
}

fn slerp_shortest(a: [f64; 4], b: [f64; 4], alpha: f64) -> [f64; 4] {
    let qa = DQuat::from_xyzw(a[0], a[1], a[2], a[3]).normalize();
    let mut qb = DQuat::from_xyzw(b[0], b[1], b[2], b[3]).normalize();
    if qa.dot(qb) < 0.0 {
        qb = -qb;
    }
    qa.slerp(qb, alpha)
        .normalize()
        .to_array()
        .map(normalize_f64)
}

fn interpolate_pose(prev: Pose, curr: Pose, alpha: f64) -> Pose {
    let a = alpha.clamp(0.0, 1.0);
    let position = [
        normalize_f64(prev.position[0] + (curr.position[0] - prev.position[0]) * a),
        normalize_f64(prev.position[1] + (curr.position[1] - prev.position[1]) * a),
        normalize_f64(prev.position[2] + (curr.position[2] - prev.position[2]) * a),
    ];
    let rotation = slerp_shortest(prev.rotation, curr.rotation, a);
    Pose { position, rotation }
}

/// Headless simulation loop controller backing both automated tests and the `winit` shell.
pub struct PlaySession {
    base_scene: Scene,
    runtime: Runtime,
    system: EventFsmScriptSystem,
    use_system: bool,
    config: PlayWindowConfig,
    accumulator: f64,
    prev_poses: BTreeMap<String, Pose>,
    curr_poses: BTreeMap<String, Pose>,
    pressed_keys: BTreeSet<String>,
    pressed_mouse_buttons: BTreeSet<String>,
    pressed_gamepad_buttons: BTreeSet<String>,
    gamepad_axes: BTreeMap<String, f64>,
    pending_mouse_dx: f64,
    pending_mouse_dy: f64,
    last_emitted_actions: BTreeMap<String, f64>,
    last_emitted_axes: BTreeMap<String, f64>,
    recorded_events: Vec<InputEvent>,
    focused: bool,
    cursor_grabbed: bool,
    should_close: bool,
}

impl PlaySession {
    /// Initializes a read-only play session from `scene` and preloaded script assets.
    /// Validates `tick_rate`, runtime limits, and script assets without opening any window.
    pub fn from_scene(
        scene: &Scene,
        script_assets: &BTreeMap<String, Vec<u8>>,
        config: PlayWindowConfig,
    ) -> Result<Self> {
        let runtime = Runtime::from_scene(scene, config.tick_rate, config.seed, MAX_TICKS)?;
        let system = EventFsmScriptSystem::from_scene(scene, script_assets)?;
        let use_system = system.has_active_components() || runtime.has_spatial();
        let poses = capture_poses(&runtime);
        let safe_config = PlayWindowConfig {
            mouse_sensitivity: if config.mouse_sensitivity.is_finite() {
                config.mouse_sensitivity.max(0.0)
            } else {
                DEFAULT_MOUSE_SENSITIVITY
            },
            max_frame_dt: if config.max_frame_dt.is_finite() && config.max_frame_dt > 0.0 {
                config.max_frame_dt
            } else {
                MAX_FRAME_DT
            },
            ..config
        };
        Ok(Self {
            base_scene: scene.clone(),
            runtime,
            system,
            use_system,
            config: safe_config,
            accumulator: 0.0,
            prev_poses: poses.clone(),
            curr_poses: poses,
            pressed_keys: BTreeSet::new(),
            pressed_mouse_buttons: BTreeSet::new(),
            pressed_gamepad_buttons: BTreeSet::new(),
            gamepad_axes: BTreeMap::new(),
            pending_mouse_dx: 0.0,
            pending_mouse_dy: 0.0,
            last_emitted_actions: BTreeMap::new(),
            last_emitted_axes: BTreeMap::new(),
            recorded_events: Vec::new(),
            focused: true,
            cursor_grabbed: false,
            should_close: false,
        })
    }

    /// Borrowed access to the underlying deterministic runtime.
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// Number of completed fixed simulation ticks.
    pub fn completed_ticks(&self) -> u64 {
        self.runtime.completed_ticks()
    }

    /// Canonical SHA-256 hash of the current simulation state.
    pub fn state_sha256(&self) -> String {
        self.runtime.state_sha256()
    }

    /// Returns the fixed simulation timestep in seconds (`1 / tick_rate`).
    pub fn tick_duration(&self) -> f64 {
        1.0 / f64::from(self.config.tick_rate)
    }

    /// Current interpolation factor in `[0.0, 1.0)` between the previous and current tick.
    pub fn alpha(&self) -> f64 {
        (self.accumulator / self.tick_duration()).clamp(0.0, 1.0)
    }

    /// Whether the window currently has OS input focus.
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Whether pointer capture is currently active.
    pub fn cursor_grabbed(&self) -> bool {
        self.cursor_grabbed
    }

    /// Updates the pointer capture flag (used by the OS window shell).
    pub fn set_cursor_grabbed(&mut self, grabbed: bool) {
        self.cursor_grabbed = grabbed;
    }

    /// Whether a close request has been received.
    pub fn should_close(&self) -> bool {
        self.should_close
    }

    /// True if any keyboard key, mouse button, gamepad button, or non-zero gamepad axis is held.
    pub fn has_pressed_inputs(&self) -> bool {
        !self.pressed_keys.is_empty()
            || !self.pressed_mouse_buttons.is_empty()
            || !self.pressed_gamepad_buttons.is_empty()
            || self.gamepad_axes.values().any(|v| *v != 0.0)
    }

    /// Polls a pure-safe-Rust gamepad source and feeds each returned event into [`Self::handle_event`].
    pub fn poll_gamepad(&mut self, source: &mut dyn GamepadSource) {
        for event in source.poll() {
            self.handle_event(event);
        }
    }

    /// Processes a single device or window event without advancing simulation time.
    pub fn handle_event(&mut self, event: DeviceEvent) {
        match event {
            DeviceEvent::KeyDown { code } => {
                if code == "Escape" {
                    self.cursor_grabbed = false;
                }
                self.pressed_keys.insert(code);
            }
            DeviceEvent::KeyUp { code } => {
                self.pressed_keys.remove(&code);
            }
            DeviceEvent::MouseButtonDown { code } => {
                self.pressed_mouse_buttons.insert(code);
            }
            DeviceEvent::MouseButtonUp { code } => {
                self.pressed_mouse_buttons.remove(&code);
            }
            DeviceEvent::MouseMotion { dx, dy } => {
                if dx.is_finite() {
                    self.pending_mouse_dx = normalize_f64(self.pending_mouse_dx + dx);
                }
                if dy.is_finite() {
                    self.pending_mouse_dy = normalize_f64(self.pending_mouse_dy + dy);
                }
            }
            DeviceEvent::GamepadButtonDown { code } => {
                self.pressed_gamepad_buttons.insert(code);
            }
            DeviceEvent::GamepadButtonUp { code } => {
                self.pressed_gamepad_buttons.remove(&code);
            }
            DeviceEvent::GamepadAxis { code, value } => {
                if value.is_finite() {
                    let clamped = normalize_f64(value.clamp(-1.0, 1.0));
                    if clamped == 0.0 {
                        self.gamepad_axes.remove(&code);
                    } else {
                        self.gamepad_axes.insert(code, clamped);
                    }
                }
            }
            DeviceEvent::FocusLost => {
                self.release_all_inputs();
                self.cursor_grabbed = false;
                self.focused = false;
            }
            DeviceEvent::FocusGained => {
                self.focused = true;
            }
            DeviceEvent::Escape => {
                self.cursor_grabbed = false;
            }
            DeviceEvent::CloseRequested => {
                self.cursor_grabbed = false;
                self.should_close = true;
            }
        }
    }

    fn release_all_inputs(&mut self) {
        self.pressed_keys.clear();
        self.pressed_mouse_buttons.clear();
        self.pressed_gamepad_buttons.clear();
        self.gamepad_axes.clear();
        self.pending_mouse_dx = 0.0;
        self.pending_mouse_dy = 0.0;
    }

    fn action_value(&self, codes: &InputBindingCodes) -> f64 {
        let active = codes.keyboard.iter().any(|c| self.pressed_keys.contains(c))
            || codes
                .mouse
                .iter()
                .any(|c| self.pressed_mouse_buttons.contains(c))
            || codes
                .gamepad
                .iter()
                .any(|c| self.pressed_gamepad_buttons.contains(c));
        if active { 1.0 } else { 0.0 }
    }

    fn axis_value(&self, codes: &InputBindingCodes, mouse_dx: f64, mouse_dy: f64) -> f64 {
        let mut total = 0.0;
        for (idx, code) in codes.keyboard.iter().enumerate() {
            if self.pressed_keys.contains(code) {
                total += if idx % 2 == 0 { 1.0 } else { -1.0 };
            }
        }
        for code in &codes.mouse {
            if code == "MouseX" {
                total += mouse_dx * self.config.mouse_sensitivity;
            } else if code == "MouseY" {
                total += mouse_dy * self.config.mouse_sensitivity;
            } else if self.pressed_mouse_buttons.contains(code) {
                total += 1.0;
            }
        }
        for code in &codes.gamepad {
            if let Some(&v) = self.gamepad_axes.get(code) {
                total += v;
            } else if self.pressed_gamepad_buttons.contains(code) {
                total += 1.0;
            }
        }
        normalize_f64(total.clamp(-1.0, 1.0))
    }

    fn collect_tick_events(&mut self, tick: u64) -> Vec<InputEvent> {
        let mouse_dx = std::mem::replace(&mut self.pending_mouse_dx, 0.0);
        let mouse_dy = std::mem::replace(&mut self.pending_mouse_dy, 0.0);
        let Some(input_map) = self.runtime.input_map().cloned() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        for (name, codes) in &input_map.actions {
            let val = self.action_value(codes);
            let prev = self.last_emitted_actions.get(name).copied().unwrap_or(0.0);
            if val != prev {
                self.last_emitted_actions.insert(name.clone(), val);
                events.push(InputEvent {
                    tick,
                    action: name.clone(),
                    entity: None,
                    value: Some(json!(val)),
                });
            }
        }
        for (name, codes) in &input_map.axes {
            let val = self.axis_value(codes, mouse_dx, mouse_dy);
            let prev = self.last_emitted_axes.get(name).copied().unwrap_or(0.0);
            if val != prev {
                self.last_emitted_axes.insert(name.clone(), val);
                events.push(InputEvent {
                    tick,
                    action: name.clone(),
                    entity: None,
                    value: Some(json!(val)),
                });
            }
        }
        events
    }

    /// Executes exactly one fixed simulation tick, recording any changed mapped inputs.
    pub fn step_one_tick(&mut self) -> Result<()> {
        if self.runtime.ended().is_some() || self.should_close {
            return Ok(());
        }
        let tick = self.runtime.completed_ticks();
        let tick_events = self.collect_tick_events(tick);
        self.prev_poses = self.curr_poses.clone();
        if self.use_system {
            self.runtime.step_tick_with(&tick_events, &mut self.system);
            if let Some(err) = self.system.take_error() {
                return Err(err);
            }
        } else {
            self.runtime.step_tick(&tick_events);
        }
        self.curr_poses = capture_poses(&self.runtime);
        self.recorded_events.extend(tick_events);
        Ok(())
    }

    /// Advances the fixed-tick accumulator by `dt_seconds` and steps `0..N` ticks.
    /// Returns the number of simulation ticks executed during this frame.
    pub fn advance_frame(&mut self, dt_seconds: f64) -> Result<u64> {
        if !dt_seconds.is_finite() || dt_seconds <= 0.0 || self.should_close {
            return Ok(0);
        }
        let clamped = dt_seconds.min(self.config.max_frame_dt);
        self.accumulator += clamped;
        let step = self.tick_duration();
        let mut ran = 0_u64;
        while self.accumulator + ACCUM_EPS >= step
            && !self.should_close
            && self.runtime.ended().is_none()
        {
            self.accumulator = (self.accumulator - step).max(0.0);
            self.step_one_tick()?;
            ran += 1;
        }
        Ok(ran)
    }

    /// Drives a timestamped device event stream through `frames` simulated display frames
    /// of duration `dt_seconds`, stopping once `duration_seconds` worth of fixed ticks run.
    pub fn run_timestamped_frames(
        &mut self,
        stream: &[(f64, DeviceEvent)],
        frames: u32,
        dt_seconds: f64,
        duration_seconds: f64,
    ) -> Result<u64> {
        let target_ticks = if duration_seconds.is_finite() && duration_seconds > 0.0 {
            (duration_seconds * f64::from(self.config.tick_rate)).round() as u64
        } else {
            0
        };
        let step = self.tick_duration();
        let mut cursor = 0_usize;
        let mut total_ran = 0_u64;
        for _ in 0..frames {
            if self.should_close || self.runtime.ended().is_some() || total_ran >= target_ticks {
                break;
            }
            if dt_seconds.is_finite() && dt_seconds > 0.0 {
                self.accumulator += dt_seconds.min(self.config.max_frame_dt);
            }
            while self.accumulator + ACCUM_EPS >= step
                && !self.should_close
                && self.runtime.ended().is_none()
                && total_ran < target_ticks
            {
                let tick_time = (self.runtime.completed_ticks() as f64) * step;
                while cursor < stream.len() && stream[cursor].0 <= tick_time + ACCUM_EPS {
                    self.handle_event(stream[cursor].1.clone());
                    cursor += 1;
                }
                self.accumulator = (self.accumulator - step).max(0.0);
                self.step_one_tick()?;
                total_ran += 1;
            }
        }
        Ok(total_ran)
    }

    /// Returns the interpolated world-space `(position, rotation)` of `entity_id` at `alpha`.
    pub fn interpolated_entity(&self, entity_id: &str, alpha: f64) -> Option<([f64; 3], [f64; 4])> {
        let curr = self.curr_poses.get(entity_id)?;
        let prev = self.prev_poses.get(entity_id).unwrap_or(curr);
        let pose = interpolate_pose(*prev, *curr, alpha);
        Some((pose.position, pose.rotation))
    }

    /// Produces a display-only [`Scene`] with entity transforms interpolated between the previous
    /// and current ticks using [`Self::alpha`]. Never modifies simulation state or project files.
    pub fn display_scene(&self) -> Scene {
        self.display_scene_at(self.alpha())
    }

    /// Produces a display-only [`Scene`] interpolated at an explicit `alpha` in `[0.0, 1.0]`.
    pub fn display_scene_at(&self, alpha: f64) -> Scene {
        let mut scene = self.base_scene.clone();
        let interpolated: BTreeMap<String, Pose> = self
            .curr_poses
            .iter()
            .map(|(id, curr)| {
                let prev = self.prev_poses.get(id).unwrap_or(curr);
                (id.clone(), interpolate_pose(*prev, *curr, alpha))
            })
            .collect();
        let parent_map: BTreeMap<String, Option<String>> = scene
            .entities
            .iter()
            .map(|(id, e)| (id.clone(), e.parent.clone()))
            .collect();
        for (id, entity) in &mut scene.entities {
            let Some(pose) = interpolated.get(id) else {
                continue;
            };
            if let Some(parent_id) = parent_map.get(id).and_then(Option::as_deref) {
                if let Some(parent_pose) = interpolated.get(parent_id) {
                    let parent_mat = DMat4::from_rotation_translation(
                        DQuat::from_xyzw(
                            parent_pose.rotation[0],
                            parent_pose.rotation[1],
                            parent_pose.rotation[2],
                            parent_pose.rotation[3],
                        ),
                        DVec3::from_array(parent_pose.position),
                    );
                    let world_mat = DMat4::from_rotation_translation(
                        DQuat::from_xyzw(
                            pose.rotation[0],
                            pose.rotation[1],
                            pose.rotation[2],
                            pose.rotation[3],
                        ),
                        DVec3::from_array(pose.position),
                    );
                    let local = parent_mat.inverse() * world_mat;
                    let (_, rot, trans) = local.to_scale_rotation_translation();
                    entity.transform.translation = trans.to_array().map(normalize_f64);
                    entity.transform.rotation = rot.to_array().map(normalize_f64).into();
                    entity.transform.delta = Delta::default();
                    continue;
                }
            }
            entity.transform.translation = pose.position;
            entity.transform.rotation = pose.rotation.into();
            entity.transform.delta = Delta::default();
        }
        scene
    }

    /// Returns the recorded `schema_version: 1` [`InputLog`] matching headless `play.run`.
    pub fn input_log(&self) -> InputLog {
        InputLog {
            schema_version: INPUT_LOG_SCHEMA_VERSION,
            events: self.recorded_events.clone(),
        }
    }

    /// Builds a [`PlayWindowSummary`] reflecting the completed session state.
    pub fn summary(&self, recorded_to: Option<String>) -> PlayWindowSummary {
        let completed_ticks = self.runtime.completed_ticks();
        PlayWindowSummary {
            tick_rate: self.config.tick_rate,
            completed_ticks,
            time_seconds: normalize_f64(
                (completed_ticks as f64) / f64::from(self.config.tick_rate),
            ),
            seed: self.config.seed,
            entity_count: self.runtime.entities().len(),
            input_count: self.recorded_events.len(),
            final_state_sha256: self.runtime.state_sha256(),
            ended: self.runtime.ended().cloned(),
            recorded_to,
        }
    }
}
