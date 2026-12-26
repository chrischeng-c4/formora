//! Acceptance and integration tests for #161 (`constraint.*`, `rig.match_pose`,
//! analytical 2-bone IK, FABRIK, all 8 constraint types, `Stage::Constraint`, and
//! `#159`/`#160`/`#211` integration).
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-constraint-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn init(&self) -> String {
        let path = self.0.join("hero.formora");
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

fn vec3_from(v: &Value) -> [f64; 3] {
    [
        v[0].as_f64().unwrap(),
        v[1].as_f64().unwrap(),
        v[2].as_f64().unwrap(),
    ]
}

fn mat4_from(v: &Value) -> [[f64; 4]; 4] {
    let mut m = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            m[c][r] = v[c][r].as_f64().unwrap();
        }
    }
    m
}

fn bone_head(bones: &Value, name: &str) -> [f64; 3] {
    let m = mat4_from(&bones[name]["world_matrix"]);
    [m[3][0], m[3][1], m[3][2]]
}

fn bone_tail(bones: &Value, name: &str) -> [f64; 3] {
    let m = mat4_from(&bones[name]["world_matrix"]);
    let len = bones[name]["length"].as_f64().unwrap();
    [
        m[3][0] + m[1][0] * len,
        m[3][1] + m[1][1] * len,
        m[3][2] + m[1][2] * len,
    ]
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn setup_two_bone_rig(ws: &Workspace, p: &str, target: [f64; 3], pole: [f64; 3]) {
    ws.ok("rig.create", p, &json!({"rig": "hero"}));
    ws.ok(
        "rig.bone_set",
        p,
        &json!({"rig": "hero", "bone": "upper", "head": [0, 0, 0], "tail": [0, 0, 1]}),
    );
    ws.ok(
        "rig.bone_set",
        p,
        &json!({"rig": "hero", "bone": "lower", "parent": "upper", "head": [0, 0, 1], "tail": [0, 0, 2]}),
    );
    ws.ok(
        "scene.create",
        p,
        &json!({"id": "ik_target", "kind": "empty", "translation": target}),
    );
    ws.ok(
        "scene.create",
        p,
        &json!({"id": "ik_pole", "kind": "empty", "translation": pole}),
    );
}

#[test]
fn ac1_two_bone_ik_right_angle_exact() {
    let ws = Workspace::new();
    let p = ws.init();
    let sqrt2 = 2.0_f64.sqrt();
    setup_two_bone_rig(&ws, &p, [0.0, 0.0, sqrt2], [0.0, 1.0, 1.0]);

    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_arm",
            "rig": "hero",
            "bone": "lower",
            "type": "ik",
            "chain_length": 2,
            "target": "ik_target",
            "pole": "ik_pole",
            "influence": 1.0
        }),
    );

    let q = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    let bones = &q["result"]["bones"];
    let root = bone_head(bones, "upper");
    let mid = bone_head(bones, "lower");
    let eff = bone_tail(bones, "lower");

    let err = dist(eff, [0.0, 0.0, sqrt2]);
    assert!(err < 1e-6, "effector error too large: {err}");

    let v1 = sub(mid, root);
    let v2 = sub(eff, mid);
    let l1 = dist(mid, root);
    let l2 = dist(eff, mid);
    assert!((l1 - 1.0).abs() < 1e-6, "l1 changed: {l1}");
    assert!((l2 - 1.0).abs() < 1e-6, "l2 changed: {l2}");
    let cos_angle = (dot(v1, v2) / (l1 * l2)).clamp(-1.0, 1.0);
    let bend_deg = cos_angle.acos().to_degrees();
    assert!(
        (bend_deg - 90.0).abs() < 1e-4,
        "expected 90° bend, got {bend_deg}°"
    );

    let cq = ws.ok(
        "constraint.query",
        &p,
        &json!({"rig": "hero", "constraint": "ik_arm"}),
    );
    let res_err = cq["result"]["constraints"][0]["ik_error"].as_f64().unwrap();
    assert!(res_err < 1e-6, "constraint.query ik_error={res_err}");
}

