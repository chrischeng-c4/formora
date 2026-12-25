//! Thin OS window runner for `play.window` (#210).
//! All simulation, accumulation, interpolation, and input recording live in `formora_game::play_window`.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::scene::Scene;
use formora_game::play_window::{PlayWindowConfig, PlayWindowSummary};
use std::collections::BTreeMap;
use std::path::Path;

/// Validates `record` path constraints before opening any window.
pub fn validate_record_path(path: &Path, in_project: bool, overwrite: bool) -> Result<()> {
    if in_project {
        return Err(Error::new(
            Code::InputInvalid,
            "/record",
            "recorded input log path must be outside the project folder",
        )
        .hint("choose a path outside --project"));
    }
    if path.exists() && !overwrite {
        return Err(Error::new(
            Code::InputInvalid,
            "/record",
            format!("input log file already exists: {}", path.display()),
        )
        .hint("pass overwrite: true or choose a new path"));
    }
    Ok(())
}

/// Runs the interactive play window and optionally writes the recorded input log on close.
#[cfg(not(feature = "preview"))]
pub fn run_window(
    _scene: &Scene,
    _script_assets: &BTreeMap<String, Vec<u8>>,
    _config: PlayWindowConfig,
    _record: Option<&Path>,
    _overwrite: bool,
) -> Result<PlayWindowSummary> {
    Err(
        Error::new(Code::RenderUnavailable, "", "this build has no play window")
            .hint("rebuild with --features preview"),
    )
}

#[cfg(feature = "preview")]
pub use imp::run_window;

#[cfg(feature = "preview")]
mod imp {
    use super::*;
    use crate::preview::Renderer;
    use formora_game::play_window::{DeviceEvent, NullGamepadSource, PlaySession};
    use formora_game::replay::write_input_log;
    use std::sync::Arc;
    use std::time::Instant;
    use winit::application::ApplicationHandler;
    use winit::dpi::LogicalSize;
    use winit::event::{DeviceEvent as WinitDeviceEvent, ElementState, MouseButton, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::keyboard::PhysicalKey;
    use winit::window::{CursorGrabMode, Window, WindowId};

    fn classify_renderer_error(message: &str) -> Code {
        let lower = message.to_ascii_lowercase();
        if lower.contains("adapter") || lower.contains("no compatible") {
            Code::RenderNoAdapter
        } else {
            Code::RenderFailed
        }
    }

    fn mouse_button_code(button: MouseButton) -> String {
        match button {
            MouseButton::Left => "MouseLeft".into(),
            MouseButton::Right => "MouseRight".into(),
            MouseButton::Middle => "MouseMiddle".into(),
            MouseButton::Back => "MouseBack".into(),
            MouseButton::Forward => "MouseForward".into(),
            MouseButton::Other(n) => format!("Mouse{n}"),
        }
    }

    fn map_key_state(key: PhysicalKey, state: ElementState) -> Option<DeviceEvent> {
        let PhysicalKey::Code(key) = key else {
            return None;
        };
        let code = format!("{key:?}");
        Some(match state {
            ElementState::Pressed => DeviceEvent::KeyDown { code },
            ElementState::Released => DeviceEvent::KeyUp { code },
        })
    }

    fn map_window_event(event: &WindowEvent) -> Option<DeviceEvent> {
        match event {
            WindowEvent::CloseRequested => Some(DeviceEvent::CloseRequested),
            WindowEvent::Focused(false) => Some(DeviceEvent::FocusLost),
            WindowEvent::Focused(true) => Some(DeviceEvent::FocusGained),
            WindowEvent::KeyboardInput { event, .. } => {
                map_key_state(event.physical_key, event.state)
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let code = mouse_button_code(*button);
                match state {
                    ElementState::Pressed => Some(DeviceEvent::MouseButtonDown { code }),
                    ElementState::Released => Some(DeviceEvent::MouseButtonUp { code }),
                }
            }
            _ => None,
        }
    }

    trait PlayHost {
        fn set_cursor_grab(&mut self, locked: bool) -> std::result::Result<(), ()>;
        fn set_cursor_visible(&mut self, visible: bool);
        fn resize(&mut self, width: u32, height: u32) -> Result<()>;
        fn draw(&mut self, scene: &Scene) -> Result<()>;
        fn request_redraw(&mut self);
        fn exit(&mut self);
    }

    struct Controller {
        session: PlaySession,
        gamepad: NullGamepadSource,
        last_frame: Instant,
        grab_applied: bool,
        failure: Option<Error>,
    }

    impl Controller {
        fn new(session: PlaySession) -> Self {
            Self {
                session,
                gamepad: NullGamepadSource,
                last_frame: Instant::now(),
                grab_applied: false,
                failure: None,
            }
        }

        fn sync_cursor_grab(&mut self, host: &mut dyn PlayHost) {
            let want = self.session.cursor_grabbed();
            if want == self.grab_applied {
                return;
            }
            if host.set_cursor_grab(want).is_err() && want {
                let _ = host.set_cursor_grab(false);
            }
            host.set_cursor_visible(!want);
            self.grab_applied = want;
        }

        fn on_window_event(&mut self, host: &mut dyn PlayHost, event: &WindowEvent) {
            if let Some(dev) = map_window_event(event) {
                self.session.handle_event(dev);
                self.sync_cursor_grab(host);
                if self.session.should_close() {
                    host.exit();
                    return;
                }
            }
            match event {
                WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                    if let Err(err) = host.resize(size.width, size.height) {
                        self.failure = Some(err);
                        host.exit();
                    }
                }
                WindowEvent::RedrawRequested => {
                    let now = Instant::now();
                    let dt = now.duration_since(self.last_frame).as_secs_f64();
                    self.last_frame = now;
                    self.on_tick_and_draw(host, dt);
                }
                _ => {}
            }
        }

        fn on_tick_and_draw(&mut self, host: &mut dyn PlayHost, dt: f64) {
            self.session.poll_gamepad(&mut self.gamepad);
            if let Err(err) = self.session.advance_frame(dt) {
                self.failure = Some(err);
                host.exit();
                return;
            }
            self.sync_cursor_grab(host);
            let scene = self.session.display_scene();
            if let Err(err) = host.draw(&scene) {
                self.failure = Some(err);
                host.exit();
            }
        }

        fn on_device_event(&mut self, event: &WinitDeviceEvent) {
            if let WinitDeviceEvent::MouseMotion { delta: (dx, dy) } = event {
                if self.session.cursor_grabbed() || self.session.focused() {
                    self.session
                        .handle_event(DeviceEvent::MouseMotion { dx: *dx, dy: *dy });
                }
            }
        }

        fn on_wait(&self, host: &mut dyn PlayHost) {
            if self.session.should_close() {
                host.exit();
            } else {
                host.request_redraw();
            }
        }
    }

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

