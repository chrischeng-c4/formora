//! End-to-end CLI tests for the eight `physics.*` operations and all acceptance criteria of #166.
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-physics-ops-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ws = Self(dir);
        let init = ws.run(&["project", "init", "--project", "scene.formora"]);
        assert_eq!(init.0, 0, "project init failed: {}", init.1);
        ws
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        self.run_with_stdin(args, None)
    }

    fn run_with_stdin(&self, args: &[&str], stdin: Option<&[u8]>) -> (i32, Value) {
        let mut child = Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run formora");
        if let Some(bytes) = stdin {
            let mut pipe = child.stdin.take().expect("piped stdin");
            pipe.write_all(bytes).expect("write stdin");
        }
        let out = child.wait_with_output().expect("wait formora");
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
        let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json (exit {code}): {e}\nstdout: {stdout}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, json)
    }

    fn op(&self, name: &str, input: Value) -> Value {
        let s = input.to_string();
        let (code, value) = self.run_with_stdin(
            &[
                "ops",
                "run",
                name,
                "--project",
                "scene.formora",
                "--input",
                "-",
            ],
            Some(s.as_bytes()),
        );
        assert_eq!(code, 0, "{name} failed: {value}");
        assert_eq!(value["ok"], true, "{name}: {value}");
        value
    }

    fn op_err(&self, name: &str, input: Value, expected_code: &str) -> Value {
        let s = input.to_string();
        let (code, value) = self.run_with_stdin(
            &[
                "ops",
                "run",
                name,
                "--project",
                "scene.formora",
                "--input",
                "-",
            ],
            Some(s.as_bytes()),
        );
        assert_eq!(code, 1, "{name} expected exit 1, got {code}: {value}");
        assert_eq!(value["ok"], false, "{name}: {value}");
        assert_eq!(
            value["error"]["code"], expected_code,
            "{name} expected {expected_code}: {value}"
        );
        value
    }

    fn batch(&self, ops: Value) -> Value {
        self.op("batch.run", json!({"operations": ops}))
    }

    fn revision(&self) -> u64 {
        let raw = fs::read_to_string(self.path("scene.formora/project.json")).unwrap();
        let doc: Value = serde_json::from_str(&raw).unwrap();
        doc["revision"].as_u64().unwrap()
    }

    fn project_bytes(&self) -> Vec<u8> {
        fs::read(self.path("scene.formora/project.json")).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn step(op: &str, input: Value) -> Value {
    json!({"operation": op, "input": input})
}

fn simulate_cli(ws: &Workspace, args: &[&str]) -> (i32, Value) {
    let mut full = vec!["physics", "simulate", "--project", "scene.formora"];
    full.extend_from_slice(args);
    ws.run(&full)
}

fn body_state<'a>(result: &'a Value, id: &str) -> &'a Value {
    result["result"]["bodies"]
        .as_array()
        .expect("bodies array")
        .iter()
        .find(|b| b["id"] == id)
        .unwrap_or_else(|| panic!("body {id} not found in {result}"))
}

fn quat_from_axis_angle(axis: [f64; 3], radians: f64) -> [f64; 4] {
    let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    let (s, c) = (radians * 0.5).sin_cos();
    [axis[0] / len * s, axis[1] / len * s, axis[2] / len * s, c]
}

fn add_box(
    ws: &Workspace,
    id: &str,
    pos: [f64; 3],
    rot: [f64; 4],
    kind: &str,
    half_extents: [f64; 3],
    (friction, restitution): (f64, f64),
) {
    ws.batch(json!([
        step(
            "scene.create",
            json!({
                "id": id,
                "kind": "cube",
                "size": [half_extents[0] * 2.0, half_extents[1] * 2.0, half_extents[2] * 2.0],
                "translation": pos,
                "rotation": rot,
            })
        ),
        step("physics.body_set", json!({"entity": id, "kind": kind})),
        step(
            "physics.collider_set",
            json!({
                "entity": id,
                "shape": {"type": "box", "half_extents": half_extents},
                "friction": friction,
                "restitution": restitution,
            })
        ),
    ]));
}

fn add_floor(ws: &Workspace, friction: f64, restitution: f64) {
    add_box(
        ws,
        "floor",
        [0.0, 0.0, -0.5],
        [0.0, 0.0, 0.0, 1.0],
        "static",
        [20.0, 20.0, 0.5],
        (friction, restitution),
    );
}