#[test]
fn ac2_unreachable_target_straightens_and_warns() {
    let ws = Workspace::new();
    let p = ws.init();
    setup_two_bone_rig(&ws, &p, [0.0, 0.0, 3.0], [0.0, 1.0, 1.0]);

    let added = ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_arm",
            "rig": "hero",
            "bone": "lower",
            "type": "ik",
            "chain_length": 2,
            "target": "ik_target",
            "pole": "ik_pole"
        }),
    );
    assert!(
        added["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "anim.ik_unreachable"),
        "expected anim.ik_unreachable warning on add: {added}"
    );

    let cq = ws.ok("constraint.query", &p, &json!({"rig": "hero"}));
    assert!(
        cq["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "anim.ik_unreachable"),
        "expected anim.ik_unreachable warning on query: {cq}"
    );

    let q = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    let eff = bone_tail(&q["result"]["bones"], "lower");
    let err = dist(eff, [0.0, 0.0, 3.0]);
    assert!(
        (err - 1.0).abs() < 1e-6,
        "expected residual 1.0 m, got {err}"
    );
}

#[test]
fn ac3_pole_flip_reverses_middle_joint_direction() {
    let ws = Workspace::new();
    let p = ws.init();
    let sqrt2 = 2.0_f64.sqrt();
    setup_two_bone_rig(&ws, &p, [0.0, 0.0, sqrt2], [0.0, 1.0, 0.5]);

    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_arm",
            "rig": "hero",
            "bone": "lower",
            "type": "ik",
            "chain_length": 2,
            "target": "ik_target",
            "pole": "ik_pole"
        }),
    );
    let q1 = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    let mid1 = bone_head(&q1["result"]["bones"], "lower");
    // Root->target is +Z, so perpendicular offset is (x, y, 0).
    let perp1 = [mid1[0], mid1[1], 0.0];

    ws.ok(
        "scene.set_transform",
        &p,
        &json!({"id": "ik_pole", "translation": [0.0, -1.0, 0.5]}),
    );
    let q2 = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    let mid2 = bone_head(&q2["result"]["bones"], "lower");
    let perp2 = [mid2[0], mid2[1], 0.0];

    assert!(
        dot(perp1, perp2) < 0.0,
        "expected flipped bend direction: perp1={perp1:?}, perp2={perp2:?}"
    );
}

#[test]
fn ac4_five_bone_fabrik_accuracy_and_length_preservation() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok("rig.create", &p, &json!({"rig": "arm"}));
    let mut prev: Option<String> = None;
    for i in 0..5 {
        let name = format!("b{i}");
        let z0 = i as f64 * 0.5;
        let z1 = (i + 1) as f64 * 0.5;
        let mut input = json!({
            "rig": "arm",
            "bone": name,
            "head": [0.0, 0.0, z0],
            "tail": [0.0, 0.0, z1]
        });
        if let Some(par) = &prev {
            input["parent"] = json!(par);
        }
        ws.ok("rig.bone_set", &p, &input);
        prev = Some(name);
    }
    let target = [1.2, 0.4, 1.3];
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "tip_target", "kind": "empty", "translation": target}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik5",
            "rig": "arm",
            "bone": "b4",
            "type": "ik",
            "chain_length": 5,
            "target": "tip_target",
            "tolerance": 1e-5,
            "max_iterations": 64
        }),
    );

    let q = ws.ok("rig.query", &p, &json!({"rig": "arm", "select": "bones"}));
    let bones = &q["result"]["bones"];
    let eff = bone_tail(bones, "b4");
    let err = dist(eff, target);
    assert!(err < 1e-4, "5-bone FABRIK error too large: {err}");

    for i in 0..5 {
        let h = bone_head(bones, &format!("b{i}"));
        let t = bone_tail(bones, &format!("b{i}"));
        let len = dist(h, t);
        assert!((len - 0.5).abs() < 1e-6, "bone b{i} length changed: {len}");
    }
}

