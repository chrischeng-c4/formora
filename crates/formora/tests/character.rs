//! Acceptance and edge-case tests for #167 (`character.*` and `ragdoll.*` operations).
use serde_json::{Value, json};
use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-char-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn init(&self) -> String {
        let path = self.0.join("world.formora");
        let path_str = path.to_str().unwrap().to_owned();
        let out = self.run(&["project", "init", "--project", &path_str]);
        assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
        path_str
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }

    fn run_json(&self, op: &str, project: &str, input: &Value) -> Output {
        let input_path = self.0.join("op-input.json");
        fs::write(&input_path, input.to_string()).unwrap();
        self.run(&[
            "ops",
            "run",
            op,
            "--project",
            project,
            "--input",
            input_path.to_str().unwrap(),
        ])
    }

    fn ok(&self, op: &str, project: &str, input: &Value) -> Value {
        let out = self.run_json(op, project, input);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{op} failed: stdout={} stderr={}",
            stdout(&out),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["ok"], true, "{val}");
        val
    }

    fn err_code(&self, op: &str, project: &str, input: &Value) -> String {
        let out = self.run_json(op, project, input);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{op} expected exit 1, got {:?}: stdout={} stderr={}",
            out.status.code(),
            stdout(&out),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["ok"], false, "{val}");
        val["error"]["code"].as_str().unwrap().to_owned()
    }

    fn revision(&self, project: &str) -> u64 {
        let doc: Value =
            serde_json::from_slice(&fs::read(PathBuf::from(project).join("project.json")).unwrap())
                .unwrap();
        doc["revision"].as_u64().unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn quat_from_y_rotation(angle_rad: f64) -> [f64; 4] {
    let half = angle_rad * 0.5;
    [0.0, half.sin(), 0.0, half.cos()]
}

fn add_static_box(
    ws: &Workspace,
    p: &str,
    id: &str,
    pos: [f64; 3],
    rot: [f64; 4],
    half_extents: [f64; 3],
) {
    ws.ok(
        "scene.create",
        p,
        &json!({
            "id": id,
            "kind": "cube",
            "translation": pos,
            "rotation": rot,
            "size": [half_extents[0] * 2.0, half_extents[1] * 2.0, half_extents[2] * 2.0]
        }),
    );
    ws.ok(
        "physics.body_set",
        p,
        &json!({"entity": id, "kind": "static"}),
    );
    ws.ok(
        "physics.collider_set",
        p,
        &json!({
            "entity": id,
            "shape": {"type": "box", "half_extents": half_extents},
            "friction": 0.8,
            "restitution": 0.0
        }),
    );
}

fn add_hero_entity(ws: &Workspace, p: &str, pos: [f64; 3]) {
    ws.ok(
        "scene.create",
        p,
        &json!({"id": "hero", "kind": "empty", "translation": pos}),
    );
    ws.ok(
        "character.set",
        p,
        &json!({
            "entity": "hero",
            "radius": 0.35,
            "height": 1.8,
            "max_slope_degrees": 45.0,
            "step_height": 0.35
        }),
    );
}

/// Builds a 15-bone humanoid skeleton standing with feet at `z = base_z`.
fn build_humanoid_15(ws: &Workspace, p: &str, rig_id: &str, base_z: f64) {
    type BoneSpec = (&'static str, Option<&'static str>, [f64; 3], [f64; 3]);
    ws.ok("rig.create", p, &json!({"rig": rig_id}));
    let bones: &[BoneSpec] = &[
        ("hips", None, [0.0, 0.0, 0.90], [0.0, 0.0, 1.05]),
        ("spine", Some("hips"), [0.0, 0.0, 1.05], [0.0, 0.0, 1.25]),
        ("chest", Some("spine"), [0.0, 0.0, 1.25], [0.0, 0.0, 1.48]),
        ("neck", Some("chest"), [0.0, 0.0, 1.48], [0.0, 0.0, 1.56]),
        ("head", Some("neck"), [0.0, 0.0, 1.56], [0.0, 0.0, 1.78]),
        (
            "upper_arm_l",
            Some("chest"),
            [0.18, 0.0, 1.45],
            [0.46, 0.0, 1.45],
        ),
        (
            "forearm_l",
            Some("upper_arm_l"),
            [0.46, 0.0, 1.45],
            [0.72, 0.0, 1.45],
        ),
        (
            "upper_arm_r",
            Some("chest"),
            [-0.18, 0.0, 1.45],
            [-0.46, 0.0, 1.45],
        ),
        (
            "forearm_r",
            Some("upper_arm_r"),
            [-0.46, 0.0, 1.45],
            [-0.72, 0.0, 1.45],
        ),
        (
            "thigh_l",
            Some("hips"),
            [0.10, 0.0, 0.90],
            [0.10, 0.0, 0.48],
        ),
        (
            "shin_l",
            Some("thigh_l"),
            [0.10, 0.0, 0.48],
            [0.10, 0.0, 0.06],
        ),
        (
            "foot_l",
            Some("shin_l"),
            [0.10, 0.0, 0.06],
            [0.10, 0.22, 0.06],
        ),
        (
            "thigh_r",
            Some("hips"),
            [-0.10, 0.0, 0.90],
            [-0.10, 0.0, 0.48],
        ),
        (
            "shin_r",
            Some("thigh_r"),
            [-0.10, 0.0, 0.48],
            [-0.10, 0.0, 0.06],
        ),
        (
            "foot_r",
            Some("shin_r"),
            [-0.10, 0.0, 0.06],
            [-0.10, 0.22, 0.06],
        ),
    ];
    assert_eq!(bones.len(), 15);
    for (name, parent, head, tail) in bones {
        let mut payload = json!({
            "rig": rig_id,
            "bone": name,
            "head": [head[0], head[1], head[2] + base_z],
            "tail": [tail[0], tail[1], tail[2] + base_z],
        });
        if let Some(par) = parent {
            payload["parent"] = json!(par);
        }
        ws.ok("rig.bone_set", p, &payload);
    }
}

fn quat_mul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn quat_conj(q: [f64; 4]) -> [f64; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

fn quat_rotate(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let u = [q[0], q[1], q[2]];
    let s = q[3];
    let uv = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    let uuv = [
        u[1] * uv[2] - u[2] * uv[1],
        u[2] * uv[0] - u[0] * uv[2],
        u[0] * uv[1] - u[1] * uv[0],
    ];
    [
        v[0] + 2.0 * (s * uv[0] + uuv[0]),
        v[1] + 2.0 * (s * uv[1] + uuv[1]),
        v[2] + 2.0 * (s * uv[2] + uuv[2]),
    ]
}

fn vec3_add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn vec3_sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn vec3_len(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn parse_vec3(v: &Value) -> [f64; 3] {
    let a = v.as_array().unwrap();
    [
        a[0].as_f64().unwrap(),
        a[1].as_f64().unwrap(),
        a[2].as_f64().unwrap(),
    ]
}

fn parse_quat(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap();
    [
        a[0].as_f64().unwrap(),
        a[1].as_f64().unwrap(),
        a[2].as_f64().unwrap(),
        a[3].as_f64().unwrap(),
    ]
}

fn quat_from_z_to(dir: [f64; 3]) -> [f64; 4] {
    let len = vec3_len(dir);
    let d = [dir[0] / len, dir[1] / len, dir[2] / len];
    let dot = d[2];
    if dot > 1.0 - 1e-12 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    if dot < -1.0 + 1e-12 {
        return [1.0, 0.0, 0.0, 0.0];
    }
    let cross = [-d[1], d[0], 0.0];
    let w = 1.0 + dot;
    let norm = (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2] + w * w).sqrt();
    [cross[0] / norm, cross[1] / norm, cross[2] / norm, w / norm]
}

fn swing_twist_angles_deg(q_local: [f64; 4]) -> (f64, f64) {
    let q = if q_local[3] < 0.0 {
        [-q_local[0], -q_local[1], -q_local[2], -q_local[3]]
    } else {
        q_local
    };
    let twist_len = (q[2] * q[2] + q[3] * q[3]).sqrt();
    let q_twist = if twist_len > 1e-12 {
        [0.0, 0.0, q[2] / twist_len, q[3] / twist_len]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let q_swing = quat_mul(q, quat_conj(q_twist));
    let swing_sin = (q_swing[0] * q_swing[0] + q_swing[1] * q_swing[1]).sqrt();
    let swing_rad = 2.0 * swing_sin.atan2(q_swing[3].abs());
    let twist_rad = 2.0 * q_twist[2].atan2(q_twist[3]);
    (swing_rad * 180.0 / PI, twist_rad.abs() * 180.0 / PI)
}

#[test]
fn ac1_flat_ground_walk_displacement() {
    let ws = Workspace::new();
    let p = ws.init();
    add_static_box(
        &ws,
        &p,
        "floor",
        [0.0, 0.0, -0.5],
        [0.0, 0.0, 0.0, 1.0],
        [50.0, 50.0, 0.5],
    );
    add_hero_entity(&ws, &p, [0.0, 0.0, 0.0]);
    let rev_before = ws.revision(&p);

    let res = ws.ok(
        "character.simulate",
        &p,
        &json!({
            "entity": "hero",
            "frames": 120,
            "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 5.0}]
        }),
    );
    assert_eq!(
        ws.revision(&p),
        rev_before,
        "simulate must not mutate project"
    );
    let frames = res["result"]["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 120);
    let last = frames.last().unwrap();
    let pos = parse_vec3(&last["position"]);
    assert!(
        (pos[0] - 10.0).abs() <= 0.1,
        "expected ~10m X displacement, got {}",
        pos[0]
    );
    assert!(
        pos[2].abs() <= 0.05,
        "expected grounded near z=0, got {}",
        pos[2]
    );
    assert_eq!(last["grounded"], true);

    // Determinism check: running twice gives identical output.
    let res2 = ws.ok(
        "character.simulate",
        &p,
        &json!({
            "entity": "hero",
            "frames": 120,
            "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 5.0}]
        }),
    );
    assert_eq!(res["result"], res2["result"]);
}

#[test]
fn ac2_slopes_climb_30_and_block_60() {
    // 30° walkable ramp going up in +X starting at x = 0, z = 0
    {
        let ws = Workspace::new();
        let p = ws.init();
        let angle = 30.0 * PI / 180.0;
        let rot = quat_from_y_rotation(-angle); // rotates +X upward to +Z
        // Half extents [10, 5, 0.5]; top surface passes through (0, 0, 0) along ramp direction.
        let n = [-angle.sin(), 0.0, angle.cos()];
        let center = [
            10.0 * angle.cos() - 0.5 * n[0],
            0.0,
            10.0 * angle.sin() - 0.5 * n[2],
        ];
        add_static_box(&ws, &p, "ramp30", center, rot, [10.0, 5.0, 0.5]);
        add_static_box(
            &ws,
            &p,
            "floor",
            [-5.0, 0.0, -0.5],
            [0.0, 0.0, 0.0, 1.0],
            [5.0, 5.0, 0.5],
        );
        add_hero_entity(&ws, &p, [-0.5, 0.0, 0.0]);

        let res = ws.ok(
            "character.simulate",
            &p,
            &json!({
                "entity": "hero",
                "frames": 120,
                "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 3.0}]
            }),
        );
        let frames = res["result"]["frames"].as_array().unwrap();
        let last_pos = parse_vec3(&frames.last().unwrap()["position"]);
        assert!(
            last_pos[2] > 1.0,
            "expected to climb 30° ramp significantly, got z={}",
            last_pos[2]
        );
        for f in frames {
            assert_eq!(
                f["grounded"], true,
                "expected grounded==true on every frame of 30° ramp, frame={f}"
            );
        }
    }

    // 60° steep ramp: must NOT climb (height gain < 0.05 m)
    {
        let ws = Workspace::new();
        let p = ws.init();
        let angle = 60.0 * PI / 180.0;
        let rot = quat_from_y_rotation(-angle);
        let n = [-angle.sin(), 0.0, angle.cos()];
        let center = [
            10.0 * angle.cos() - 0.5 * n[0],
            0.0,
            10.0 * angle.sin() - 0.5 * n[2],
        ];
        add_static_box(&ws, &p, "ramp60", center, rot, [10.0, 5.0, 0.5]);
        add_static_box(
            &ws,
            &p,
            "floor",
            [-5.0, 0.0, -0.5],
            [0.0, 0.0, 0.0, 1.0],
            [5.0, 5.0, 0.5],
        );
        add_hero_entity(&ws, &p, [-1.0, 0.0, 0.0]);

        let res = ws.ok(
            "character.simulate",
            &p,
            &json!({
                "entity": "hero",
                "frames": 120,
                "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 4.0}]
            }),
        );
        let frames = res["result"]["frames"].as_array().unwrap();
        let max_z = frames
            .iter()
            .map(|f| parse_vec3(&f["position"])[2])
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(
            max_z < 0.05,
            "expected height gain < 0.05m on 60° steep ramp, got max_z={max_z}"
        );
    }
}

#[test]
fn ac3_auto_step_and_step_block() {
    // 0.30 m step climbs up (step_height = 0.35 m)
    {
        let ws = Workspace::new();
        let p = ws.init();
        add_static_box(
            &ws,
            &p,
            "floor",
            [0.0, 0.0, -0.5],
            [0.0, 0.0, 0.0, 1.0],
            [20.0, 20.0, 0.5],
        );
        // Step from x=1.0..=5.0, z=0.0..=0.30
        add_static_box(
            &ws,
            &p,
            "step_ok",
            [3.0, 0.0, 0.15],
            [0.0, 0.0, 0.0, 1.0],
            [2.0, 5.0, 0.15],
        );
        add_hero_entity(&ws, &p, [0.0, 0.0, 0.0]);

        let res = ws.ok(
            "character.simulate",
            &p,
            &json!({
                "entity": "hero",
                "frames": 60,
                "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 3.0}]
            }),
        );
        let last = res["result"]["frames"].as_array().unwrap().last().unwrap();
        let pos = parse_vec3(&last["position"]);
        assert!(
            pos[0] > 1.5 && (pos[2] - 0.30).abs() < 0.02,
            "expected character to climb 0.30m step, got pos={pos:?}"
        );
        assert_eq!(last["grounded"], true);
    }

    // 0.50 m step blocks character with penetration < 0.005 m
    {
        let ws = Workspace::new();
        let p = ws.init();
        add_static_box(
            &ws,
            &p,
            "floor",
            [0.0, 0.0, -0.5],
            [0.0, 0.0, 0.0, 1.0],
            [20.0, 20.0, 0.5],
        );
        // Step from x=1.0..=5.0, z=0.0..=0.50
        add_static_box(
            &ws,
            &p,
            "step_tall",
            [3.0, 0.0, 0.25],
            [0.0, 0.0, 0.0, 1.0],
            [2.0, 5.0, 0.25],
        );
        add_hero_entity(&ws, &p, [0.0, 0.0, 0.0]);

        let res = ws.ok(
            "character.simulate",
            &p,
            &json!({
                "entity": "hero",
                "frames": 60,
                "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 3.0}]
            }),
        );
        let last = res["result"]["frames"].as_array().unwrap().last().unwrap();
        let pos = parse_vec3(&last["position"]);
        let penetration = (pos[0] + 0.35) - 1.0;
        assert!(
            penetration < 0.005,
            "expected penetration < 0.005m against 0.50m step, got pos={pos:?} pen={penetration}"
        );
        assert!(
            pos[2] < 0.05,
            "character must not climb 0.50m step, got z={}",
            pos[2]
        );
    }
}

#[test]
fn ac4_jump_analytical_apex() {
    let ws = Workspace::new();
    let p = ws.init();
    add_static_box(
        &ws,
        &p,
        "floor",
        [0.0, 0.0, -0.5],
        [0.0, 0.0, 0.0, 1.0],
        [20.0, 20.0, 0.5],
    );
    add_hero_entity(&ws, &p, [0.0, 0.0, 0.0]);

    let res = ws.ok(
        "character.simulate",
        &p,
        &json!({
            "entity": "hero",
            "frames": 90,
            "inputs": [{"frame": 0, "jump_speed": 5.0}]
        }),
    );
    let frames = res["result"]["frames"].as_array().unwrap();
    let max_z = frames
        .iter()
        .map(|f| parse_vec3(&f["position"])[2])
        .fold(f64::NEG_INFINITY, f64::max);
    let analytical = 25.0 / (2.0 * 9.81);
    assert!(
        (max_z - analytical).abs() <= 0.05,
        "expected jump apex {analytical:.4} ± 0.05m, got {max_z:.4}m"
    );
    let last = frames.last().unwrap();
    assert_eq!(
        last["grounded"], true,
        "expected character to land back on ground"
    );
}

#[test]
fn ac5_and_ac6_ragdoll_15_bone_humanoid_stability_and_settling() {
    let ws = Workspace::new();
    let p = ws.init();
    add_static_box(
        &ws,
        &p,
        "floor",
        [0.0, 0.0, -0.5],
        [0.0, 0.0, 0.0, 1.0],
        [30.0, 30.0, 0.5],
    );
    build_humanoid_15(&ws, &p, "hero_rig", 0.25);

    let created = ws.ok(
        "ragdoll.create",
        &p,
        &json!({"rig": "hero_rig", "total_mass": 70.0}),
    );
    let ragdoll_id = created["result"]["id"].as_str().unwrap().to_owned();
    assert_eq!(ragdoll_id, "hero_rig");
    let created_bones = created["result"]["bones"].as_object().unwrap();
    assert_eq!(created_bones.len(), 15);

    // Verify mass sums to 70 kg.
    let mass_sum: f64 = created_bones
        .values()
        .map(|b| b["mass"].as_f64().unwrap())
        .sum();
    assert!((mass_sum - 70.0).abs() < 1e-6, "mass_sum={mass_sum}");

    // Configure knee limit override.
    ws.ok(
        "ragdoll.configure",
        &p,
        &json!({
            "ragdoll": "hero_rig",
            "bone": "shin_l",
            "swing_degrees": 5.0,
            "twist_degrees": 130.0
        }),
    );

    // AC5: 300 frames with impulse on chest
    let rev_before = ws.revision(&p);
    let sim300 = ws.ok(
        "ragdoll.simulate",
        &p,
        &json!({
            "ragdoll": "hero_rig",
            "frames": 300,
            "impulses": [{"bone": "chest", "impulse": [50.0, 0.0, 0.0]}]
        }),
    );
    assert_eq!(
        ws.revision(&p),
        rev_before,
        "ragdoll.simulate must not mutate project"
    );

    // Re-read configured ragdoll bone metadata for anchor/limit checks.
    let doc: Value =
        serde_json::from_slice(&fs::read(PathBuf::from(&p).join("project.json")).unwrap()).unwrap();
    let r_bones = doc["ragdolls"]["hero_rig"]["bones"].as_object().unwrap();
    let mut rest_rot: std::collections::BTreeMap<String, [f64; 4]> = Default::default();
    let mut rest_mid: std::collections::BTreeMap<String, [f64; 3]> = Default::default();
    for (name, b) in r_bones {
        let h = parse_vec3(&b["head"]);
        let t = parse_vec3(&b["tail"]);
        rest_mid.insert(
            name.clone(),
            [
                0.5 * (h[0] + t[0]),
                0.5 * (h[1] + t[1]),
                0.5 * (h[2] + t[2]),
            ],
        );
        rest_rot.insert(name.clone(), quat_from_z_to(vec3_sub(t, h)));
    }

    let frames300 = sim300["result"]["frames"].as_array().unwrap();
    assert_eq!(frames300.len(), 300);
    let mut max_sep = 0.0f64;
    let mut max_ang_violation = 0.0f64;
    for f in frames300 {
        let poses = f["bones"].as_object().unwrap();
        for (name, b) in r_bones {
            let pose = &poses[name];
            let pos = parse_vec3(&pose["position"]);
            let rot = parse_quat(&pose["rotation"]);
            assert!(pos.iter().all(|v| v.is_finite()), "NaN pos in {name}");
            assert!(rot.iter().all(|v| v.is_finite()), "NaN rot in {name}");
            if let Some(parent_name) = b["parent"].as_str() {
                let p_pose = &poses[parent_name];
                let p_pos = parse_vec3(&p_pose["position"]);
                let p_rot = parse_quat(&p_pose["rotation"]);
                let anchor_world = parse_vec3(&b["head"]);
                let local_a = quat_rotate(
                    quat_conj(rest_rot[parent_name]),
                    vec3_sub(anchor_world, rest_mid[parent_name]),
                );
                let local_b = quat_rotate(
                    quat_conj(rest_rot[name]),
                    vec3_sub(anchor_world, rest_mid[name]),
                );
                let wa = vec3_add(p_pos, quat_rotate(p_rot, local_a));
                let wb = vec3_add(pos, quat_rotate(rot, local_b));
                let sep = vec3_len(vec3_sub(wa, wb));
                max_sep = max_sep.max(sep);

                let q_rel0 = quat_mul(quat_conj(rest_rot[parent_name]), rest_rot[name]);
                let q_cur = quat_mul(quat_conj(p_rot), rot);
                let q_local = quat_mul(quat_conj(q_rel0), q_cur);
                let (swing_deg, twist_deg) = swing_twist_angles_deg(q_local);
                let swing_lim = b["swing_degrees"].as_f64().unwrap();
                let twist_lim = b["twist_degrees"].as_f64().unwrap();
                max_ang_violation = max_ang_violation
                    .max(swing_deg - swing_lim)
                    .max(twist_deg - twist_lim);
            }
        }
    }
    assert!(
        max_sep < 0.02,
        "expected joint anchor separation < 0.02m, got {max_sep:.6}m"
    );
    assert!(
        max_ang_violation < 2.0,
        "expected angular limit violation < 2°, got {max_ang_violation:.4}°"
    );

    // AC6: 600 frames settling on ground -> max bone speed < 0.05 m/s, penetration < 0.01 m, zero NaN
    let sim600 = ws.ok(
        "ragdoll.simulate",
        &p,
        &json!({
            "ragdoll": "hero_rig",
            "frames": 600
        }),
    );
    let last_frame = sim600["result"]["frames"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    let last_bones = last_frame["bones"].as_object().unwrap();
    let mut max_speed = 0.0f64;
    let mut max_pen = 0.0f64;
    for (name, b) in r_bones {
        let pose = &last_bones[name];
        let pos = parse_vec3(&pose["position"]);
        let rot = parse_quat(&pose["rotation"]);
        let vel = parse_vec3(&pose["linear_velocity"]);
        let ang = parse_vec3(&pose["angular_velocity"]);
        assert!(
            pos.iter()
                .chain(&rot)
                .chain(&vel)
                .chain(&ang)
                .all(|v| v.is_finite())
        );
        max_speed = max_speed.max(vec3_len(vel));

        let radius = b["radius"].as_f64().unwrap();
        let len = b["length"].as_f64().unwrap();
        let half_h = (0.5 * len - radius).max(1e-6);
        let axis = quat_rotate(rot, [0.0, 0.0, 1.0]);
        let min_z = (pos[2] + axis[2] * half_h - radius).min(pos[2] - axis[2] * half_h - radius);
        max_pen = max_pen.max(-min_z);
    }
    assert!(
        max_speed < 0.05,
        "expected max bone speed < 0.05 m/s after 600 frames, got {max_speed:.6}"
    );
    assert!(
        max_pen < 0.01,
        "expected ground penetration < 0.01m after 600 frames, got {max_pen:.6}"
    );
}

#[test]
fn ac7_validation_errors_and_short_bone_warning() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "hero", "kind": "empty", "translation": [0.0, 0.0, 0.0]}),
    );
    let rev = ws.revision(&p);

    // height < 2 * radius
    assert_eq!(
        ws.err_code(
            "character.set",
            &p,
            &json!({"entity": "hero", "radius": 0.35, "height": 0.5})
        ),
        "character.invalid_capsule"
    );
    assert_eq!(
        ws.revision(&p),
        rev,
        "revision must stay unchanged on error"
    );

    // missing entity
    assert_eq!(
        ws.err_code(
            "character.set",
            &p,
            &json!({"entity": "ghost", "radius": 0.35, "height": 1.8})
        ),
        "physics.entity_not_found"
    );

    // non-strictly-increasing input frames
    ws.ok(
        "character.set",
        &p,
        &json!({"entity": "hero", "radius": 0.35, "height": 1.8}),
    );
    assert_eq!(
        ws.err_code(
            "character.simulate",
            &p,
            &json!({
                "entity": "hero",
                "frames": 10,
                "inputs": [
                    {"frame": 5, "move": [1.0, 0.0], "speed": 2.0},
                    {"frame": 5, "move": [0.0, 1.0], "speed": 2.0}
                ]
            })
        ),
        "character.invalid_input"
    );

    // missing skeleton for ragdoll.create
    assert_eq!(
        ws.err_code(
            "ragdoll.create",
            &p,
            &json!({"rig": "no_such_rig", "total_mass": 70.0})
        ),
        "ragdoll.skeleton_not_found"
    );

    // short bone (< 0.02 m) merges into parent with warning
    ws.ok("rig.create", &p, &json!({"rig": "short_rig"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "short_rig", "bone": "hips", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 1.2]}),
    );
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "short_rig", "bone": "tiny", "parent": "hips", "head": [0.0, 0.0, 1.2], "tail": [0.0, 0.0, 1.21]}),
    );
    let created = ws.ok(
        "ragdoll.create",
        &p,
        &json!({"rig": "short_rig", "total_mass": 20.0}),
    );
    let bones = created["result"]["bones"].as_object().unwrap();
    assert_eq!(bones.len(), 1);
    assert!(bones.contains_key("hips"));
    assert_eq!(created["result"]["merged_into"]["tiny"], "hips");
    let warnings = created["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w["code"] == "ragdoll.short_bone_merged"),
        "expected ragdoll.short_bone_merged warning, got {warnings:?}"
    );
}

