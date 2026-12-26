//! Integration tests for issue #163 (`0.4-05`): animation blending, NLA, state machine,
//! blend spaces, foot lock, baking, and foot-slide checking.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("formora-anim-blending-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn formora() -> Command {
    Command::new(env!("CARGO_BIN_EXE_formora"))
}

fn run_raw(args: &[&str]) -> Output {
    formora().args(args).output().expect("formora runs")
}

fn run_json(args: &[&str]) -> (i32, Value, String) {
    let out = run_raw(args);
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(out.stderr).expect("utf8 stderr");
    let val: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!("invalid JSON stdout (exit {code}): {e}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    });
    (code, val, stderr)
}

fn ops_run(project: &Path, op: &str, input: &Value) -> (i32, Value) {
    let p = project.to_str().unwrap();
    let raw = input.to_string();
    let (code, val, _) = run_json(&["ops", "run", op, "--project", p, "--input", &raw]);
    (code, val)
}

fn init_project(dir: &Path) -> std::path::PathBuf {
    let project = dir.join("hero.formora");
    let (code, val, stderr) =
        run_json(&["project", "init", "--project", project.to_str().unwrap()]);
    assert_eq!(code, 0, "project init failed: {val} {stderr}");
    project
}

/// Builds a biped rig with `walk` (1.0 s, 1.4 m/s) and `run` (0.7 s, 4.0 m/s) actions.
/// Includes hip/thigh/shin/foot keyframes and `contact.L` / `contact.R` intervals.
fn setup_biped_locomotion(project: &Path) {
    let (code, val) = ops_run(
        project,
        "rig.template",
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    assert_eq!(code, 0, "rig.template failed: {val}");

    // Walk action: 1.0 s cycle, left foot planted [0.0, 0.5], right foot planted [0.5, 1.0].
    let (code, val) = ops_run(
        project,
        "anim.action_create",
        &json!({"action": "walk", "fps": 60, "start": 0.0, "end": 1.0, "loop": true}),
    );
    assert_eq!(code, 0, "walk create failed: {val}");

    // Gentle leg swing (Euler degrees around X axis so joint delta < 15 deg per step).
    for (bone, keys) in [
        (
            "thigh.L",
            json!([
                {"time": 0.0, "value": -15.0, "interpolation": "linear"},
                {"time": 0.5, "value": 15.0, "interpolation": "linear"},
                {"time": 1.0, "value": -15.0, "interpolation": "linear"}
            ]),
        ),
        (
            "thigh.R",
            json!([
                {"time": 0.0, "value": 15.0, "interpolation": "linear"},
                {"time": 0.5, "value": -15.0, "interpolation": "linear"},
                {"time": 1.0, "value": 15.0, "interpolation": "linear"}
            ]),
        ),
        (
            "shin.L",
            json!([
                {"time": 0.0, "value": 5.0, "interpolation": "linear"},
                {"time": 0.25, "value": 10.0, "interpolation": "linear"},
                {"time": 0.5, "value": 5.0, "interpolation": "linear"},
                {"time": 0.75, "value": 25.0, "interpolation": "linear"},
                {"time": 1.0, "value": 5.0, "interpolation": "linear"}
            ]),
        ),
        (
            "shin.R",
            json!([
                {"time": 0.0, "value": 5.0, "interpolation": "linear"},
                {"time": 0.25, "value": 25.0, "interpolation": "linear"},
                {"time": 0.5, "value": 5.0, "interpolation": "linear"},
                {"time": 0.75, "value": 10.0, "interpolation": "linear"},
                {"time": 1.0, "value": 5.0, "interpolation": "linear"}
            ]),
        ),
    ] {
        let (code, val) = ops_run(
            project,
            "anim.key_set",
            &json!({
                "action": "walk",
                "target": format!("/rigs/hero/bones/{bone}/rotation_euler_degrees/0"),
                "keys": keys
            }),
        );
        assert_eq!(code, 0, "walk key_set {bone} failed: {val}");
    }

    // Contact events for walk.
    for (name, from, to) in [("contact.L", 0.0, 0.45), ("contact.R", 0.5, 0.95)] {
        let (code, val) = ops_run(
            project,
            "anim.event_set",
            &json!({"action": "walk", "name": name, "from": from, "to": to}),
        );
        assert_eq!(code, 0, "walk event_set {name} failed: {val}");
    }

    // Run action: 0.7 s cycle.
    let (code, val) = ops_run(
        project,
        "anim.action_create",
        &json!({"action": "run", "fps": 60, "start": 0.0, "end": 0.7, "loop": true}),
    );
    assert_eq!(code, 0, "run create failed: {val}");

    for (bone, keys) in [
        (
            "thigh.L",
            json!([
                {"time": 0.0, "value": -28.0, "interpolation": "linear"},
                {"time": 0.35, "value": 28.0, "interpolation": "linear"},
                {"time": 0.7, "value": -28.0, "interpolation": "linear"}
            ]),
        ),
        (
            "thigh.R",
            json!([
                {"time": 0.0, "value": 28.0, "interpolation": "linear"},
                {"time": 0.35, "value": -28.0, "interpolation": "linear"},
                {"time": 0.7, "value": 28.0, "interpolation": "linear"}
            ]),
        ),
        (
            "shin.L",
            json!([
                {"time": 0.0, "value": 10.0, "interpolation": "linear"},
                {"time": 0.175, "value": 20.0, "interpolation": "linear"},
                {"time": 0.35, "value": 10.0, "interpolation": "linear"},
                {"time": 0.525, "value": 40.0, "interpolation": "linear"},
                {"time": 0.7, "value": 10.0, "interpolation": "linear"}
            ]),
        ),
        (
            "shin.R",
            json!([
                {"time": 0.0, "value": 10.0, "interpolation": "linear"},
                {"time": 0.175, "value": 40.0, "interpolation": "linear"},
                {"time": 0.35, "value": 10.0, "interpolation": "linear"},
                {"time": 0.525, "value": 20.0, "interpolation": "linear"},
                {"time": 0.7, "value": 10.0, "interpolation": "linear"}
            ]),
        ),
    ] {
        let (code, val) = ops_run(
            project,
            "anim.key_set",
            &json!({
                "action": "run",
                "target": format!("/rigs/hero/bones/{bone}/rotation_euler_degrees/0"),
                "keys": keys
            }),
        );
        assert_eq!(code, 0, "run key_set {bone} failed: {val}");
    }

    for (name, from, to) in [("contact.L", 0.0, 0.25), ("contact.R", 0.35, 0.60)] {
        let (code, val) = ops_run(
            project,
            "anim.event_set",
            &json!({"action": "run", "name": name, "from": from, "to": to}),
        );
        assert_eq!(code, 0, "run event_set {name} failed: {val}");
    }
}

fn locomotion_graph(foot_lock_enabled: bool, playback_rate_override: Option<f64>) -> Value {
    let mut bs = json!({
        "kind": "blend_space_1d",
        "parameter": "speed",
        "sync_phase": true,
        "samples": [
            {"action": "walk", "position": 1.4, "speed": 1.4, "period": 1.0},
            {"action": "run", "position": 4.0, "speed": 4.0, "period": 0.7}
        ]
    });
    if let Some(rate) = playback_rate_override {
        bs["playback_rate_override"] = json!(rate);
    }
    let mut state = json!({
        "name": "locomotion",
        "sync_group": "ground"
    });
    for (k, v) in bs.as_object().unwrap() {
        state[k] = v.clone();
    }
    json!({
        "parameters": {"speed": 0.0},
        "initial_state": "locomotion",
        "states": [state],
        "transitions": [],
        "foot_lock": {
            "enabled": foot_lock_enabled,
            "feet": [
                {"bone": "foot.L", "contact_event": "contact.L", "chain_length": 2, "ease_in": 0.05, "ease_out": 0.05},
                {"bone": "foot.R", "contact_event": "contact.R", "chain_length": 2, "ease_in": 0.05, "ease_out": 0.05}
            ]
        }
    })
}

fn quat_angle_deg(a: &[f64; 4], b: &[f64; 4]) -> f64 {
    let dot = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3])
        .abs()
        .min(1.0);
    2.0 * dot.acos().to_degrees()
}