#[test]
fn ac5_zero_influence_equals_fk_pose() {
    let ws = Workspace::new();
    let p = ws.init();
    setup_two_bone_rig(&ws, &p, [0.5, 0.5, 1.0], [0.0, 1.0, 1.0]);
    ws.ok(
        "rig.pose_set",
        &p,
        &json!({
            "rig": "hero",
            "bones": {
                "upper": {"rotation_euler_degrees": [15.0, 0.0, 0.0]},
                "lower": {"rotation_euler_degrees": [25.0, 0.0, 0.0]}
            }
        }),
    );
    let fk = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));

    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_zero",
            "rig": "hero",
            "bone": "lower",
            "type": "ik",
            "chain_length": 2,
            "target": "ik_target",
            "pole": "ik_pole",
            "influence": 0.0
        }),
    );
    let constrained = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));

    for name in ["upper", "lower"] {
        let m1 = mat4_from(&fk["result"]["bones"][name]["world_matrix"]);
        let m2 = mat4_from(&constrained["result"]["bones"][name]["world_matrix"]);
        for c in 0..4 {
            for r in 0..4 {
                assert!(
                    (m1[c][r] - m2[c][r]).abs() < 1e-9,
                    "bone {name} matrix mismatch at [{c}][{r}]: {} vs {}",
                    m1[c][r],
                    m2[c][r]
                );
            }
        }
    }
}

#[test]
fn ac6_match_pose_to_fk_and_to_ik_roundtrip() {
    let ws = Workspace::new();
    let p = ws.init();
    setup_two_bone_rig(&ws, &p, [0.3, 0.6, 1.2], [0.0, 1.0, 0.8]);
    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_arm",
            "rig": "hero",
            "bone": "lower",
            "type": "ik",
            "chain_length": 2,
            "target": "ik_target",
            "pole": "ik_pole"
        }),
    );

    let before = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    let upper_h_before = bone_head(&before["result"]["bones"], "upper");
    let lower_h_before = bone_head(&before["result"]["bones"], "lower");
    let lower_t_before = bone_tail(&before["result"]["bones"], "lower");

    // Match IK -> FK, then disable IK.
    ws.ok(
        "rig.match_pose",
        &p,
        &json!({"rig": "hero", "constraint": "ik_arm", "to": "fk"}),
    );
    ws.ok(
        "constraint.set",
        &p,
        &json!({"constraint": "ik_arm", "enabled": false}),
    );

    let after = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    assert!(
        dist(
            bone_head(&after["result"]["bones"], "upper"),
            upper_h_before
        ) < 1e-5
    );
    assert!(
        dist(
            bone_head(&after["result"]["bones"], "lower"),
            lower_h_before
        ) < 1e-5
    );
    assert!(
        dist(
            bone_tail(&after["result"]["bones"], "lower"),
            lower_t_before
        ) < 1e-5
    );

    // Move FK pose, then match FK -> IK target.
    ws.ok(
        "rig.pose_set",
        &p,
        &json!({"rig": "hero", "bones": {"upper": {"rotation_euler_degrees": [40.0, 0.0, 0.0]}}}),
    );
    let fk_now = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    let expected_target = bone_tail(&fk_now["result"]["bones"], "lower");

    ws.ok(
        "rig.match_pose",
        &p,
        &json!({"rig": "hero", "constraint": "ik_arm", "to": "ik"}),
    );
    let inspected = ws.ok("scene.inspect", &p, &json!({"id": "ik_target"}));
    let moved_target = vec3_from(&inspected["result"]["entity"]["transform"]["translation"]);
    assert!(
        dist(moved_target, expected_target) < 1e-5,
        "match_pose --to ik mismatch: {moved_target:?} vs {expected_target:?}"
    );
}

