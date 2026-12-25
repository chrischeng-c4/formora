//! Headless tests for `formora_game::play_window` (#210).
//! Zero OS windows are opened; all device events are injected directly.
use formora_core::game::{CameraMode, CameraRigComponent, EntityGameComponents, VelocityComponent};
use formora_core::scene::{Entity, EntityKind, Geometry, Scene, Transform};
use formora_game::events::EventFsmScriptSystem;
use formora_game::play_window::{
    DeviceEvent, GamepadSource, NullGamepadSource, PlaySession, PlayWindowConfig,
};
use formora_game::replay::{InputEvent, InputLog, load_input_log, write_input_log};
use formora_game::runtime::Runtime;
use formora_game::template::build_template;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

struct ScriptedGamepad {
    batches: std::collections::VecDeque<Vec<DeviceEvent>>,
}

impl GamepadSource for ScriptedGamepad {
    fn poll(&mut self) -> Vec<DeviceEvent> {
        self.batches.pop_front().unwrap_or_default()
    }
}

fn temp_path(name: &str) -> std::path::PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "formora-play-window-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn robot_course_with_fp_camera() -> Scene {
    let mut scene = build_template("robot_course").unwrap().scene;
    scene.game.components.insert(
        "main_cam".into(),
        EntityGameComponents {
            camera_rig: Some(CameraRigComponent {
                target: "robot".into(),
                mode: CameraMode::FirstPerson,
                distance: 4.0,
                height: 2.0,
                smoothing: 1.0,
                clip_radius: 0.2,
                eye_height: 1.6,
                pitch_degrees: 0.0,
                pitch_min_degrees: -89.0,
                pitch_max_degrees: 89.0,
                yaw_degrees: 0.0,
                pitch_speed_degrees: 90.0,
                yaw_speed_degrees: 90.0,
            }),
            ..EntityGameComponents::default()
        },
    );
    scene
}

fn moving_box_scene() -> Scene {
    let mut scene = Scene::default();
    scene.entities.insert(
        "box".into(),
        Entity {
            name: "Box".into(),
            parent: None,
            transform: Transform {
                translation: [0.0, 0.0, 0.0],
                ..Transform::default()
            },
            content: EntityKind::Mesh {
                geometry: Geometry::Cube {
                    size: [1.0, 1.0, 1.0],
                },
                material: None,
            },
        },
    );
    scene.game.components.insert(
        "box".into(),
        EntityGameComponents {
            velocity: Some(VelocityComponent {
                linear: [6.0, 0.0, 0.0],
                angular: [0.0, 0.0, std::f64::consts::FRAC_PI_2],
            }),
            ..EntityGameComponents::default()
        },
    );
    scene
}

fn replay_headless(
    scene: &Scene,
    tick_rate: u32,
    seed: u64,
    ticks: u64,
    events: &[InputEvent],
) -> String {
    let mut runtime = Runtime::from_scene(scene, tick_rate, seed, ticks).unwrap();
    let mut sys = EventFsmScriptSystem::from_scene(scene, &BTreeMap::new()).unwrap();
    let use_sys = sys.has_active_components()
        || runtime.has_spatial()
        || events.iter().any(|e| e.action == "emit_event");
    if use_sys {
        let _ = sys.run_ticks(&mut runtime, ticks, events).unwrap();
    } else {
        let _ = runtime.run(ticks, events).unwrap();
    }
    runtime.state_sha256()
}

