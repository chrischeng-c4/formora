//! End-to-end CLI tests for #178: navmesh (`nav.build`, `nav.path`), behavior trees
//! (`ai.set_tree`), perception (`ai.set_perception`), `play.ai_state`, and Epic #7 Steps 1-4.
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
            "formora-nav-ai-178-{label}-{}-{}",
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
    let tmp = std::env::temp_dir().join(format!(
        "formora-178-in-{}-{}.json",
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

fn point_to_segment_dist_2d(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let apx = p[0] - a[0];
    let apy = p[1] - a[1];
    let len_sq = abx * abx + aby * aby;
    let t = if len_sq <= 1e-12 {
        0.0
    } else {
        ((apx * abx + apy * aby) / len_sq).clamp(0.0, 1.0)
    };
    let cx = a[0] + t * abx;
    let cy = a[1] + t * aby;
    ((p[0] - cx).powi(2) + (p[1] - cy).powi(2)).sqrt()
}

fn segment_to_aabb_dist_2d(a: [f64; 2], b: [f64; 2], min: [f64; 2], max: [f64; 2]) -> f64 {
    // Sample densely along segment plus endpoints and corners against AABB.
    let mut best = f64::INFINITY;
    let steps = 200;
    for i in 0..=steps {
        let t = (i as f64) / (steps as f64);
        let px = a[0] + (b[0] - a[0]) * t;
        let py = a[1] + (b[1] - a[1]) * t;
        let dx = (min[0] - px).max(0.0).max(px - max[0]);
        let dy = (min[1] - py).max(0.0).max(py - max[1]);
        best = best.min((dx * dx + dy * dy).sqrt());
    }
    let corners = [
        [min[0], min[1]],
        [max[0], min[1]],
        [max[0], max[1]],
        [min[0], max[1]],
    ];
    for c in corners {
        best = best.min(point_to_segment_dist_2d(c, a, b));
    }
    best
}

// AC 1: Empty plane (0,0,0) -> (8,0,0) path length 8.0 m (+- 0.1 m).
#[test]
fn ac1_empty_plane_straight_path_length_8m() {
    let dir = Workdir::new("ac1");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "floor", "kind": "cube", "size": [12.0, 8.0, 0.2], "translation": [4.0, 0.0, -0.1]}),
        0,
    );
    let proj_s = proj.to_string_lossy();
    let built = run_json(
        &[
            "nav",
            "build",
            "--project",
            &proj_s,
            "--agent-radius",
            "0.3",
            "--agent-height",
            "1.8",
            "--max-slope-degrees",
            "45",
            "--max-step",
            "0.3",
            "--cell-size",
            "0.1",
        ],
        0,
    );
    assert_eq!(built["ok"], true, "{built}");
    let path = run_json(
        &[
            "nav",
            "path",
            "--project",
            &proj_s,
            "--from",
            "0,0,0",
            "--to",
            "8,0,0",
        ],
        0,
    );
    assert_eq!(path["ok"], true, "{path}");
    let len = path["result"]["length"].as_f64().unwrap();
    assert!(
        (len - 8.0).abs() <= 0.1,
        "expected path length 8.0 +- 0.1 m, got {len} ({path})"
    );
}

