//! Integration tests for #159 (`anim.*` keyframes, curves, drivers) through the CLI binary.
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
            "formora-anim-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn project(&self) -> PathBuf {
        self.0.join("hero.formora")
    }

    fn init(&self) -> String {
        let path = self.project();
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

    fn ok(&self, op: &str, project: &str, input: &Value) -> Value {
        let out = self.run(&[
            "ops",
            "run",
            op,
            "--project",
            project,
            "--input",
            &input.to_string(),
        ]);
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

    fn err(&self, op: &str, project: &str, input: &Value) -> (i32, Value) {
        let out = self.run(&[
            "ops",
            "run",
            op,
            "--project",
            project,
            "--input",
            &input.to_string(),
        ]);
        let code = out.status.code().unwrap();
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["ok"], false, "{val}");
        (code, val)
    }

    fn project_json(&self) -> Value {
        serde_json::from_slice(&fs::read(self.project().join("project.json")).unwrap()).unwrap()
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

fn create_cube(ws: &Workspace, p: &str, id: &str) {
    ws.ok("scene.create", p, &json!({"id": id, "kind": "cube"}));
}

#[test]
fn ac1_linear_interpolation() {
    let ws = Workspace::new();
    let p = ws.init();
    create_cube(&ws, &p, "cube");
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "bob", "fps": 30, "start": 0, "end": 1, "loop": false}),
    );
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "bob",
            "target": "/entities/cube/translation/2",
            "keys": [
                {"time": 0.0, "value": 0.0, "interpolation": "linear"},
                {"time": 1.0, "value": 10.0, "interpolation": "linear"}
            ]
        }),
    );
    let sampled = ws.ok("anim.sample", &p, &json!({"action": "bob", "time": 0.25}));
    let value = sampled["result"]["values"]["/entities/cube/translation/2"]
        .as_f64()
        .unwrap();
    assert!((value - 2.5).abs() <= 1e-9, "got {value}");
}

#[test]
fn ac2_bezier_horizontal_tangents() {
    let ws = Workspace::new();
    let p = ws.init();
    create_cube(&ws, &p, "cube");
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "ease", "fps": 30, "start": 0, "end": 1, "loop": false}),
    );
    let third = 1.0 / 3.0;
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "ease",
            "target": "/entities/cube/translation/2",
            "keys": [
                {"time": 0.0, "value": 0.0, "interpolation": "bezier", "out_tangent": [third, 0.0]},
                {"time": 1.0, "value": 10.0, "interpolation": "bezier", "in_tangent": [third, 0.0]}
            ]
        }),
    );
    let sampled = ws.ok("anim.sample", &p, &json!({"action": "ease", "time": 0.25}));
    let value = sampled["result"]["values"]["/entities/cube/translation/2"]
        .as_f64()
        .unwrap();
    assert!((value - 1.5625).abs() <= 1e-6, "got {value}");
}

#[test]
fn ac3_cycle_and_cycle_offset_extrapolation() {
    let ws = Workspace::new();
    let p = ws.init();
    create_cube(&ws, &p, "cube");
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "cyc", "fps": 30, "start": 0, "end": 2, "loop": true}),
    );
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "cyc",
            "target": "/entities/cube/translation/0",
            "extrapolation": "cycle",
            "keys": [
                {"time": 0.0, "value": 1.0, "interpolation": "linear"},
                {"time": 2.0, "value": 5.0, "interpolation": "linear"}
            ]
        }),
    );
    let t = 0.4;
    let period = 2.0;
    let v0 = ws.ok("anim.sample", &p, &json!({"action": "cyc", "time": t}))["result"]["values"]
        ["/entities/cube/translation/0"]
        .as_f64()
        .unwrap();
    let v3 = ws.ok(
        "anim.sample",
        &p,
        &json!({"action": "cyc", "time": t + 3.0 * period}),
    )["result"]["values"]["/entities/cube/translation/0"]
        .as_f64()
        .unwrap();
    assert!((v0 - v3).abs() < 1e-9, "v0={v0} v3={v3}");

    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "cyc",
            "target": "/entities/cube/translation/1",
            "extrapolation": "cycle_offset",
            "keys": [
                {"time": 0.0, "value": 1.0, "interpolation": "linear"},
                {"time": 2.0, "value": 5.0, "interpolation": "linear"}
            ]
        }),
    );
    let o0 = ws.ok("anim.sample", &p, &json!({"action": "cyc", "time": t}))["result"]["values"]
        ["/entities/cube/translation/1"]
        .as_f64()
        .unwrap();
    let o3 = ws.ok(
        "anim.sample",
        &p,
        &json!({"action": "cyc", "time": t + 3.0 * period}),
    )["result"]["values"]["/entities/cube/translation/1"]
        .as_f64()
        .unwrap();
    let expected_diff = 3.0 * (5.0 - 1.0);
    assert!(
        ((o3 - o0) - expected_diff).abs() < 1e-9,
        "o0={o0} o3={o3} expected_diff={expected_diff}"
    );
}

