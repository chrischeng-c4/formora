//! Minimal `winit` shell driving `formora_render::view::ViewSession` read-only (#203).
use super::ViewOpenSummary;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_render::preview::RgbaPresenter;
use formora_render::view::{REVISION_POLL_INTERVAL_MS, ViewMode, ViewSession, ViewState};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

struct ViewWindowApp {
    session: ViewSession,
    width: u32,
    height: u32,
    window: Option<Arc<Window>>,
    presenter: Option<RgbaPresenter>,
    failure: Option<Error>,
    reloads: u64,
    dragging_left: bool,
    dragging_middle: bool,
    last_cursor: Option<(f64, f64)>,
    drag_distance: f64,
    dirty: bool,
}

impl ViewWindowApp {
    fn new(session: ViewSession, width: u32, height: u32) -> Self {
        Self {
            session,
            width,
            height,
            window: None,
            presenter: None,
            failure: None,
            reloads: 0,
            dragging_left: false,
            dragging_middle: false,
            last_cursor: None,
            drag_distance: 0.0,
            dirty: true,
        }
    }

    fn summary(&self) -> ViewOpenSummary {
        ViewOpenSummary {
            revision: self.session.revision(),
            mode: self.session.state().mode,
            selected: self.session.state().selected.clone(),
            reloads: self.reloads,
        }
    }
}

impl ApplicationHandler for ViewWindowApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let init = (|| -> Result<()> {
            let window = Arc::new(
                event_loop
                    .create_window(
                        Window::default_attributes()
                            .with_title("Formora — Inspection View (Read-Only)")
                            .with_inner_size(LogicalSize::new(
                                self.width as f64,
                                self.height as f64,
                            )),
                    )
                    .map_err(|e| Error::new(Code::ViewNoDisplay, "", e.to_string()))?,
            );
            let size = window.inner_size();
            let w = size.width.max(1);
            let h = size.height.max(1);
            let presenter = RgbaPresenter::new(window.clone(), w, h)?;
            self.width = w;
            self.height = h;
            self.window = Some(window);
            self.presenter = Some(presenter);
            self.dirty = true;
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
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                self.width = size.width;
                self.height = size.height;
                if let Some(presenter) = self.presenter.as_mut() {
                    presenter.resize(size.width, size.height);
                }
                self.dirty = true;
            }
            WindowEvent::MouseInput { state, button, .. } => match (button, state) {
                (MouseButton::Left, ElementState::Pressed) => {
                    self.dragging_left = true;
                    self.drag_distance = 0.0;
                }
                (MouseButton::Left, ElementState::Released) => {
                    let was_click = self.drag_distance < 4.0;
                    self.dragging_left = false;
                    if was_click {
                        if let Some((cx, cy)) = self.last_cursor {
                            let _ = self.session.pick_pixel(
                                self.width,
                                self.height,
                                cx.max(0.0) as u32,
                                cy.max(0.0) as u32,
                            );
                            self.dirty = true;
                        }
                    }
                }
                (MouseButton::Middle | MouseButton::Right, ElementState::Pressed) => {
                    self.dragging_middle = true;
                }
                (MouseButton::Middle | MouseButton::Right, ElementState::Released) => {
                    self.dragging_middle = false;
                }
                _ => {}
            },
            WindowEvent::CursorMoved { position, .. } => {
                let next = (position.x, position.y);
                if let Some((px, py)) = self.last_cursor {
                    let dx = next.0 - px;
                    let dy = next.1 - py;
                    if self.dragging_left {
                        self.drag_distance += dx.abs() + dy.abs();
                        self.session.orbit(-dx * 0.35, dy * 0.35);
                        self.dirty = true;
                    } else if self.dragging_middle {
                        let scale = self.session.state().camera.distance * 0.002;
                        self.session.pan(-dx * scale, dy * scale);
                        self.dirty = true;
                    }
                }
                self.last_cursor = Some(next);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let scroll = match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(y),
                    MouseScrollDelta::PixelDelta(p) => p.y / 60.0,
                };
                if scroll != 0.0 {
                    let factor = libm::pow(0.9, scroll);
                    self.session.zoom_by_factor(factor);
                    self.dirty = true;
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if let PhysicalKey::Code(key) = event.physical_key {
                    match key {
                        KeyCode::Escape => event_loop.exit(),
                        KeyCode::Digit1 => {
                            self.session.set_mode(ViewMode::Shaded);
                            self.dirty = true;
                        }
                        KeyCode::Digit2 => {
                            self.session.set_mode(ViewMode::Wireframe);
                            self.dirty = true;
                        }
                        KeyCode::Digit3 => {
                            self.session.set_mode(ViewMode::Normal);
                            self.dirty = true;
                        }
                        KeyCode::Digit4 => {
                            self.session.set_mode(ViewMode::ObjectId);
                            self.dirty = true;
                        }
                        KeyCode::Space => {
                            self.session.toggle_play();
                            self.dirty = true;
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(presenter) = self.presenter.as_mut() {
                    match self.session.render_frame(self.width, self.height) {
                        Ok(buf) => {
                            if let Err(err) = presenter.present(&buf) {
                                self.failure = Some(err);
                                event_loop.exit();
                            }
                        }
                        Err(err) => {
                            self.failure = Some(err);
                            event_loop.exit();
                        }
                    }
                }
                self.dirty = false;
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self.session.poll_if_due(now) {
            self.reloads = self.reloads.saturating_add(1);
            self.dirty = true;
        }
        if self.dirty {
            if let Some(window) = self.window.as_ref() {
                window.request_redraw();
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            now + Duration::from_millis(REVISION_POLL_INTERVAL_MS),
        ));
    }
}

pub fn run_window(
    project_path: &Path,
    initial_state: ViewState,
    width: u32,
    height: u32,
) -> Result<ViewOpenSummary> {
    let session = ViewSession::open(project_path, initial_state)?;
    let event_loop =
        EventLoop::new().map_err(|e| Error::new(Code::ViewNoDisplay, "", e.to_string()))?;
    let mut app = ViewWindowApp::new(session, width, height);
    event_loop
        .run_app(&mut app)
        .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;
    if let Some(err) = app.failure {
        return Err(err);
    }
    Ok(app.summary())
}
