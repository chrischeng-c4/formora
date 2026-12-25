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
use super::glb::{LoadedGlbScene, load_glb_file};
use super::gpu::PbrGpuRenderer;
use super::{BackdropMode, RenderGlbOptions};

trait ViewerHost {
    fn set_title(&mut self, title: &str);
    fn request_redraw(&mut self);
    fn exit(&mut self);
    fn resize(&mut self, width: u32, height: u32);
    fn draw(&mut self, cam: &CameraState, opts: &RenderGlbOptions) -> Result<(), String>;
    fn capture(
        &mut self,
        cam: &CameraState,
        opts: &RenderGlbOptions,
        path: &Path,
    ) -> Result<(), String>;
}

struct ViewerState {
    glb_name: String,
    cam: CameraState,
    initial_cam: CameraState,
    opts: RenderGlbOptions,
    initial_opts: RenderGlbOptions,
    cursor: Option<PhysicalPosition<f64>>,
    dragging_left: bool,
    dragging_right: bool,
    modifiers: ModifiersState,
    capture_path: PathBuf,
    failure: Option<String>,
    pending_scene: Option<LoadedGlbScene>,
}

impl ViewerState {
    fn from_glb(glb_path: &Path, opts: &RenderGlbOptions) -> Result<Self, String> {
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
        Ok(Self {
            glb_name: glb_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("scene.glb")
                .to_string(),
            cam: cam.clone(),
            initial_cam: cam,
            opts: opts.clone(),
            initial_opts: opts.clone(),
            cursor: None,
            dragging_left: false,
            dragging_right: false,
            modifiers: ModifiersState::empty(),
            capture_path: std::env::temp_dir().join("formora-pbr-capture.png"),
            failure: None,
            pending_scene: Some(scene),
        })
    }

    fn title_text(&self) -> String {
        let az = self.cam.azimuth_rad.to_degrees();
        let el = self.cam.elevation_rad.to_degrees();
        format!(
            "Formora PBR — {} | az={az:.1}° el={el:.1}° sun=({:.0}°,{:.0}°) | Drag orbit · Right pan · Scroll zoom · Shift+Drag sun · O ocean · B backdrop · S capture · R reset",
            self.glb_name, self.opts.sun_azim_deg, self.opts.sun_elev_deg
        )
    }

    fn update_title(&self, host: &mut dyn ViewerHost) {
        host.set_title(&self.title_text());
    }

