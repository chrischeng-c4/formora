//! Minimal OS window adapter forwarding `winit` events to `play_window::controller::Controller`.
use super::controller::{Controller, PlayHost, classify_renderer_error};
use super::finish_session;
use crate::preview::Renderer;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::scene::Scene;
use formora_game::play_window::{PlaySession, PlayWindowConfig, PlayWindowSummary};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{DeviceEvent as WinitDeviceEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{CursorGrabMode, Window, WindowId};

struct WinitHost<'a> {
    window: Option<&'a Window>,
    renderer: Option<&'a mut Renderer>,
    event_loop: &'a ActiveEventLoop,
}

impl PlayHost for WinitHost<'_> {
    fn set_cursor_grab(&mut self, locked: bool) -> std::result::Result<(), ()> {
        let Some(window) = self.window else {
            return Ok(());
        };
        let mode = if locked {
            CursorGrabMode::Locked
        } else {
            CursorGrabMode::None
        };
        window
            .set_cursor_grab(mode)
            .or_else(|_| {
                if locked {
                    window.set_cursor_grab(CursorGrabMode::Confined)
                } else {
                    Ok(())
                }
            })
            .map_err(|_| ())
    }
    fn set_cursor_visible(&mut self, visible: bool) {
        if let Some(window) = self.window {
            window.set_cursor_visible(visible);
        }
    }
    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        if let Some(renderer) = self.renderer.as_mut() {
            renderer
                .resize(width, height)
                .map_err(|e| Error::new(Code::RenderFailed, "", e.0))?;
        }
        Ok(())
    }
    fn draw(&mut self, scene: &Scene) -> Result<()> {
        if let Some(renderer) = self.renderer.as_mut() {
            renderer
                .draw(scene)
                .map_err(|e| Error::new(Code::RenderFailed, "", e.0))?;
        }
        Ok(())
    }
    fn request_redraw(&mut self) {
        if let Some(window) = self.window {
            window.request_redraw();
        }
    }
    fn exit(&mut self) {
        self.event_loop.exit();
    }
}

struct PlayWindowApp {
    ctrl: Controller,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
}

impl ApplicationHandler for PlayWindowApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let init = (|| -> Result<()> {
            let window = Arc::new(
                event_loop
                    .create_window(
                        Window::default_attributes()
                            .with_title("Formora — Play (Esc releases cursor)")
                            .with_inner_size(LogicalSize::new(1280.0, 800.0)),
                    )
                    .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?,
            );
            let size = window.inner_size();
            let renderer = pollster::block_on(Renderer::new(
                Some(window.clone()),
                size.width.max(1),
                size.height.max(1),
            ))
            .map_err(|e| Error::new(classify_renderer_error(&e.0), "", e.0))?;
            self.window = Some(window);
            self.renderer = Some(renderer);
            self.ctrl.last_frame = Instant::now();
            self.ctrl.session.set_cursor_grabbed(true);
            let mut host = WinitHost {
                window: self.window.as_deref(),
                renderer: self.renderer.as_mut(),
                event_loop,
            };
            self.ctrl.sync_cursor_grab(&mut host);
            Ok(())
        })();
        if let Err(err) = init {
            self.ctrl.failure = Some(err);
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let mut host = WinitHost {
            window: self.window.as_deref(),
            renderer: self.renderer.as_mut(),
            event_loop,
        };
        self.ctrl.on_window_event(&mut host, &event);
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _id: winit::event::DeviceId,
        event: WinitDeviceEvent,
    ) {
        self.ctrl.on_device_event(&event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.set_control_flow(ControlFlow::Poll);
        let mut host = WinitHost {
            window: self.window.as_deref(),
            renderer: self.renderer.as_mut(),
            event_loop,
        };
        self.ctrl.on_wait(&mut host);
    }
}

/// Opens the OS play window, drives [`PlaySession`] until closed, and writes `--record` if requested.
pub fn run_window(
    scene: &Scene,
    script_assets: &BTreeMap<String, Vec<u8>>,
    config: PlayWindowConfig,
    record: Option<&Path>,
    overwrite: bool,
) -> Result<PlayWindowSummary> {
    let session = PlaySession::from_scene(scene, script_assets, config)?;
    let event_loop =
        EventLoop::new().map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;
    let mut app = PlayWindowApp {
        ctrl: Controller::new(session),
        window: None,
        renderer: None,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;
    finish_session(&app.ctrl.session, app.ctrl.failure, record, overwrite)
}
