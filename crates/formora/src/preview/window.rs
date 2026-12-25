use super::{Playback, Renderer, math};
use crate::scene::{Annotation, Command, Result, Scene, SceneError};
use crate::session::{ApplyRequest, Session};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, Ime, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

enum Event {
    Stop,
}

struct Draft {
    entity: String,
    position: [f64; 3],
    text: String,
}

trait PreviewHost {
    fn viewport(&self) -> Option<(u32, u32)>;
    fn set_title(&mut self, title: &str);
    fn set_ime_allowed(&mut self, allowed: bool);
    fn request_redraw(&mut self);
    fn exit(&mut self);
    fn read_clipboard(&mut self) -> Result<String>;
    fn resize(&mut self, width: u32, height: u32) -> Result<()>;
    fn draw(&mut self, scene: &Scene) -> Result<()>;
    fn capture(&mut self, scene: &Scene, path: &Path) -> Result<()>;
}

struct PreviewState {
    session: Arc<Mutex<Session>>,
    playback: Playback,
    cursor: Option<PhysicalPosition<f64>>,
    modifiers: ModifiersState,
    draft: Option<Draft>,
    composing: bool,
    last_frame: Instant,
    last_title: Instant,
    displayed_title: String,
    capture: PathBuf,
    capture_first: bool,
    failure: Option<SceneError>,
    last_error: String,
}

impl PreviewState {
    fn new(session: Arc<Mutex<Session>>, playback: Playback, capture: Option<PathBuf>) -> Self {
        let now = Instant::now();
        Self {
            session,
            playback,
            cursor: None,
            modifiers: ModifiersState::empty(),
            draft: None,
            composing: false,
            last_frame: now,
            last_title: now,
            displayed_title: String::new(),
            capture_first: capture.is_some(),
            capture: capture.unwrap_or_else(|| std::env::temp_dir().join("formora-preview.png")),
            failure: None,
            last_error: String::new(),
        }
    }

    fn format_title(&self) -> String {
        if let Some(draft) = &self.draft {
            format!(
                "Formora — Note: {}  |  Enter saves · Esc cancels",
                draft.text
            )
        } else {
            let door = self
                .playback
                .scene
                .doors
                .values()
                .next()
                .map(|d| {
                    format!(
                        "Door {:.0}% · {:.2}s  |  ",
                        d.progress * 100.0,
                        d.duration_seconds
                    )
                })
                .unwrap_or_default();
            let state = if self.playback.playing {
                "Pause"
            } else {
                "Play"
            };
            format!("Formora — {door}Click door · Space {state} · Shift+click note · S capture")
        }
    }

    fn title(&mut self, host: &mut dyn PreviewHost) {
        self.last_error.clear();
        if host.viewport().is_none() {
            return;
        }
        let title = self.format_title();
        if title != self.displayed_title {
            host.set_title(&title);
            self.displayed_title = title;
        }
        self.last_title = Instant::now();
    }

    fn show_error(&mut self, host: &mut dyn PreviewHost, error: SceneError) {
        self.playback.playing = false;
        if self.last_error != error.0 {
            eprintln!("Preview: {error}");
            self.last_error = error.0.clone();
        }
        if host.viewport().is_some() {
            let title = format!("Formora — {error}");
            if title != self.displayed_title {
                host.set_title(&title);
                self.displayed_title = title;
            }
        }
    }

    fn click(&mut self, host: &mut dyn PreviewHost) -> Result<()> {
        let Some(cursor) = self.cursor else {
            return Ok(());
        };
        let Some((width, height)) = host.viewport() else {
            return Ok(());
        };
        let (origin, direction) =
            math::ray(&self.playback.scene, width, height, cursor.x, cursor.y)?;
        if let Some(hit) = math::pick(&self.playback.scene, origin, direction)? {
            if self.modifiers.shift_key() {
                self.draft = Some(Draft {
                    entity: hit.entity,
                    position: hit.position.to_array(),
                    text: String::new(),
                });
                host.set_ime_allowed(true);
            } else if let Some(door) = math::door_for_entity(&self.playback.scene, &hit.entity) {
                self.playback.toggle_door(&door)?;
            }
        }
        self.title(host);
        Ok(())
    }