// AC 2: 4 m wall in middle -> path length within 5% of analytical shortest radius-expanded length,
// and every segment keeps distance >= 0.3 - 0.1 = 0.2 m from the wall.
#[test]
fn ac2_four_meter_wall_detour_accuracy_and_clearance() {
    let dir = Workdir::new("ac2");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "floor", "kind": "cube", "size": [14.0, 10.0, 0.2], "translation": [4.0, 0.0, -0.1]}),
        0,
    );
    // Wall: x in [3.9, 4.1], y in [-2.0, 2.0], z in [0.0, 2.5].
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "wall", "kind": "cube", "size": [0.2, 4.0, 2.5], "translation": [4.0, 0.0, 1.25]}),
        0,
    );
    let proj_s = proj.to_string_lossy();
    let built = run_json(
        &[
            "nav",
            "build",
            "--project",
            &proj_s,
            "--agent-radius",
            "0.3",
            "--agent-height",
            "1.8",
            "--cell-size",
            "0.1",
        ],
        0,
    );
    assert_eq!(built["ok"], true, "{built}");
    let path = run_json(
        &[
            "nav",
            "path",
            "--project",
            &proj_s,
            "--from",
            "0,0,0",
            "--to",
            "8,0,0",
        ],
        0,
    );
    assert_eq!(path["ok"], true, "{path}");
    let len = path["result"]["length"].as_f64().unwrap();
    // Analytical shortest path around wall box [3.9,4.1] x [-2.0,2.0] expanded by radius 0.3:
    // corners at (3.9 - 0.3, 2.3) = (3.6, 2.3) and (4.4, 2.3) -> or straight corner (4.0, 2.3).
    let expected = 2.0 * (3.9_f64.powi(2) + 2.3_f64.powi(2)).sqrt() + 0.2;
    let rel_err = (len - expected).abs() / expected;
    assert!(
        rel_err <= 0.05,
        "expected length ~{expected:.3} m (+-5%), got {len:.3} m (err={:.2}%)",
        rel_err * 100.0
    );
    let wps = path["result"]["waypoints"].as_array().unwrap();
    assert!(wps.len() >= 3, "expected detour waypoints, got {wps:?}");
    let wall_min = [3.9, -2.0];
    let wall_max = [4.1, 2.0];
    for pair in wps.windows(2) {
        let a = [pair[0][0].as_f64().unwrap(), pair[0][1].as_f64().unwrap()];
        let b = [pair[1][0].as_f64().unwrap(), pair[1][1].as_f64().unwrap()];
        let dist = segment_to_aabb_dist_2d(a, b, wall_min, wall_max);
        assert!(
            dist >= 0.2 - 1e-6,
            "segment {a:?}->{b:?} too close to wall: dist={dist:.4} m < 0.2 m"
        );
    }
}

// AC 3: Completely enclosed target returns nav.no_path.
#[test]
fn ac3_enclosed_target_returns_no_path() {
    let dir = Workdir::new("ac3");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "floor", "kind": "cube", "size": [14.0, 10.0, 0.2], "translation": [4.0, 0.0, -0.1]}),
        0,
    );
    // 4 walls fully enclosing (6, 0).
    for (id, size, pos) in [
        ("w_n", [3.0, 0.2, 2.5], [6.0, 1.5, 1.25]),
        ("w_s", [3.0, 0.2, 2.5], [6.0, -1.5, 1.25]),
        ("w_e", [0.2, 3.2, 2.5], [7.5, 0.0, 1.25]),
        ("w_w", [0.2, 3.2, 2.5], [4.5, 0.0, 1.25]),
    ] {
        run_op(
            &proj,
            "scene.create",
            &json!({"id": id, "kind": "cube", "size": size, "translation": pos}),
            0,
        );
    }
    let proj_s = proj.to_string_lossy();
    run_json(
        &[
            "nav",
            "build",
            "--project",
            &proj_s,
            "--agent-radius",
            "0.3",
            "--cell-size",
            "0.1",
        ],
        0,
    );
    let err = run_json(
        &[
            "nav",
            "path",
            "--project",
            &proj_s,
            "--from",
            "0,0,0",
            "--to",
            "6,0,0",
        ],
        1,
    );
    assert_eq!(err["error"]["code"], "nav.no_path", "{err}");
}

