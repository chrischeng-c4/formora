//! Interactive Metal/WebGPU `.glb` PBR preview window with orbit, pan, zoom, and sun control.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::DVec3;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use super::camera::CameraState;
use super::glb::load_glb_file;
use super::gpu::PbrGpuRenderer;
use super::{BackdropMode, RenderGlbOptions};

struct ViewerApp {
    glb_name: String,
    cam: CameraState,
    initial_cam: CameraState,
    opts: RenderGlbOptions,
    initial_opts: RenderGlbOptions,
    window: Option<Arc<Window>>,
    renderer: Option<PbrGpuRenderer>,
    cursor: Option<PhysicalPosition<f64>>,
    dragging_left: bool,
    dragging_right: bool,
    modifiers: ModifiersState,
    capture_path: PathBuf,
    failure: Option<String>,
    pending_scene: Option<super::glb::LoadedGlbScene>,
}

impl ViewerApp {
    fn update_title(&self) {
        let Some(win) = &self.window else {
            return;
        };
        let az = self.cam.azimuth_rad.to_degrees();
        let el = self.cam.elevation_rad.to_degrees();
        win.set_title(&format!(
            "Formora PBR — {} | az={az:.1}° el={el:.1}° sun=({:.0}°,{:.0}°) | Drag orbit · Right pan · Scroll zoom · Shift+Drag sun · O ocean · B backdrop · S capture · R reset",
            self.glb_name, self.opts.sun_azim_deg, self.opts.sun_elev_deg
        ));
    }

    fn orbit(&mut self, dx: f64, dy: f64) {
        if self.modifiers.shift_key() {
            self.opts.sun_azim_deg = (self.opts.sun_azim_deg + dx as f32 * 0.4) % 360.0;
            self.opts.sun_elev_deg = (self.opts.sun_elev_deg - dy as f32 * 0.25).clamp(4.0, 88.0);
        } else {
            self.cam.azimuth_rad -= dx * 0.006;
            self.cam.elevation_rad = (self.cam.elevation_rad + dy * 0.005).clamp(-1.45, 1.54);
        }
        self.update_title();
    }

    fn pan(&mut self, dx: f64, dy: f64) {
        let view_dir = DVec3::new(
            self.cam.elevation_rad.cos() * self.cam.azimuth_rad.cos(),
            self.cam.elevation_rad.cos() * self.cam.azimuth_rad.sin(),
            self.cam.elevation_rad.sin(),
        )
        .normalize();
        let up_ref = if view_dir.z.abs() > 0.999 {
            DVec3::Y
        } else {
            DVec3::Z
        };
        let right = up_ref.cross(view_dir).normalize();
        let up = view_dir.cross(right).normalize();
        let speed = self.cam.distance * 0.0012;
        self.cam.target -= right * (dx * speed);
        self.cam.target += up * (dy * speed);
    }
}

impl ApplicationHandler<()> for ViewerApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let init = (|| -> Result<(), String> {
            let win = Arc::new(
                event_loop
                    .create_window(
                        Window::default_attributes()
                            .with_title("Formora PBR")
                            .with_inner_size(LogicalSize::new(
                                self.opts.width as f64,
                                self.opts.height as f64,
                            )),
                    )
                    .map_err(|e| e.to_string())?,
            );
            let sz = win.inner_size();
            let mut renderer = pollster::block_on(PbrGpuRenderer::new(
                Some(win.clone()),
                sz.width.max(1),
                sz.height.max(1),
                self.opts.msaa_samples,
            ))?;
            if let Some(scene) = self.pending_scene.take() {
                renderer.upload_scene(&scene)?;
            }
            self.window = Some(win);
            self.renderer = Some(renderer);
            self.update_title();
            Ok(())
        })();
        if let Err(err) = init {
            self.failure = Some(err);
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(sz) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(sz.width, sz.height);
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                self.modifiers = m.state();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let down = state == ElementState::Pressed;
                match button {
                    MouseButton::Left => self.dragging_left = down,
                    MouseButton::Right | MouseButton::Middle => self.dragging_right = down,
                    _ => {}
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(prev) = self.cursor {
                    let dx = position.x - prev.x;
                    let dy = position.y - prev.y;
                    if self.dragging_left {
                        self.orbit(dx, dy);
                    } else if self.dragging_right {
                        self.pan(dx, dy);
                    }
                }
                self.cursor = Some(position);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let scroll_y = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64 * 1.2,
                    MouseScrollDelta::PixelDelta(pos) => pos.y * 0.02,
                };
                let factor = (1.0 - scroll_y * 0.08).clamp(0.5, 2.0);
                self.cam.distance = (self.cam.distance * factor).clamp(
                    self.cam.base_fit_distance * 0.05,
                    self.cam.base_fit_distance * 20.0,
                );
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match &event.logical_key {
                    Key::Named(NamedKey::Escape) => event_loop.exit(),
                    _ if event.physical_key == PhysicalKey::Code(KeyCode::KeyO) => {
                        self.opts.ocean_horizon = !self.opts.ocean_horizon;
                        self.update_title();
                    }
                    _ if event.physical_key == PhysicalKey::Code(KeyCode::KeyB) => {
                        self.opts.backdrop = match self.opts.backdrop {
                            BackdropMode::Sky => BackdropMode::Studio,
                            BackdropMode::Studio => BackdropMode::Sky,
                        };
                        self.update_title();
                    }
                    _ if event.physical_key == PhysicalKey::Code(KeyCode::KeyR) => {
                        self.cam = self.initial_cam.clone();
                        self.opts = self.initial_opts.clone();
                        self.update_title();
                    }
                    _ if event.physical_key == PhysicalKey::Code(KeyCode::KeyS) => {
                        if let Some(r) = &self.renderer {
                            if let Err(err) =
                                r.capture_png(&self.cam, &self.opts, &self.capture_path)
                            {
                                eprintln!("Capture failed: {err}");
                            } else {
                                eprintln!("Captured {}", self.capture_path.display());
                            }
                        }
                    }
                    _ => {}
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(r) = &mut self.renderer {
                    if let Err(err) = r.draw_window(&self.cam, &self.opts) {
                        self.failure = Some(err);
                        event_loop.exit();
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(16),
        ));
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }
}

pub fn preview_glb(glb_path: &Path, opts: &RenderGlbOptions) -> Result<(), String> {
    opts.validate()?;
    if !glb_path.is_file() {
        return Err(format!("Input GLB not found: {}", glb_path.display()));
    }
    let scene = load_glb_file(glb_path)?;
    let (bmin, bmax) = if opts.focus_core {
        (scene.core_bbox_min, scene.core_bbox_max)
    } else {
        (scene.full_bbox_min, scene.full_bbox_max)
    };
    let cam = CameraState::fit_from_options(bmin, bmax, opts);
    let event_loop = EventLoop::new().map_err(|e| format!("EventLoop error: {e}"))?;
    let mut app = ViewerApp {
        glb_name: glb_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("scene.glb")
            .to_string(),
        cam: cam.clone(),
        initial_cam: cam,
        opts: opts.clone(),
        initial_opts: opts.clone(),
        window: None,
        renderer: None,
        cursor: None,
        dragging_left: false,
        dragging_right: false,
        modifiers: ModifiersState::empty(),
        capture_path: std::env::temp_dir().join("formora-pbr-capture.png"),
        failure: None,
        pending_scene: Some(scene),
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Window run error: {e}"))?;
    if let Some(err) = app.failure {
        Err(err)
    } else {
        Ok(())
    }
}
