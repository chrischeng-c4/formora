//! Shared headless inspection viewer state, camera controller, lock-free 250 ms revision
//! watcher, and deterministic 3D + HUD compositor (`#203`, `Formora Design`).
//!
//! This module contains zero windowing or CLI dependencies so every crate below `formora`
//! stays headless and testable in CI.
use crate::cpu_raster::{RasterBuffer, RenderCamera, RenderPass, prepare_scene, rasterize_cpu};
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::EvaluatedScene;
use formora_core::operation::{Registry, Result};
use formora_core::project;
use formora_core::scene::{EntityKind, Scene, unknown_entity};
use formora_mesh::surfaces::Surfaces;
use glam::{DVec3, DVec4};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Default viewer image width in pixels.
pub const DEFAULT_VIEW_WIDTH: u32 = 1280;
/// Default viewer image height in pixels.
pub const DEFAULT_VIEW_HEIGHT: u32 = 800;
/// Perspective near plane distance in metres.
pub const NEAR_PLANE: f64 = 0.01;
/// Minimum orbit camera distance in metres (strictly greater than [`NEAR_PLANE`]).
pub const MIN_CAMERA_DISTANCE: f64 = 0.02;
/// Maximum orbit camera distance in metres.
pub const MAX_CAMERA_DISTANCE: f64 = 10_000.0;
/// Minimum/maximum elevation angles in degrees to avoid gimbal singularity at the Z poles.
pub const MIN_ELEVATION_DEGREES: f64 = -89.9;
pub const MAX_ELEVATION_DEGREES: f64 = 89.9;
/// Lock-free disk revision polling interval in milliseconds.
pub const REVISION_POLL_INTERVAL_MS: u64 = 250;
/// Maximum size in bytes of a `view.json` state file.
pub const MAX_VIEW_STATE_BYTES: u64 = 1024 * 1024;

// Formora Design System tokens (Stitch `projects/4117820528698702905`).
const BG_CANVAS: [u8; 3] = [0x16, 0x18, 0x1D];
const CHROME_BG: [u8; 3] = [0x1E, 0x21, 0x28];
const CARD_BG: [u8; 3] = [0x26, 0x2A, 0x33];
const BORDER_COLOR: [u8; 3] = [0x34, 0x39, 0x46];
const TEXT_PRIMARY: [u8; 3] = [0xF3, 0xF5, 0xF8];
const TEXT_MUTED: [u8; 3] = [0x9B, 0xA3, 0xB2];
const ACCENT_SELECT: [u8; 3] = [0x28, 0x5D, 0xE7];
const ACCENT_PIN: [u8; 3] = [0xF0, 0xA4, 0x28];
const ACCENT_SYNC: [u8; 3] = [0x2E, 0xB8, 0x72];
const ACCENT_ERROR: [u8; 3] = [0xE0, 0x4F, 0x5F];

const HEADER_HEIGHT: u32 = 48;
const FOOTER_HEIGHT: u32 = 40;
const LEFT_PANEL_WIDTH: u32 = 240;
const RIGHT_PANEL_WIDTH: u32 = 280;

/// Display mode for the inspection viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    /// Lit shaded 3D view (default).
    #[default]
    Shaded,
    /// Triangle edge wireframe view.
    Wireframe,
    /// World-space surface normals mapped to RGB.
    Normal,
    /// Deterministic unblended entity ID colors paired with `object_id_map`.
    ObjectId,
}

impl ViewMode {
    /// Maps this display mode to the underlying rasterizer pass.
    pub const fn render_pass(self) -> RenderPass {
        match self {
            Self::Shaded => RenderPass::Color,
            Self::Wireframe => RenderPass::Wireframe,
            Self::Normal => RenderPass::Normal,
            Self::ObjectId => RenderPass::ObjectId,
        }
    }

    /// Stable lowercase mode label for HUD and JSON responses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shaded => "shaded",
            Self::Wireframe => "wireframe",
            Self::Normal => "normal",
            Self::ObjectId => "object_id",
        }
    }

    /// Cycles to the next display mode (`shaded -> wireframe -> normal -> object_id`).
    pub const fn next(self) -> Self {
        match self {
            Self::Shaded => Self::Wireframe,
            Self::Wireframe => Self::Normal,
            Self::Normal => Self::ObjectId,
            Self::ObjectId => Self::Shaded,
        }
    }
}

fn default_target() -> [f64; 3] {
    [0.0, 0.0, 0.0]
}
fn default_azimuth() -> f64 {
    35.0
}
fn default_elevation() -> f64 {
    24.0
}
fn default_distance() -> f64 {
    4.0
}
fn default_fov() -> f64 {
    50.0
}
fn default_true() -> bool {
    true
}

/// Normalizes an azimuth angle in degrees into `[0.0, 360.0)`.
pub fn normalize_azimuth_degrees(degrees: f64) -> f64 {
    let wrapped = degrees.rem_euclid(360.0);
    if wrapped == 360.0 || wrapped == -0.0 {
        0.0
    } else {
        wrapped
    }
}

/// Orbit/pan/zoom camera state (right-handed, Z-up, metres, degrees).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewCamera {
    /// Optional scene camera entity ID. When set, overrides orbit coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// Orbit target point in world space (metres).
    #[serde(default = "default_target")]
    pub target: [f64; 3],
    /// Horizontal orbit angle in degrees, normalized to `[0, 360)`.
    #[serde(default = "default_azimuth")]
    pub azimuth_degrees: f64,
    /// Vertical orbit angle in degrees, clamped to `[-89.9, 89.9]`.
    #[serde(default = "default_elevation")]
    pub elevation_degrees: f64,
    /// Orbit distance from `target` in metres (clamped strictly above `0.01 m`).
    #[serde(default = "default_distance")]
    pub distance: f64,
    /// Vertical field of view in degrees.
    #[serde(default = "default_fov")]
    pub fov_degrees: f64,
}

impl Default for ViewCamera {
    fn default() -> Self {
        Self {
            entity: None,
            target: default_target(),
            azimuth_degrees: default_azimuth(),
            elevation_degrees: default_elevation(),
            distance: default_distance(),
            fov_degrees: default_fov(),
        }
    }
}

impl ViewCamera {
    /// World-space eye position computed deterministically with `libm`.
    pub fn position(&self) -> DVec3 {
        let az = normalize_azimuth_degrees(self.azimuth_degrees).to_radians();
        let el = self
            .elevation_degrees
            .clamp(MIN_ELEVATION_DEGREES, MAX_ELEVATION_DEGREES)
            .to_radians();
        let dist = self
            .distance
            .clamp(MIN_CAMERA_DISTANCE, MAX_CAMERA_DISTANCE);
        let sin_el = libm::sin(el);
        let cos_el = libm::cos(el);
        let sin_az = libm::sin(az);
        let cos_az = libm::cos(az);
        let offset = DVec3::new(cos_el * sin_az, -cos_el * cos_az, sin_el) * dist;
        DVec3::from_array(self.target) + offset
    }

    /// Returns `(forward, right, up)` unit basis vectors for the orbit camera.
    pub fn basis(&self) -> (DVec3, DVec3, DVec3) {
        let pos = self.position();
        let target = DVec3::from_array(self.target);
        let raw_fwd = target - pos;
        let fwd_len = libm::sqrt(raw_fwd.length_squared());
        let forward = if fwd_len > 1e-12 {
            raw_fwd / fwd_len
        } else {
            DVec3::Y
        };
        let raw_right = forward.cross(DVec3::Z);
        let right_len = libm::sqrt(raw_right.length_squared());
        let right = if right_len > 1e-12 {
            raw_right / right_len
        } else {
            DVec3::X
        };
        let up = right.cross(forward);
        (forward, right, up)
    }