#[test]
fn existing_project_json_omits_empty_physics_maps() {
    let ws = Workspace::new();
    ws.op("scene.create", json!({"id": "cube", "kind": "cube"}));
    let raw = String::from_utf8(ws.project_bytes()).unwrap();
    for key in [
        "physics_bodies",
        "physics_colliders",
        "physics_joints",
        "physics_fields",
    ] {
        assert!(!raw.contains(key), "unexpected key {key} in {raw}");
    }
}

#[test]
fn criterion_1_free_fall_60_frames_matches_analytic() {
    let ws = Workspace::new();
    ws.op(
        "scene.create",
        json!({"id": "ball", "kind": "empty", "translation": [0.0, 0.0, 10.0]}),
    );
    ws.op(
        "physics.body_set",
        json!({"entity": "ball", "kind": "dynamic", "density": 1000.0}),
    );
    ws.op(
        "physics.collider_set",
        json!({"entity": "ball", "shape": {"type": "sphere", "radius": 0.5}}),
    );
    let before = ws.project_bytes();
    let (code, res) = simulate_cli(&ws, &["--frames", "60", "--ids", "ball", "--seed", "1"]);
    assert_eq!(code, 0, "{res}");
    assert_eq!(
        before,
        ws.project_bytes(),
        "simulate must not mutate project"
    );
    let z = body_state(&res, "ball")["position"][2].as_f64().unwrap();
    assert!(
        (z - 5.095).abs() < 0.1,
        "free fall z={z}, expected 5.095+-0.1"
    );
}

#[test]
fn criterion_2_unit_cube_comes_to_rest_on_floor() {
    let ws = Workspace::new();
    add_floor(&ws, 0.5, 0.0);
    add_box(
        &ws,
        "box",
        [0.0, 0.0, 2.0],
        [0.0, 0.0, 0.0, 1.0],
        "dynamic",
        [0.5, 0.5, 0.5],
        (0.5, 0.0),
    );
    let res = ws.op(
        "physics.simulate",
        json!({"frames": 300, "ids": ["box"], "contacts": true}),
    );
    let st = body_state(&res, "box");
    let z = st["position"][2].as_f64().unwrap();
    let v = st["linear_velocity"].as_array().unwrap();
    let speed = (v[0].as_f64().unwrap().powi(2)
        + v[1].as_f64().unwrap().powi(2)
        + v[2].as_f64().unwrap().powi(2))
    .sqrt();
    assert!((z - 0.5).abs() <= 0.005, "rest z={z}, expected 0.5+-0.005");
    assert!(speed < 0.01, "rest speed={speed}, expected < 0.01");
    assert!(
        res["result"]["contacts"]
            .as_array()
            .is_some_and(|c| !c.is_empty()),
        "expected contacts when resting: {res}"
    );
}

#[test]
fn criterion_3_incline_friction_static_and_sliding() {
    let angle = 30.0_f64.to_radians();
    let rot = quat_from_axis_angle([0.0, 1.0, 0.0], angle);
    let normal = [angle.sin(), 0.0, angle.cos()];
    let tangent = [angle.cos(), 0.0, -angle.sin()];
    let start = [normal[0] * 0.5, 0.0, normal[2] * 0.5];
    let ramp_pos = [normal[0] * -0.5, 0.0, normal[2] * -0.5];

    let travel = |friction: f64| -> f64 {
        let ws = Workspace::new();
        add_box(
            &ws,
            "ramp",
            ramp_pos,
            rot,
            "static",
            [10.0, 2.0, 0.5],
            (friction, 0.0),
        );
        add_box(
            &ws,
            "sled",
            start,
            rot,
            "dynamic",
            [0.5, 0.5, 0.5],
            (friction, 0.0),
        );
        let res = ws.op(
            "physics.simulate",
            json!({"frames": 120, "ids": ["sled"], "substeps": 4}),
        );
        let p = body_state(&res, "sled")["position"].as_array().unwrap();
        let dp = [
            p[0].as_f64().unwrap() - start[0],
            p[1].as_f64().unwrap() - start[1],
            p[2].as_f64().unwrap() - start[2],
        ];
        dp[0] * tangent[0] + dp[1] * tangent[1] + dp[2] * tangent[2]
    };

    let still = travel(0.7);
    assert!(still.abs() < 0.01, "friction 0.7 displacement={still}");
    let slid = travel(0.3);
    assert!(
        (slid - 4.71).abs() <= 4.71 * 0.05,
        "friction 0.3 displacement={slid}, expected 4.71+-5%"
    );
}