#[test]
fn character_and_ragdoll_edge_cases_rename_delete_and_validation() {
    let ws = Workspace::new();
    let p = ws.init();
    add_static_box(
        &ws,
        &p,
        "floor",
        [0.0, 0.0, -0.5],
        [0.0, 0.0, 0.0, 1.0],
        [20.0, 20.0, 0.5],
    );
    // Low ceiling above hero to exercise ceiling hit in jump and auto-step.
    add_static_box(
        &ws,
        &p,
        "ceiling",
        [0.0, 0.0, 2.5],
        [0.0, 0.0, 0.0, 1.0],
        [5.0, 5.0, 0.2],
    );
    add_hero_entity(&ws, &p, [0.0, 0.0, 0.0]);

    // Invalid capsule parameter variants (radius, slope, step_height).
    assert_eq!(
        ws.err_code(
            "character.set",
            &p,
            &json!({"entity": "hero", "radius": 0.0, "height": 1.8})
        ),
        "character.invalid_capsule"
    );
    assert_eq!(
        ws.err_code(
            "character.set",
            &p,
            &json!({"entity": "hero", "radius": 0.35, "height": 1.8, "max_slope_degrees": 95.0})
        ),
        "character.invalid_capsule"
    );
    assert_eq!(
        ws.err_code(
            "character.set",
            &p,
            &json!({"entity": "hero", "radius": 0.35, "height": 1.8, "step_height": -0.1})
        ),
        "character.invalid_capsule"
    );
    assert_eq!(
        ws.err_code(
            "character.set",
            &p,
            &json!({"entity": "hero", "radius": 0.35, "height": 1.8, "gravity": [0.0, 0.0, 1e12]})
        ),
        "character.invalid_capsule"
    );

    // Character simulate edge cases: missing controller, negative speed, jump hits ceiling, diagonal move normalized, custom start_position.
    assert_eq!(
        ws.err_code(
            "character.simulate",
            &p,
            &json!({"entity": "floor", "frames": 5})
        ),
        "physics.entity_not_found"
    );
    assert_eq!(
        ws.err_code(
            "character.simulate",
            &p,
            &json!({
                "entity": "hero",
                "frames": 5,
                "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": -1.0}]
            })
        ),
        "character.invalid_input"
    );
    assert_eq!(
        ws.err_code(
            "character.simulate",
            &p,
            &json!({
                "entity": "hero",
                "frames": 5,
                "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 1.0, "jump_speed": -2.0}]
            })
        ),
        "character.invalid_input"
    );
    assert_eq!(
        ws.err_code(
            "character.simulate",
            &p,
            &json!({"entity": "hero", "frames": 200_000})
        ),
        "physics.limit_exceeded"
    );
    assert_eq!(
        ws.err_code(
            "character.simulate",
            &p,
            &json!({"entity": "hero", "frames": 5, "fps": 0.5})
        ),
        "character.invalid_input"
    );
    assert_eq!(
        ws.err_code(
            "character.simulate",
            &p,
            &json!({"entity": "hero", "frames": 5, "start_position": [0.0, 0.0, -0.5]})
        ),
        "character.start_blocked"
    );
    let ceil_jump = ws.ok(
        "character.simulate",
        &p,
        &json!({
            "entity": "hero",
            "frames": 45,
            "inputs": [{"frame": 0, "move": [1.0, 1.0], "speed": 2.0, "jump_speed": 8.0}]
        }),
    );
    let max_z = ceil_jump["result"]["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| parse_vec3(&f["position"])[2])
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        max_z + 1.8 <= 2.31,
        "ceiling should clamp jump height, max_z={max_z}"
    );

    // Rename moves character config; delete removes it cleanly; remove flag removes config.
    ws.ok(
        "scene.rename",
        &p,
        &json!({"of": "entities", "id": "hero", "new_id": "player"}),
    );
    let doc: Value =
        serde_json::from_slice(&fs::read(PathBuf::from(&p).join("project.json")).unwrap()).unwrap();
    assert!(doc["characters"].get("player").is_some());
    assert!(doc["characters"].get("hero").is_none());
    ws.ok(
        "character.set",
        &p,
        &json!({"entity": "player", "remove": true}),
    );
    let doc: Value =
        serde_json::from_slice(&fs::read(PathBuf::from(&p).join("project.json")).unwrap()).unwrap();
    assert!(doc.get("characters").is_none());
    ws.ok(
        "character.set",
        &p,
        &json!({"entity": "player", "radius": 0.35, "height": 1.8}),
    );
    ws.ok("scene.delete", &p, &json!({"id": "player"}));
    let doc: Value =
        serde_json::from_slice(&fs::read(PathBuf::from(&p).join("project.json")).unwrap()).unwrap();
    assert!(doc.get("characters").is_none());

    // Ragdoll validation errors: invalid mass, empty rig, missing bone, bad overrides, missing ragdoll, bad impulse/frames/fps/substeps/gravity.
    ws.ok("rig.create", &p, &json!({"rig": "empty_rig"}));
    assert_eq!(
        ws.err_code(
            "ragdoll.create",
            &p,
            &json!({"rig": "empty_rig", "total_mass": 0.0})
        ),
        "ragdoll.invalid_value"
    );
    assert_eq!(
        ws.err_code("ragdoll.create", &p, &json!({"rig": "empty_rig"})),
        "ragdoll.invalid_value"
    );
    // Single short root bone is kept with warning.
    ws.ok("rig.create", &p, &json!({"rig": "tiny_root"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "tiny_root", "bone": "nub", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 1.01]}),
    );
    let tiny = ws.ok(
        "ragdoll.create",
        &p,
        &json!({"rig": "tiny_root", "total_mass": 5.0}),
    );
    assert_eq!(tiny["result"]["bones"].as_object().unwrap().len(), 1);
    assert!(
        tiny["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "ragdoll.short_bone_merged")
    );
    // Configure overrides and errors.
    ws.ok(
        "ragdoll.configure",
        &p,
        &json!({
            "ragdoll": "tiny_root",
            "bone": "nub",
            "radius": 0.05,
            "length": 0.25,
            "mass": 6.0,
            "swing_degrees": 90.0,
            "twist_degrees": 60.0
        }),
    );
    assert_eq!(
        ws.err_code(
            "ragdoll.configure",
            &p,
            &json!({"ragdoll": "missing", "bone": "nub"})
        ),
        "ragdoll.not_found"
    );
    assert_eq!(
        ws.err_code(
            "ragdoll.configure",
            &p,
            &json!({"ragdoll": "tiny_root", "bone": "missing"})
        ),
        "rig.bone_not_found"
    );
    for bad in [
        json!({"ragdoll": "tiny_root", "bone": "nub", "radius": -1.0}),
        json!({"ragdoll": "tiny_root", "bone": "nub", "length": 0.0}),
        json!({"ragdoll": "tiny_root", "bone": "nub", "mass": 0.0}),
        json!({"ragdoll": "tiny_root", "bone": "nub", "swing_degrees": 181.0}),
        json!({"ragdoll": "tiny_root", "bone": "nub", "twist_degrees": -5.0}),
    ] {
        assert_eq!(
            ws.err_code("ragdoll.configure", &p, &bad),
            "ragdoll.invalid_value"
        );
    }
    assert_eq!(
        ws.err_code(
            "ragdoll.simulate",
            &p,
            &json!({"ragdoll": "missing", "frames": 1})
        ),
        "ragdoll.not_found"
    );
    assert_eq!(
        ws.err_code(
            "ragdoll.simulate",
            &p,
            &json!({"ragdoll": "tiny_root", "frames": 200_000})
        ),
        "physics.limit_exceeded"
    );
    assert_eq!(
        ws.err_code(
            "ragdoll.simulate",
            &p,
            &json!({"ragdoll": "tiny_root", "frames": 5, "fps": 0.0})
        ),
        "ragdoll.invalid_value"
    );
    assert_eq!(
        ws.err_code(
            "ragdoll.simulate",
            &p,
            &json!({"ragdoll": "tiny_root", "frames": 5, "substeps": 0})
        ),
        "ragdoll.invalid_value"
    );
    assert_eq!(
        ws.err_code(
            "ragdoll.simulate",
            &p,
            &json!({"ragdoll": "tiny_root", "frames": 5, "gravity": [0.0, 0.0, 1e12]})
        ),
        "ragdoll.invalid_value"
    );
    assert_eq!(
        ws.err_code(
            "ragdoll.simulate",
            &p,
            &json!({"ragdoll": "tiny_root", "frames": 5, "impulses": [{"bone": "nope", "impulse": [1.0, 0.0, 0.0]}]})
        ),
        "rig.bone_not_found"
    );
    assert_eq!(
        ws.err_code(
            "ragdoll.simulate",
            &p,
            &json!({"ragdoll": "tiny_root", "frames": 5, "impulses": [{"bone": "nub", "impulse": [1e12, 0.0, 0.0]}]})
        ),
        "ragdoll.invalid_value"
    );
}

