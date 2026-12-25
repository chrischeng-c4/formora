//! End-to-end CLI tests for #177: input mapping, follow & first-person cameras, triggers,
//! planar/strike/occluders integration, play.query_sight, and game.template (robot_course).
//! Note: all JSON inputs > a few bytes go through temp files or stdin so argv stays well under 32 KiB.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

struct Workdir(PathBuf);

impl Workdir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-game-177-{label}-{}-{}",
            std::process::id(),
            NEXT_TMP.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write_json(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        path
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn formora_bin() -> &'static str {
    env!("CARGO_BIN_EXE_formora")
}

fn run_json(args: &[&str], expected_exit: i32) -> Value {
    let out = Command::new(formora_bin()).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(expected_exit),
        "args={args:?}\nstdout={stdout}\nstderr={stderr}"
    );
    serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!("invalid JSON stdout: {e}\nargs={args:?}\nstdout={stdout}\nstderr={stderr}")
    })
}

fn run_op(project: &Path, op: &str, input: &Value, expected_exit: i32) -> Value {
    let dir = std::env::temp_dir();
    let tmp = dir.join(format!(
        "formora-177-in-{}-{}.json",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&tmp, serde_json::to_vec(input).unwrap()).unwrap();
    let project_s = project.to_string_lossy();
    let tmp_s = tmp.to_string_lossy();
    let res = run_json(
        &["ops", "run", op, "--project", &project_s, "--input", &tmp_s],
        expected_exit,
    );
    let _ = fs::remove_file(&tmp);
    res
}

fn init_project(dir: &Workdir, name: &str) -> PathBuf {
    let project = dir.path(name);
    let project_s = project.to_string_lossy();
    let res = run_json(&["project", "init", "--project", &project_s], 0);
    assert_eq!(res["ok"], true);
    project
}

// AC #1: Character radius=0.3 m walks toward wall for 300 ticks -> stops 0.3 m from wall face (+- 0.002 m).
#[test]
fn ac1_character_stops_at_radius_from_wall_without_penetrating() {
    let dir = Workdir::new("ac1");
    let proj = init_project(&dir, "p.formora");
    // Wall front face at x = 2.0 (center 2.1, size x=0.2).
    assert_eq!(
        run_op(
            &proj,
            "scene.create",
            &json!({"id": "wall", "kind": "cube", "size": [0.2, 6.0, 2.5], "translation": [2.1, 0.0, 1.25]}),
            0
        )["ok"],
        true
    );
    assert_eq!(
        run_op(
            &proj,
            "scene.create",
            &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": [0.0, 0.0, 0.0]}),
            0
        )["ok"],
        true
    );
    assert_eq!(
        run_op(
            &proj,
            "game.set_component",
            &json!({"entity": "robot", "component": "character", "value": {"radius": 0.3, "height": 1.6}}),
            0
        )["ok"],
        true
    );
    assert_eq!(
        run_op(
            &proj,
            "game.set_component",
            &json!({"entity": "robot", "component": "velocity", "value": {"linear": [2.0, 0.0, 0.0]}}),
            0
        )["ok"],
        true
    );
    let state = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": 300, "tick_rate": 60, "entity": "robot"}),
        0,
    );
    let x = state["result"]["entities"]["robot"]["position"][0]
        .as_f64()
        .unwrap();
    let dist_to_face = 2.0 - x;
    assert!(
        dist_to_face >= 0.3 && (dist_to_face - 0.3).abs() <= 0.002,
        "expected distance to wall face 0.3 +- 0.002 m, got {dist_to_face} (x={x})"
    );
}

// AC #2: Thin 0.01 m wall, single-tick displacement 5.0 m -> character does NOT tunnel through wall.
#[test]
fn ac2_thin_wall_prevents_high_speed_tunneling() {
    let dir = Workdir::new("ac2");
    let proj = init_project(&dir, "p.formora");
    // Wall front face at x = 2.0, thickness 0.01 m (center 2.005).
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "wall", "kind": "cube", "size": [0.01, 10.0, 2.5], "translation": [2.005, 0.0, 1.25]}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": [0.0, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "character", "value": {"radius": 0.3, "height": 1.6}}),
        0,
    );
    // 5.0 m displacement in 1 tick at 60 Hz => velocity = 300.0 m/s.
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "velocity", "value": {"linear": [300.0, 0.0, 0.0]}}),
        0,
    );
    let state = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": 1, "tick_rate": 60, "entity": "robot"}),
        0,
    );
    let x = state["result"]["entities"]["robot"]["position"][0]
        .as_f64()
        .unwrap();
    assert!(
        x <= 2.0 - 0.3 + 1e-6,
        "character tunneled through wall: x={x}"
    );
    assert!(
        (2.0 - x - 0.3).abs() <= 0.002,
        "expected stop just before wall face, got x={x}"
    );
}