    fn save_note(&mut self, host: &mut dyn PreviewHost) -> Result<()> {
        let Some(draft) = &self.draft else {
            return Ok(());
        };
        if draft.text.trim().is_empty() {
            return Err(SceneError("Type a note, then press Enter.".into()));
        }
        {
            let mut session = self
                .session
                .lock()
                .map_err(|_| SceneError("scene session is unavailable".into()))?;
            let revision = session.scene().revision;
            session.apply(ApplyRequest {
                expected_revision: revision,
                commands: vec![Command::Annotate {
                    annotation: Annotation {
                        entity: Some(draft.entity.clone()),
                        position: draft.position,
                        text: draft.text.clone(),
                    },
                }],
            })?;
            self.playback.sync(session.scene())?;
        }
        self.draft = None;
        self.composing = false;
        host.set_ime_allowed(false);
        self.title(host);
        Ok(())
    }

    fn capture(&mut self, host: &mut dyn PreviewHost) -> Result<()> {
        if host.viewport().is_some() {
            host.capture(&self.playback.scene, &self.capture)?;
            eprintln!("Captured {}", self.capture.display());
        }
        Ok(())
    }

    fn frame(&mut self, host: &mut dyn PreviewHost) -> Result<()> {
        {
            let session = self
                .session
                .lock()
                .map_err(|_| SceneError("scene session is unavailable".into()))?;
            if session.scene().revision != self.playback.scene.revision {
                self.last_error.clear();
            }
            self.playback.sync(session.scene())?;
        }
        let now = Instant::now();
        let delta = now.duration_since(self.last_frame).as_secs_f64();
        self.last_frame = now;
        self.playback.advance(delta)?;
        if host.viewport().is_some() {
            host.draw(&self.playback.scene)?;
        }
        if self.capture_first {
            self.capture(host)?;
            self.capture_first = false;
        }
        if self.last_error.is_empty() && self.last_title.elapsed() > Duration::from_millis(200) {
            self.title(host);
        }
        Ok(())
    }

    fn on_key_pressed(
        &mut self,
        host: &mut dyn PreviewHost,
        logical_key: &Key,
        physical_key: PhysicalKey,
        text: Option<&str>,
    ) -> Result<()> {
        if self.draft.is_some() {
            match logical_key {
                _ if physical_key == PhysicalKey::Code(KeyCode::KeyV)
                    && (self.modifiers.super_key() || self.modifiers.control_key()) =>
                {
                    match host.read_clipboard() {
                        Ok(clip) => {
                            self.draft
                                .as_mut()
                                .expect("draft exists")
                                .text
                                .extend(clip.chars().filter(|c| !c.is_control()));
                            self.composing = false;
                            self.title(host);
                            Ok(())
                        }
                        Err(error) => Err(error),
                    }
                }
                Key::Named(NamedKey::Enter) if !self.composing => self.save_note(host),
                Key::Named(NamedKey::Escape) => {
                    self.draft = None;
                    self.composing = false;
                    host.set_ime_allowed(false);
                    self.title(host);
                    Ok(())
                }
                Key::Named(NamedKey::Backspace) if !self.composing => {
                    self.draft.as_mut().expect("draft exists").text.pop();
                    self.title(host);
                    Ok(())
                }
                _ => {
                    if !self.composing
                        && !self.modifiers.control_key()
                        && !self.modifiers.super_key()
                    {
                        if let Some(typed) = text {
                            self.draft
                                .as_mut()
                                .expect("draft exists")
                                .text
                                .extend(typed.chars().filter(|c| !c.is_control()));
                        }
                    }
                    self.title(host);
                    Ok(())
                }
            }
        } else {
            match logical_key {
                Key::Named(NamedKey::Space) => {
                    self.playback.playing = !self.playback.playing;
                    self.title(host);
                    Ok(())
                }
                Key::Named(NamedKey::Escape) => {
                    host.exit();
                    Ok(())
                }
                _ if physical_key == PhysicalKey::Code(KeyCode::KeyS) => self.capture(host),
                _ if physical_key == PhysicalKey::Code(KeyCode::KeyR) => {
                    match self.session.lock() {
                        Ok(session) => {
                            self.playback = Playback::new(session.scene());
                            Ok(())
                        }
                        Err(_) => Err(SceneError("scene session is unavailable".into())),
                    }
                }
                _ => Ok(()),
            }
        }
    }