        fn window_event(
            &mut self,
            event_loop: &ActiveEventLoop,
            _id: WindowId,
            event: WindowEvent,
        ) {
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
        if let Some(err) = app.ctrl.failure {
            return Err(err);
        }
        let recorded_to = if let Some(path) = record {
            write_input_log(path, &app.ctrl.session.input_log(), overwrite)?;
            Some(path.to_string_lossy().into_owned())
        } else {
            None
        };
        Ok(app.ctrl.session.summary(recorded_to))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use winit::dpi::PhysicalSize;
        use winit::event::DeviceId;

        #[derive(Default)]
        struct MockHost {
            grab_fail: bool,
            resize_fail: bool,
            draw_fail: bool,
            grabs: Vec<bool>,
            visible: Vec<bool>,
            resizes: Vec<(u32, u32)>,
            draws: usize,
            redraws: usize,
            exited: bool,
        }

        impl PlayHost for MockHost {
            fn set_cursor_grab(&mut self, locked: bool) -> std::result::Result<(), ()> {
                self.grabs.push(locked);
                if self.grab_fail && locked {
                    Err(())
                } else {
                    Ok(())
                }
            }
            fn set_cursor_visible(&mut self, visible: bool) {
                self.visible.push(visible);
            }
            fn resize(&mut self, width: u32, height: u32) -> Result<()> {
                self.resizes.push((width, height));
                if self.resize_fail {
                    Err(Error::new(Code::RenderFailed, "", "resize failed"))
                } else {
                    Ok(())
                }
            }
            fn draw(&mut self, _scene: &Scene) -> Result<()> {
                self.draws += 1;
                if self.draw_fail {
                    Err(Error::new(Code::RenderFailed, "", "draw failed"))
                } else {
                    Ok(())
                }
            }
            fn request_redraw(&mut self) {
                self.redraws += 1;
            }
            fn exit(&mut self) {
                self.exited = true;
            }
        }

        #[test]
        fn renderer_error_classification_detects_missing_adapter() {
            assert_eq!(
                classify_renderer_error("No compatible graphics adapter found"),
                Code::RenderNoAdapter
            );
            assert_eq!(classify_renderer_error("surface lost"), Code::RenderFailed);
        }

        #[test]
        fn controller_handles_events_grab_resize_draw_and_errors_headlessly() {
            let scene = formora_game::template::build_template("robot_course")
                .unwrap()
                .scene;
            let session =
                PlaySession::from_scene(&scene, &BTreeMap::new(), PlayWindowConfig::default())
                    .unwrap();
            let mut ctrl = Controller::new(session);
            let mut host = MockHost {
                grab_fail: true,
                ..Default::default()
            };

            ctrl.session.set_cursor_grabbed(true);
            ctrl.sync_cursor_grab(&mut host);
            assert_eq!(host.grabs, vec![true, false]);
            assert_eq!(host.visible, vec![false]);

            ctrl.on_device_event(&WinitDeviceEvent::MouseMotion { delta: (4.0, -2.0) });
            ctrl.on_window_event(
                &mut host,
                &WindowEvent::Resized(PhysicalSize::new(640, 480)),
            );
            assert_eq!(host.resizes, vec![(640, 480)]);
            ctrl.on_window_event(&mut host, &WindowEvent::RedrawRequested);
            assert_eq!(host.draws, 1);
            ctrl.on_wait(&mut host);
            assert_eq!(host.redraws, 1);

            host.draw_fail = true;
            ctrl.on_tick_and_draw(&mut host, 1.0 / 60.0);
            assert!(host.exited);
            assert_eq!(ctrl.failure.take().unwrap().code, Code::RenderFailed);

            host.exited = false;
            host.resize_fail = true;
            ctrl.on_window_event(
                &mut host,
                &WindowEvent::Resized(PhysicalSize::new(320, 240)),
            );
            assert!(host.exited);
            assert_eq!(ctrl.failure.take().unwrap().code, Code::RenderFailed);

            host.exited = false;
            ctrl.on_window_event(&mut host, &WindowEvent::CloseRequested);
            assert!(host.exited);
            host.exited = false;
            ctrl.on_wait(&mut host);
            assert!(host.exited);
        }

        #[test]
        fn mouse_button_and_window_event_mapping_is_headless() {
            use winit::keyboard::{KeyCode, NativeKeyCode};
            assert_eq!(
                map_key_state(PhysicalKey::Code(KeyCode::KeyW), ElementState::Pressed),
                Some(DeviceEvent::KeyDown {
                    code: "KeyW".into()
                })
            );
            assert_eq!(
                map_key_state(PhysicalKey::Code(KeyCode::KeyW), ElementState::Released),
                Some(DeviceEvent::KeyUp {
                    code: "KeyW".into()
                })
            );
            assert_eq!(
                map_key_state(
                    PhysicalKey::Unidentified(NativeKeyCode::Unidentified),
                    ElementState::Pressed
                ),
                None
            );
            assert_eq!(mouse_button_code(MouseButton::Left), "MouseLeft");
            assert_eq!(mouse_button_code(MouseButton::Right), "MouseRight");
            assert_eq!(mouse_button_code(MouseButton::Middle), "MouseMiddle");
            assert_eq!(mouse_button_code(MouseButton::Back), "MouseBack");
            assert_eq!(mouse_button_code(MouseButton::Forward), "MouseForward");
            assert_eq!(mouse_button_code(MouseButton::Other(7)), "Mouse7");
            assert_eq!(
                map_window_event(&WindowEvent::Focused(false)),
                Some(DeviceEvent::FocusLost)
            );
            assert_eq!(
                map_window_event(&WindowEvent::Focused(true)),
                Some(DeviceEvent::FocusGained)
            );
            assert_eq!(
                map_window_event(&WindowEvent::CloseRequested),
                Some(DeviceEvent::CloseRequested)
            );
            assert_eq!(
                map_window_event(&WindowEvent::MouseInput {
                    device_id: DeviceId::dummy(),
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                }),
                Some(DeviceEvent::MouseButtonDown {
                    code: "MouseLeft".into()
                })
            );
            assert_eq!(
                map_window_event(&WindowEvent::MouseInput {
                    device_id: DeviceId::dummy(),
                    state: ElementState::Released,
                    button: MouseButton::Right,
                }),
                Some(DeviceEvent::MouseButtonUp {
                    code: "MouseRight".into()
                })
            );
            assert_eq!(map_window_event(&WindowEvent::RedrawRequested), None);
        }

        #[test]
        fn controller_ignores_zero_resize_and_unfocused_mouse_motion() {
            let scene = formora_game::template::build_template("robot_course")
                .unwrap()
                .scene;
            let session =
                PlaySession::from_scene(&scene, &BTreeMap::new(), PlayWindowConfig::default())
                    .unwrap();
            let mut ctrl = Controller::new(session);
            let mut host = MockHost::default();

            // Zero-size resize is ignored.
            ctrl.on_window_event(&mut host, &WindowEvent::Resized(PhysicalSize::new(0, 0)));
            assert!(host.resizes.is_empty());

            // Unfocused & ungrabbed mouse motion is ignored.
            ctrl.on_window_event(&mut host, &WindowEvent::Focused(false));
            ctrl.on_device_event(&WinitDeviceEvent::MouseMotion {
                delta: (20.0, 20.0),
            });
            ctrl.on_tick_and_draw(&mut host, 1.0 / 60.0);
            assert!(ctrl.session.input_log().events.is_empty());

            // Re-grab then release syncs grab state and cursor visibility cleanly.
            ctrl.session.set_cursor_grabbed(true);
            ctrl.sync_cursor_grab(&mut host);
            ctrl.sync_cursor_grab(&mut host); // idempotent no-op
            ctrl.session.set_cursor_grabbed(false);
            ctrl.sync_cursor_grab(&mut host);
            assert_eq!(host.grabs, vec![true, false]);
            assert_eq!(host.visible, vec![false, true]);
        }
    }
}