// AC 4: 0.25 m step passable, 0.5 m step blocked; 30 deg slope walkable, 60 deg slope blocked.
#[test]
fn ac4_step_height_and_slope_thresholds() {
    // Part A: 0.25 m step passable vs 0.5 m step blocked.
    let dir = Workdir::new("ac4-step");
    let proj_ok = init_project(&dir, "step_ok.formora");
    run_op(
        &proj_ok,
        "scene.create",
        &json!({"id": "low", "kind": "cube", "size": [4.0, 4.0, 0.2], "translation": [0.0, 0.0, -0.1]}),
        0,
    );
    run_op(
        &proj_ok,
        "scene.create",
        &json!({"id": "high", "kind": "cube", "size": [4.0, 4.0, 0.45], "translation": [4.0, 0.0, 0.025]}),
        0,
    );
    let s_ok = proj_ok.to_string_lossy();
    run_json(
        &[
            "nav",
            "build",
            "--project",
            &s_ok,
            "--agent-radius",
            "0.3",
            "--max-step",
            "0.3",
            "--cell-size",
            "0.1",
        ],
        0,
    );
    let p_ok = run_json(
        &[
            "nav",
            "path",
            "--project",
            &s_ok,
            "--from",
            "0,0,0",
            "--to",
            "4,0,0.25",
        ],
        0,
    );
    assert_eq!(p_ok["ok"], true, "0.25 m step should be passable: {p_ok}");

    let proj_bad = init_project(&dir, "step_bad.formora");
    run_op(
        &proj_bad,
        "scene.create",
        &json!({"id": "low", "kind": "cube", "size": [4.0, 4.0, 0.2], "translation": [0.0, 0.0, -0.1]}),
        0,
    );
    run_op(
        &proj_bad,
        "scene.create",
        &json!({"id": "high", "kind": "cube", "size": [4.0, 4.0, 0.7], "translation": [4.0, 0.0, 0.15]}),
        0,
    );
    let s_bad = proj_bad.to_string_lossy();
    run_json(
        &[
            "nav",
            "build",
            "--project",
            &s_bad,
            "--agent-radius",
            "0.3",
            "--max-step",
            "0.3",
            "--cell-size",
            "0.1",
        ],
        0,
    );
    let p_bad = run_json(
        &[
            "nav",
            "path",
            "--project",
            &s_bad,
            "--from",
            "0,0,0",
            "--to",
            "4,0,0.5",
        ],
        1,
    );
    assert_eq!(
        p_bad["error"]["code"], "nav.no_path",
        "0.5 m step should be blocked: {p_bad}"
    );

    // Part B: 30 deg slope walkable vs 60 deg slope blocked (max_slope_degrees = 45).
    let build_ramp = |name: &str, deg: f64| {
        let proj = init_project(&dir, name);
        let rad = deg.to_radians();
        let ry = -rad; // tilt plane around Y so normal tilts toward -X/+Z (slope = deg)
        let qy = (ry * 0.5).sin();
        let qw = (ry * 0.5).cos();
        let dz = 2.0 * rad.sin();
        run_op(
            &proj,
            "scene.create",
            &json!({
                "id": "ramp",
                "kind": "plane",
                "size": [4.0, 4.0],
                "translation": [0.0, 0.0, dz],
                "rotation": [0.0, qy, 0.0, qw]
            }),
            0,
        );
        let ps = proj.to_string_lossy().into_owned();
        run_json(
            &[
                "nav",
                "build",
                "--project",
                &ps,
                "--agent-radius",
                "0.3",
                "--max-slope-degrees",
                "45",
                "--cell-size",
                "0.1",
            ],
            0,
        );
        (proj, ps, dz)
    };

    let (_p30, s30, dz30) = build_ramp("slope30.formora", 30.0);
    let r30_rad = 30.0_f64.to_radians();
    let z_a = dz30 + 0.5 * r30_rad.tan();
    let z_b = dz30 - 0.5 * r30_rad.tan();
    let from30 = format!("-0.5,0,{z_a}");
    let to30 = format!("0.5,0,{z_b}");
    let r30 = run_json(
        &[
            "nav",
            "path",
            "--project",
            &s30,
            "--from",
            &from30,
            "--to",
            &to30,
        ],
        0,
    );
    assert_eq!(r30["ok"], true, "30 deg slope should be walkable: {r30}");

    let (_p60, s60, dz60) = build_ramp("slope60.formora", 60.0);
    let r60_rad = 60.0_f64.to_radians();
    let from60 = format!("-0.5,0,{}", dz60 + 0.5 * r60_rad.tan());
    let to60 = format!("0.5,0,{}", dz60 - 0.5 * r60_rad.tan());
    let r60 = run_json(
        &[
            "nav",
            "path",
            "--project",
            &s60,
            "--from",
            &from60,
            "--to",
            &to60,
        ],
        1,
    );
    assert_eq!(
        r60["error"]["code"], "nav.point_off_mesh",
        "60 deg slope should not be walkable: {r60}"
    );
}