// AC 1: Recorded run.inputs.json with keyboard, mouse, and gamepad events replays headlessly
// to the exact same final state_sha256.
#[test]
fn recorded_input_log_replays_to_identical_state_hash() {
    let scene = robot_course_with_fp_camera();
    let cfg = PlayWindowConfig {
        tick_rate: 60,
        seed: 42,
        ..PlayWindowConfig::default()
    };
    let mut session = PlaySession::from_scene(&scene, &BTreeMap::new(), cfg).unwrap();
    let mut gamepad = ScriptedGamepad {
        batches: std::collections::VecDeque::from([
            vec![],
            vec![DeviceEvent::GamepadAxis {
                code: "LeftStickX".into(),
                value: 0.5,
            }],
            vec![DeviceEvent::GamepadButtonDown {
                code: "ButtonWest".into(),
            }],
            vec![
                DeviceEvent::GamepadButtonUp {
                    code: "ButtonWest".into(),
                },
                DeviceEvent::GamepadAxis {
                    code: "LeftStickX".into(),
                    value: 0.0,
                },
            ],
        ]),
    };

    for tick in 0..30 {
        session.poll_gamepad(&mut gamepad);
        match tick {
            1 => {
                session.handle_event(DeviceEvent::KeyDown {
                    code: "KeyW".into(),
                });
            }
            4 => {
                session.handle_event(DeviceEvent::MouseMotion { dx: 10.0, dy: -4.0 });
            }
            6 => {
                session.handle_event(DeviceEvent::MouseButtonDown {
                    code: "MouseLeft".into(),
                });
            }
            8 => {
                session.handle_event(DeviceEvent::MouseButtonUp {
                    code: "MouseLeft".into(),
                });
            }
            12 => {
                session.handle_event(DeviceEvent::KeyUp {
                    code: "KeyW".into(),
                });
                session.handle_event(DeviceEvent::KeyDown {
                    code: "KeyS".into(),
                });
            }
            18 => {
                session.handle_event(DeviceEvent::KeyUp {
                    code: "KeyS".into(),
                });
            }
            _ => {}
        }
        session.step_one_tick().unwrap();
    }

    assert_eq!(session.completed_ticks(), 30);
    let recorded_hash = session.state_sha256();
    let log: InputLog = session.input_log();
    assert!(!log.events.is_empty(), "expected recorded input events");

    let log_path = temp_path("run.inputs.json");
    write_input_log(&log_path, &log, true).unwrap();
    let reloaded = load_input_log(&log_path).unwrap();
    let _ = std::fs::remove_dir_all(log_path.parent().unwrap());

    let replayed_hash = replay_headless(&scene, 60, 42, 30, &reloaded);
    assert_eq!(replayed_hash, recorded_hash);
}

// AC 2: Driving the same timestamped input stream at simulated 30, 60, and 144 Hz frame rates
// produces the exact same final state_sha256, and intermediate alpha interpolates display only.
#[test]
fn frame_rates_30_60_144_produce_identical_state_hash() {
    let scene = robot_course_with_fp_camera();
    let stream = vec![
        (
            0.0,
            DeviceEvent::KeyDown {
                code: "KeyW".into(),
            },
        ),
        (0.25, DeviceEvent::MouseMotion { dx: 8.0, dy: -4.0 }),
        (
            0.5,
            DeviceEvent::KeyDown {
                code: "KeyD".into(),
            },
        ),
        (
            0.75,
            DeviceEvent::KeyUp {
                code: "KeyW".into(),
            },
        ),
        (
            0.9,
            DeviceEvent::KeyUp {
                code: "KeyD".into(),
            },
        ),
    ];
    let duration = 1.0_f64;
    let mut hashes = Vec::new();
    for hz in [30_u32, 60_u32, 144_u32] {
        let mut session = PlaySession::from_scene(
            &scene,
            &BTreeMap::new(),
            PlayWindowConfig {
                tick_rate: 60,
                seed: 7,
                ..PlayWindowConfig::default()
            },
        )
        .unwrap();
        let dt = 1.0 / f64::from(hz);
        let frames = hz;
        let ticks = session
            .run_timestamped_frames(&stream, frames, dt, duration)
            .unwrap();
        assert_eq!(ticks, 60, "expected 60 fixed ticks at {hz} Hz");
        assert_eq!(session.completed_ticks(), 60);
        hashes.push(session.state_sha256());
    }
    assert_eq!(hashes[0], hashes[1], "30 Hz vs 60 Hz mismatch");
    assert_eq!(hashes[1], hashes[2], "60 Hz vs 144 Hz mismatch");
}