#[test]
fn ac7_mutual_constraint_cycle_rejected_and_revision_unchanged() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok("scene.create", &p, &json!({"id": "a", "kind": "empty"}));
    ws.ok("scene.create", &p, &json!({"id": "b", "kind": "empty"}));

    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "c_ab", "entity": "a", "type": "copy_location", "target": "b"}),
    );
    let rev = ws.revision(&p);
    let code = ws.err_code(
        "constraint.add",
        &p,
        &json!({"id": "c_ba", "entity": "b", "type": "copy_location", "target": "a"}),
    );
    assert_eq!(code, "constraint.cycle");
    assert_eq!(ws.revision(&p), rev, "revision must not change on cycle");

    // Self-target cycle.
    let code = ws.err_code(
        "constraint.add",
        &p,
        &json!({"id": "c_self", "entity": "b", "type": "copy_location", "target": "b"}),
    );
    assert_eq!(code, "constraint.cycle");
    assert_eq!(ws.revision(&p), rev);
}

#[test]
fn all_eight_constraint_types_and_error_codes() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "src", "kind": "empty", "translation": [2.0, 3.0, 4.0]}),
    );
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "dst", "kind": "empty", "translation": [0.0, 0.0, 0.0]}),
    );
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "rot_src", "kind": "empty", "rotation_euler_degrees": [0.0, 0.0, 90.0]}),
    );

    // copy_location, copy_rotation, copy_transforms, limit_location, limit_rotation, aim, child_of
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "cl", "entity": "dst", "type": "copy_location", "target": "src"}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "cr", "entity": "dst", "type": "copy_rotation", "target": "rot_src"}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "ll", "entity": "dst", "type": "limit_location", "max": [1.0, 2.0, 3.0]}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "lr",
            "entity": "dst",
            "type": "limit_rotation",
            "min_degrees": [-45.0, -45.0, -45.0],
            "max_degrees": [45.0, 45.0, 45.0]
        }),
    );

    let cq = ws.ok("constraint.query", &p, &json!({"entity": "dst"}));
    let world = cq["result"]["world_transform"].as_array().unwrap();
    assert!((world[3][0].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert!((world[3][1].as_f64().unwrap() - 2.0).abs() < 1e-6);
    assert!((world[3][2].as_f64().unwrap() - 3.0).abs() < 1e-6);

    // copy_transforms + aim + child_of on separate entities.
    ws.ok("scene.create", &p, &json!({"id": "ct_e", "kind": "empty"}));
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "ct", "entity": "ct_e", "type": "copy_transforms", "target": "src"}),
    );
    ws.ok("scene.create", &p, &json!({"id": "aim_e", "kind": "empty"}));
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "aim_c", "entity": "aim_e", "type": "aim", "target": "src"}),
    );
    ws.ok("scene.create", &p, &json!({"id": "co_e", "kind": "empty"}));
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "co_c", "entity": "co_e", "type": "child_of", "target": "src"}),
    );

    // Error codes: missing target, invalid chain length.
    assert_eq!(
        ws.err_code(
            "constraint.add",
            &p,
            &json!({"id": "bad_t", "entity": "dst", "type": "copy_location", "target": "ghost"})
        ),
        "constraint.target_not_found"
    );
    setup_two_bone_rig(&ws, &p, [0.0, 0.0, 1.5], [0.0, 1.0, 1.0]);
    assert_eq!(
        ws.err_code(
            "constraint.add",
            &p,
            &json!({
                "id": "bad_chain",
                "rig": "hero",
                "bone": "lower",
                "type": "ik",
                "chain_length": 5,
                "target": "ik_target"
            })
        ),
        "constraint.chain_invalid"
    );
    assert_eq!(
        ws.err_code(
            "constraint.add",
            &p,
            &json!({
                "id": "bad_chain_zero",
                "rig": "hero",
                "bone": "lower",
                "type": "ik",
                "chain_length": 0,
                "target": "ik_target"
            })
        ),
        "constraint.chain_invalid"
    );

    // In-use guards for entity delete and bone remove.
    assert_eq!(
        ws.err_code("scene.delete", &p, &json!({"id": "src"})),
        "scene.in_use"
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_hero",
            "rig": "hero",
            "bone": "lower",
            "type": "ik",
            "chain_length": 2,
            "target": "ik_target"
        }),
    );
    assert_eq!(
        ws.err_code(
            "rig.bone_remove",
            &p,
            &json!({"rig": "hero", "bone": "lower"})
        ),
        "scene.in_use"
    );

    // Action/driver channel target `/constraints/<id>/influence`.
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "fade", "fps": 30, "start": 0, "end": 1}),
    );
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "fade",
            "target": "/constraints/ik_hero/influence",
            "keys": [{"time": 0, "value": 0.0}, {"time": 1, "value": 1.0}]
        }),
    );
    assert_eq!(
        ws.err_code("constraint.remove", &p, &json!({"constraint": "ik_hero"})),
        "scene.in_use"
    );
    ws.ok(
        "anim.key_remove",
        &p,
        &json!({"action": "fade", "target": "/constraints/ik_hero/influence", "from": 0, "to": 1}),
    );
    ws.ok("constraint.remove", &p, &json!({"constraint": "ik_hero"}));
}