#[test]
fn review_439_ragdoll_parent_cycle_rejected_without_crash() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok("rig.create", &p, &json!({"rig": "hero_rig"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "hero_rig", "bone": "hips", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 1.2]}),
    );
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "hero_rig", "bone": "chest", "parent": "hips", "head": [0.0, 0.0, 1.2], "tail": [0.0, 0.0, 1.6]}),
    );
    ws.ok("ragdoll.create", &p, &json!({"rig": "hero_rig"}));

    // Inject a 2-bone parent cycle into project.json (untrusted input).
    let proj_file = PathBuf::from(&p).join("project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&proj_file).unwrap()).unwrap();
    doc["ragdolls"]["hero_rig"]["bones"]["hips"]["parent"] = json!("chest");
    doc["ragdolls"]["hero_rig"]["bones"]["chest"]["parent"] = json!("hips");
    fs::write(&proj_file, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();

    let out = ws.run_json(
        "ragdoll.simulate",
        &p,
        &json!({"ragdoll": "hero_rig", "frames": 5}),
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected clean exit 1 on ragdoll parent cycle, got {:?}: stdout={} stderr={}",
        out.status.code(),
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["ok"], false, "{val}");
}

#[test]
fn review_439_ragdoll_simulate_starts_from_rig_pose() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok("rig.create", &p, &json!({"rig": "hero_rig"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "hero_rig", "bone": "hips", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 1.2]}),
    );
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "hero_rig", "bone": "chest", "parent": "hips", "head": [0.0, 0.0, 1.2], "tail": [0.0, 0.0, 1.6]}),
    );
    ws.ok("ragdoll.create", &p, &json!({"rig": "hero_rig"}));

    // Pose hips so it translates +5.0 m along its local +Y axis (world +Z for vertical bone).
    ws.ok(
        "rig.pose_set",
        &p,
        &json!({
            "rig": "hero_rig",
            "bones": {
                "hips": {"translation": [0.0, 5.0, 0.0]}
            }
        }),
    );
    let sim = ws.ok(
        "ragdoll.simulate",
        &p,
        &json!({
            "ragdoll": "hero_rig",
            "frames": 5,
            "gravity": [0.0, 0.0, 0.0]
        }),
    );
    let f0 = &sim["result"]["frames"][0]["bones"];
    let hips_pos = parse_vec3(&f0["hips"]["position"]);
    let chest_pos = parse_vec3(&f0["chest"]["position"]);
    assert!(
        (hips_pos[2] - 6.1).abs() < 0.05,
        "expected hips to start from posed FK position z~6.1, got {hips_pos:?}"
    );
    assert!(
        (chest_pos[2] - 6.4).abs() < 0.05,
        "expected chest to follow posed hips z~6.4, got {chest_pos:?}"
    );
}