#[test]
fn interpolation_smooths_display_scene_without_altering_simulation() {
    let scene = moving_box_scene();
    let mut session = PlaySession::from_scene(
        &scene,
        &BTreeMap::new(),
        PlayWindowConfig {
            tick_rate: 60,
            seed: 1,
            ..PlayWindowConfig::default()
        },
    )
    .unwrap();
    let mut noop = NullGamepadSource;
    session.poll_gamepad(&mut noop);

    // Advance by 1.5 ticks (at 144 Hz vs 60 Hz: dt = 1/40s = 1.5 * 1/60s).
    let ran = session.advance_frame(1.5 / 60.0).unwrap();
    assert_eq!(ran, 1);
    let alpha = session.alpha();
    assert!(
        (alpha - 0.5).abs() < 1e-6,
        "expected alpha ~= 0.5, got {alpha}"
    );
    let hash_before = session.state_sha256();
    let display = session.display_scene();
    let hash_after = session.state_sha256();
    assert_eq!(hash_before, hash_after, "display_scene mutated simulation");

    // Box started at x=0, velocity=6 m/s => 0.1 m per tick at 60 Hz.
    // Tick 0->1: prev=0.0, curr=0.1, at alpha=0.5 => display x=0.05!
    let box_x = display.entities["box"].transform.translation[0];
    assert!(
        (box_x - 0.05).abs() < 1e-6,
        "expected interpolated x ~= 0.05, got {box_x}"
    );
    let sim_x = session.runtime().entities()["box"].position[0];
    assert!(
        (sim_x - 0.1).abs() < 1e-6,
        "expected simulation x ~= 0.1, got {sim_x}"
    );
    let rot_q = session.interpolated_entity("box", 0.5).unwrap().1;
    let norm = rot_q.iter().map(|c| c * c).sum::<f64>().sqrt();
    assert!((norm - 1.0).abs() < 1e-9, "interpolated quat not unit");
}

// AC 3: Same total mouse movement split into different sub-event counts produces identical state.
#[test]
fn mouse_delta_aggregation_is_invariant_to_sub_event_splits() {
    let scene = robot_course_with_fp_camera();
    let splits: [Vec<(f64, f64)>; 3] = [
        vec![(12.0, -6.0)],
        vec![(4.0, -2.0), (4.0, -2.0), (4.0, -2.0)],
        vec![(1.0, -0.5); 12],
    ];
    let mut hashes = Vec::new();
    for events in splits {
        let mut session = PlaySession::from_scene(
            &scene,
            &BTreeMap::new(),
            PlayWindowConfig {
                tick_rate: 60,
                seed: 9,
                ..PlayWindowConfig::default()
            },
        )
        .unwrap();
        for (dx, dy) in events {
            session.handle_event(DeviceEvent::MouseMotion { dx, dy });
        }
        session.step_one_tick().unwrap();
        // Next tick with zero motion must not carry over previous delta.
        session.step_one_tick().unwrap();
        hashes.push(session.state_sha256());
    }
    assert_eq!(hashes[0], hashes[1]);
    assert_eq!(hashes[1], hashes[2]);
}