    /// Orbits around `target` by `(delta_azimuth_deg, delta_elevation_deg)`.
    pub fn orbit(&mut self, delta_azimuth_deg: f64, delta_elevation_deg: f64) {
        self.entity = None;
        if delta_azimuth_deg.is_finite() {
            self.azimuth_degrees =
                normalize_azimuth_degrees(self.azimuth_degrees + delta_azimuth_deg);
        }
        if delta_elevation_deg.is_finite() {
            self.elevation_degrees = (self.elevation_degrees + delta_elevation_deg)
                .clamp(MIN_ELEVATION_DEGREES, MAX_ELEVATION_DEGREES);
        }
    }

    /// Pans `target` along the camera's local right and up axes (metres).
    pub fn pan(&mut self, right_m: f64, up_m: f64) {
        self.entity = None;
        if !right_m.is_finite() || !up_m.is_finite() {
            return;
        }
        let (_, right, up) = self.basis();
        let delta = right * right_m + up * up_m;
        let next = DVec3::from_array(self.target) + delta;
        if next.is_finite() {
            self.target = next.to_array();
        }
    }

    /// Scales camera distance multiplicatively while staying strictly above [`NEAR_PLANE`].
    pub fn zoom_by_factor(&mut self, factor: f64) {
        self.entity = None;
        if factor.is_finite() && factor > 0.0 {
            self.distance =
                (self.distance * factor).clamp(MIN_CAMERA_DISTANCE, MAX_CAMERA_DISTANCE);
        }
    }

    /// Shrinks camera distance by `delta_m` (positive zooms in) while staying strictly above [`NEAR_PLANE`].
    pub fn zoom_by_delta(&mut self, delta_m: f64) {
        self.entity = None;
        if delta_m.is_finite() {
            self.distance =
                (self.distance - delta_m).clamp(MIN_CAMERA_DISTANCE, MAX_CAMERA_DISTANCE);
        }
    }

    /// Returns a normalized copy of this camera with valid angles and clamped distance.
    pub fn normalized(&self) -> Self {
        Self {
            entity: self.entity.clone(),
            target: self.target,
            azimuth_degrees: normalize_azimuth_degrees(self.azimuth_degrees),
            elevation_degrees: self
                .elevation_degrees
                .clamp(MIN_ELEVATION_DEGREES, MAX_ELEVATION_DEGREES),
            distance: self
                .distance
                .clamp(MIN_CAMERA_DISTANCE, MAX_CAMERA_DISTANCE),
            fov_degrees: self.fov_degrees.clamp(1.0, 179.0),
        }
    }

    /// Frames world-space AABB `bounds` symmetrically from the default isometric angle.
    pub fn frame_bounds(bounds: [DVec3; 2]) -> Self {
        let center = (bounds[0] + bounds[1]) * 0.5;
        let extent = bounds[1] - bounds[0];
        let radius = (libm::sqrt(extent.length_squared()) * 0.5).max(0.5);
        let fov = default_fov();
        let half_fov = (fov * 0.5).to_radians();
        let dist = ((radius / libm::tan(half_fov)) * 1.45)
            .clamp(MIN_CAMERA_DISTANCE.max(1.2), MAX_CAMERA_DISTANCE);
        Self {
            entity: None,
            target: center.to_array(),
            azimuth_degrees: default_azimuth(),
            elevation_degrees: default_elevation(),
            distance: dist,
            fov_degrees: fov,
        }
    }

    /// Converts this camera to a [`RenderCamera`] for rasterization at `width × height`.
    pub fn to_render_camera(
        &self,
        evaluated: &EvaluatedScene,
        width: u32,
        height: u32,
        path: &str,
    ) -> Result<RenderCamera> {
        let aspect = (width as f64) / (height.max(1) as f64);
        if let Some(id) = &self.entity {
            let Some(element) = evaluated.elements.get(id) else {
                return Err(Error::new(
                    Code::EntityNotFound,
                    path,
                    format!("camera entity {} does not exist", quoted(id)),
                ));
            };
            let EntityKind::Camera {
                vertical_fov_degrees,
                near,
                far,
            } = element.content
            else {
                return Err(Error::new(
                    Code::InputInvalid,
                    path,
                    format!("entity {} is not a camera", quoted(id)),
                ));
            };
            let world = element.world_matrix();
            let det = world.determinant();
            if !det.is_finite() || det.abs() <= 1e-18 {
                return Err(Error::new(
                    Code::SceneInvalid,
                    path,
                    format!("camera entity {} has a singular transform", quoted(id)),
                ));
            }
            let view = world.inverse();
            let position = world.transform_point3(DVec3::ZERO);
            let fov = vertical_fov_degrees.to_radians();
            let projection = glam::dcamera::rh::proj::directx::perspective(fov, aspect, near, far);
            let view_projection = projection * view;
            if !view_projection.is_finite() || !view_projection.as_mat4().is_finite() {
                return Err(Error::new(
                    Code::SceneInvalid,
                    path,
                    "camera transform exceeds render range",
                ));
            }
            return Ok(RenderCamera {
                view,
                view_rel: view,
                projection,
                view_projection,
                position,
                near,
                far,
                is_ortho: false,
            });
        }

        let norm = self.normalized();
        let position = norm.position();
        let target = DVec3::from_array(norm.target);
        let (_, _, up) = norm.basis();
        let near = NEAR_PLANE;
        let far = (norm.distance * 10.0).max(1000.0);
        let fov = norm.fov_degrees.to_radians();
        let view = glam::dcamera::rh::view::look_at_mat4(position, target, up);
        let projection = glam::dcamera::rh::proj::directx::perspective(fov, aspect, near, far);
        let view_projection = projection * view;
        if !view_projection.is_finite() || !view_projection.as_mat4().is_finite() {
            return Err(Error::new(
                Code::SceneInvalid,
                path,
                "camera transform exceeds render range",
            ));
        }
        Ok(RenderCamera {
            view,
            view_rel: view,
            projection,
            view_projection,
            position,
            near,
            far,
            is_ortho: false,
        })
    }
}

/// Toggleable viewport overlays.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlays {
    /// Draw the Z=0 reference grid in non-`object_id` modes.
    #[serde(default = "default_true")]
    pub grid: bool,
    /// Draw the selected entity's bounding-box highlight in non-`object_id` modes.
    #[serde(default = "default_true")]
    pub selection_outline: bool,
    /// Draw projected `#idx` annotation pins in non-`object_id` modes.
    #[serde(default = "default_true")]
    pub annotations: bool,
    /// Draw translucent Formora Design chrome around the outer viewport edges.
    #[serde(default = "default_true")]
    pub hud: bool,
}

impl Default for ViewOverlays {
    fn default() -> Self {
        Self {
            grid: true,
            selection_outline: true,
            annotations: true,
            hud: true,
        }
    }
}

/// Persisted viewer state (`view.json`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewState {
    /// Orbit or scene camera state.
    #[serde(default)]
    pub camera: ViewCamera,
    /// Active display mode.
    #[serde(default)]
    pub mode: ViewMode,
    /// Optional selected entity ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    /// Viewport overlay flags.
    #[serde(default)]
    pub overlays: ViewOverlays,
}

/// Partial JSON representation used when loading `--state` so omitted `camera` auto-frames.
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewStatePatch {
    /// Optional explicit camera; when omitted the scene bounds are auto-framed.
    #[serde(default)]
    pub camera: Option<ViewCamera>,
    /// Active display mode.
    #[serde(default)]
    pub mode: ViewMode,
    /// Optional selected entity ID.
    #[serde(default)]
    pub selected: Option<String>,
    /// Viewport overlay flags.
    #[serde(default)]
    pub overlays: ViewOverlays,
}