// AC #3: Walking across trigger zone once -> goal.enter and goal.exit fire exactly 1 time each
// (including boundary-inclusive behavior).
#[test]
fn ac3_trigger_emits_enter_and_exit_exactly_once_with_inclusive_boundary() {
    let dir = Workdir::new("ac3");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "goal", "kind": "empty", "translation": [2.0, 0.0, 0.0]}),
        0,
    );
    let tr = run_op(
        &proj,
        "game.set_trigger",
        &json!({"entity": "goal", "shape": "box", "size": [1.0, 1.0, 2.0], "emit": "goal"}),
        0,
    );
    assert_eq!(tr["ok"], true, "{tr}");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": [0.0, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "character", "value": {"radius": 0.3, "height": 1.6}}),
        0,
    );
    // Moves 0.5 m per tick at 10 Hz (velocity = 5.0 m/s):
    // tick 0 -> x=0.5, tick 1 -> x=1.0, tick 2 -> x=1.5 (exact box boundary -> INSIDE!),
    // tick 3 -> x=2.0 (inside), tick 4 -> x=2.5 (exact far boundary -> INSIDE!), tick 5 -> x=3.0 (OUTSIDE!).
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "velocity", "value": {"linear": [5.0, 0.0, 0.0]}}),
        0,
    );
    let evs = run_op(
        &proj,
        "play.events",
        &json!({"ticks": 10, "tick_rate": 10}),
        0,
    );
    let list = evs["result"]["events"].as_array().unwrap();
    let enters: Vec<_> = list.iter().filter(|e| e["name"] == "goal.enter").collect();
    let exits: Vec<_> = list.iter().filter(|e| e["name"] == "goal.exit").collect();
    assert_eq!(enters.len(), 1, "events={list:?}");
    assert_eq!(exits.len(), 1, "events={list:?}");
    // Entered exactly at boundary x=1.5 (tick 2), exited at x=3.0 (tick 5).
    assert_eq!(enters[0]["tick"], 2, "events={list:?}");
    assert_eq!(exits[0]["tick"], 5, "events={list:?}");
}

// AC #4: Follow camera clips against wall between camera and target (< 4.0 m, not inside wall);
// without wall, after 120 ticks distance is 4.0 m (+- 0.01 m).
#[test]
fn ac4_follow_camera_clips_wall_and_converges_without_wall() {
    let dir = Workdir::new("ac4");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": [0.0, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "character", "value": {"radius": 0.3, "height": 1.6}}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "main", "kind": "camera", "translation": [-1.0, 0.0, 0.0]}),
        0,
    );
    assert_eq!(
        run_op(
            &proj,
            "game.set_camera",
            &json!({"camera": "main", "target": "robot", "mode": "follow", "distance": 4.0, "height": 0.0, "smoothing": 0.15}),
            0
        )["ok"],
        true
    );
    // Without wall: after 120 ticks distance from target is 4.0 m (+- 0.01 m).
    let open = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": 120, "tick_rate": 60, "entity": "main"}),
        0,
    );
    let pos = &open["result"]["entities"]["main"]["position"];
    let dx = pos[0].as_f64().unwrap();
    let dy = pos[1].as_f64().unwrap();
    let dist_open = (dx * dx + dy * dy).sqrt();
    assert!(
        (dist_open - 4.0).abs() <= 0.01,
        "expected open distance 4.0 +- 0.01 m, got {dist_open} (pos={pos})"
    );

    // Add wall between target (x=0) and desired camera (x=-4): wall occupies x in [-2.2, -1.8].
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "wall", "kind": "cube", "size": [0.4, 6.0, 3.0], "translation": [-2.0, 0.0, 1.5]}),
        0,
    );
    let blocked = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": 120, "tick_rate": 60, "entity": "main"}),
        0,
    );
    let bpos = &blocked["result"]["entities"]["main"]["position"];
    let bx = bpos[0].as_f64().unwrap();
    let by = bpos[1].as_f64().unwrap();
    let dist_blocked = (bx * bx + by * by).sqrt();
    assert!(
        dist_blocked < 4.0 && bx > -1.8,
        "expected clipped camera in front of wall (x > -1.8, dist < 4.0), got x={bx}, dist={dist_blocked}"
    );
}