#[test]
fn criterion_4_pendulum_period_matches_analytic() {
    let ws = Workspace::new();
    let angle = 5.0_f64.to_radians();
    let bob_pos = [angle.sin(), 0.0, -angle.cos()];
    ws.batch(json!([
        step(
            "scene.create",
            json!({"id": "pivot", "kind": "empty", "translation": [0.0, 0.0, 0.0]})
        ),
        step(
            "physics.body_set",
            json!({"entity": "pivot", "kind": "static"})
        ),
        step(
            "scene.create",
            json!({"id": "bob", "kind": "empty", "translation": bob_pos})
        ),
        step(
            "physics.body_set",
            json!({"entity": "bob", "kind": "dynamic"})
        ),
        step(
            "physics.collider_set",
            json!({"entity": "bob", "shape": {"type": "sphere", "radius": 0.05}})
        ),
        step(
            "physics.joint_set",
            json!({
                "id": "rod",
                "type": "hinge",
                "a": "pivot",
                "b": "bob",
                "anchor": [0.0, 0.0, 0.0],
                "axis": [0.0, 1.0, 0.0],
            })
        ),
    ]));
    // Measure first full period by finding the first positive peak after crossing through negative x.
    // Step in fine increments by simulating increasing frame counts? Better: check at 120 Hz via substeps.
    let mut prev_x = bob_pos[0];
    let mut crossed_neg = false;
    let mut prev_dx = -1.0;
    let mut peak_frame = None;
    for frames in (60..=150).step_by(2) {
        let res = ws.op(
            "physics.simulate",
            json!({"frames": frames, "fps": 60.0, "substeps": 8, "ids": ["bob"]}),
        );
        let x = body_state(&res, "bob")["position"][0].as_f64().unwrap();
        let dx = x - prev_x;
        if x < 0.0 {
            crossed_neg = true;
        }
        if crossed_neg && prev_dx > 0.0 && dx <= 0.0 {
            peak_frame = Some(frames - 1);
            break;
        }
        prev_x = x;
        prev_dx = dx;
    }
    let period = peak_frame.expect("pendulum should complete one swing") as f64 / 60.0;
    assert!(
        (period - 2.006).abs() <= 2.006 * 0.02,
        "pendulum period={period}s, expected 2.006+-2%"
    );
}

#[test]
fn criterion_5_ball_restitution_0_8_bounce_height() {
    let ws = Workspace::new();
    add_floor(&ws, 0.5, 0.8);
    ws.batch(json!([
        step(
            "scene.create",
            json!({"id": "ball", "kind": "empty", "translation": [0.0, 0.0, 1.5]})
        ),
        step(
            "physics.body_set",
            json!({"entity": "ball", "kind": "dynamic"})
        ),
        step(
            "physics.collider_set",
            json!({
                "entity": "ball",
                "shape": {"type": "sphere", "radius": 0.5},
                "restitution": 0.8,
            })
        ),
    ]));
    // Ball drops 1 m (center 1.5 -> 0.5 in ~0.45 s), then bounces back up to ~1.14 m (height 0.64 m).
    let mut max_z = 0.0_f64;
    let mut bounced = false;
    for frames in (28..=75).step_by(2) {
        let res = ws.op(
            "physics.simulate",
            json!({"frames": frames, "fps": 60.0, "substeps": 8, "ids": ["ball"]}),
        );
        let st = body_state(&res, "ball");
        let z = st["position"][2].as_f64().unwrap();
        let vz = st["linear_velocity"][2].as_f64().unwrap();
        if vz > 0.0 {
            bounced = true;
        }
        if bounced {
            max_z = max_z.max(z);
        }
    }
    let bounce_height = max_z - 0.5;
    assert!(
        (bounce_height - 0.64).abs() <= 0.08,
        "bounce height={bounce_height}, expected 0.64+-0.08"
    );
}