    fn on_window_event(&mut self, host: &mut dyn PreviewHost, event: WindowEvent) {
        let result = match event {
            WindowEvent::CloseRequested => {
                host.exit();
                Ok(())
            }
            WindowEvent::Resized(size) => {
                if let Err(error) = host.resize(size.width, size.height) {
                    eprintln!("{error}");
                }
                Ok(())
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some(position);
                Ok(())
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                Ok(())
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => self.click(host),
            WindowEvent::RedrawRequested => self.frame(host),
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                self.composing = !text.is_empty();
                Ok(())
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                if let Some(draft) = &mut self.draft {
                    draft.text.push_str(&text);
                }
                self.composing = false;
                self.title(host);
                Ok(())
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.on_key_pressed(
                    host,
                    &event.logical_key,
                    event.physical_key,
                    event.text.as_deref(),
                )
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            self.show_error(host, error);
        }
    }

    fn about_to_wait(&self, host: &mut dyn PreviewHost) -> ControlFlow {
        host.request_redraw();
        ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(16))
    }
}

struct EventHost<'a> {
    window: &'a mut Option<Arc<Window>>,
    renderer: &'a mut Option<Renderer>,
    event_loop: &'a ActiveEventLoop,
}

impl PreviewHost for EventHost<'_> {
    fn viewport(&self) -> Option<(u32, u32)> {
        self.renderer.as_ref().map(|r| (r.width, r.height))
    }

    fn set_title(&mut self, title: &str) {
        if let Some(window) = self.window.as_ref() {
            window.set_title(title);
        }
    }

    fn set_ime_allowed(&mut self, allowed: bool) {
        if let Some(window) = self.window.as_ref() {
            window.set_ime_allowed(allowed);
        }
    }

    fn request_redraw(&mut self) {
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    fn exit(&mut self) {
        self.event_loop.exit();
    }

    fn read_clipboard(&mut self) -> Result<String> {
        arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.get_text())
            .map_err(|error| SceneError(format!("Cannot paste note: {error}")))
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.resize(width, height)?;
        }
        Ok(())
    }

    fn draw(&mut self, scene: &Scene) -> Result<()> {
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.draw(scene)?;
        }
        Ok(())
    }

    fn capture(&mut self, scene: &Scene, path: &Path) -> Result<()> {
        if let Some(renderer) = self.renderer.as_ref() {
            renderer.capture(scene, path)?;
        }
        Ok(())
    }
}

struct App {
    state: PreviewState,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
}

impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let initialized = (|| -> Result<()> {
            let window = Arc::new(
                event_loop
                    .create_window(
                        Window::default_attributes()
                            .with_title("Formora")
                            .with_inner_size(LogicalSize::new(1280.0, 800.0)),
                    )
                    .map_err(|e| SceneError(e.to_string()))?,
            );
            let size = window.inner_size();
            let renderer = pollster::block_on(Renderer::new(
                Some(window.clone()),
                size.width.max(1),
                size.height.max(1),
            ))?;
            eprintln!("Preview GPU: {}", renderer.adapter);
            self.window = Some(window);
            self.renderer = Some(renderer);
            self.state.last_frame = Instant::now();
            let mut host = EventHost {
                window: &mut self.window,
                renderer: &mut self.renderer,
                event_loop,
            };
            self.state.title(&mut host);
            Ok(())
        })();
        if let Err(error) = initialized {
            self.state.failure = Some(error);
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _event: Event) {
        event_loop.exit();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let mut host = EventHost {
            window: &mut self.window,
            renderer: &mut self.renderer,
            event_loop,
        };
        self.state.on_window_event(&mut host, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let mut host = EventHost {
            window: &mut self.window,
            renderer: &mut self.renderer,
            event_loop,
        };
        let flow = self.state.about_to_wait(&mut host);
        event_loop.set_control_flow(flow);
    }
}

