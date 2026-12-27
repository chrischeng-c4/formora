//! Built-in playable game templates for `game.template`.
use crate::replay::{InputEvent, InputLog};
use formora_core::error::{Code, Error, quoted};
use formora_core::game::{
    CameraMode, CameraRigComponent, CharacterComponent, EndCondition, EntityGameComponents,
    GameValue, InputBindingCodes, InputMap, MeleeComponent, StateMachine, StateMachineState,
    StateTransition, TriggerComponent, TriggerShape,
};
use formora_core::operation::Result;
use formora_core::scene::{Door, Entity, EntityKind, Geometry, Scene, Transform};
use formora_core::ui::{UiAnchor, UiConditionalText, UiDocument, UiInsets, UiLayoutMode, UiNode};
use serde_json::json;
use std::collections::BTreeMap;

/// Built-in template output containing the scene, initial assets, winning input log, and recommended tick count.
pub struct GeneratedTemplate {
    pub name: String,
    pub scene: Scene,
    pub assets: Vec<Vec<u8>>,
    pub winning_input_log: InputLog,
    pub recommended_ticks: u64,
}

/// Builds a named game template project.
pub fn build_template(name: &str) -> Result<GeneratedTemplate> {
    match name {
        "robot_course" => Ok(build_robot_course()),
        other => Err(Error::new(
            Code::GameTemplateUnknown,
            "/name",
            format!("unknown game template {}", quoted(other)),
        )
        .hint("available templates: robot_course")),
    }
}

fn cube_entity(name: &str, size: [f64; 3], translation: [f64; 3]) -> Entity {
    Entity {
        name: name.to_owned(),
        parent: None,
        transform: Transform {
            translation,
            ..Transform::default()
        },
        content: EntityKind::Mesh {
            geometry: Geometry::Cube { size },
            material: None,
        },
    }
}