// AC 4: FocusLost releases all pressed keys/buttons/axes and cursor grab;
// Escape releases cursor grab without closing the session.
#[test]
fn focus_loss_releases_all_inputs_and_escape_only_releases_grab() {
    let scene = robot_course_with_fp_camera();
    let mut session = PlaySession::from_scene(
        &scene,
        &BTreeMap::new(),
        PlayWindowConfig {
            tick_rate: 60,
            seed: 5,
            ..PlayWindowConfig::default()
        },
    )
    .unwrap();
    session.set_cursor_grabbed(true);
    session.handle_event(DeviceEvent::KeyDown {
        code: "KeyW".into(),
    });
    session.handle_event(DeviceEvent::MouseButtonDown {
        code: "MouseLeft".into(),
    });
    session.handle_event(DeviceEvent::GamepadButtonDown {
        code: "ButtonSouth".into(),
    });
    session.handle_event(DeviceEvent::GamepadAxis {
        code: "LeftStickX".into(),
        value: 0.75,
    });
    session.handle_event(DeviceEvent::MouseMotion { dx: 10.0, dy: 5.0 });
    assert!(session.has_pressed_inputs());
    assert!(session.cursor_grabbed());

    // Escape releases cursor grab WITHOUT stopping the session.
    session.handle_event(DeviceEvent::Escape);
    assert!(!session.cursor_grabbed());
    assert!(!session.should_close());
    assert!(session.has_pressed_inputs());

    // Re-grab, then press Escape via KeyDown as well.
    session.set_cursor_grabbed(true);
    session.handle_event(DeviceEvent::KeyDown {
        code: "Escape".into(),
    });
    assert!(!session.cursor_grabbed());
    assert!(!session.should_close());

    // Step one tick while W/MouseLeft/Gamepad are held so actions become active.
    session.step_one_tick().unwrap();
    assert_ne!(
        session.runtime().spatial().axis_values.get("move_forward"),
        Some(&0.0)
    );

    // FocusLost clears EVERY held key/button/axis and cursor grab without closing.
    session.set_cursor_grabbed(true);
    session.handle_event(DeviceEvent::FocusLost);
    assert!(!session.cursor_grabbed());
    assert!(!session.should_close());
    assert!(!session.has_pressed_inputs());
    assert!(!session.focused());

    session.step_one_tick().unwrap();
    for (name, val) in &session.runtime().spatial().axis_values {
        assert_eq!(
            *val, 0.0,
            "axis/action {name} remained active after FocusLost"
        );
    }

    // FocusGained restores focus flag; CloseRequested requests clean shutdown.
    session.handle_event(DeviceEvent::FocusGained);
    assert!(session.focused());
    session.handle_event(DeviceEvent::CloseRequested);
    assert!(session.should_close());
    assert!(!session.cursor_grabbed());
}

#[test]
fn non_finite_inputs_are_ignored_and_replay_matches_on_legacy_scene() {
    let scene = moving_box_scene();
    let mut session = PlaySession::from_scene(
        &scene,
        &BTreeMap::new(),
        PlayWindowConfig {
            tick_rate: 60,
            seed: 3,
            ..PlayWindowConfig::default()
        },
    )
    .unwrap();
    session.handle_event(DeviceEvent::MouseMotion {
        dx: f64::NAN,
        dy: f64::INFINITY,
    });
    session.handle_event(DeviceEvent::GamepadAxis {
        code: "LeftStickX".into(),
        value: f64::NAN,
    });
    assert_eq!(session.advance_frame(-1.0).unwrap(), 0);
    assert_eq!(session.advance_frame(f64::NAN).unwrap(), 0);
    for _ in 0..10 {
        session.step_one_tick().unwrap();
    }
    let log = session.input_log();
    assert!(log.events.is_empty());
    assert_eq!(
        replay_headless(&scene, 60, 3, 10, &log.events),
        session.state_sha256()
    );
    let summary = session.summary(None);
    assert_eq!(summary.completed_ticks, 10);
    assert_eq!(summary.final_state_sha256, session.state_sha256());
    let _ = json!(summary);
}

#[test]
fn parented_entity_interpolation_and_edge_cases() {
    let mut scene = moving_box_scene();
    scene.entities.insert(
        "child".into(),
        Entity {
            name: "Child".into(),
            parent: Some("box".into()),
            transform: Transform {
                translation: [0.0, 2.0, 0.0],
                ..Transform::default()
            },
            content: EntityKind::Empty,
        },
    );
    let mut session = PlaySession::from_scene(
        &scene,
        &BTreeMap::new(),
        PlayWindowConfig {
            tick_rate: 60,
            seed: 2,
            mouse_sensitivity: f64::NAN,
            max_frame_dt: -1.0,
        },
    )
    .unwrap();
    session.step_one_tick().unwrap();
    let display = session.display_scene_at(0.5);
    assert!(display.entities.contains_key("child"));
    assert!(session.interpolated_entity("missing", 0.5).is_none());

    // CloseRequested makes subsequent ticks and frames no-ops.
    session.handle_event(DeviceEvent::CloseRequested);
    assert!(session.step_one_tick().is_ok());
    assert_eq!(session.advance_frame(0.1).unwrap(), 0);
    assert_eq!(
        session
            .run_timestamped_frames(&[], 5, 1.0 / 60.0, 1.0)
            .unwrap(),
        0
    );

    // Zero duration is a no-op.
    let mut s2 =
        PlaySession::from_scene(&scene, &BTreeMap::new(), PlayWindowConfig::default()).unwrap();
    assert_eq!(
        s2.run_timestamped_frames(&[], 5, 1.0 / 60.0, 0.0).unwrap(),
        0
    );
}