/// `--state` accepts either a path to a JSON file or an inline JSON object.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum ViewStateInput {
    /// Path to a `view.json` file on disk.
    Path(String),
    /// Inline JSON object matching `ViewStatePatch`.
    Inline(Box<ViewStatePatch>),
}

/// Resolves an optional `--state` input into a [`ViewState`] plus whether `camera` was explicit.
pub fn resolve_view_state_input(
    input: Option<&ViewStateInput>,
    path: &str,
) -> Result<(ViewStatePatch, bool)> {
    match input {
        None => Ok((ViewStatePatch::default(), false)),
        Some(ViewStateInput::Inline(patch)) => {
            let explicit = patch.camera.is_some();
            Ok(((**patch).clone(), explicit))
        }
        Some(ViewStateInput::Path(file_path)) => {
            if file_path.is_empty() {
                return Err(Error::new(
                    Code::InputInvalid,
                    path,
                    "state file path must not be empty",
                ));
            }
            let file = std::fs::File::open(file_path).map_err(|e| {
                Error::new(
                    Code::InputInvalid,
                    path,
                    format!("cannot read view state {file_path:?}: {e}"),
                )
            })?;
            let mut bytes = Vec::new();
            file.take(MAX_VIEW_STATE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| {
                    Error::new(
                        Code::InputInvalid,
                        path,
                        format!("cannot read view state {file_path:?}: {e}"),
                    )
                })?;
            if bytes.len() as u64 > MAX_VIEW_STATE_BYTES {
                return Err(Error::new(
                    Code::LimitExceeded,
                    path,
                    format!("view state file exceeds {MAX_VIEW_STATE_BYTES} bytes"),
                ));
            }
            let value = formora_core::json::value_from_slice(&bytes).map_err(|e| {
                Error::new(
                    Code::InputInvalid,
                    path,
                    format!("view state {file_path:?} is not valid JSON: {e}"),
                )
            })?;
            let patch: ViewStatePatch = serde_json::from_value(value).map_err(|e| {
                Error::new(
                    Code::InputInvalid,
                    path,
                    format!("invalid view state {file_path:?}: {e}"),
                )
            })?;
            let explicit = patch.camera.is_some();
            Ok((patch, explicit))
        }
    }
}

/// Finalizes a [`ViewStatePatch`] against a scene (auto-framing when `camera` is omitted).
pub fn materialize_view_state(
    registry: &Registry,
    scene: &Scene,
    patch: ViewStatePatch,
    state_path: &str,
) -> Result<ViewState> {
    let camera = match patch.camera {
        Some(cam) => cam,
        None => auto_frame_camera(registry, scene).unwrap_or_default(),
    };
    let state = ViewState {
        camera,
        mode: patch.mode,
        selected: patch.selected,
        overlays: patch.overlays,
    };
    validate_view_state(scene, &state, state_path)?;
    Ok(state)
}

/// Validates entity references and finite camera parameters in `state`.
pub fn validate_view_state(scene: &Scene, state: &ViewState, state_path: &str) -> Result<()> {
    if let Some(id) = &state.selected {
        if !scene.entities.contains_key(id) {
            return Err(unknown_entity(scene, &format!("{state_path}/selected"), id));
        }
    }
    if let Some(cam_id) = &state.camera.entity {
        let Some(entity) = scene.entities.get(cam_id) else {
            return Err(unknown_entity(
                scene,
                &format!("{state_path}/camera/entity"),
                cam_id,
            ));
        };
        if !matches!(entity.content, EntityKind::Camera { .. }) {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{state_path}/camera/entity"),
                format!("entity {} is not a camera", quoted(cam_id)),
            ));
        }
    }
    if !state.camera.target.iter().all(|v| v.is_finite())
        || !state.camera.azimuth_degrees.is_finite()
        || !state.camera.elevation_degrees.is_finite()
        || !state.camera.distance.is_finite()
        || !state.camera.fov_degrees.is_finite()
    {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{state_path}/camera"),
            "camera parameters must be finite numbers",
        ));
    }
    if state.camera.distance <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{state_path}/camera/distance"),
            format!(
                "camera distance must be positive (clamped to >= {MIN_CAMERA_DISTANCE} m on zoom)"
            ),
        ));
    }
    if !(1.0..=179.0).contains(&state.camera.fov_degrees) {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{state_path}/camera/fov_degrees"),
            "camera fov_degrees must be between 1 and 179 degrees",
        ));
    }
    Ok(())
}

/// Computes world-space AABB `[min, max]` and dimensions `[dx, dy, dz]` for an entity.
pub fn entity_world_bounds(evaluated: &EvaluatedScene, id: &str) -> Option<([DVec3; 2], [f64; 3])> {
    let element = evaluated.elements.get(id)?;
    let world = element.world_matrix();
    let mesh_scene = Scene {
        materials: evaluated.materials.clone(),
        mesh_assets: evaluated
            .meshes
            .iter()
            .map(|(k, v)| (k.clone(), v.mesh.clone()))
            .collect(),
        ..Scene::default()
    };
    let mut surfaces = Surfaces::new(&mesh_scene);
    let mut bounds: Option<(DVec3, DVec3)> = None;
    let mut push = |p: DVec3| {
        if p.is_finite() {
            let (lo, hi) = bounds.unwrap_or((p, p));
            bounds = Some((lo.min(p), hi.max(p)));
        }
    };
    match &element.content {
        EntityKind::Mesh { geometry, .. } => {
            if let Ok(tris) = surfaces.triangles(geometry) {
                for tri in tris.iter() {
                    for p in tri.points {
                        push(world.transform_point3(p));
                    }
                }
            }
        }
        _ => {
            push(world.transform_point3(DVec3::ZERO));
        }
    }
    let (lo, hi) = bounds?;
    let dim = hi - lo;
    Some(([lo, hi], [dim.x, dim.y, dim.z]))
}

/// Computes scene bounds from all visible geometry, or `None` for empty scenes.
fn scene_geometry_bounds(evaluated: &EvaluatedScene) -> Option<[DVec3; 2]> {
    let mesh_scene = Scene {
        materials: evaluated.materials.clone(),
        mesh_assets: evaluated
            .meshes
            .iter()
            .map(|(k, v)| (k.clone(), v.mesh.clone()))
            .collect(),
        ..Scene::default()
    };
    let mut surfaces = Surfaces::new(&mesh_scene);
    let mut bounds: Option<(DVec3, DVec3)> = None;
    for element in evaluated.elements.values() {
        if !element.visible {
            continue;
        }
        if let EntityKind::Mesh { geometry, .. } = &element.content {
            let world = element.world_matrix();
            if let Ok(tris) = surfaces.triangles(geometry) {
                for tri in tris.iter() {
                    for p in tri.points {
                        let wp = world.transform_point3(p);
                        if wp.is_finite() {
                            let (lo, hi) = bounds.unwrap_or((wp, wp));
                            bounds = Some((lo.min(wp), hi.max(wp)));
                        }
                    }
                }
            }
        }
    }
    bounds.map(|(lo, hi)| [lo, hi])
}

/// Auto-frames the scene's visible geometry bounds (or returns the default camera if empty).
pub fn auto_frame_camera(registry: &Registry, scene: &Scene) -> Option<ViewCamera> {
    let evaluated = registry.evaluate(scene).ok()?;
    let bounds = scene_geometry_bounds(&evaluated)?;
    Some(ViewCamera::frame_bounds(bounds))
}