// AC #5: ArcStrike reach=1.0 m, half_angle=45 deg hits target at 0.9 m ahead, misses 1.3 m r=0.1 m.
#[test]
fn ac5_arc_strike_hits_in_range_and_misses_out_of_range() {
    let dir = Workdir::new("ac5");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": [0.0, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "character", "value": {"radius": 0.3, "height": 1.6}}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "melee", "value": {"reach": 1.0, "half_angle_degrees": 45.0, "height": 1.0}}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "near_target", "kind": "cube", "size": [0.2, 0.2, 1.6], "translation": [0.9, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "near_target", "component": "character", "value": {"radius": 0.1, "height": 1.6}}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "far_target", "kind": "cube", "size": [0.2, 0.2, 1.6], "translation": [1.3, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "far_target", "component": "character", "value": {"radius": 0.1, "height": 1.6}}),
        0,
    );
    run_op(
        &proj,
        "input.set_map",
        &json!({"actions": {"attack": {"keyboard": ["KeyJ"]}}}),
        0,
    );
    let log = dir.write_json(
        "attack.json",
        &json!({
            "schema_version": 1,
            "events": [{"tick": 0, "action": "attack", "entity": "robot", "value": 1.0}]
        }),
    );
    let evs = run_op(
        &proj,
        "play.events",
        &json!({"ticks": 2, "input_log": log.to_string_lossy()}),
        0,
    );
    let hits: Vec<_> = evs["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["name"] == "strike.hit")
        .collect();
    assert_eq!(hits.len(), 1, "events={evs}");
    assert_eq!(hits[0]["payload"]["target"], "near_target");

    // Remove near_target -> far_target at 1.3 m with r=0.1 m (nearest edge 1.2 m > 1.0 m) misses.
    run_op(&proj, "scene.delete", &json!({"id": "near_target"}), 0);
    let evs2 = run_op(
        &proj,
        "play.events",
        &json!({"ticks": 2, "input_log": log.to_string_lossy()}),
        0,
    );
    let hits2: Vec<_> = evs2["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["name"] == "strike.hit")
        .collect();
    assert!(hits2.is_empty(), "expected miss, got events={evs2}");
}

// AC #6: play.query_sight returns visible=false with wall between entities, true after removing wall.
#[test]
fn ac6_query_sight_respects_wall_occlusion() {
    let dir = Workdir::new("ac6");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "guard", "kind": "cube", "size": [0.5, 0.5, 1.8], "translation": [0.0, 0.0, 0.9]}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.8], "translation": [6.0, 0.0, 0.9]}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "wall", "kind": "cube", "size": [0.2, 4.0, 2.5], "translation": [3.0, 0.0, 1.25]}),
        0,
    );
    let blocked = run_op(
        &proj,
        "play.query_sight",
        &json!({"from": "guard", "to": "robot", "at_tick": 0}),
        0,
    );
    assert_eq!(blocked["ok"], true, "{blocked}");
    assert_eq!(blocked["result"]["visible"], false, "{blocked}");
    assert!((blocked["result"]["distance"].as_f64().unwrap() - 6.0).abs() <= 1e-6);

    run_op(&proj, "scene.delete", &json!({"id": "wall"}), 0);
    let clear = run_op(
        &proj,
        "play.query_sight",
        &json!({"from": "guard", "to": "robot", "at_tick": 0}),
        0,
    );
    assert_eq!(clear["result"]["visible"], true, "{clear}");
    assert!((clear["result"]["distance"].as_f64().unwrap() - 6.0).abs() <= 1e-6);
}