#[test]
fn criterion_6_raycast_unit_cube_exact_distance_and_normal() {
    let ws = Workspace::new();
    add_box(
        &ws,
        "unit_cube",
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        "static",
        [0.5, 0.5, 0.5],
        (0.5, 0.0),
    );
    let res = ws.op(
        "physics.raycast",
        json!({"origin": [0.0, 0.0, 5.0], "direction": [0.0, 0.0, -1.0], "max_distance": 100.0}),
    );
    let hit = &res["result"]["hit"];
    assert_eq!(hit["id"], "unit_cube", "{res}");
    let dist = hit["distance"].as_f64().unwrap();
    assert!((dist - 4.5).abs() <= 1e-9, "dist={dist}");
    let normal = hit["normal"].as_array().unwrap();
    assert!((normal[0].as_f64().unwrap() - 0.0).abs() <= 1e-9);
    assert!((normal[1].as_f64().unwrap() - 0.0).abs() <= 1e-9);
    assert!((normal[2].as_f64().unwrap() - 1.0).abs() <= 1e-9);
}

#[test]
fn criterion_7_two_hundred_boxes_bit_identical_across_two_processes() {
    let ws = Workspace::new();
    let mut ops = vec![
        step(
            "scene.create",
            json!({"id": "floor", "kind": "cube", "size": [40.0, 40.0, 1.0], "translation": [0.0, 0.0, -0.5]}),
        ),
        step(
            "physics.body_set",
            json!({"entity": "floor", "kind": "static"}),
        ),
        step(
            "physics.collider_set",
            json!({"entity": "floor", "shape": {"type": "box", "half_extents": [20.0, 20.0, 0.5]}}),
        ),
    ];
    for i in 0..200 {
        let id = format!("b{i:03}");
        let x = (i % 10) as f64 * 1.5 - 7.0;
        let y = ((i / 10) % 10) as f64 * 1.5 - 7.0;
        let z = (i / 100) as f64 * 2.0 + 1.5;
        ops.push(step(
            "scene.create",
            json!({"id": id, "kind": "cube", "translation": [x, y, z]}),
        ));
        ops.push(step(
            "physics.body_set",
            json!({"entity": id, "kind": "dynamic"}),
        ));
        ops.push(step(
            "physics.collider_set",
            json!({"entity": id, "shape": {"type": "box", "half_extents": [0.5, 0.5, 0.5]}}),
        ));
    }
    ws.batch(Value::Array(ops));

    let run_once = || {
        let out = Command::new(BIN)
            .current_dir(&ws.0)
            .args([
                "physics",
                "simulate",
                "--project",
                "scene.formora",
                "--frames",
                "300",
                "--seed",
                "42",
            ])
            .output()
            .expect("spawn formora");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let a = run_once();
    let b = run_once();
    assert_eq!(
        a, b,
        "two processes with identical seed must produce bit-identical output"
    );
}

#[test]
fn criterion_8_dynamic_trimesh_rejected_with_unchanged_revision() {
    let ws = Workspace::new();
    let trimesh = json!({
        "type": "trimesh",
        "vertices": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        "triangles": [[0, 1, 2]],
    });
    ws.op("scene.create", json!({"id": "tri", "kind": "empty"}));
    ws.op(
        "physics.body_set",
        json!({"entity": "tri", "kind": "dynamic"}),
    );
    let rev = ws.revision();
    ws.op_err(
        "physics.collider_set",
        json!({"entity": "tri", "shape": trimesh}),
        "physics.dynamic_trimesh",
    );
    assert_eq!(ws.revision(), rev, "revision must not change");

    // Also reject switching a static trimesh body to dynamic.
    ws.op(
        "physics.body_set",
        json!({"entity": "tri", "kind": "static"}),
    );
    ws.op(
        "physics.collider_set",
        json!({"entity": "tri", "shape": trimesh}),
    );
    let rev2 = ws.revision();
    ws.op_err(
        "physics.body_set",
        json!({"entity": "tri", "kind": "dynamic"}),
        "physics.dynamic_trimesh",
    );
    assert_eq!(
        ws.revision(),
        rev2,
        "revision must not change when switching to dynamic"
    );
}

#[test]
fn spatial_queries_fields_joints_and_references_work() {
    let ws = Workspace::new();
    add_box(
        &ws,
        "a",
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        "static",
        [0.5, 0.5, 0.5],
        (0.5, 0.0),
    );
    add_box(
        &ws,
        "b",
        [0.0, 0.0, 3.0],
        [0.0, 0.0, 0.0, 1.0],
        "dynamic",
        [0.5, 0.5, 0.5],
        (0.5, 0.0),
    );
    ws.op(
        "physics.body_set",
        json!({"entity": "b", "kind": "dynamic", "mass": 1.0}),
    );
    ws.op(
        "physics.collider_set",
        json!({
            "entity": "b",
            "shape": {"type": "box", "half_extents": [0.5, 0.5, 0.5]},
            "layers": 2,
            "sensor": true,
        }),
    );

    // Shapecast skips sensor by default, hits a.
    let sc = ws.op(
        "physics.shapecast",
        json!({
            "shape": {"type": "sphere", "radius": 0.2},
            "from": [0.0, 0.0, 5.0],
            "to": [0.0, 0.0, -5.0],
        }),
    );
    assert_eq!(sc["result"]["hit"]["id"], "a", "{sc}");

    // Overlap with sensors=true sees b, with mask=1 sees only a.
    let ov_all = ws.op(
        "physics.overlap",
        json!({
            "shape": {"type": "box", "half_extents": [1.0, 1.0, 5.0]},
            "position": [0.0, 0.0, 1.0],
            "sensors": true,
        }),
    );
    assert_eq!(ov_all["result"]["ids"], json!(["a", "b"]));

    let ov_masked = ws.op(
        "physics.overlap",
        json!({
            "shape": {"type": "box", "half_extents": [1.0, 1.0, 5.0]},
            "position": [0.0, 0.0, 1.0],
            "sensors": true,
            "mask": 1,
        }),
    );
    assert_eq!(ov_masked["result"]["ids"], json!(["a"]));

    // Joint + field CRUD + reference integration.
    ws.op(
        "physics.body_set",
        json!({"entity": "b", "kind": "dynamic", "mass": 1.0}),
    );
    ws.op(
        "physics.joint_set",
        json!({
            "id": "h1",
            "type": "hinge",
            "a": "a",
            "b": "b",
            "axis": [0.0, 0.0, 1.0],
            "limits_degrees": [0.0, 90.0],
        }),
    );
    ws.op(
        "physics.field_set",
        json!({"id": "wind", "type": "uniform", "force": [3.0, 0.0, 0.0]}),
    );

    // Deleting an entity referenced by a joint fails with scene.in_use.
    let del_err = ws.op_err("scene.delete", json!({"id": "b"}), "scene.in_use");
    assert_eq!(
        del_err["error"]["details"]["referenced_by"],
        json!(["physics_joint/h1"])
    );

    // scene.query referenced_by finds a and b for physics_joint/h1.
    let q = ws.op(
        "scene.query",
        json!({"where": {"referenced_by": "physics_joint/h1"}}),
    );
    let found: Vec<&str> = q["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(found, vec!["a", "b"]);

    // Renaming updates joint reference and body/collider keys.
    ws.op("scene.rename", json!({"id": "b", "new_id": "b_renamed"}));
    let q2 = ws.op(
        "scene.query",
        json!({"where": {"referenced_by": "physics_joint/h1"}}),
    );
    let found2: Vec<&str> = q2["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(found2, vec!["a", "b_renamed"]);

    // Duplicate copies body & collider.
    ws.op(
        "scene.duplicate",
        json!({"id": "a", "new_id": "a_copy", "offset": [5.0, 0.0, 0.0]}),
    );
    let ray_copy = ws.op(
        "physics.raycast",
        json!({"origin": [5.0, 0.0, 5.0], "direction": [0.0, 0.0, -1.0], "max_distance": 10.0}),
    );
    assert_eq!(ray_copy["result"]["hit"]["id"], "a_copy");

    // Removing joint & field, then deleting entities succeeds cleanly.
    ws.op("physics.joint_set", json!({"id": "h1", "remove": true}));
    ws.op("physics.field_set", json!({"id": "wind", "remove": true}));
    ws.op("scene.delete", json!({"id": "b_renamed"}));

    // Error cases.
    ws.op_err(
        "physics.body_set",
        json!({"entity": "missing", "kind": "dynamic"}),
        "physics.entity_not_found",
    );
    ws.op("scene.create", json!({"id": "empty_e", "kind": "empty"}));
    ws.op_err(
        "physics.collider_set",
        json!({"entity": "empty_e", "shape": {"type": "sphere", "radius": 0.5}}),
        "physics.body_not_found",
    );
    ws.op_err(
        "physics.simulate",
        json!({"frames": 100_001}),
        "physics.limit_exceeded",
    );
    ws.op_err(
        "physics.joint_set",
        json!({"id": "h1", "remove": true}),
        "physics.joint_not_found",
    );
    ws.op_err(
        "physics.field_set",
        json!({"id": "wind", "remove": true}),
        "physics.field_not_found",
    );
    let _ = Path::new("");
}