    fn orbit(&mut self, host: &mut dyn ViewerHost, dx: f64, dy: f64) {
        if self.modifiers.shift_key() {
            self.opts.sun_azim_deg = (self.opts.sun_azim_deg + dx as f32 * 0.4) % 360.0;
            self.opts.sun_elev_deg = (self.opts.sun_elev_deg - dy as f32 * 0.25).clamp(4.0, 88.0);
        } else {
            self.cam.azimuth_rad -= dx * 0.006;
            self.cam.elevation_rad = (self.cam.elevation_rad + dy * 0.005).clamp(-1.45, 1.54);
        }
        self.update_title(host);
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

    fn zoom(&mut self, delta: MouseScrollDelta) {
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

    fn on_mouse_input(&mut self, state: ElementState, button: MouseButton) {
        let down = state == ElementState::Pressed;
        match button {
            MouseButton::Left => self.dragging_left = down,
            MouseButton::Right | MouseButton::Middle => self.dragging_right = down,
            _ => {}
        }
    }

    fn on_cursor_moved(&mut self, host: &mut dyn ViewerHost, position: PhysicalPosition<f64>) {
        if let Some(prev) = self.cursor {
            let dx = position.x - prev.x;
            let dy = position.y - prev.y;
            if self.dragging_left {
                self.orbit(host, dx, dy);
            } else if self.dragging_right {
                self.pan(dx, dy);
            }
        }
        self.cursor = Some(position);
    }

    fn on_key_pressed(
        &mut self,
        host: &mut dyn ViewerHost,
        logical_key: &Key,
        physical_key: PhysicalKey,
    ) {
        match logical_key {
            Key::Named(NamedKey::Escape) => host.exit(),
            _ if physical_key == PhysicalKey::Code(KeyCode::KeyO) => {
                self.opts.ocean_horizon = !self.opts.ocean_horizon;
                self.update_title(host);
            }
            _ if physical_key == PhysicalKey::Code(KeyCode::KeyB) => {
                self.opts.backdrop = match self.opts.backdrop {
                    BackdropMode::Sky => BackdropMode::Studio,
                    BackdropMode::Studio => BackdropMode::Sky,
                };
                self.update_title(host);
            }
            _ if physical_key == PhysicalKey::Code(KeyCode::KeyR) => {
                self.cam = self.initial_cam.clone();
                self.opts = self.initial_opts.clone();
                self.update_title(host);
            }
            _ if physical_key == PhysicalKey::Code(KeyCode::KeyS) => {
                if let Err(err) = host.capture(&self.cam, &self.opts, &self.capture_path) {
                    eprintln!("Capture failed: {err}");
                } else {
                    eprintln!("Captured {}", self.capture_path.display());
                }
            }
            _ => {}
        }
    }

    fn on_window_event(&mut self, host: &mut dyn ViewerHost, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => host.exit(),
            WindowEvent::Resized(sz) => host.resize(sz.width, sz.height),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::MouseInput { state, button, .. } => self.on_mouse_input(state, button),
            WindowEvent::CursorMoved { position, .. } => self.on_cursor_moved(host, position),
            WindowEvent::MouseWheel { delta, .. } => self.zoom(delta),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.on_key_pressed(host, &event.logical_key, event.physical_key);
            }
            WindowEvent::RedrawRequested => {
                if let Err(err) = host.draw(&self.cam, &self.opts) {
                    self.failure = Some(err);
                    host.exit();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&self, host: &mut dyn ViewerHost) -> ControlFlow {
        host.request_redraw();
        ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(16))
    }
}

struct WinitViewerHost<'a> {
    window: &'a mut Option<Arc<Window>>,
    renderer: &'a mut Option<PbrGpuRenderer>,
    event_loop: &'a ActiveEventLoop,
}

impl ViewerHost for WinitViewerHost<'_> {
    fn set_title(&mut self, title: &str) {
        if let Some(win) = self.window.as_ref() {
            win.set_title(title);
        }
    }

    fn request_redraw(&mut self) {
        if let Some(win) = self.window.as_ref() {
            win.request_redraw();
        }
    }

    fn exit(&mut self) {
        self.event_loop.exit();
    }

    fn resize(&mut self, width: u32, height: u32) {
        if let Some(r) = self.renderer.as_mut() {
            r.resize(width, height);
        }
    }

    fn draw(&mut self, cam: &CameraState, opts: &RenderGlbOptions) -> Result<(), String> {
        if let Some(r) = self.renderer.as_mut() {
            r.draw_window(cam, opts)?;
        }
        Ok(())
    }

    fn capture(
        &mut self,
        cam: &CameraState,
        opts: &RenderGlbOptions,
        path: &Path,
    ) -> Result<(), String> {
        if let Some(r) = self.renderer.as_ref() {
            r.capture_png(cam, opts, path)?;
        }
        Ok(())
    }
}

struct ViewerApp {
    state: ViewerState,
    window: Option<Arc<Window>>,
    renderer: Option<PbrGpuRenderer>,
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
                                self.state.opts.width as f64,
                                self.state.opts.height as f64,
                            )),
                    )
                    .map_err(|e| e.to_string())?,
            );
            let sz = win.inner_size();
            let mut renderer = pollster::block_on(PbrGpuRenderer::new(
                Some(win.clone()),
                sz.width.max(1),
                sz.height.max(1),
                self.state.opts.msaa_samples,
            ))?;
            if let Some(scene) = self.state.pending_scene.take() {
                renderer.upload_scene(&scene)?;
            }
            self.window = Some(win);
            self.renderer = Some(renderer);
            let mut host = WinitViewerHost {
                window: &mut self.window,
                renderer: &mut self.renderer,
                event_loop,
            };
            self.state.update_title(&mut host);
            Ok(())
        })();
        if let Err(err) = init {
            self.state.failure = Some(err);
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let mut host = WinitViewerHost {
            window: &mut self.window,
            renderer: &mut self.renderer,
            event_loop,
        };
        self.state.on_window_event(&mut host, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let mut host = WinitViewerHost {
            window: &mut self.window,
            renderer: &mut self.renderer,
            event_loop,
        };
        let flow = self.state.about_to_wait(&mut host);
        event_loop.set_control_flow(flow);
    }
}