#[test]
fn review_439_ragdoll_configure_rejects_length_below_twice_radius() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok("rig.create", &p, &json!({"rig": "hero_rig"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "hero_rig", "bone": "hips", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 1.4]}),
    );
    ws.ok("ragdoll.create", &p, &json!({"rig": "hero_rig"}));
    let rev = ws.revision(&p);

    // Both supplied with length < 2 * radius.
    assert_eq!(
        ws.err_code(
            "ragdoll.configure",
            &p,
            &json!({"ragdoll": "hero_rig", "bone": "hips", "radius": 0.5, "length": 0.2})
        ),
        "ragdoll.invalid_value"
    );
    assert_eq!(ws.revision(&p), rev);

    // Radius alone exceeds half of existing length (0.4).
    assert_eq!(
        ws.err_code(
            "ragdoll.configure",
            &p,
            &json!({"ragdoll": "hero_rig", "bone": "hips", "radius": 0.25})
        ),
        "ragdoll.invalid_value"
    );
    assert_eq!(ws.revision(&p), rev);

    // Length alone smaller than 2 * existing radius.
    assert_eq!(
        ws.err_code(
            "ragdoll.configure",
            &p,
            &json!({"ragdoll": "hero_rig", "bone": "hips", "length": 0.05})
        ),
        "ragdoll.invalid_value"
    );
    assert_eq!(ws.revision(&p), rev);
}