// AC 5: 10 m sight range, 90 deg angle: 9 m ahead visible, 11 m not visible,
// 50 deg off-axis not visible, behind wall not visible.
#[test]
fn ac5_perception_sight_range_angle_and_occlusion() {
    let dir = Workdir::new("ac5");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "guard", "kind": "cube", "size": [0.5, 0.5, 1.8], "translation": [0.0, 0.0, 0.9]}),
        0,
    );
    run_op(
        &proj,
        "ai.set_perception",
        &json!({
            "entity": "guard",
            "sight_range": 10.0,
            "sight_angle_degrees": 90.0,
            "hearing_range": 6.0,
            "memory_ticks": 300
        }),
        0,
    );
    let proj_s = proj.to_string_lossy();
    let check_sees = |robot_pos: [f64; 3]| -> bool {
        let _ = run_op(&proj, "scene.delete", &json!({"id": "robot"}), 0);
        run_op(
            &proj,
            "scene.create",
            &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": robot_pos}),
            0,
        );
        let st = run_json(
            &[
                "play",
                "ai-state",
                "--project",
                &proj_s,
                "--entity",
                "guard",
                "--at-tick",
                "1",
                "--seed",
                "7",
            ],
            0,
        );
        st["result"]["perceived"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["entity"] == "robot" && p["visible"] == true)
    };
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": [9.0, 0.0, 0.9]}),
        0,
    );
    let st9 = run_json(
        &[
            "play",
            "ai-state",
            "--project",
            &proj_s,
            "--entity",
            "guard",
            "--at-tick",
            "1",
            "--seed",
            "7",
        ],
        0,
    );
    assert!(
        st9["result"]["perceived"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["entity"] == "robot" && p["visible"] == true),
        "9 m ahead should be visible: {st9}"
    );
    assert!(
        !check_sees([11.0, 0.0, 0.9]),
        "11 m ahead should NOT be visible"
    );
    let ang = 50.0_f64.to_radians();
    assert!(
        !check_sees([5.0 * ang.cos(), 5.0 * ang.sin(), 0.9]),
        "50 deg off-axis should NOT be visible"
    );
    // Wall at x = 4.5 blocks 9 m ahead.
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "wall", "kind": "cube", "size": [0.2, 4.0, 2.5], "translation": [4.5, 0.0, 1.25]}),
        0,
    );
    assert!(
        !check_sees([9.0, 0.0, 0.9]),
        "behind wall should NOT be visible"
    );
}