#[test]
fn ac4_driver_clamp_expression() {
    let ws = Workspace::new();
    let p = ws.init();
    create_cube(&ws, &p, "a");
    create_cube(&ws, &p, "b");
    ws.ok(
        "anim.driver_set",
        &p,
        &json!({
            "target": "/entities/b/translation/0",
            "expression": "clamp(a*2, 0, 5)",
            "variables": {"a": "/entities/a/translation/0"}
        }),
    );

    ws.ok(
        "scene.set_transform",
        &p,
        &json!({"id": "a", "translation": [1.5, 0.0, 0.0]}),
    );
    let s1 = ws.ok("anim.sample", &p, &json!({"time": 0.0}));
    let b1 = s1["result"]["values"]["/entities/b/translation/0"]
        .as_f64()
        .unwrap();
    assert!((b1 - 3.0).abs() <= 1e-9, "got {b1}");

    ws.ok(
        "scene.set_transform",
        &p,
        &json!({"id": "a", "translation": [10.0, 0.0, 0.0]}),
    );
    let s2 = ws.ok("anim.sample", &p, &json!({"time": 0.0}));
    let b2 = s2["result"]["values"]["/entities/b/translation/0"]
        .as_f64()
        .unwrap();
    assert!((b2 - 5.0).abs() <= 1e-9, "got {b2}");
}

#[test]
fn ac5_driver_cycle_rejected_without_changing_revision() {
    let ws = Workspace::new();
    let p = ws.init();
    create_cube(&ws, &p, "a");
    create_cube(&ws, &p, "b");
    ws.ok(
        "anim.driver_set",
        &p,
        &json!({
            "target": "/entities/b/translation/0",
            "expression": "a + 1",
            "variables": {"a": "/entities/a/translation/0"}
        }),
    );
    let before = ws.project_json();
    let before_rev = before["revision"].as_u64().unwrap();

    let (exit, err) = ws.err(
        "anim.driver_set",
        &p,
        &json!({
            "target": "/entities/a/translation/0",
            "expression": "b + 1",
            "variables": {"b": "/entities/b/translation/0"}
        }),
    );
    assert_eq!(exit, 1);
    assert_eq!(err["error"]["code"], "anim.driver_cycle", "{err}");
    assert_eq!(ws.project_json()["revision"].as_u64().unwrap(), before_rev);
}