pub fn run(session: Session, mcp: bool, capture: Option<PathBuf>) -> Result<()> {
    let event_loop = EventLoop::<Event>::with_user_event()
        .build()
        .map_err(|e| SceneError(e.to_string()))?;
    let playback = Playback::new(session.scene());
    let shared = Arc::new(Mutex::new(session));
    if mcp {
        let session = shared.clone();
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            if let Err(error) = crate::agent::mcp_serve_shared(session, stdin.lock(), stdout.lock())
            {
                eprintln!("MCP: {error}");
            }
            let _ = proxy.send_event(Event::Stop);
        });
    }
    let mut app = App {
        state: PreviewState::new(shared, playback, capture),
        window: None,
        renderer: None,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| SceneError(e.to_string()))?;
    match app.state.failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::room_demo;
    use winit::dpi::PhysicalSize;

    struct MockHost {
        viewport: Option<(u32, u32)>,
        titles: Vec<String>,
        ime_states: Vec<bool>,
        redraws: usize,
        exited: bool,
        clipboard: std::result::Result<String, String>,
        resizes: Vec<(u32, u32)>,
        resize_err: Option<String>,
        draws: usize,
        captures: Vec<PathBuf>,
    }

    impl Default for MockHost {
        fn default() -> Self {
            Self {
                viewport: None,
                titles: Vec::new(),
                ime_states: Vec::new(),
                redraws: 0,
                exited: false,
                clipboard: Ok(String::new()),
                resizes: Vec::new(),
                resize_err: None,
                draws: 0,
                captures: Vec::new(),
            }
        }
    }

    impl PreviewHost for MockHost {
        fn viewport(&self) -> Option<(u32, u32)> {
            self.viewport
        }
        fn set_title(&mut self, title: &str) {
            self.titles.push(title.to_string());
        }
        fn set_ime_allowed(&mut self, allowed: bool) {
            self.ime_states.push(allowed);
        }
        fn request_redraw(&mut self) {
            self.redraws += 1;
        }
        fn exit(&mut self) {
            self.exited = true;
        }
        fn read_clipboard(&mut self) -> Result<String> {
            self.clipboard.clone().map_err(SceneError)
        }
        fn resize(&mut self, width: u32, height: u32) -> Result<()> {
            self.resizes.push((width, height));
            if let Some(msg) = &self.resize_err {
                return Err(SceneError(msg.clone()));
            }
            self.viewport = Some((width, height));
            Ok(())
        }
        fn draw(&mut self, _scene: &Scene) -> Result<()> {
            self.draws += 1;
            Ok(())
        }
        fn capture(&mut self, _scene: &Scene, path: &Path) -> Result<()> {
            self.captures.push(path.to_path_buf());
            Ok(())
        }
    }

    fn make_state(capture: Option<PathBuf>) -> PreviewState {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "formora-preview-window-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::create_dir_all(&dir);
        let scene_path = dir.join("scene.json");
        let scene = room_demo().unwrap();
        scene.save(&scene_path).unwrap();
        let session = Session::open(&scene_path).unwrap();
        let playback = Playback::new(session.scene());
        PreviewState::new(Arc::new(Mutex::new(session)), playback, capture)
    }

    #[test]
    fn title_error_resize_redraw_capture_and_controls_work_headless() {
        let mut host = MockHost {
            viewport: None,
            clipboard: Ok("pasted\ntext".into()),
            ..Default::default()
        };
        let mut state = make_state(Some(PathBuf::from("/tmp/mock-cap.png")));

        // No viewport: title/click/capture are safe no-ops
        state.title(&mut host);
        assert!(host.titles.is_empty());
        state.click(&mut host).unwrap();
        state.save_note(&mut host).unwrap();
        state.capture(&mut host).unwrap();
        assert!(host.captures.is_empty());

        // Cursor without viewport
        state.on_window_event(
            &mut host,
            WindowEvent::CursorMoved {
                device_id: winit::event::DeviceId::dummy(),
                position: PhysicalPosition::new(400.0, 300.0),
            },
        );
        state.click(&mut host).unwrap();

        // Enable viewport & resize error path
        host.viewport = Some((800, 600));
        host.resize_err = Some("resize boom".into());
        state.on_window_event(&mut host, WindowEvent::Resized(PhysicalSize::new(640, 480)));
        host.resize_err = None;
        state.on_window_event(&mut host, WindowEvent::Resized(PhysicalSize::new(800, 600)));
        assert_eq!(host.resizes.len(), 2);

        // Title updates once and deduplicates
        state.title(&mut host);
        assert_eq!(host.titles.len(), 1);
        assert!(host.titles[0].contains("Door"));
        assert!(host.titles[0].contains("Play"));
        state.title(&mut host);
        assert_eq!(host.titles.len(), 1);

        // Error display sets playing=false and updates title
        state.playback.playing = true;
        state.show_error(&mut host, SceneError("boom".into()));
        assert!(!state.playback.playing);
        assert_eq!(host.titles.last().unwrap(), "Formora — boom");
        state.show_error(&mut host, SceneError("boom".into()));
        assert_eq!(host.titles.len(), 2);

        // Space toggles play, S captures, R resets, unknown key is no-op, Escape exits
        state
            .on_key_pressed(
                &mut host,
                &Key::Named(NamedKey::Space),
                PhysicalKey::Code(KeyCode::Space),
                None,
            )
            .unwrap();
        assert!(state.playback.playing);
        assert!(host.titles.last().unwrap().contains("Pause"));
        state
            .on_key_pressed(
                &mut host,
                &Key::Character("s".into()),
                PhysicalKey::Code(KeyCode::KeyS),
                None,
            )
            .unwrap();
        assert_eq!(host.captures.len(), 1);
        state
            .on_key_pressed(
                &mut host,
                &Key::Character("r".into()),
                PhysicalKey::Code(KeyCode::KeyR),
                None,
            )
            .unwrap();
        assert!(!state.playback.playing);
        state
            .on_key_pressed(
                &mut host,
                &Key::Character("x".into()),
                PhysicalKey::Code(KeyCode::KeyX),
                None,
            )
            .unwrap();

        // RedrawRequested triggers capture_first & title refresh after 200ms
        state.last_title = Instant::now() - Duration::from_millis(300);
        state.last_error.clear();
        {
            let mut s = state.session.lock().unwrap();
            let rev = s.scene().revision;
            s.apply(ApplyRequest {
                expected_revision: rev,
                commands: vec![Command::Annotate {
                    annotation: Annotation {
                        entity: None,
                        position: [0.0, 0.0, 0.0],
                        text: "sync".into(),
                    },
                }],
            })
            .unwrap();
        }
        state.on_window_event(&mut host, WindowEvent::RedrawRequested);
        assert_eq!(host.draws, 1);
        assert!(!state.capture_first);
        assert_eq!(host.captures.len(), 2);

        // about_to_wait & CloseRequested
        let _flow = state.about_to_wait(&mut host);
        assert_eq!(host.redraws, 1);
        state.on_window_event(&mut host, WindowEvent::CloseRequested);
        assert!(host.exited);
        host.exited = false;
        state
            .on_key_pressed(
                &mut host,
                &Key::Named(NamedKey::Escape),
                PhysicalKey::Code(KeyCode::Escape),
                None,
            )
            .unwrap();
        assert!(host.exited);
    }

    #[test]
    fn draft_typing_ime_paste_save_and_cancel_paths() {
        let mut host = MockHost {
            viewport: Some((800, 600)),
            clipboard: Ok("clip\t!".into()),
            ..Default::default()
        };
        let mut state = make_state(None);
        state.draft = Some(Draft {
            entity: "door_panel".into(),
            position: [0.0, 0.0, 1.0],
            text: String::new(),
        });

        // Empty note rejected
        assert!(state.save_note(&mut host).is_err());

        // IME preedit blocks Enter/Backspace/typing
        state.on_window_event(&mut host, WindowEvent::Ime(Ime::Preedit("a".into(), None)));
        assert!(state.composing);
        state
            .on_key_pressed(
                &mut host,
                &Key::Character("z".into()),
                PhysicalKey::Code(KeyCode::KeyZ),
                Some("z"),
            )
            .unwrap();
        assert_eq!(state.draft.as_ref().unwrap().text, "");

        // IME commit clears composing and appends text
        state.on_window_event(&mut host, WindowEvent::Ime(Ime::Commit("hi".into())));
        assert!(!state.composing);
        assert_eq!(state.draft.as_ref().unwrap().text, "hi");

        // Regular key typing + backspace
        state
            .on_key_pressed(
                &mut host,
                &Key::Character(" ".into()),
                PhysicalKey::Code(KeyCode::Space),
                Some(" \n"),
            )
            .unwrap();
        state
            .on_key_pressed(
                &mut host,
                &Key::Named(NamedKey::Backspace),
                PhysicalKey::Code(KeyCode::Backspace),
                None,
            )
            .unwrap();
        assert_eq!(state.draft.as_ref().unwrap().text, "hi");

        // Ctrl+V paste success & failure
        state.modifiers = ModifiersState::CONTROL;
        state
            .on_key_pressed(
                &mut host,
                &Key::Character("v".into()),
                PhysicalKey::Code(KeyCode::KeyV),
                None,
            )
            .unwrap();
        assert_eq!(state.draft.as_ref().unwrap().text, "hiclip!");
        host.clipboard = Err("no clipboard".into());
        assert!(
            state
                .on_key_pressed(
                    &mut host,
                    &Key::Character("v".into()),
                    PhysicalKey::Code(KeyCode::KeyV),
                    None,
                )
                .is_err()
        );

        // Save note with Enter (clears modifiers first)
        state.modifiers = ModifiersState::empty();
        state
            .on_key_pressed(
                &mut host,
                &Key::Named(NamedKey::Enter),
                PhysicalKey::Code(KeyCode::Enter),
                None,
            )
            .unwrap();
        assert!(state.draft.is_none());
        assert_eq!(host.ime_states.last(), Some(&false));

        // Cancel draft with Escape
        state.draft = Some(Draft {
            entity: "door_panel".into(),
            position: [0.0, 0.0, 0.0],
            text: "drop".into(),
        });
        state
            .on_key_pressed(
                &mut host,
                &Key::Named(NamedKey::Escape),
                PhysicalKey::Code(KeyCode::Escape),
                None,
            )
            .unwrap();
        assert!(state.draft.is_none());

        // Click paths: find a pixel that hits the door entity and toggle it, then shift+click it
        let mut door_px = None;
        'scan: for y in (100..500).step_by(20) {
            for x in (100..700).step_by(20) {
                let (origin, dir) =
                    math::ray(&state.playback.scene, 800, 600, x as f64, y as f64).unwrap();
                if let Some(hit) = math::pick(&state.playback.scene, origin, dir).unwrap() {
                    if math::door_for_entity(&state.playback.scene, &hit.entity).is_some() {
                        door_px = Some(PhysicalPosition::new(x as f64, y as f64));
                        break 'scan;
                    }
                }
            }
        }
        state.cursor = Some(door_px.unwrap_or(PhysicalPosition::new(400.0, 300.0)));
        state.modifiers = ModifiersState::SHIFT;
        state.on_window_event(
            &mut host,
            WindowEvent::MouseInput {
                device_id: winit::event::DeviceId::dummy(),
                state: ElementState::Released,
                button: MouseButton::Left,
            },
        );
        state.modifiers = ModifiersState::empty();
        state.draft = None;
        state.on_window_event(
            &mut host,
            WindowEvent::ModifiersChanged(ModifiersState::empty().into()),
        );
        state.click(&mut host).unwrap();
        if door_px.is_some() {
            assert!(state.playback.playing);
        }
    }

    #[test]
    fn poisoned_session_lock_returns_error() {
        let mut state = make_state(None);
        let poisoned = state.session.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().unwrap();
            panic!("poison");
        })
        .join();
        let mut host = MockHost {
            viewport: Some((800, 600)),
            ..Default::default()
        };
        assert!(state.frame(&mut host).is_err());
        assert!(
            state
                .on_key_pressed(
                    &mut host,
                    &Key::Character("r".into()),
                    PhysicalKey::Code(KeyCode::KeyR),
                    None,
                )
                .is_err()
        );
        state.draft = Some(Draft {
            entity: "door_panel".into(),
            position: [0.0; 3],
            text: "ok".into(),
        });
        assert!(state.save_note(&mut host).is_err());
    }
}