#[test]
fn ik_deforms_skinned_mesh_and_rename_updates_constraint_targets() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok(
        "rig.template",
        &p,
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    ws.ok(
        "rig.bind",
        &p,
        &json!({"rig": "hero", "mesh": "body", "method": "linear"}),
    );
    ws.ok(
        "rig.weights_auto",
        &p,
        &json!({"mesh": "body", "rig": "hero", "max_influences": 4}),
    );
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "foot_t", "kind": "empty", "translation": [0.1, 0.3, 0.4]}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_l",
            "rig": "hero",
            "bone": "shin.L",
            "type": "ik",
            "chain_length": 2,
            "target": "foot_t",
            "influence": 1.0
        }),
    );

    // Query skinned vertices/bounds through rig.query (invokes evaluate_rig_worlds).
    let before_q = ws.ok(
        "rig.query",
        &p,
        &json!({"rig": "hero", "mesh": "body", "select": "bounds"}),
    );
    assert!(before_q["result"]["bounds"].is_array());

    // Rename target entity and confirm constraint still resolves cleanly.
    ws.ok(
        "scene.rename",
        &p,
        &json!({"of": "entities", "id": "foot_t", "new_id": "foot_moved"}),
    );
    let cq = ws.ok(
        "constraint.query",
        &p,
        &json!({"rig": "hero", "constraint": "ik_l"}),
    );
    assert_eq!(
        cq["result"]["constraints"][0]["params"]["target"]["id"],
        "foot_moved"
    );
    let _ = ws.ok("rig.validate", &p, &json!({"rig": "hero", "mesh": "body"}));
}

#[test]
fn review_442_bone_remove_ik_chain_ancestor_in_use() {
    let ws = Workspace::new();
    let p = ws.init();
    setup_two_bone_rig(&ws, &p, [0.0, 0.0, 1.5], [0.0, 1.0, 1.0]);
    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_leg",
            "rig": "hero",
            "bone": "lower",
            "type": "ik",
            "chain_length": 2,
            "target": "ik_target"
        }),
    );

    let out = ws.run_json(
        "rig.bone_remove",
        &p,
        &json!({"rig": "hero", "bone": "upper"}),
    );
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["error"]["code"], "scene.in_use", "{val}");
    assert_eq!(
        val["error"]["details"]["referenced_by"],
        json!(["constraint/ik_leg"]),
        "{val}"
    );
}

