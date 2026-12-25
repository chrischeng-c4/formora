//! Headless controller and validation for `play.window` (#210).
//! All simulation, accumulation, interpolation, and input recording live in `formora_game::play_window`.
//! The minimal `winit` event-loop adapter lives in `play_window/winit_shell.rs`.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_game::play_window::{PlaySession, PlayWindowSummary};
use formora_game::replay::write_input_log;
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
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(Error::new(
            Code::InputInvalid,
            "/record",
            "record path needs a filename",
        )
        .hint("choose a file path outside --project"));
    }
    if path.is_dir() {
        return Err(Error::new(
            Code::InputInvalid,
            "/record",
            format!("record path is a directory: {}", path.display()),
        )
        .hint("choose a file path, not a directory"));
    }
    if path.symlink_metadata().is_ok() && !overwrite {
        return Err(Error::new(
            Code::InputInvalid,
            "/record",
            format!("input log file already exists: {}", path.display()),
        )
        .hint("pass overwrite: true or choose a new path"));
    }
    Ok(())
}

/// Finalizes a finished play session, returning any fatal window/renderer error or writing
/// `--record` with errors mapped to JSON pointer `"/record"`.
pub fn finish_session(
    session: &PlaySession,
    failure: Option<Error>,
    record: Option<&Path>,
    overwrite: bool,
) -> Result<PlayWindowSummary> {
    if let Some(err) = failure {
        return Err(err);
    }
    let recorded_to = if let Some(path) = record {
        write_input_log(path, &session.input_log(), overwrite).map_err(|mut err| {
            err.path = "/record".into();
            err
        })?;
        Some(path.to_string_lossy().into_owned())
    } else {
        None
    };
    Ok(session.summary(recorded_to))
}

/// Runs the interactive play window and optionally writes the recorded input log on close.
#[cfg(not(feature = "preview"))]
pub fn run_window(
    _scene: &formora_core::scene::Scene,
    _script_assets: &std::collections::BTreeMap<String, Vec<u8>>,
    _config: formora_game::play_window::PlayWindowConfig,
    _record: Option<&Path>,
    _overwrite: bool,
) -> Result<PlayWindowSummary> {
    Err(
        Error::new(Code::RenderUnavailable, "", "this build has no play window")
            .hint("rebuild with --features preview"),
    )
}

#[cfg(feature = "preview")]
mod winit_shell;

#[cfg(feature = "preview")]
pub use winit_shell::run_window;

#[cfg(feature = "preview")]
pub(crate) mod controller {
    use super::*;
    use formora_core::scene::Scene;
    use formora_game::play_window::{DeviceEvent, NullGamepadSource};
    use std::time::Instant;
    use winit::event::{DeviceEvent as WinitDeviceEvent, ElementState, MouseButton, WindowEvent};
    use winit::keyboard::PhysicalKey;

    pub(crate) fn classify_renderer_error(message: &str) -> Code {
        let lower = message.to_ascii_lowercase();
        if lower.contains("adapter") || lower.contains("no compatible") {
            Code::RenderNoAdapter
        } else {
            Code::RenderFailed
        }
    }

    pub(crate) fn mouse_button_code(button: MouseButton) -> String {
        match button {
            MouseButton::Left => "MouseLeft".into(),
            MouseButton::Right => "MouseRight".into(),
            MouseButton::Middle => "MouseMiddle".into(),
            MouseButton::Back => "MouseBack".into(),
            MouseButton::Forward => "MouseForward".into(),
            MouseButton::Other(n) => format!("Mouse{n}"),
        }
    }

    pub(crate) fn map_key_state(key: PhysicalKey, state: ElementState) -> Option<DeviceEvent> {
        let PhysicalKey::Code(key) = key else {
            return None;
        };
        let code = format!("{key:?}");
        Some(match state {
            ElementState::Pressed => DeviceEvent::KeyDown { code },
            ElementState::Released => DeviceEvent::KeyUp { code },
        })
    }

    pub(crate) fn map_window_event(event: &WindowEvent) -> Option<DeviceEvent> {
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

    pub(crate) trait PlayHost {
        fn set_cursor_grab(&mut self, locked: bool) -> std::result::Result<(), ()>;
        fn set_cursor_visible(&mut self, visible: bool);
        fn resize(&mut self, width: u32, height: u32) -> Result<()>;
        fn draw(&mut self, scene: &Scene) -> Result<()>;
        fn request_redraw(&mut self);
        fn exit(&mut self);
    }

    pub(crate) struct Controller {
        pub(crate) session: PlaySession,
        gamepad: NullGamepadSource,
        pub(crate) last_frame: Instant,
        grab_applied: bool,
        pub(crate) failure: Option<Error>,
    }

    impl Controller {
        pub(crate) fn new(session: PlaySession) -> Self {
            Self {
                session,
                gamepad: NullGamepadSource,
                last_frame: Instant::now(),
                grab_applied: false,
                failure: None,
            }
        }

        pub(crate) fn sync_cursor_grab(&mut self, host: &mut dyn PlayHost) {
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

        pub(crate) fn on_window_event(&mut self, host: &mut dyn PlayHost, event: &WindowEvent) {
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

        pub(crate) fn on_tick_and_draw(&mut self, host: &mut dyn PlayHost, dt: f64) {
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

        pub(crate) fn on_device_event(&mut self, event: &WinitDeviceEvent) {
            if let WinitDeviceEvent::MouseMotion { delta: (dx, dy) } = event {
                if self.session.cursor_grabbed() || self.session.focused() {
                    self.session
                        .handle_event(DeviceEvent::MouseMotion { dx: *dx, dy: *dy });
                }
            }
        }

        pub(crate) fn on_wait(&self, host: &mut dyn PlayHost) {
            if self.session.should_close() {
                host.exit();
            } else {
                host.request_redraw();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use formora_game::play_window::PlayWindowConfig;
        use std::collections::BTreeMap;
        use winit::dpi::PhysicalSize;
        use winit::event::DeviceId;
        use winit::keyboard::{KeyCode, NativeKeyCode};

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

            ctrl.on_window_event(&mut host, &WindowEvent::Resized(PhysicalSize::new(0, 0)));
            assert!(host.resizes.is_empty());

            ctrl.on_window_event(&mut host, &WindowEvent::Focused(false));
            ctrl.on_device_event(&WinitDeviceEvent::MouseMotion {
                delta: (20.0, 20.0),
            });
            ctrl.on_tick_and_draw(&mut host, 1.0 / 60.0);
            assert!(ctrl.session.input_log().events.is_empty());

            ctrl.session.set_cursor_grabbed(true);
            ctrl.sync_cursor_grab(&mut host);
            ctrl.sync_cursor_grab(&mut host);
            ctrl.session.set_cursor_grabbed(false);
            ctrl.sync_cursor_grab(&mut host);
            assert_eq!(host.grabs, vec![true, false]);
            assert_eq!(host.visible, vec![false, true]);
        }
    }
}