/// AC 1 & 2: 1D blend space weights 0.5/0.5 (1e-9), period 0.85 s, root advances 27 m (0.01 m) in 10 s.
#[test]
fn blend_space_1d_weights_period_and_root_distance() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    setup_biped_locomotion(&project);

    let graph_file = dir.path().join("locomotion.json");
    std::fs::write(&graph_file, locomotion_graph(false, None).to_string()).unwrap();
    let (code, val, _) = run_json(&[
        "anim",
        "graph-set",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "locomotion",
        "--input",
        graph_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "graph-set failed: {val}");

    let (code, val) = ops_run(
        &project,
        "anim.simulate",
        &json!({
            "rig": "hero",
            "graph": "locomotion",
            "dt": 1.0 / 60.0,
            "duration": 10.0,
            "parameters": [{"time": 0.0, "speed": 2.7}]
        }),
    );
    assert_eq!(code, 0, "anim.simulate failed: {val}");
    let steps = val["result"]["steps"].as_array().expect("steps array");
    assert!(!steps.is_empty());

    let first = &steps[0];
    let w_walk = first["action_weights"]["walk"].as_f64().unwrap();
    let w_run = first["action_weights"]["run"].as_f64().unwrap();
    assert!((w_walk - 0.5).abs() <= 1e-9, "walk weight {w_walk}");
    assert!((w_run - 0.5).abs() <= 1e-9, "run weight {w_run}");
    let period = first["blended_period"].as_f64().unwrap();
    assert!((period - 0.85).abs() <= 1e-9, "blended period {period}");

    let last = steps.last().unwrap();
    let rx = last["root_position"][0].as_f64().unwrap();
    let ry = last["root_position"][1].as_f64().unwrap();
    let rz = last["root_position"][2].as_f64().unwrap();
    let dist = (rx * rx + ry * ry + rz * rz).sqrt();
    assert!(
        (dist - 27.0).abs() <= 0.01,
        "root advanced {dist} m, expected 27 m"
    );
}