// AC 6: Guard behavior tree reaches within 1 m of robot within 600 ticks after spotting it.
#[test]
fn ac6_guard_behavior_tree_chases_spotted_robot_within_600_ticks() {
    let dir = Workdir::new("ac6");
    let proj = init_project(&dir, "p.formora");
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "floor", "kind": "cube", "size": [14.0, 8.0, 0.2], "translation": [4.0, 0.0, -0.1]}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "guard", "kind": "cube", "size": [0.5, 0.5, 1.8], "translation": [0.0, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "guard", "component": "character", "value": {"radius": 0.3, "height": 1.8, "speed": 2.5}}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "robot", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": [6.0, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "game.set_component",
        &json!({"entity": "robot", "component": "character", "value": {"radius": 0.3, "height": 1.6, "speed": 2.0}}),
        0,
    );
    run_op(
        &proj,
        "ai.set_perception",
        &json!({
            "entity": "guard",
            "sight_range": 10.0,
            "sight_angle_degrees": 90.0,
            "hearing_range": 6.0
        }),
        0,
    );
    let bt_file = dir.write_json(
        "guard_bt.json",
        &json!({
            "id": "guard_bt",
            "entity": "guard",
            "root": {
                "type": "sequence",
                "children": [
                    { "type": "condition", "check": "has_perceived_target", "target": "robot" },
                    { "type": "move_to", "target_from_perception": true, "stop_distance": 0.8 }
                ]
            }
        }),
    );
    let proj_s = proj.to_string_lossy();
    let bt_s = bt_file.to_string_lossy();
    run_json(&["nav", "build", "--project", &proj_s], 0);
    let set_bt = run_json(
        &["ai", "set-tree", "--project", &proj_s, "--input", &bt_s],
        0,
    );
    assert_eq!(set_bt["ok"], true, "{set_bt}");

    let state = run_op(
        &proj,
        "play.state",
        &json!({"at_tick": 600, "tick_rate": 60, "seed": 7}),
        0,
    );
    let gp = &state["result"]["entities"]["guard"]["position"];
    let rp = &state["result"]["entities"]["robot"]["position"];
    let dx = gp[0].as_f64().unwrap() - rp[0].as_f64().unwrap();
    let dy = gp[1].as_f64().unwrap() - rp[1].as_f64().unwrap();
    let dist = (dx * dx + dy * dy).sqrt();
    assert!(
        dist <= 1.0,
        "guard should reach within 1.0 m of robot in 600 ticks, got dist={dist:.3} m"
    );
}

// AC 7: Building navmesh twice on same input produces identical asset SHA-256.
#[test]
fn ac7_nav_build_is_deterministic_and_reports_errors() {
    let dir = Workdir::new("ac7");
    let proj = init_project(&dir, "p.formora");
    let proj_s = proj.to_string_lossy();

    // Error: nav.not_built before building.
    let e = run_json(
        &[
            "nav",
            "path",
            "--project",
            &proj_s,
            "--from",
            "0,0,0",
            "--to",
            "1,0,0",
        ],
        1,
    );
    assert_eq!(e["error"]["code"], "nav.not_built", "{e}");

    // Error: nav.grid_too_large (> 4,000,000 cells).
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "huge_floor", "kind": "cube", "size": [300.0, 300.0, 0.2], "translation": [0.0, 0.0, -0.1]}),
        0,
    );
    let e = run_json(
        &["nav", "build", "--project", &proj_s, "--cell-size", "0.1"],
        1,
    );
    assert_eq!(e["error"]["code"], "nav.grid_too_large", "{e}");

    run_op(&proj, "scene.delete", &json!({"id": "huge_floor"}), 0);
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "floor", "kind": "cube", "size": [10.0, 6.0, 0.2], "translation": [4.0, 0.0, -0.1]}),
        0,
    );
    let b1 = run_json(&["nav", "build", "--project", &proj_s], 0);
    let b2 = run_json(&["nav", "build", "--project", &proj_s], 0);
    assert_eq!(b1["result"]["asset"], b2["result"]["asset"]);

    // Error: nav.point_off_mesh.
    let e = run_json(
        &[
            "nav",
            "path",
            "--project",
            &proj_s,
            "--from",
            "0,0,0",
            "--to",
            "99,99,0",
        ],
        1,
    );
    assert_eq!(e["error"]["code"], "nav.point_off_mesh", "{e}");

    // Error: nav.stale after modifying static geometry.
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "pillar", "kind": "cube", "size": [0.5, 0.5, 2.0], "translation": [4.0, 0.0, 1.0]}),
        0,
    );
    let e = run_json(
        &[
            "nav",
            "path",
            "--project",
            &proj_s,
            "--from",
            "0,0,0",
            "--to",
            "8,0,0",
        ],
        1,
    );
    assert_eq!(e["error"]["code"], "nav.stale", "{e}");

    // Error: ai.unknown_node & ai.tree_too_deep.
    let bad_node = dir.write_json(
        "bad_node.json",
        &json!({"id": "bad", "root": {"type": "magic_portal"}}),
    );
    let e = run_json(
        &[
            "ai",
            "set-tree",
            "--project",
            &proj_s,
            "--input",
            &bad_node.to_string_lossy(),
        ],
        1,
    );
    assert_eq!(e["error"]["code"], "ai.unknown_node", "{e}");

    let mut deep = json!({"type": "wait", "ticks": 1});
    for _ in 0..32 {
        deep = json!({"type": "inverter", "child": deep});
    }
    let deep_file = dir.write_json("deep.json", &json!({"id": "deep", "root": deep}));
    let e = run_json(
        &[
            "ai",
            "set-tree",
            "--project",
            &proj_s,
            "--input",
            &deep_file.to_string_lossy(),
        ],
        1,
    );
    assert_eq!(e["error"]["code"], "ai.tree_too_deep", "{e}");
}