#[test]
fn review_442_hierarchy_and_ik_ancestor_order_and_parent_child_cycle() {
    let ws = Workspace::new();
    let p = ws.init();

    // 2a: entity hierarchy propagation (z_parent copies src -> child -> a_follower copies child)
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "src", "kind": "empty", "translation": [5.0, 0.0, 0.0]}),
    );
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "z_parent", "kind": "empty", "translation": [0.0, 0.0, 0.0]}),
    );
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "child", "kind": "empty", "parent": "z_parent", "translation": [0.0, 0.0, 0.0]}),
    );
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "a_follower", "kind": "empty", "translation": [0.0, 0.0, 0.0]}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "c_parent", "entity": "z_parent", "type": "copy_location", "target": "src"}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "c_follow", "entity": "a_follower", "type": "copy_location", "target": "child"}),
    );
    let cq = ws.ok(
        "constraint.query",
        &p,
        &json!({"entity": "a_follower", "constraint": "c_follow"}),
    );
    let w = mat4_from(&cq["result"]["world_transform"]);
    assert!(
        (w[3][0] - 5.0).abs() < 1e-6,
        "a_follower stayed stale at x={}, expected 5.0",
        w[3][0]
    );

    // 2b: IK chain ancestor ordering (a_upper -> z_lower IK, b_follower copies a_upper rotation)
    ws.ok("rig.create", &p, &json!({"rig": "arm"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "arm", "bone": "a_upper", "head": [0, 0, 0], "tail": [0, 0, 1]}),
    );
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "arm", "bone": "z_lower", "parent": "a_upper", "head": [0, 0, 1], "tail": [0, 0, 2]}),
    );
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "arm", "bone": "b_follower", "head": [2, 0, 0], "tail": [2, 0, 1]}),
    );
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "arm_tgt", "kind": "empty", "translation": [0.0, 2.0, 0.0]}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({"id": "ik_arm", "rig": "arm", "bone": "z_lower", "type": "ik", "chain_length": 2, "target": "arm_tgt"}),
    );
    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "rot_follow",
            "rig": "arm",
            "bone": "b_follower",
            "type": "copy_rotation",
            "target": {"rig": "arm", "bone": "a_upper"}
        }),
    );
    let rq = ws.ok("rig.query", &p, &json!({"rig": "arm", "select": "bones"}));
    let m_up = mat4_from(&rq["result"]["bones"]["a_upper"]["world_matrix"]);
    let m_fl = mat4_from(&rq["result"]["bones"]["b_follower"]["world_matrix"]);
    let y_up = [m_up[1][0], m_up[1][1], m_up[1][2]];
    let y_fl = [m_fl[1][0], m_fl[1][1], m_fl[1][2]];
    assert!(
        dist(y_up, y_fl) < 1e-6,
        "b_follower rotation stayed stale: y_up={y_up:?}, y_fl={y_fl:?}"
    );

    // 2c: parent -> child constraint cycle must be rejected
    ws.ok("scene.create", &p, &json!({"id": "par", "kind": "empty"}));
    ws.ok(
        "scene.create",
        &p,
        &json!({"id": "chi", "kind": "empty", "parent": "par"}),
    );
    let rev = ws.revision(&p);
    let code = ws.err_code(
        "constraint.add",
        &p,
        &json!({"id": "par_chi_cyc", "entity": "par", "type": "copy_location", "target": "chi"}),
    );
    assert_eq!(code, "constraint.cycle");
    assert_eq!(ws.revision(&p), rev);
}

#[test]
fn review_442_ik_partial_influence_keeps_joints_connected() {
    let ws = Workspace::new();
    let p = ws.init();
    setup_two_bone_rig(&ws, &p, [0.0, 2.0, 0.0], [0.0, 1.0, 0.0]);
    ws.ok(
        "constraint.add",
        &p,
        &json!({
            "id": "ik_half",
            "rig": "hero",
            "bone": "lower",
            "type": "ik",
            "chain_length": 2,
            "target": "ik_target",
            "pole": "ik_pole",
            "influence": 0.5
        }),
    );

    let rq = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    let upper_tail = bone_tail(&rq["result"]["bones"], "upper");
    let lower_head = bone_head(&rq["result"]["bones"], "lower");
    let gap = dist(upper_tail, lower_head);
    assert!(
        gap < 1e-6,
        "IK influence=0.5 detached lower head from upper tail by {gap} m (upper_tail={upper_tail:?}, lower_head={lower_head:?})"
    );
}