/// Diagnostic overlay state for `Formora Design` error and headless frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    /// Failed to load or validate the project document.
    LoadError,
    /// No compatible GPU adapter is available.
    NoGpu,
    /// No display server is available for interactive windowing.
    NoDisplay,
}

/// Output of the shared inspection viewer compositor.
#[derive(Clone)]
pub struct ViewFrame {
    /// Final composited `RGBA8` frame buffer (same layout for `view.open` and `view.snapshot`).
    pub buffer: RasterBuffer,
    /// Lookup map from `"#rrggbb"` pixel color to entity ID (populated in `object_id` mode).
    pub object_id_map: Option<BTreeMap<String, String>>,
    /// World-space bounding dimensions `[dx, dy, dz]` in metres of the selected entity, if any.
    pub selected_dimensions: Option<[f64; 3]>,
    /// Resolved camera used to draw this frame.
    pub camera: ViewCamera,
}

/// Renders one deterministic frame through the shared `Formora Design` layout & compositor.
pub fn render_view_frame(
    title: &str,
    scene: &Scene,
    state: &ViewState,
    width: u32,
    height: u32,
    playing: bool,
) -> Result<ViewFrame> {
    let registry = Registry::new();
    render_view_frame_with(&registry, title, scene, state, width, height, playing)
}

/// Same as [`render_view_frame`] using a caller-provided [`Registry`] for scene evaluators.
pub fn render_view_frame_with(
    registry: &Registry,
    title: &str,
    scene: &Scene,
    state: &ViewState,
    width: u32,
    height: u32,
    playing: bool,
) -> Result<ViewFrame> {
    validate_view_state(scene, state, "/state")?;
    let evaluated = registry.evaluate(scene)?;
    let camera = state
        .camera
        .to_render_camera(&evaluated, width, height, "/state/camera")?;
    let selected_dimensions = state
        .selected
        .as_deref()
        .and_then(|id| entity_world_bounds(&evaluated, id))
        .map(|(_, dims)| dims);

    let pass = state.mode.render_pass();
    let (mut buffer, object_ids) = match prepare_scene(&evaluated) {
        Ok(render_scene) => {
            let mut buf = rasterize_cpu(&render_scene, &camera, width, height, pass);
            if state.mode == ViewMode::Shaded || state.mode == ViewMode::Wireframe {
                replace_bg_with_canvas(&mut buf);
            }
            (buf, render_scene.object_ids)
        }
        Err(err) if err.code == Code::RenderEmptyScene => {
            let buf = match state.mode {
                ViewMode::ObjectId | ViewMode::Normal => RasterBuffer::blank(width, height, pass),
                ViewMode::Shaded | ViewMode::Wireframe => solid_rgba(width, height, BG_CANVAS),
            };
            (buf, BTreeMap::new())
        }
        Err(err) => return Err(err),
    };

    // Preserve pure unblended RGB ID pixels in object_id mode so pixel-to-ID lookup is exact.
    let preserve_id_pixels = state.mode == ViewMode::ObjectId;

    if !preserve_id_pixels {
        if state.overlays.grid {
            draw_ground_grid(&mut buffer, &camera, width, height);
        }
        if state.overlays.selection_outline {
            if let Some(id) = state.selected.as_deref() {
                if let Some(([lo, hi], _)) = entity_world_bounds(&evaluated, id) {
                    draw_selection_box(&mut buffer, &camera, width, height, lo, hi);
                }
            }
        }
        if state.overlays.annotations {
            draw_annotation_pins(&mut buffer, &camera, width, height, &scene.annotations);
        }
    }

    if state.overlays.hud {
        draw_hud_chrome(
            &mut buffer,
            width,
            height,
            title,
            scene,
            state,
            selected_dimensions,
            &object_ids,
            playing,
            preserve_id_pixels,
        );
    }

    if scene.entities.is_empty() && !preserve_id_pixels {
        draw_empty_overlay(&mut buffer, width, height, scene.revision);
    }

    Ok(ViewFrame {
        buffer,
        object_id_map: (state.mode == ViewMode::ObjectId).then_some(object_ids),
        selected_dimensions,
        camera: state.camera.normalized(),
    })
}

/// Renders a diagnostic screen (`LoadError`, `NoGpu`, or `NoDisplay`) with `Formora Design` tokens.
pub fn render_diagnostic_frame(
    title: &str,
    width: u32,
    height: u32,
    kind: DiagnosticKind,
    error: &Error,
) -> RasterBuffer {
    let mut buffer = solid_rgba(width, height, BG_CANVAS);
    let header_h = HEADER_HEIGHT.min(height / 6).max(20);
    fill_rect_alpha(
        &mut buffer,
        width,
        height,
        0,
        0,
        width,
        header_h,
        CHROME_BG,
        235,
    );
    fill_rect(
        &mut buffer,
        width,
        height,
        0,
        header_h.saturating_sub(1),
        width,
        1,
        BORDER_COLOR,
    );
    draw_text(
        &mut buffer,
        width,
        height,
        14,
        (header_h.saturating_sub(7)) / 2,
        title,
        TEXT_PRIMARY,
        1,
    );

    let (heading, accent) = match kind {
        DiagnosticKind::LoadError => ("LOAD ERROR - 250MS WATCH ACTIVE", ACCENT_ERROR),
        DiagnosticKind::NoGpu => ("NO GPU ADAPTER AVAILABLE", ACCENT_PIN),
        DiagnosticKind::NoDisplay => ("NO DISPLAY SERVER DETECTED", ACCENT_PIN),
    };
    let card_w = (width.saturating_mul(3) / 4).clamp(240.min(width), 620.min(width));
    let card_h = 156u32.min(height.saturating_sub(header_h + 24));
    let card_x = (width.saturating_sub(card_w)) / 2;
    let card_y = (height.saturating_sub(card_h)) / 2;
    fill_rect(
        &mut buffer,
        width,
        height,
        card_x,
        card_y,
        card_w,
        card_h,
        CARD_BG,
    );
    draw_rect_outline(
        &mut buffer,
        width,
        height,
        card_x,
        card_y,
        card_w,
        card_h,
        accent,
    );
    fill_rect(
        &mut buffer,
        width,
        height,
        card_x,
        card_y,
        card_w,
        4,
        accent,
    );

    draw_text(
        &mut buffer,
        width,
        height,
        card_x + 16,
        card_y + 18,
        heading,
        accent,
        1,
    );
    let code_line = format!("CODE: {}", error.code.as_str());
    draw_text(
        &mut buffer,
        width,
        height,
        card_x + 16,
        card_y + 40,
        &code_line,
        TEXT_PRIMARY,
        1,
    );
    if !error.path.is_empty() {
        let path_line = format!("PATH: {}", truncate_chars(&error.path, 58));
        draw_text(
            &mut buffer,
            width,
            height,
            card_x + 16,
            card_y + 58,
            &path_line,
            TEXT_MUTED,
            1,
        );
    }
    let msg_line = truncate_chars(&error.message, 62);
    draw_text(
        &mut buffer,
        width,
        height,
        card_x + 16,
        card_y + 80,
        &msg_line,
        TEXT_PRIMARY,
        1,
    );
    let hint = if error.hint.is_empty() {
        "Use: formora view snapshot --project <dir> --output view.png"
    } else {
        error.hint.as_str()
    };
    let hint_line = truncate_chars(hint, 64);
    draw_text(
        &mut buffer,
        width,
        height,
        card_x + 16,
        card_y + 108,
        &hint_line,
        TEXT_MUTED,
        1,
    );
    buffer
}