// Regression #189-1: Tick-0 state hash on FSM/script scenes must include systems.state_machines
// and match headless play.run --ticks 0 identically.
#[test]
fn tick_zero_state_hash_matches_headless_play_run_on_fsm_scene() {
    let scene = robot_course_with_fp_camera();
    let session = PlaySession::from_scene(
        &scene,
        &BTreeMap::new(),
        PlayWindowConfig {
            tick_rate: 60,
            seed: 0,
            ..PlayWindowConfig::default()
        },
    )
    .unwrap();
    assert_eq!(session.completed_ticks(), 0);
    let expected = replay_headless(&scene, 60, 0, 0, &[]);
    assert_eq!(session.state_sha256(), expected);
    assert_eq!(session.summary(None).final_state_sha256, expected);
}

// Regression #189-3a: display_scene_at must preserve world positions for parented entities
// under parent scale and delta scale.
#[test]
fn display_scene_preserves_scaled_parent_and_delta_scale_world_positions() {
    use formora_core::transforms::world_matrices_validated;
    let mut scene = Scene::default();
    scene.entities.insert(
        "parent".into(),
        Entity {
            name: "Parent".into(),
            parent: None,
            transform: Transform {
                translation: [0.0, 0.0, 0.0],
                scale: [2.0, 2.0, 2.0],
                ..Transform::default()
            },
            content: EntityKind::Empty,
        },
    );
    scene.entities.insert(
        "child".into(),
        Entity {
            name: "Child".into(),
            parent: Some("parent".into()),
            transform: Transform {
                translation: [0.0, 1.0, 0.0],
                ..Transform::default()
            },
            content: EntityKind::Mesh {
                geometry: Geometry::Cube {
                    size: [1.0, 1.0, 1.0],
                },
                material: None,
            },
        },
    );
    let mut delta_box = Entity {
        name: "DeltaBox".into(),
        parent: None,
        transform: Transform {
            translation: [3.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            ..Transform::default()
        },
        content: EntityKind::Mesh {
            geometry: Geometry::Cube {
                size: [1.0, 1.0, 1.0],
            },
            material: None,
        },
    };
    delta_box.transform.delta.scale = [2.0, 1.0, 3.0];
    scene.entities.insert("delta_box".into(), delta_box);

    let session =
        PlaySession::from_scene(&scene, &BTreeMap::new(), PlayWindowConfig::default()).unwrap();
    let display = session.display_scene_at(0.0);
    let mats = world_matrices_validated(&display).unwrap();
    let child_world = mats["child"].w_axis;
    assert!(
        (child_world.x - 0.0).abs() < 1e-9
            && (child_world.y - 2.0).abs() < 1e-9
            && (child_world.z - 0.0).abs() < 1e-9,
        "expected child world [0, 2, 0], got [{}, {}, {}]",
        child_world.x,
        child_world.y,
        child_world.z
    );
    let delta_x_len = mats["delta_box"].x_axis.truncate().length();
    let delta_z_len = mats["delta_box"].z_axis.truncate().length();
    assert!(
        (delta_x_len - 2.0).abs() < 1e-9 && (delta_z_len - 3.0).abs() < 1e-9,
        "expected delta_box scale [2, 1, 3], got x={delta_x_len}, z={delta_z_len}"
    );
}

// Regression #189-3b: check_tick_limit enforces MAX_TICKS with play.tick_limit.
#[test]
fn tick_limit_rejects_stepping_past_max_ticks() {
    use formora_core::error::Code;
    use formora_core::game::MAX_TICKS;
    use formora_game::play_window::check_tick_limit;
    assert!(check_tick_limit(MAX_TICKS - 1).is_ok());
    let err = check_tick_limit(MAX_TICKS).unwrap_err();
    assert_eq!(err.code, Code::PlayTickLimit);
}