pub fn preview_glb(glb_path: &Path, opts: &RenderGlbOptions) -> Result<(), String> {
    let state = ViewerState::from_glb(glb_path, opts)?;
    let event_loop = EventLoop::new().map_err(|e| format!("EventLoop error: {e}"))?;
    let mut app = ViewerApp {
        state,
        window: None,
        renderer: None,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Window run error: {e}"))?;
    match app.state.failure {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalSize;
    use winit::event::DeviceId;

    #[derive(Default)]
    struct MockViewerHost {
        titles: Vec<String>,
        redraws: usize,
        exited: bool,
        resizes: Vec<(u32, u32)>,
        draw_err: Option<String>,
        draws: usize,
        capture_err: Option<String>,
        captures: Vec<PathBuf>,
    }

    impl ViewerHost for MockViewerHost {
        fn set_title(&mut self, title: &str) {
            self.titles.push(title.to_string());
        }
        fn request_redraw(&mut self) {
            self.redraws += 1;
        }
        fn exit(&mut self) {
            self.exited = true;
        }
        fn resize(&mut self, width: u32, height: u32) {
            self.resizes.push((width, height));
        }
        fn draw(&mut self, _cam: &CameraState, _opts: &RenderGlbOptions) -> Result<(), String> {
            self.draws += 1;
            match &self.draw_err {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }
        fn capture(
            &mut self,
            _cam: &CameraState,
            _opts: &RenderGlbOptions,
            path: &Path,
        ) -> Result<(), String> {
            self.captures.push(path.to_path_buf());
            match &self.capture_err {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }
    }

    fn write_min_glb(path: &Path) {
        let mut bin = Vec::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let gltf = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "mesh": 0 }],
            "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }],
            "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 36 }],
            "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" }],
            "buffers": [{ "byteLength": 36 }]
        });
        let mut text = serde_json::to_vec(&gltf).unwrap();
        while text.len() % 4 != 0 {
            text.push(b' ');
        }
        let total = 12 + 8 + text.len() + 8 + bin.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        out.extend_from_slice(&text);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn from_glb_validates_options_missing_file_and_focus_modes() {
        let dir = std::env::temp_dir().join(format!("formora-winglb-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let missing = dir.join("missing.glb");
        let opts = RenderGlbOptions::default();
        assert!(ViewerState::from_glb(&missing, &opts).is_err());

        let mut bad_opts = opts.clone();
        bad_opts.width = 0;
        assert!(ViewerState::from_glb(&missing, &bad_opts).is_err());

        let glb = dir.join("tri.glb");
        write_min_glb(&glb);
        let s_full = ViewerState::from_glb(&glb, &opts).unwrap();
        assert_eq!(s_full.glb_name, "tri.glb");
        assert!(s_full.title_text().contains("tri.glb"));

        let mut core_opts = opts.clone();
        core_opts.focus_core = true;
        let _s_core = ViewerState::from_glb(&glb, &core_opts).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn orbit_pan_zoom_keys_resize_redraw_and_exit_work_headless() {
        let opts = RenderGlbOptions::default();
        let cam = CameraState::fit_from_options([0.0; 3], [1.0; 3], &opts);
        let mut state = ViewerState {
            glb_name: "demo.glb".into(),
            cam: cam.clone(),
            initial_cam: cam,
            opts: opts.clone(),
            initial_opts: opts,
            cursor: None,
            dragging_left: false,
            dragging_right: false,
            modifiers: ModifiersState::empty(),
            capture_path: PathBuf::from("/tmp/demo-cap.png"),
            failure: None,
            pending_scene: None,
        };
        let mut host = MockViewerHost::default();

        // Resize, modifiers, cursor move baseline
        state.on_window_event(&mut host, WindowEvent::Resized(PhysicalSize::new(640, 480)));
        assert_eq!(host.resizes, [(640, 480)]);
        state.on_window_event(
            &mut host,
            WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: PhysicalPosition::new(100.0, 100.0),
            },
        );

        // Left drag orbits camera
        state.on_window_event(
            &mut host,
            WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state: ElementState::Pressed,
                button: MouseButton::Left,
            },
        );
        let az0 = state.cam.azimuth_rad;
        state.on_cursor_moved(&mut host, PhysicalPosition::new(120.0, 90.0));
        assert_ne!(state.cam.azimuth_rad, az0);
        state.on_window_event(&mut host, WindowEvent::Focused(true));

        // Shift+Left drag moves sun
        state.on_window_event(
            &mut host,
            WindowEvent::ModifiersChanged(ModifiersState::SHIFT.into()),
        );
        let sun0 = state.opts.sun_azim_deg;
        state.on_cursor_moved(&mut host, PhysicalPosition::new(140.0, 80.0));
        assert_ne!(state.opts.sun_azim_deg, sun0);
        state.on_mouse_input(ElementState::Released, MouseButton::Left);

        // Right drag pans target (both regular and near-vertical view)
        state.on_mouse_input(ElementState::Pressed, MouseButton::Right);
        let target0 = state.cam.target;
        state.on_cursor_moved(&mut host, PhysicalPosition::new(150.0, 100.0));
        assert_ne!(state.cam.target, target0);
        state.cam.elevation_rad = std::f64::consts::FRAC_PI_2;
        state.pan(5.0, -5.0);
        state.on_mouse_input(ElementState::Released, MouseButton::Middle);
        state.on_mouse_input(ElementState::Pressed, MouseButton::Other(4));

        // Zoom both LineDelta and PixelDelta
        let d0 = state.cam.distance;
        state.on_window_event(
            &mut host,
            WindowEvent::MouseWheel {
                device_id: DeviceId::dummy(),
                delta: MouseScrollDelta::LineDelta(0.0, 1.0),
                phase: winit::event::TouchPhase::Moved,
            },
        );
        assert!(state.cam.distance < d0);
        let d1 = state.cam.distance;
        state.zoom(MouseScrollDelta::PixelDelta(PhysicalPosition::new(
            0.0, -10.0,
        )));
        assert!(state.cam.distance > d1);

        // Keys: O, B (twice), S (ok + err), R, unknown, Escape
        state.on_key_pressed(
            &mut host,
            &Key::Character("o".into()),
            PhysicalKey::Code(KeyCode::KeyO),
        );
        assert!(state.opts.ocean_horizon);
        state.on_key_pressed(
            &mut host,
            &Key::Character("b".into()),
            PhysicalKey::Code(KeyCode::KeyB),
        );
        assert_eq!(state.opts.backdrop, BackdropMode::Studio);
        state.on_key_pressed(
            &mut host,
            &Key::Character("b".into()),
            PhysicalKey::Code(KeyCode::KeyB),
        );
        assert_eq!(state.opts.backdrop, BackdropMode::Sky);

        state.on_key_pressed(
            &mut host,
            &Key::Character("s".into()),
            PhysicalKey::Code(KeyCode::KeyS),
        );
        host.capture_err = Some("disk full".into());
        state.on_key_pressed(
            &mut host,
            &Key::Character("s".into()),
            PhysicalKey::Code(KeyCode::KeyS),
        );
        assert_eq!(host.captures.len(), 2);

        state.on_key_pressed(
            &mut host,
            &Key::Character("r".into()),
            PhysicalKey::Code(KeyCode::KeyR),
        );
        assert!(!state.opts.ocean_horizon);
        state.on_key_pressed(
            &mut host,
            &Key::Character("x".into()),
            PhysicalKey::Code(KeyCode::KeyX),
        );

        // Redraw ok, redraw err exits & records failure
        state.on_window_event(&mut host, WindowEvent::RedrawRequested);
        assert_eq!(host.draws, 1);
        assert!(!host.exited);
        host.draw_err = Some("gpu lost".into());
        state.on_window_event(&mut host, WindowEvent::RedrawRequested);
        assert!(host.exited);
        assert_eq!(state.failure.as_deref(), Some("gpu lost"));

        host.exited = false;
        state.on_key_pressed(
            &mut host,
            &Key::Named(NamedKey::Escape),
            PhysicalKey::Code(KeyCode::Escape),
        );
        assert!(host.exited);
        host.exited = false;
        state.on_window_event(&mut host, WindowEvent::CloseRequested);
        assert!(host.exited);

        let _flow = state.about_to_wait(&mut host);
        assert_eq!(host.redraws, 1);
    }
}