// AC #7: game.template robot_course passes validate.run and play.run ends with variable won == true.
#[test]
fn ac7_robot_course_template_validates_and_wins_with_bundled_inputs() {
    let dir = Workdir::new("ac7");
    let proj = dir.path("course.formora");
    let inputs_path = dir.path("course.inputs.json");
    let proj_s = proj.to_string_lossy();
    let inputs_s = inputs_path.to_string_lossy();
    let created = run_json(
        &[
            "game",
            "template",
            "--name",
            "robot_course",
            "--project",
            &proj_s,
            "--input-log",
            &inputs_s,
        ],
        0,
    );
    assert_eq!(created["ok"], true, "{created}");
    assert!(inputs_path.is_file(), "bundled input log file missing");

    let valid = run_op(&proj, "validate.run", &json!({}), 0);
    assert_eq!(valid["result"]["passed"], true, "{valid}");

    let ticks = created["result"]["recommended_ticks"].as_u64().unwrap();
    let run = run_op(
        &proj,
        "play.run",
        &json!({"ticks": ticks, "input_log": inputs_s}),
        0,
    );
    assert_eq!(run["ok"], true, "{run}");
    assert_eq!(run["result"]["ended"]["outcome"], "win", "{run}");

    let state = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": ticks, "input_log": inputs_s}),
        0,
    );
    assert_eq!(state["result"]["variables"]["won"], true, "{state}");
}

// AC #8 & AC #9: First-person camera locks position to target + eye_height (+- 1e-6 m),
// clamps pitch at upper/lower limit, and replays identically tick-for-tick.
#[test]
fn ac8_ac9_first_person_camera_eye_height_pitch_clamp_and_deterministic_replay() {
    let dir = Workdir::new("ac89");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.8], "translation": [1.0, 2.0, 0.5]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "character", "value": {"radius": 0.3, "height": 1.8}}),
        0,
    );
    // Wall right at the robot's side shouldn't clip first-person camera.
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "main", "kind": "camera", "translation": [0.0, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_camera",
        &json!({
            "camera": "main",
            "target": "robot",
            "mode": "first_person",
            "eye_height": 1.65,
            "pitch_min_degrees": -75.0,
            "pitch_max_degrees": 75.0,
            "pitch_speed_degrees": 90.0
        }),
        0,
    );
    run_op(
        &proj,
        "input.set_map",
        &json!({
            "axes": {
                "look_pitch": {"mouse": ["MouseY"]},
                "look_yaw": {"mouse": ["MouseX"]},
                "move_forward": {"keyboard": ["KeyW"]}
            }
        }),
        0,
    );
    let log = dir.write_json(
        "fp.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 0, "action": "move_forward", "value": 1.0},
                {"tick": 0, "action": "look_pitch", "value": 1.0},
                {"tick": 0, "action": "look_yaw", "value": 0.5},
                {"tick": 100, "action": "look_pitch", "value": -1.0}
            ]
        }),
    );

    let s_up_1 = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": 90, "tick_rate": 60, "input_log": log.to_string_lossy()}),
        0,
    );
    let s_up_2 = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": 90, "tick_rate": 60, "input_log": log.to_string_lossy()}),
        0,
    );
    assert_eq!(
        s_up_1["result"]["entities"]["main"], s_up_2["result"]["entities"]["main"],
        "replay mismatch at tick 90"
    );
    assert_eq!(
        s_up_1["result"]["systems"]["cameras"]["main"],
        s_up_2["result"]["systems"]["cameras"]["main"]
    );

    let rpos = &s_up_1["result"]["entities"]["robot"]["position"];
    let cpos = &s_up_1["result"]["entities"]["main"]["position"];
    assert!((cpos[0].as_f64().unwrap() - rpos[0].as_f64().unwrap()).abs() <= 1e-6);
    assert!((cpos[1].as_f64().unwrap() - rpos[1].as_f64().unwrap()).abs() <= 1e-6);
    assert!((cpos[2].as_f64().unwrap() - (rpos[2].as_f64().unwrap() + 1.65)).abs() <= 1e-6);
    let pitch_up = s_up_1["result"]["systems"]["cameras"]["main"]["pitch_degrees"]
        .as_f64()
        .unwrap();
    assert!(
        (pitch_up - 75.0).abs() <= 1e-6,
        "expected clamp at +75.0, got {pitch_up}"
    );

    // Pitch down past lower limit clamps at -75.0.
    let s_dn = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": 300, "tick_rate": 60, "input_log": log.to_string_lossy()}),
        0,
    );
    let pitch_dn = s_dn["result"]["systems"]["cameras"]["main"]["pitch_degrees"]
        .as_f64()
        .unwrap();
    assert!(
        (pitch_dn - -75.0).abs() <= 1e-6,
        "expected clamp at -75.0, got {pitch_dn}"
    );
}