// Epic #7 Steps 1-4: robot_course -> nav.build -> nav.path -> autonomous play.run -> play.replay.
#[test]
fn epic7_steps_1_to_4_robot_course_autonomous_win_and_replay() {
    let dir = Workdir::new("epic7");
    let proj = dir.path("course.formora");
    let replay = dir.path("run.replay.json");
    let proj_s = proj.to_string_lossy();
    let replay_s = replay.to_string_lossy();

    let tpl = run_json(
        &[
            "game",
            "template",
            "--name",
            "robot_course",
            "--project",
            &proj_s,
        ],
        0,
    );
    assert_eq!(tpl["ok"], true, "{tpl}");
    let val = run_json(&["validate", "--project", &proj_s], 0);
    assert_eq!(val["result"]["passed"], true, "{val}");

    let nav = run_json(
        &[
            "nav",
            "build",
            "--project",
            &proj_s,
            "--agent-radius",
            "0.3",
            "--agent-height",
            "1.8",
        ],
        0,
    );
    assert_eq!(nav["ok"], true, "{nav}");
    let path = run_json(
        &[
            "nav",
            "path",
            "--project",
            &proj_s,
            "--from",
            "1,0,0",
            "--to",
            "7.5,0,0",
        ],
        0,
    );
    assert_eq!(path["ok"], true, "{path}");
    assert!(path["result"]["length"].as_f64().unwrap() > 0.0, "{path}");

    let run = run_json(
        &[
            "play",
            "run",
            "--project",
            &proj_s,
            "--ticks",
            "3600",
            "--seed",
            "7",
            "--record",
            &replay_s,
        ],
        0,
    );
    assert_eq!(run["ok"], true, "{run}");
    assert_eq!(run["result"]["ended"]["outcome"], "win", "{run}");
    let end_tick = run["result"]["completed_ticks"].as_u64().unwrap();
    assert!(end_tick <= 3600, "end_tick={end_tick}");

    let st = run_json(
        &[
            "play",
            "state",
            "--project",
            &proj_s,
            "--at-tick",
            &end_tick.to_string(),
            "--seed",
            "7",
        ],
        0,
    );
    assert_eq!(st["result"]["variables"]["won"], true, "{st}");

    let rep = run_json(
        &[
            "play",
            "replay",
            "--project",
            &proj_s,
            "--replay",
            &replay_s,
        ],
        0,
    );
    assert_eq!(rep["result"]["passed"], true, "{rep}");
}