/// AC 3: crossfade 0.2 s -> 0.1 s after transition start, both states have weight 0.5 (1e-6).
#[test]
fn state_machine_crossfade_midpoint_weights() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    setup_biped_locomotion(&project);

    let graph = json!({
        "parameters": {"speed": 0.0},
        "initial_state": "walk_state",
        "states": [
            {"name": "walk_state", "kind": "action", "action": "walk"},
            {"name": "run_state", "kind": "action", "action": "run"}
        ],
        "transitions": [
            {"from": "walk_state", "to": "run_state", "condition": "speed > 2.5", "crossfade": 0.2}
        ]
    });
    let (code, val) = ops_run(
        &project,
        "anim.graph_set",
        &json!({"graph": "fsm", "definition": graph}),
    );
    assert_eq!(code, 0, "graph_set failed: {val}");

    let (code, val) = ops_run(
        &project,
        "anim.simulate",
        &json!({
            "rig": "hero",
            "graph": "fsm",
            "dt": 0.05,
            "duration": 0.5,
            "parameters": [
                {"time": 0.0, "speed": 1.0},
                {"time": 0.1, "speed": 3.0}
            ]
        }),
    );
    assert_eq!(code, 0, "simulate failed: {val}");
    let steps = val["result"]["steps"].as_array().unwrap();
    // Transition triggers at step with t = 0.10. At t = 0.20 (0.1 s later), weights are 0.5 / 0.5.
    let mid = steps
        .iter()
        .find(|s| (s["time"].as_f64().unwrap() - 0.2).abs() <= 1e-9)
        .expect("step at t=0.2");
    let w_walk = mid["state_weights"]["walk_state"].as_f64().unwrap();
    let w_run = mid["state_weights"]["run_state"].as_f64().unwrap();
    assert!((w_walk - 0.5).abs() <= 1e-6, "walk_state weight {w_walk}");
    assert!((w_run - 0.5).abs() <= 1e-6, "run_state weight {w_run}");
}