#[test]
fn ac6_hundred_samples_exact_after_reopen() {
    let ws = Workspace::new();
    let p = ws.init();
    create_cube(&ws, &p, "cube");
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "wave", "fps": 60, "start": 0, "end": 2, "loop": true}),
    );
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "wave",
            "target": "/entities/cube/translation/2",
            "extrapolation": "cycle",
            "keys": [
                {"time": 0.0, "value": 0.0, "interpolation": "bezier"},
                {"time": 1.0, "value": 3.5, "interpolation": "bezier", "in_tangent": [0.25, 1.0], "out_tangent": [0.3, -1.0]},
                {"time": 2.0, "value": 0.0, "interpolation": "bezier"}
            ]
        }),
    );
    let samples_before: Vec<u64> = (0..100)
        .map(|i| {
            let t = (i as f64) * 0.02;
            let v = ws.ok("anim.sample", &p, &json!({"action": "wave", "time": t}))["result"]
                ["values"]["/entities/cube/translation/2"]
                .as_f64()
                .unwrap();
            v.to_bits()
        })
        .collect();
    // Each call above is a fresh process; also re-run 100 samples after reading project bytes.
    let raw = fs::read(ws.project().join("project.json")).unwrap();
    let copy = ws.0.join("reopened.formora");
    fs::create_dir_all(&copy).unwrap();
    fs::write(copy.join("project.json"), raw).unwrap();
    let copy_str = copy.to_str().unwrap();
    let samples_after: Vec<u64> = (0..100)
        .map(|i| {
            let t = (i as f64) * 0.02;
            let v = ws.ok(
                "anim.sample",
                copy_str,
                &json!({"action": "wave", "time": t}),
            )["result"]["values"]["/entities/cube/translation/2"]
                .as_f64()
                .unwrap();
            v.to_bits()
        })
        .collect();
    assert_eq!(samples_before, samples_after);
}

#[test]
fn ac7_undo_key_set_restores_project_json_except_revision() {
    let ws = Workspace::new();
    let p = ws.init();
    create_cube(&ws, &p, "cube");
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "bob", "fps": 30, "start": 0, "end": 1, "loop": false}),
    );
    let mut before = ws.project_json();
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "bob",
            "target": "/entities/cube/translation/2",
            "keys": [
                {"time": 0.0, "value": 0.0, "interpolation": "linear"},
                {"time": 1.0, "value": 10.0}
            ]
        }),
    );
    let undo_out = ws.run(&["undo", "--project", &p]);
    assert_eq!(undo_out.status.code(), Some(0), "{}", stdout(&undo_out));
    let mut after = ws.project_json();
    assert_ne!(before["revision"], after["revision"]);
    before.as_object_mut().unwrap().remove("revision");
    after.as_object_mut().unwrap().remove("revision");
    assert_eq!(before, after);
}

#[test]
fn rotation_mode_conflict_and_errors_and_references() {
    let ws = Workspace::new();
    let p = ws.init();
    create_cube(&ws, &p, "cube");
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "spin", "fps": 30, "start": 0, "end": 1, "loop": false}),
    );
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "spin",
            "target": "/entities/cube/rotation/3",
            "keys": [{"time": 0.0, "value": 1.0}]
        }),
    );
    let (exit, err) = ws.err(
        "anim.key_set",
        &p,
        &json!({
            "action": "spin",
            "target": "/entities/cube/rotation_euler_degrees/2",
            "keys": [{"time": 0.0, "value": 45.0}]
        }),
    );
    assert_eq!(exit, 1);
    assert_eq!(err["error"]["code"], "anim.rotation_mode_conflict", "{err}");

    let (exit, err) = ws.err("scene.delete", &p, &json!({"id": "cube"}));
    assert_eq!(exit, 1);
    assert_eq!(err["error"]["code"], "scene.in_use", "{err}");

    let (exit, err) = ws.err(
        "anim.driver_set",
        &p,
        &json!({
            "target": "/entities/cube/translation/0",
            "expression": "1 + ",
            "variables": {}
        }),
    );
    assert_eq!(exit, 1);
    assert_eq!(err["error"]["code"], "anim.expression_invalid", "{err}");

    let (exit, err) = ws.err(
        "anim.driver_set",
        &p,
        &json!({
            "target": "/entities/missing/translation/0",
            "expression": "1",
            "variables": {}
        }),
    );
    assert_eq!(exit, 1);
    assert_eq!(err["error"]["code"], "anim.target_not_found", "{err}");

    ws.ok(
        "anim.key_remove",
        &p,
        &json!({
            "action": "spin",
            "target": "/entities/cube/rotation/3",
            "from": 0.0,
            "to": 1.0
        }),
    );
    let queried = ws.ok(
        "anim.query",
        &p,
        &json!({"action": "spin", "limit": 100}),
    );
    assert_eq!(queried["result"]["keys"].as_array().unwrap().len(), 0);
}