/// Builds the `robot_course` acceptance template:
/// - floor, outer walls, divider wall with doorway
/// - hinged door controlled by `door_sm` (`closed` -> `open` on `door.open`)
/// - `robot` (`character` + `melee`), `guard`, `target`
/// - `goal` trigger volume (`goal.enter` / `goal.exit`) + `goal_sm` setting `won = true`
/// - follow camera `main_cam` (`active_camera`)
/// - `input_map` with keyboard/mouse/gamepad bindings
/// - end condition `reach_goal` (`won == true`, outcome `"win"`)
fn build_robot_course() -> GeneratedTemplate {
    let mut scene = Scene::default();

    // Floor: top surface at z = 0.0.
    scene.entities.insert(
        "floor".into(),
        cube_entity("Floor", [12.0, 6.0, 0.2], [5.0, 0.0, -0.1]),
    );
    // Side walls.
    scene.entities.insert(
        "wall_north".into(),
        cube_entity("North Wall", [12.0, 0.2, 2.5], [5.0, 3.0, 1.25]),
    );
    scene.entities.insert(
        "wall_south".into(),
        cube_entity("South Wall", [12.0, 0.2, 2.5], [5.0, -3.0, 1.25]),
    );
    // Divider walls leaving a 1.2 m doorway at x = 4.0, y in [-0.6, 0.6].
    scene.entities.insert(
        "wall_divider_left".into(),
        cube_entity("Divider Left", [0.2, 2.4, 2.5], [4.0, 1.8, 1.25]),
    );
    scene.entities.insert(
        "wall_divider_right".into(),
        cube_entity("Divider Right", [0.2, 2.4, 2.5], [4.0, -1.8, 1.25]),
    );

    // Hinged door panel across the doorway.
    scene.entities.insert(
        "door".into(),
        cube_entity("Door", [0.12, 1.2, 2.2], [4.0, 0.0, 1.1]),
    );
    let quarter = std::f64::consts::FRAC_PI_4;
    scene.doors.insert(
        "course_door".into(),
        Door {
            entity: "door".into(),
            closed_rotation: [0.0, 0.0, 0.0, 1.0],
            open_rotation: [0.0, 0.0, libm::sin(quarter), libm::cos(quarter)],
            duration_seconds: 0.5,
            progress: 0.0,
            target_open: false,
            trigger_revision: 0,
        },
    );

    // Robot (player character) with melee sector and default autonomous behavior tree.
    scene.entities.insert(
        "robot".into(),
        cube_entity("Robot", [0.5, 0.5, 1.6], [1.0, 0.0, 0.0]),
    );
    scene.game.behavior_trees.insert(
        "robot_bt".into(),
        formora_core::game::BehaviorTreeDoc {
            entity: Some("robot".into()),
            root: json!({
                "type": "sequence",
                "children": [
                    { "type": "emit_event", "event": "door.open", "entity": "door" },
                    { "type": "wait", "ticks": 35 },
                    {
                        "type": "move_to",
                        "target": [7.5, 0.0, 0.0],
                        "stop_distance": 0.4,
                        "respect_player_input": true
                    }
                ]
            }),
        },
    );
    scene.game.components.insert(
        "robot".into(),
        EntityGameComponents {
            character: Some(CharacterComponent {
                radius: 0.3,
                height: 1.6,
                speed: 3.0,
            }),
            melee: Some(MeleeComponent {
                reach: 1.0,
                half_angle_degrees: 45.0,
                height: 1.0,
            }),
            behavior_tree: Some("robot_bt".into()),
            ..EntityGameComponents::default()
        },
    );

    // Training target off the main corridor line.
    scene.entities.insert(
        "target".into(),
        cube_entity("Target", [0.4, 0.4, 1.6], [2.2, 1.5, 0.8]),
    );

    // Guard entity beyond the divider wall for sightline checks.
    scene.entities.insert(
        "guard".into(),
        cube_entity("Guard", [0.5, 0.5, 1.8], [6.5, 1.8, 0.9]),
    );

    // Goal trigger zone and FSM that marks `won = true` on `goal.enter`.
    scene.entities.insert(
        "goal".into(),
        Entity {
            name: "Goal".into(),
            parent: None,
            transform: Transform {
                translation: [7.5, 0.0, 0.0],
                ..Transform::default()
            },
            content: EntityKind::Empty,
        },
    );
    scene.game.components.insert(
        "goal".into(),
        EntityGameComponents {
            trigger: Some(TriggerComponent {
                shape: TriggerShape::Box {
                    size: [1.5, 1.5, 2.0],
                },
                on_enter: "goal.enter".into(),
                on_exit: Some("goal.exit".into()),
                emit: Some("goal".into()),
            }),
            state_machine: Some("goal_sm".into()),
            ..EntityGameComponents::default()
        },
    );
    scene.game.state_machines.insert(
        "goal_sm".into(),
        StateMachine {
            entity: Some("goal".into()),
            initial: "waiting".into(),
            states: vec![
                StateMachineState::named("waiting"),
                StateMachineState {
                    name: "reached".into(),
                    on_enter_emit: Some("goal.won".into()),
                    on_enter_payload: None,
                    on_enter_set_variables: BTreeMap::from([("won".into(), GameValue::Bool(true))]),
                },
            ],
            transitions: vec![StateTransition {
                from: "waiting".into(),
                to: "reached".into(),
                event: Some("goal.enter".into()),
                after_ticks: None,
                variable: None,
                emit: None,
                emit_payload: None,
                set_variables: BTreeMap::new(),
            }],
        },
    );

    // Follow camera tracking robot.
    scene.entities.insert(
        "main_cam".into(),
        Entity {
            name: "Main Camera".into(),
            parent: None,
            transform: Transform {
                translation: [-3.0, 0.0, 2.0],
                ..Transform::default()
            },
            content: EntityKind::Camera {
                vertical_fov_degrees: 50.0,
                near: 0.1,
                far: 100.0,
            },
        },
    );
    scene.active_camera = Some("main_cam".into());
    scene.game.components.insert(
        "main_cam".into(),
        EntityGameComponents {
            camera_rig: Some(CameraRigComponent {
                target: "robot".into(),
                mode: CameraMode::Follow,
                distance: 4.0,
                height: 2.0,
                smoothing: 0.15,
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

    // Door FSM.
    let door_comps = scene.game.components.entry("door".into()).or_default();
    door_comps.state_machine = Some("door_sm".into());
    scene.game.state_machines.insert(
        "door_sm".into(),
        StateMachine {
            entity: Some("door".into()),
            initial: "closed".into(),
            states: vec![
                StateMachineState::named("closed"),
                StateMachineState {
                    name: "open".into(),
                    on_enter_emit: Some("door.opened".into()),
                    on_enter_payload: None,
                    on_enter_set_variables: BTreeMap::new(),
                },
            ],
            transitions: vec![StateTransition {
                from: "closed".into(),
                to: "open".into(),
                event: Some("door.open".into()),
                after_ticks: None,
                variable: None,
                emit: None,
                emit_payload: None,
                set_variables: BTreeMap::new(),
            }],
        },
    );

    // Input mapping.
    scene.game.input_map = Some(InputMap {
        actions: BTreeMap::from([
            (
                "attack".into(),
                InputBindingCodes {
                    keyboard: vec!["KeyJ".into()],
                    mouse: vec!["MouseLeft".into()],
                    gamepad: vec!["ButtonWest".into()],
                },
            ),
            (
                "interact".into(),
                InputBindingCodes {
                    keyboard: vec!["KeyE".into()],
                    mouse: vec![],
                    gamepad: vec!["ButtonSouth".into()],
                },
            ),
        ]),
        axes: BTreeMap::from([
            (
                "move_forward".into(),
                InputBindingCodes {
                    keyboard: vec!["KeyW".into(), "KeyS".into()],
                    mouse: vec![],
                    gamepad: vec!["LeftStickY".into()],
                },
            ),
            (
                "move_right".into(),
                InputBindingCodes {
                    keyboard: vec!["KeyD".into(), "KeyA".into()],
                    mouse: vec![],
                    gamepad: vec!["LeftStickX".into()],
                },
            ),
            (
                "look_pitch".into(),
                InputBindingCodes {
                    keyboard: vec![],
                    mouse: vec!["MouseY".into()],
                    gamepad: vec!["RightStickY".into()],
                },
            ),
            (
                "look_yaw".into(),
                InputBindingCodes {
                    keyboard: vec![],
                    mouse: vec!["MouseX".into()],
                    gamepad: vec!["RightStickX".into()],
                },
            ),
        ]),
    });

    // Global variable & win condition.
    scene
        .game
        .rules
        .variables
        .insert("won".into(), GameValue::Bool(false));
    scene.game.rules.end_conditions.insert(
        "reach_goal".into(),
        EndCondition::VariableEquals {
            variable: "won".into(),
            value: GameValue::Bool(true),
            outcome: "win".into(),
        },
    );

    // Default HUD bound to `won` (Epic #7 Step 7).
    let mut hud_root = UiNode::new("hud_root", "panel");
    hud_root.anchor = UiAnchor::TopLeft;
    hud_root.margin = UiInsets::All(16.0);
    hud_root.padding = UiInsets::All(12.0);
    hud_root.width = Some(320.0);
    hud_root.height = Some(96.0);
    hud_root.layout = UiLayoutMode::Column;
    hud_root.spacing = 8.0;
    hud_root.color = Some([0.08, 0.1, 0.14, 0.85]);

    let mut hud_title = UiNode::new("hud_title", "text");
    hud_title.text = Some("ROBOT COURSE".into());
    hud_title.font_size = Some(24.0);
    hud_title.color = Some([1.0, 1.0, 1.0, 1.0]);

    let mut hud_status = UiNode::new("hud_status", "text");
    hud_status.text = Some("Won: {won}".into());
    hud_status.text_if = Some(UiConditionalText {
        variable: "won".into(),
        equals: GameValue::Bool(true),
        text: "YOU WIN!".into(),
        else_text: Some("REACH THE GOAL".into()),
    });
    hud_status.font_size = Some(20.0);
    hud_status.color = Some([0.3, 1.0, 0.4, 1.0]);

    hud_root.children = vec![hud_title, hud_status];
    scene
        .game
        .ui_documents
        .insert("hud".into(), UiDocument { root: hud_root });

    let winning_input_log = InputLog {
        schema_version: formora_core::game::INPUT_LOG_SCHEMA_VERSION,
        events: vec![
            InputEvent {
                tick: 0,
                action: "emit_event".into(),
                entity: Some("door".into()),
                value: Some(json!({"name": "door.open"})),
            },
            InputEvent {
                tick: 35,
                action: "move_forward".into(),
                entity: Some("robot".into()),
                value: Some(json!(1.0)),
            },
        ],
    };

    // Built-in 440 Hz synthesized beep sound asset and event bindings for door/goal cues.
    let beep_wav = formora_audio::wav::synth_sine_wav_pcm16(
        440.0,
        0.25,
        formora_core::audio::OUTPUT_SAMPLE_RATE,
        0.5,
    );
    let beep_asset_id = formora_core::project::AssetId::of(&beep_wav);
    let beep_frames = (beep_wav.len().saturating_sub(44) / 2) as u64;
    scene.audio.sounds.insert(
        "beep".into(),
        formora_core::audio::SoundAsset {
            asset: beep_asset_id.to_string(),
            size_bytes: beep_wav.len() as u64,
            sample_rate: formora_core::audio::OUTPUT_SAMPLE_RATE,
            channels: 1,
            frames: beep_frames,
            duration_seconds: (beep_frames as f64)
                / f64::from(formora_core::audio::OUTPUT_SAMPLE_RATE),
        },
    );
    scene.audio.buses.insert(
        "sfx".into(),
        formora_core::audio::AudioBus {
            parent: Some(formora_core::audio::MASTER_BUS.into()),
            gain_db: 0.0,
        },
    );
    for event_name in ["door.opened", "goal.won"] {
        scene.audio.events.insert(
            event_name.into(),
            formora_core::audio::AudioEventBinding {
                sound: "beep".into(),
                bus: "sfx".into(),
                attenuation: formora_core::audio::AttenuationMode::Inverse,
                ref_distance: formora_core::audio::DEFAULT_REF_DISTANCE,
                max_distance: formora_core::audio::DEFAULT_MAX_DISTANCE,
                gain_db: 0.0,
                max_voices: formora_core::audio::DEFAULT_MAX_VOICES,
            },
        );
    }

    GeneratedTemplate {
        name: "robot_course".into(),
        scene,
        assets: vec![beep_wav],
        winning_input_log,
        recommended_ticks: 240,
    }
}