/// AC 4, 5, 6, 7, 8: foot_lock < 0.005 m; no foot_lock + forced rate 1.0 exits code 2;
/// adjacent step joint rotation < 15 deg; bake matches simulate within 1e-4 m; byte-identical output.
#[test]
fn foot_lock_foot_slide_smoothness_bake_and_determinism() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    setup_biped_locomotion(&project);

    // Graph with foot_lock ON.
    let locked_file = dir.path().join("loco_locked.json");
    std::fs::write(&locked_file, locomotion_graph(true, None).to_string()).unwrap();
    let (code, val, _) = run_json(&[
        "anim",
        "graph-set",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "loco_locked",
        "--input",
        locked_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "graph-set locked failed: {val}");

    // Graph with foot_lock OFF and forced playback_rate = 1.0.
    let unlocked_file = dir.path().join("loco_unlocked.json");
    std::fs::write(
        &unlocked_file,
        locomotion_graph(false, Some(1.0)).to_string(),
    )
    .unwrap();
    let (code, val, _) = run_json(&[
        "anim",
        "graph-set",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "loco_unlocked",
        "--input",
        unlocked_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "graph-set unlocked failed: {val}");

    let params = json!([
        {"time": 0.0, "speed": 1.4},
        {"time": 3.0, "speed": 4.0},
        {"time": 10.0, "speed": 4.0}
    ]);
    let params_file = dir.path().join("params.json");
    std::fs::write(&params_file, json!({"parameters": params}).to_string()).unwrap();

    // AC 8: two identical simulate runs produce byte-identical stdout JSON.
    let sim_input = json!({
        "rig": "hero",
        "graph": "loco_locked",
        "dt": 1.0 / 60.0,
        "duration": 10.0,
        "parameters": params
    });
    let out1 = run_raw(&[
        "ops",
        "run",
        "anim.simulate",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &sim_input.to_string(),
    ]);
    let out2 = run_raw(&[
        "ops",
        "run",
        "anim.simulate",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &sim_input.to_string(),
    ]);
    assert_eq!(out1.status.code(), Some(0));
    assert_eq!(
        out1.stdout, out2.stdout,
        "simulate output must be byte-identical"
    );

    let sim_json: Value = serde_json::from_slice(&out1.stdout).unwrap();
    let steps = sim_json["result"]["steps"].as_array().unwrap();

    // AC 6: adjacent steps change every joint rotation by < 15 degrees.
    let mut prev_rots: Option<std::collections::BTreeMap<String, [f64; 4]>> = None;
    for step in steps {
        let mut cur_rots = std::collections::BTreeMap::new();
        for (bone, tf) in step["bones"].as_object().unwrap() {
            let r = tf["rotation"].as_array().unwrap();
            let q = [
                r[0].as_f64().unwrap(),
                r[1].as_f64().unwrap(),
                r[2].as_f64().unwrap(),
                r[3].as_f64().unwrap(),
            ];
            if let Some(prev) = &prev_rots {
                if let Some(pq) = prev.get(bone) {
                    let deg = quat_angle_deg(pq, &q);
                    assert!(
                        deg < 15.0,
                        "bone {bone} jumped {deg} deg at t={}",
                        step["time"]
                    );
                }
            }
            cur_rots.insert(bone.clone(), q);
        }
        prev_rots = Some(cur_rots);
    }

    // Bake locked simulation into `walk_run_locked`.
    let (code, val, _) = run_json(&[
        "anim",
        "bake",
        "--project",
        project.to_str().unwrap(),
        "--rig",
        "hero",
        "--graph",
        "loco_locked",
        "--action",
        "walk_run_locked",
        "--duration",
        "10",
        "--input",
        params_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "anim bake locked failed: {val}");

    // AC 4: foot_lock enabled -> max horizontal foot slide < 0.005 m (exit code 0).
    let (code, val, _) = run_json(&[
        "anim",
        "foot-slide",
        "--project",
        project.to_str().unwrap(),
        "--rig",
        "hero",
        "--action",
        "walk_run_locked",
        "--feet",
        "foot.L,foot.R",
    ]);
    assert_eq!(code, 0, "foot-slide locked should pass: {val}");
    assert_eq!(val["ok"], true);
    assert_eq!(val["result"]["passed"], true);
    let max_slide = val["result"]["max_slide"].as_f64().unwrap();
    assert!(
        max_slide < 0.005,
        "locked max foot slide {max_slide} >= 0.005 m"
    );

    // AC 7: baked action sampled at same timestamps matches simulate bone positions within < 1e-4 m.
    let mid_step = &steps[steps.len() / 2];
    let t = mid_step["time"].as_f64().unwrap();
    let (code, sample_val) = ops_run(
        &project,
        "anim.sample",
        &json!({"action": "walk_run_locked", "time": t}),
    );
    assert_eq!(code, 0, "anim.sample failed: {sample_val}");
    let sampled_values = sample_val["result"]["values"].as_object().unwrap();
    let foot_sim_pos = mid_step["bones"]["foot.L"]["position"].as_array().unwrap();
    for axis in 0..3 {
        let key = format!("/rigs/hero/bones/foot.L/translation/{axis}");
        let sim_v = foot_sim_pos[axis].as_f64().unwrap();
        let bake_v = sampled_values[&key].as_f64().unwrap();
        assert!(
            (bake_v - sim_v).abs() < 1e-4,
            "baked vs sim mismatch on {key} at t={t}: {bake_v} vs {sim_v}"
        );
    }

    // Bake unlocked simulation (rate forced to 1.0) into `walk_run_unlocked`.
    let (code, val, _) = run_json(&[
        "anim",
        "bake",
        "--project",
        project.to_str().unwrap(),
        "--rig",
        "hero",
        "--graph",
        "loco_unlocked",
        "--action",
        "walk_run_unlocked",
        "--duration",
        "10",
        "--input",
        params_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "anim bake unlocked failed: {val}");

    // AC 5: foot_lock disabled + rate=1.0 -> exceeds 0.01 m and exits with code 2!
    let (code, val, _) = run_json(&[
        "anim",
        "foot-slide",
        "--project",
        project.to_str().unwrap(),
        "--rig",
        "hero",
        "--action",
        "walk_run_unlocked",
        "--feet",
        "foot.L,foot.R",
    ]);
    assert_eq!(code, 2, "foot-slide unlocked should exit 2: {val}");
    assert_eq!(val["ok"], true);
    assert_eq!(val["result"]["passed"], false);
    assert!(val["result"]["max_slide"].as_f64().unwrap() > 0.01);
}

/// Error codes: degenerate blend spaces, limit exceeded, missing action, unknown parameter.
#[test]
fn error_codes_degenerate_limit_missing_action_unknown_param() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    setup_biped_locomotion(&project);

    // 1. Overlapping 1D blend space -> anim.blend_space_degenerate.
    let (code, val) = ops_run(
        &project,
        "anim.graph_set",
        &json!({
            "graph": "bad1d",
            "definition": {
                "parameters": {"speed": 0.0},
                "initial_state": "s",
                "states": [{
                    "name": "s",
                    "kind": "blend_space_1d",
                    "parameter": "speed",
                    "samples": [
                        {"action": "walk", "position": 1.0},
                        {"action": "run", "position": 1.0}
                    ]
                }],
                "transitions": []
            }
        }),
    );
    assert_eq!(code, 1);
    assert_eq!(val["error"]["code"], "anim.blend_space_degenerate");

    // 2. Collinear 2D blend space -> anim.blend_space_degenerate.
    let (code, val) = ops_run(
        &project,
        "anim.graph_set",
        &json!({
            "graph": "bad2d",
            "definition": {
                "parameters": {"vx": 0.0, "vy": 0.0},
                "initial_state": "s",
                "states": [{
                    "name": "s",
                    "kind": "blend_space_2d",
                    "parameter_x": "vx",
                    "parameter_y": "vy",
                    "samples": [
                        {"action": "walk", "position": [0.0, 0.0]},
                        {"action": "run", "position": [1.0, 1.0]},
                        {"action": "walk", "position": [2.0, 2.0]}
                    ]
                }],
                "transitions": []
            }
        }),
    );
    assert_eq!(code, 1);
    assert_eq!(val["error"]["code"], "anim.blend_space_degenerate");

    // 3. Missing action -> anim.action_not_found.
    let (code, val) = ops_run(
        &project,
        "anim.graph_set",
        &json!({
            "graph": "missing_act",
            "definition": {
                "parameters": {},
                "initial_state": "s",
                "states": [{"name": "s", "kind": "action", "action": "ghost"}],
                "transitions": []
            }
        }),
    );
    assert_eq!(code, 1);
    assert_eq!(val["error"]["code"], "anim.action_not_found");

    // 4. Unknown parameter -> anim.parameter_unknown.
    let (code, val) = ops_run(
        &project,
        "anim.graph_set",
        &json!({
            "graph": "missing_param",
            "definition": {
                "parameters": {"speed": 0.0},
                "initial_state": "s",
                "states": [{
                    "name": "s",
                    "kind": "blend_space_1d",
                    "parameter": "nope",
                    "samples": [
                        {"action": "walk", "position": 1.0},
                        {"action": "run", "position": 4.0}
                    ]
                }],
                "transitions": []
            }
        }),
    );
    assert_eq!(code, 1);
    assert_eq!(val["error"]["code"], "anim.parameter_unknown");

    // 5. > 100,000 simulation steps -> anim.limit_exceeded.
    let (code, val) = ops_run(
        &project,
        "anim.graph_set",
        &json!({
            "graph": "ok",
            "definition": {
                "parameters": {"speed": 0.0},
                "initial_state": "s",
                "states": [{"name": "s", "kind": "action", "action": "walk"}],
                "transitions": []
            }
        }),
    );
    assert_eq!(code, 0, "ok graph_set failed: {val}");

    let (code, val) = ops_run(
        &project,
        "anim.simulate",
        &json!({
            "rig": "hero",
            "graph": "ok",
            "dt": 0.001,
            "duration": 200.0
        }),
    );
    assert_eq!(code, 1);
    assert_eq!(val["error"]["code"], "anim.limit_exceeded");
}

/// NLA replace, additive, blend_in/blend_out, repeat, and bone mask.
#[test]
fn nla_replace_additive_and_mask() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    setup_biped_locomotion(&project);

    let (code, val) = ops_run(
        &project,
        "anim.nla_set",
        &json!({
            "rig": "hero",
            "tracks": [
                {
                    "name": "base",
                    "strips": [
                        {"action": "walk", "start": 0.0, "repeat": 4.0, "blend_in": 0.2, "blend_out": 0.2, "blend_mode": "replace"}
                    ]
                },
                {
                    "name": "upper",
                    "strips": [
                        {"action": "run", "start": 0.5, "repeat": 2.0, "blend_mode": "additive", "mask": ["thigh.L", "shin.L"]}
                    ]
                }
            ]
        }),
    );
    assert_eq!(code, 0, "anim.nla_set failed: {val}");
    assert_eq!(val["result"]["rig"], "hero");
    assert_eq!(val["result"]["track_count"], 2);
}