/// Read-only unlocked viewer session backing both headless tests and the `winit` shell.
pub struct ViewSession {
    project_path: PathBuf,
    title: String,
    scene: Scene,
    revision: u64,
    state: ViewState,
    playing: bool,
    last_error: Option<Error>,
    last_poll: Instant,
    poll_interval: Duration,
    last_object_id_map: BTreeMap<String, String>,
    registry: Registry,
}

impl ViewSession {
    /// Opens a read-only viewer session on `project_path` without acquiring any write lock.
    pub fn open(project_path: &Path, initial_state: ViewState) -> Result<Self> {
        Self::open_with_registry(project_path, initial_state, Registry::new(), true)
    }

    /// Opens a session with an explicit registry and optional auto-framing of default camera.
    pub fn open_with_registry(
        project_path: &Path,
        mut initial_state: ViewState,
        registry: Registry,
        auto_frame_if_default: bool,
    ) -> Result<Self> {
        let (revision, scene) = project::read(project_path, |s| Ok(s.clone()))?;
        if auto_frame_if_default && initial_state.camera == ViewCamera::default() {
            if let Some(framed) = auto_frame_camera(&registry, &scene) {
                initial_state.camera = framed;
            }
        }
        validate_view_state(&scene, &initial_state, "/state")?;
        let title = project_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "project.formora".into());
        Ok(Self {
            project_path: project_path.to_path_buf(),
            title,
            scene,
            revision,
            state: initial_state,
            playing: false,
            last_error: None,
            last_poll: Instant::now(),
            poll_interval: Duration::from_millis(REVISION_POLL_INTERVAL_MS),
            last_object_id_map: BTreeMap::new(),
            registry,
        })
    }

    /// Current loaded project revision.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Read-only view of the loaded scene.
    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Read-only view of the current viewer state.
    pub fn state(&self) -> &ViewState {
        &self.state
    }

    /// Whether preview playback toggle is currently active.
    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Last load error observed during polling, if any.
    pub fn last_error(&self) -> Option<&Error> {
        self.last_error.as_ref()
    }

    /// Polls `project.json` revision on disk if at least `250 ms` have elapsed since the last poll.
    /// Returns `true` when a new revision was loaded.
    pub fn poll_if_due(&mut self, now: Instant) -> bool {
        if now.duration_since(self.last_poll) < self.poll_interval {
            return false;
        }
        self.last_poll = now;
        self.reload()
    }

    /// Performs an immediate lock-free read and hot-reloads if the on-disk revision changed.
    /// Always preserves camera parameters and display mode.
    pub fn reload(&mut self) -> bool {
        match project::read(&self.project_path, |s| Ok(s.clone())) {
            Ok((rev, scene)) => {
                self.last_error = None;
                if rev != self.revision {
                    self.revision = rev;
                    if let Some(sel) = &self.state.selected {
                        if !scene.entities.contains_key(sel) {
                            self.state.selected = None;
                        }
                    }
                    if let Some(cam_id) = &self.state.camera.entity {
                        if !scene.entities.contains_key(cam_id) {
                            self.state.camera.entity = None;
                        }
                    }
                    self.scene = scene;
                    return true;
                }
                false
            }
            Err(err) => {
                self.last_error = Some(err);
                false
            }
        }
    }

    /// Orbits the camera while preserving target and distance.
    pub fn orbit(&mut self, delta_azimuth_deg: f64, delta_elevation_deg: f64) {
        self.state
            .camera
            .orbit(delta_azimuth_deg, delta_elevation_deg);
    }

    /// Pans the camera target in screen-aligned metres.
    pub fn pan(&mut self, right_m: f64, up_m: f64) {
        self.state.camera.pan(right_m, up_m);
    }

    /// Zooms by a positive factor while staying strictly above [`NEAR_PLANE`].
    pub fn zoom_by_factor(&mut self, factor: f64) {
        self.state.camera.zoom_by_factor(factor);
    }

    /// Zooms by a delta in metres while staying strictly above [`NEAR_PLANE`].
    pub fn zoom_by_delta(&mut self, delta_m: f64) {
        self.state.camera.zoom_by_delta(delta_m);
    }

    /// Switches the active display mode.
    pub fn set_mode(&mut self, mode: ViewMode) {
        self.state.mode = mode;
    }

    /// Toggles the play/pause preview indicator (read-only).
    pub fn toggle_play(&mut self) {
        self.playing = !self.playing;
    }

    /// Selects an entity by ID (validates existence).
    pub fn select_entity(&mut self, id: Option<String>) -> Result<()> {
        if let Some(entity_id) = &id {
            if !self.scene.entities.contains_key(entity_id) {
                return Err(unknown_entity(&self.scene, "/selected", entity_id));
            }
        }
        self.state.selected = id;
        Ok(())
    }

    /// Switches to a named scene camera entity or returns to orbit mode (`None`).
    pub fn switch_camera(&mut self, entity_id: Option<String>) -> Result<()> {
        if let Some(id) = &entity_id {
            let Some(entity) = self.scene.entities.get(id) else {
                return Err(unknown_entity(&self.scene, "/camera/entity", id));
            };
            if !matches!(entity.content, EntityKind::Camera { .. }) {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/camera/entity",
                    format!("entity {} is not a camera", quoted(id)),
                ));
            }
        }
        self.state.camera.entity = entity_id;
        Ok(())
    }

    /// Renders a picking buffer at `(width, height)` and selects the entity under pixel `(x, y)`.
    pub fn pick_pixel(
        &mut self,
        width: u32,
        height: u32,
        x: u32,
        y: u32,
    ) -> Result<Option<String>> {
        if x >= width || y >= height {
            return Ok(None);
        }
        let mut pick_state = self.state.clone();
        pick_state.mode = ViewMode::ObjectId;
        pick_state.overlays = ViewOverlays {
            grid: false,
            selection_outline: false,
            annotations: false,
            hud: false,
        };
        let frame = render_view_frame_with(
            &self.registry,
            &self.title,
            &self.scene,
            &pick_state,
            width,
            height,
            self.playing,
        )?;
        let picked = match (&frame.buffer, &frame.object_id_map) {
            (RasterBuffer::Rgba8 { data, .. }, Some(map)) => {
                let off = ((y as usize) * (width as usize) + (x as usize)) * 4;
                let hex = format!(
                    "#{:02x}{:02x}{:02x}",
                    data[off],
                    data[off + 1],
                    data[off + 2]
                );
                map.get(&hex).cloned()
            }
            _ => None,
        };
        self.state.selected = picked.clone();
        Ok(picked)
    }

    /// Renders the current state (or a Load Error diagnostic frame if the latest reload failed).
    pub fn render_frame(&mut self, width: u32, height: u32) -> Result<RasterBuffer> {
        if let Some(err) = &self.last_error {
            return Ok(render_diagnostic_frame(
                &self.title,
                width,
                height,
                DiagnosticKind::LoadError,
                err,
            ));
        }
        let frame = render_view_frame_with(
            &self.registry,
            &self.title,
            &self.scene,
            &self.state,
            width,
            height,
            self.playing,
        )?;
        if let Some(map) = frame.object_id_map {
            self.last_object_id_map = map;
        }
        Ok(frame.buffer)
    }

    /// Returns the object ID color legend from the most recent `object_id` frame.
    pub fn last_object_id_map(&self) -> &BTreeMap<String, String> {
        &self.last_object_id_map
    }
}

// ---- Deterministic raster overlay & HUD helpers ----

fn solid_rgba(width: u32, height: u32, rgb: [u8; 3]) -> RasterBuffer {
    let count = (width as usize) * (height as usize);
    let mut data = vec![0u8; count * 4];
    for px in data.chunks_exact_mut(4) {
        px[0] = rgb[0];
        px[1] = rgb[1];
        px[2] = rgb[2];
        px[3] = 255;
    }
    RasterBuffer::Rgba8 {
        width,
        height,
        data,
    }
}