#[test]
fn review_439_ragdoll_collides_with_non_default_env_layer() {
    let ws = Workspace::new();
    let p = ws.init();
    // Static floor on layer 2 (bitmask 4), NOT layer 0 (bitmask 1).
    ws.ok(
        "scene.create",
        &p,
        &json!({
            "id": "floor_l2",
            "kind": "cube",
            "translation": [0.0, 0.0, -0.5],
            "size": [40.0, 40.0, 1.0]
        }),
    );
    ws.ok(
        "physics.body_set",
        &p,
        &json!({"entity": "floor_l2", "kind": "static"}),
    );
    ws.ok(
        "physics.collider_set",
        &p,
        &json!({
            "entity": "floor_l2",
            "shape": {"type": "box", "half_extents": [20.0, 20.0, 0.5]},
            "layers": 4,
            "friction": 0.8,
            "restitution": 0.0
        }),
    );
    ws.ok("rig.create", &p, &json!({"rig": "hero_rig"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "hero_rig", "bone": "hips", "head": [0.0, 0.0, 0.8], "tail": [0.0, 0.0, 1.2]}),
    );
    ws.ok("ragdoll.create", &p, &json!({"rig": "hero_rig"}));

    let sim = ws.ok(
        "ragdoll.simulate",
        &p,
        &json!({"ragdoll": "hero_rig", "frames": 180}),
    );
    let last_pos = parse_vec3(
        &sim["result"]["frames"].as_array().unwrap().last().unwrap()["bones"]["hips"]["position"],
    );
    assert!(
        last_pos[2] > -0.05,
        "expected ragdoll to collide with floor on layer 4, fell to z={}",
        last_pos[2]
    );
}