// Verify all 6 new error codes via real CLI.
#[test]
fn error_codes_177_are_reported_cleanly() {
    let dir = Workdir::new("errs");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "main", "kind": "camera"}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6]}),
        0,
    );

    // 1. camera.target_not_found
    let e = run_op(
        &proj,
        "game.set_camera",
        &json!({"camera": "main", "target": "ghost"}),
        1,
    );
    assert_eq!(e["error"]["code"], "camera.target_not_found", "{e}");

    // 2. trigger.invalid_shape
    let e = run_op(
        &proj,
        "game.set_trigger",
        &json!({"entity": "robot", "shape": "pyramid", "emit": "goal"}),
        1,
    );
    assert_eq!(e["error"]["code"], "trigger.invalid_shape", "{e}");

    // 3. game.template_unknown
    let out_p = dir.path("unknown.formora");
    let out_s = out_p.to_string_lossy();
    let e = run_json(
        &[
            "game",
            "template",
            "--name",
            "does_not_exist",
            "--project",
            &out_s,
        ],
        1,
    );
    assert_eq!(e["error"]["code"], "game.template_unknown", "{e}");

    // 4. input.unknown_action & 5. input.value_out_of_range
    run_op(
        &proj,
        "input.set_map",
        &json!({"actions": {"attack": {"keyboard": ["KeyJ"]}}}),
        0,
    );
    let bad_action = dir.write_json(
        "bad_action.json",
        &json!({"schema_version": 1, "events": [{"tick": 0, "action": "fly", "value": 1.0}]}),
    );
    let e = run_op(
        &proj,
        "play.run",
        &json!({"ticks": 1, "input_log": bad_action.to_string_lossy()}),
        1,
    );
    assert_eq!(e["error"]["code"], "input.unknown_action", "{e}");

    let bad_val = dir.write_json(
        "bad_val.json",
        &json!({"schema_version": 1, "events": [{"tick": 0, "action": "attack", "value": 1.5}]}),
    );
    let e = run_op(
        &proj,
        "play.run",
        &json!({"ticks": 1, "input_log": bad_val.to_string_lossy()}),
        1,
    );
    assert_eq!(e["error"]["code"], "input.value_out_of_range", "{e}");

    // 6. character.start_blocked
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "wall", "kind": "cube", "size": [1.0, 1.0, 2.0], "translation": [0.0, 0.0, 1.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "character", "value": {"radius": 0.3, "height": 1.6}}),
        0,
    );
    let e = run_op(&proj, "play.run", &json!({"ticks": 1}), 1);
    assert_eq!(e["error"]["code"], "character.start_blocked", "{e}");
}

#[test]
fn review_167_play_events_validation_and_template_dry_run_writes_nothing() {
    let dir = Workdir::new("rev167");
    // 1. play.events must reject unknown actions and out-of-range values when input_map is set.
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "input.set_map",
        &json!({"actions": {"attack": {"keyboard": ["KeyJ"]}}}),
        0,
    );
    let bad_action = dir.write_json(
        "bad_action.json",
        &json!({"schema_version": 1, "events": [{"tick": 0, "action": "teleport", "value": 1.0}]}),
    );
    let e = run_op(
        &proj,
        "play.events",
        &json!({"ticks": 5, "input_log": bad_action.to_string_lossy()}),
        1,
    );
    assert_eq!(e["error"]["code"], "input.unknown_action", "{e}");

    let bad_val = dir.write_json(
        "bad_val.json",
        &json!({"schema_version": 1, "events": [{"tick": 0, "action": "attack", "value": 2.0}]}),
    );
    let e = run_op(
        &proj,
        "play.events",
        &json!({"ticks": 5, "input_log": bad_val.to_string_lossy()}),
        1,
    );
    assert_eq!(e["error"]["code"], "input.value_out_of_range", "{e}");

    // 2. game.template --input-log ... --dry-run must NOT create the project OR the input log file.
    let dry_proj = dir.path("dry.formora");
    let dry_log = dir.path("dry.inputs.json");
    let dry_proj_s = dry_proj.to_string_lossy();
    let dry_log_s = dry_log.to_string_lossy();
    let dry_res = run_json(
        &[
            "game",
            "template",
            "--name",
            "robot_course",
            "--project",
            &dry_proj_s,
            "--input-log",
            &dry_log_s,
            "--dry-run",
        ],
        0,
    );
    assert_eq!(dry_res["ok"], true, "{dry_res}");
    assert!(!dry_proj.exists(), "dry-run must not create project folder");
    assert!(
        !dry_log.exists(),
        "dry-run must not write external --input-log file"
    );
}