fn replace_bg_with_canvas(buffer: &mut RasterBuffer) {
    if let RasterBuffer::Rgba8 { data, .. } = buffer {
        for px in data.chunks_exact_mut(4) {
            if (px[0] == 30 && px[1] == 34 && px[2] == 42)
                || (px[0] == 18 && px[1] == 20 && px[2] == 26)
            {
                px[0] = BG_CANVAS[0];
                px[1] = BG_CANVAS[1];
                px[2] = BG_CANVAS[2];
            }
        }
    }
}

fn project_point_f64(
    camera: &RenderCamera,
    width: u32,
    height: u32,
    p: DVec3,
) -> Option<(f64, f64)> {
    let clip = camera.view_projection * DVec4::new(p.x, p.y, p.z, 1.0);
    if clip.w <= 1e-6 || clip.z < 0.0 || !clip.is_finite() {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    let sx = (ndc.x * 0.5 + 0.5) * (width as f64);
    let sy = (0.5 - ndc.y * 0.5) * (height as f64);
    if !sx.is_finite() || !sy.is_finite() {
        return None;
    }
    Some((sx, sy))
}

fn project_point(camera: &RenderCamera, width: u32, height: u32, p: DVec3) -> Option<(i32, i32)> {
    let (sx, sy) = project_point_f64(camera, width, height, p)?;
    if sx < -1.0 || sy < -1.0 || sx > (width as f64) || sy > (height as f64) {
        return None;
    }
    Some((libm::round(sx) as i32, libm::round(sy) as i32))
}

/// Clips a 2D line segment to `[0, width - 1] × [0, height - 1]` using Cohen-Sutherland in `f64`
/// before converting endpoints to `i64` for Bresenham stepping.
fn clip_segment_to_viewport(
    mut x0: f64,
    mut y0: f64,
    mut x1: f64,
    mut y1: f64,
    width: u32,
    height: u32,
) -> Option<(i64, i64, i64, i64)> {
    if width == 0 || height == 0 {
        return None;
    }
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return None;
    }
    let xmin = 0.0;
    let ymin = 0.0;
    let xmax = (width - 1) as f64;
    let ymax = (height - 1) as f64;

    const INSIDE: u8 = 0;
    const LEFT: u8 = 1;
    const RIGHT: u8 = 2;
    const BOTTOM: u8 = 4;
    const TOP: u8 = 8;

    let outcode = |x: f64, y: f64| -> u8 {
        let mut code = INSIDE;
        if x < xmin {
            code |= LEFT;
        } else if x > xmax {
            code |= RIGHT;
        }
        if y < ymin {
            code |= TOP;
        } else if y > ymax {
            code |= BOTTOM;
        }
        code
    };

    let mut c0 = outcode(x0, y0);
    let mut c1 = outcode(x1, y1);
    for _ in 0..8 {
        if (c0 | c1) == 0 {
            return Some((
                libm::round(x0).clamp(xmin, xmax) as i64,
                libm::round(y0).clamp(ymin, ymax) as i64,
                libm::round(x1).clamp(xmin, xmax) as i64,
                libm::round(y1).clamp(ymin, ymax) as i64,
            ));
        }
        if (c0 & c1) != 0 {
            return None;
        }
        let out = if c0 != 0 { c0 } else { c1 };
        let dx = x1 - x0;
        let dy = y1 - y0;
        let (x, y) = if (out & TOP) != 0 {
            if dy.abs() <= 1e-18 {
                return None;
            }
            (x0 + dx * (ymin - y0) / dy, ymin)
        } else if (out & BOTTOM) != 0 {
            if dy.abs() <= 1e-18 {
                return None;
            }
            (x0 + dx * (ymax - y0) / dy, ymax)
        } else if (out & RIGHT) != 0 {
            if dx.abs() <= 1e-18 {
                return None;
            }
            (xmax, y0 + dy * (xmax - x0) / dx)
        } else {
            if dx.abs() <= 1e-18 {
                return None;
            }
            (xmin, y0 + dy * (xmin - x0) / dx)
        };
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if out == c0 {
            x0 = x;
            y0 = y;
            c0 = outcode(x0, y0);
        } else {
            x1 = x;
            y1 = y;
            c1 = outcode(x1, y1);
        }
    }
    None
}

fn draw_ground_grid(buffer: &mut RasterBuffer, camera: &RenderCamera, width: u32, height: u32) {
    let extent = 6;
    for i in -extent..=extent {
        let f = i as f64;
        let color_x = if i == 0 {
            [0xB0, 0x43, 0x4D]
        } else {
            [0x2A, 0x2F, 0x3A]
        };
        let color_y = if i == 0 {
            [0x3D, 0x99, 0x62]
        } else {
            [0x2A, 0x2F, 0x3A]
        };
        if let (Some(a), Some(b)) = (
            project_point_f64(camera, width, height, DVec3::new(-(extent as f64), f, 0.0)),
            project_point_f64(camera, width, height, DVec3::new(extent as f64, f, 0.0)),
        ) {
            draw_line_under_bg(buffer, width, height, a.0, a.1, b.0, b.1, color_x);
        }
        if let (Some(a), Some(b)) = (
            project_point_f64(camera, width, height, DVec3::new(f, -(extent as f64), 0.0)),
            project_point_f64(camera, width, height, DVec3::new(f, extent as f64, 0.0)),
        ) {
            draw_line_under_bg(buffer, width, height, a.0, a.1, b.0, b.1, color_y);
        }
    }
}

fn draw_selection_box(
    buffer: &mut RasterBuffer,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    lo: DVec3,
    hi: DVec3,
) {
    let corners = [
        DVec3::new(lo.x, lo.y, lo.z),
        DVec3::new(hi.x, lo.y, lo.z),
        DVec3::new(hi.x, hi.y, lo.z),
        DVec3::new(lo.x, hi.y, lo.z),
        DVec3::new(lo.x, lo.y, hi.z),
        DVec3::new(hi.x, lo.y, hi.z),
        DVec3::new(hi.x, hi.y, hi.z),
        DVec3::new(lo.x, hi.y, hi.z),
    ];
    let edges = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    for (a, b) in edges {
        if let (Some(pa), Some(pb)) = (
            project_point_f64(camera, width, height, corners[a]),
            project_point_f64(camera, width, height, corners[b]),
        ) {
            draw_line(buffer, width, height, pa.0, pa.1, pb.0, pb.1, ACCENT_SELECT);
        }
    }
}

fn draw_annotation_pins(
    buffer: &mut RasterBuffer,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    annotations: &[formora_core::scene::Annotation],
) {
    for (idx, note) in annotations.iter().enumerate() {
        let Some((px, py)) = project_point(camera, width, height, DVec3::from_array(note.position))
        else {
            continue;
        };
        if px < 0 || py < 0 || px >= width as i32 || py >= height as i32 {
            continue;
        }
        let label = format!("#{idx}");
        let badge_w = (label.len() as u32) * 6 + 6;
        let badge_h = 13u32;
        let bx = (px as u32).min(width.saturating_sub(badge_w));
        let by = (py as u32).saturating_sub(badge_h + 3);
        fill_rect(buffer, width, height, bx, by, badge_w, badge_h, ACCENT_PIN);
        draw_text(buffer, width, height, bx + 3, by + 3, &label, BG_CANVAS, 1);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal compositor layout helper"
)]
fn draw_hud_chrome(
    buffer: &mut RasterBuffer,
    width: u32,
    height: u32,
    title: &str,
    scene: &Scene,
    state: &ViewState,
    selected_dimensions: Option<[f64; 3]>,
    object_ids: &BTreeMap<String, String>,
    playing: bool,
    preserve_id_pixels: bool,
) {
    if width < 200 || height < 120 {
        return;
    }
    let header_h = HEADER_HEIGHT.min(height / 8).max(20);
    let footer_h = FOOTER_HEIGHT.min(height / 9).max(18);
    let left_w = LEFT_PANEL_WIDTH.min(width / 4);
    let right_w = RIGHT_PANEL_WIDTH.min(width / 4);
    let panel_top = header_h;
    let panel_h = height.saturating_sub(header_h + footer_h);

    let alpha = if preserve_id_pixels { 255 } else { 228 };

    // Top header bar
    fill_rect_alpha(
        buffer, width, height, 0, 0, width, header_h, CHROME_BG, alpha,
    );
    fill_rect(
        buffer,
        width,
        height,
        0,
        header_h.saturating_sub(1),
        width,
        1,
        BORDER_COLOR,
    );
    let ty = (header_h.saturating_sub(7)) / 2;
    let header_left = format!(
        "{}  REV {}  250MS",
        truncate_chars(title, 22),
        scene.revision
    );
    draw_text(buffer, width, height, 12, ty, &header_left, TEXT_PRIMARY, 1);
    fill_rect(
        buffer,
        width,
        height,
        12 + (header_left.len() as u32) * 6 + 6,
        ty + 1,
        5,
        5,
        ACCENT_SYNC,
    );
    let mode_label = format!("MODE: {}", state.mode.as_str().to_ascii_uppercase());
    let mx = width.saturating_sub((mode_label.len() as u32) * 6 + 16);
    if mx > 12 + (header_left.len() as u32) * 6 + 20 {
        draw_text(buffer, width, height, mx, ty, &mode_label, ACCENT_SELECT, 1);
    }

    // Bottom transport bar
    let fy = height.saturating_sub(footer_h);
    fill_rect_alpha(
        buffer, width, height, 0, fy, width, footer_h, CHROME_BG, alpha,
    );
    fill_rect(buffer, width, height, 0, fy, width, 1, BORDER_COLOR);
    let status = if playing {
        "PLAYING (READ-ONLY)"
    } else {
        "PAUSED (READ-ONLY)"
    };
    let fty = fy + (footer_h.saturating_sub(7)) / 2;
    draw_text(buffer, width, height, 12, fty, status, TEXT_MUTED, 1);
    let cam_info = format!(
        "AZ {:.1} EL {:.1} D {:.2}M",
        normalize_azimuth_degrees(state.camera.azimuth_degrees),
        state.camera.elevation_degrees,
        state.camera.distance
    );
    let cx = width.saturating_sub((cam_info.len() as u32) * 6 + 12);
    if cx > 160 {
        draw_text(buffer, width, height, cx, fty, &cam_info, TEXT_MUTED, 1);
    }

    // Left panel: object list & selected entity metrics (or color legend in object_id mode)
    if left_w >= 110 && panel_h >= 60 {
        fill_rect_alpha(
            buffer, width, height, 0, panel_top, left_w, panel_h, CHROME_BG, alpha,
        );
        fill_rect(
            buffer,
            width,
            height,
            left_w.saturating_sub(1),
            panel_top,
            1,
            panel_h,
            BORDER_COLOR,
        );
        draw_text(
            buffer,
            width,
            height,
            10,
            panel_top + 10,
            "OBJECTS",
            TEXT_MUTED,
            1,
        );
        let mut y = panel_top + 26;
        let max_y = panel_top + panel_h.saturating_sub(68);
        for id in scene.entities.keys() {
            if y + 14 > max_y {
                break;
            }
            let is_sel = state.selected.as_deref() == Some(id.as_str());
            if is_sel {
                fill_rect(
                    buffer,
                    width,
                    height,
                    6,
                    y.saturating_sub(2),
                    left_w.saturating_sub(12),
                    12,
                    ACCENT_SELECT,
                );
            }
            let mut text_x = 12u32;
            if state.mode == ViewMode::ObjectId {
                if let Some((hex, _)) = object_ids.iter().find(|(_, v)| v.as_str() == id.as_str()) {
                    let swatch = parse_hex_rgb(hex).unwrap_or(BORDER_COLOR);
                    fill_rect(buffer, width, height, 10, y + 1, 6, 6, swatch);
                    text_x = 20;
                }
            }
            let max_chars = ((left_w.saturating_sub(text_x + 8)) / 6) as usize;
            draw_text(
                buffer,
                width,
                height,
                text_x,
                y,
                &truncate_chars(id, max_chars),
                TEXT_PRIMARY,
                1,
            );
            y += 14;
        }
        if let Some(sel) = &state.selected {
            let card_y = panel_top + panel_h.saturating_sub(58);
            fill_rect(
                buffer,
                width,
                height,
                6,
                card_y,
                left_w.saturating_sub(12),
                50,
                CARD_BG,
            );
            draw_rect_outline(
                buffer,
                width,
                height,
                6,
                card_y,
                left_w.saturating_sub(12),
                50,
                BORDER_COLOR,
            );
            let max_chars = ((left_w.saturating_sub(24)) / 6) as usize;
            draw_text(
                buffer,
                width,
                height,
                12,
                card_y + 8,
                &truncate_chars(sel, max_chars),
                TEXT_PRIMARY,
                1,
            );
            if let Some(d) = selected_dimensions {
                let dim_text = format!("{:.2}X{:.2}X{:.2}M", d[0], d[1], d[2]);
                draw_text(
                    buffer,
                    width,
                    height,
                    12,
                    card_y + 26,
                    &truncate_chars(&dim_text, max_chars),
                    TEXT_MUTED,
                    1,
                );
            }
        }
    }

    // Right panel: annotations feed
    if right_w >= 110 && panel_h >= 60 {
        let rx = width.saturating_sub(right_w);
        fill_rect_alpha(
            buffer, width, height, rx, panel_top, right_w, panel_h, CHROME_BG, alpha,
        );
        fill_rect(
            buffer,
            width,
            height,
            rx,
            panel_top,
            1,
            panel_h,
            BORDER_COLOR,
        );
        let title_str = format!("NOTES ({})", scene.annotations.len());
        draw_text(
            buffer,
            width,
            height,
            rx + 10,
            panel_top + 10,
            &title_str,
            ACCENT_PIN,
            1,
        );
        let mut y = panel_top + 28;
        let max_y = panel_top + panel_h.saturating_sub(16);
        let max_chars = ((right_w.saturating_sub(24)) / 6) as usize;
        for (idx, note) in scene.annotations.iter().enumerate() {
            if y + 32 > max_y {
                break;
            }
            fill_rect(
                buffer,
                width,
                height,
                rx + 6,
                y,
                right_w.saturating_sub(12),
                28,
                CARD_BG,
            );
            draw_rect_outline(
                buffer,
                width,
                height,
                rx + 6,
                y,
                right_w.saturating_sub(12),
                28,
                BORDER_COLOR,
            );
            let head = match &note.entity {
                Some(ent) => format!(
                    "#{idx} {}",
                    truncate_chars(ent, max_chars.saturating_sub(4))
                ),
                None => format!("#{idx} WORLD"),
            };
            draw_text(buffer, width, height, rx + 12, y + 5, &head, ACCENT_PIN, 1);
            draw_text(
                buffer,
                width,
                height,
                rx + 12,
                y + 16,
                &truncate_chars(&note.text, max_chars),
                TEXT_PRIMARY,
                1,
            );
            y += 34;
        }
    }
}

fn draw_empty_overlay(buffer: &mut RasterBuffer, width: u32, height: u32, revision: u64) {
    let card_w = 240u32.min(width.saturating_sub(16));
    let card_h = 64u32.min(height.saturating_sub(16));
    let cx = (width.saturating_sub(card_w)) / 2;
    let cy = (height.saturating_sub(card_h)) / 2;
    fill_rect_alpha(buffer, width, height, cx, cy, card_w, card_h, CARD_BG, 235);
    draw_rect_outline(buffer, width, height, cx, cy, card_w, card_h, BORDER_COLOR);
    let line1 = format!("0 ENTITIES - REV {revision}");
    draw_text(
        buffer,
        width,
        height,
        cx + 16,
        cy + 16,
        &line1,
        TEXT_PRIMARY,
        1,
    );
    draw_text(
        buffer,
        width,
        height,
        cx + 16,
        cy + 36,
        "WATCHING 250MS FOR EDITS",
        TEXT_MUTED,
        1,
    );
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let raw = hex.strip_prefix('#')?;
    if raw.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some([r, g, b])
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn put_px(buffer: &mut RasterBuffer, width: u32, height: u32, x: i32, y: i32, rgb: [u8; 3]) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    if let RasterBuffer::Rgba8 { data, .. } = buffer {
        let off = ((y as usize) * (width as usize) + (x as usize)) * 4;
        data[off] = rgb[0];
        data[off + 1] = rgb[1];
        data[off + 2] = rgb[2];
        data[off + 3] = 255;
    }
}

fn put_px_under_bg(
    buffer: &mut RasterBuffer,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    rgb: [u8; 3],
) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    if let RasterBuffer::Rgba8 { data, .. } = buffer {
        let off = ((y as usize) * (width as usize) + (x as usize)) * 4;
        if data[off] == BG_CANVAS[0]
            && data[off + 1] == BG_CANVAS[1]
            && data[off + 2] == BG_CANVAS[2]
        {
            data[off] = rgb[0];
            data[off + 1] = rgb[1];
            data[off + 2] = rgb[2];
            data[off + 3] = 255;
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "internal pixel blitter")]
fn fill_rect(
    buffer: &mut RasterBuffer,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    rgb: [u8; 3],
) {
    fill_rect_alpha(buffer, width, height, x, y, w, h, rgb, 255);
}

#[expect(clippy::too_many_arguments, reason = "internal pixel blitter")]
fn fill_rect_alpha(
    buffer: &mut RasterBuffer,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    rgb: [u8; 3],
    alpha: u8,
) {
    let x_end = x.saturating_add(w).min(width);
    let y_end = y.saturating_add(h).min(height);
    if let RasterBuffer::Rgba8 { data, .. } = buffer {
        let a = u32::from(alpha);
        let inv_a = 255u32.saturating_sub(a);
        for py in y..y_end {
            let row = (py as usize) * (width as usize);
            for px in x..x_end {
                let off = (row + (px as usize)) * 4;
                if alpha == 255 {
                    data[off] = rgb[0];
                    data[off + 1] = rgb[1];
                    data[off + 2] = rgb[2];
                    data[off + 3] = 255;
                } else {
                    data[off] =
                        ((u32::from(rgb[0]) * a + u32::from(data[off]) * inv_a) / 255) as u8;
                    data[off + 1] =
                        ((u32::from(rgb[1]) * a + u32::from(data[off + 1]) * inv_a) / 255) as u8;
                    data[off + 2] =
                        ((u32::from(rgb[2]) * a + u32::from(data[off + 2]) * inv_a) / 255) as u8;
                    data[off + 3] = 255;
                }
            }
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "internal rect outline helper")]
fn draw_rect_outline(
    buffer: &mut RasterBuffer,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    rgb: [u8; 3],
) {
    if w == 0 || h == 0 {
        return;
    }
    fill_rect(buffer, width, height, x, y, w, 1, rgb);
    fill_rect(buffer, width, height, x, y + h - 1, w, 1, rgb);
    fill_rect(buffer, width, height, x, y, 1, h, rgb);
    fill_rect(buffer, width, height, x + w - 1, y, 1, h, rgb);
}

#[expect(clippy::too_many_arguments, reason = "Bresenham line rasterizer")]
fn draw_line(
    buffer: &mut RasterBuffer,
    width: u32,
    height: u32,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    rgb: [u8; 3],
) {
    let Some((mut x0, mut y0, x1, y1)) = clip_segment_to_viewport(x0, y0, x1, y1, width, height)
    else {
        return;
    };
    let dx = x1.saturating_sub(x0).saturating_abs();
    let dy = -y1.saturating_sub(y0).saturating_abs();
    let sx: i64 = if x0 < x1 { 1 } else { -1 };
    let sy: i64 = if y0 < y1 { 1 } else { -1 };
    let mut err = dx.saturating_add(dy);
    let mut steps = 0usize;
    let max_steps = (width as usize)
        .saturating_add(height as usize)
        .saturating_mul(2)
        + 16;
    while steps < max_steps {
        put_px(buffer, width, height, x0 as i32, y0 as i32, rgb);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = err.saturating_mul(2);
        if e2 >= dy {
            err = err.saturating_add(dy);
            x0 = x0.saturating_add(sx);
        }
        if e2 <= dx {
            err = err.saturating_add(dx);
            y0 = y0.saturating_add(sy);
        }
        steps += 1;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Bresenham line rasterizer under background"
)]
fn draw_line_under_bg(
    buffer: &mut RasterBuffer,
    width: u32,
    height: u32,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    rgb: [u8; 3],
) {
    let Some((mut x0, mut y0, x1, y1)) = clip_segment_to_viewport(x0, y0, x1, y1, width, height)
    else {
        return;
    };
    let dx = x1.saturating_sub(x0).saturating_abs();
    let dy = -y1.saturating_sub(y0).saturating_abs();
    let sx: i64 = if x0 < x1 { 1 } else { -1 };
    let sy: i64 = if y0 < y1 { 1 } else { -1 };
    let mut err = dx.saturating_add(dy);
    let mut steps = 0usize;
    let max_steps = (width as usize)
        .saturating_add(height as usize)
        .saturating_mul(2)
        + 16;
    while steps < max_steps {
        put_px_under_bg(buffer, width, height, x0 as i32, y0 as i32, rgb);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = err.saturating_mul(2);
        if e2 >= dy {
            err = err.saturating_add(dy);
            x0 = x0.saturating_add(sx);
        }
        if e2 <= dx {
            err = err.saturating_add(dx);
            y0 = y0.saturating_add(sy);
        }
        steps += 1;
    }
}

#[expect(clippy::too_many_arguments, reason = "bitmap text helper")]
fn draw_text(
    buffer: &mut RasterBuffer,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    text: &str,
    rgb: [u8; 3],
    scale: u32,
) {
    let mut cursor_x = x;
    for ch in text.chars() {
        let rows = glyph_5x7(ch.to_ascii_uppercase());
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits & (1 << (4 - rx))) != 0 {
                    fill_rect(
                        buffer,
                        width,
                        height,
                        cursor_x + rx * scale,
                        y + (ry as u32) * scale,
                        scale,
                        scale,
                        rgb,
                    );
                }
            }
        }
        cursor_x = cursor_x.saturating_add(6 * scale);
    }
}

/// Minimal built-in 5×7 ASCII bitmap font (no external files, zero provenance issues).
const fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110,
        ],
        '6' => [
            0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        ':' => [
            0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '/' => [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        ' ' => [0b00000; 7],
        _ => [
            0b00000, 0b00000, 0b01110, 0b01010, 0b01110, 0b00000, 0b00000,
        ],
    }
}
