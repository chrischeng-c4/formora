//! Integration tests for #162 (`shapekey.*` operations, animation target, and `Stage::ShapeKey`).
use formora::evaluated::{EvaluatedScene, Evaluator, Stage};
use formora::operation::Project;
use formora::scene::Scene;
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
            "formora-shapekey-test-{}-{}",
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

    fn ok_cli(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?} failed: stdout={} stderr={}",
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
        assert_eq!(val["ok"], false, "{op} unexpectedly succeeded: {val}");
        (code, val)
    }

    fn project_json(&self) -> Value {
        serde_json::from_slice(&fs::read(self.project().join("project.json")).unwrap()).unwrap()
    }

    fn project_bytes(&self) -> Vec<u8> {
        fs::read(self.project().join("project.json")).unwrap()
    }

    fn revision(&self) -> u64 {
        self.project_json()["revision"].as_u64().unwrap()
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

fn triangle_mesh(z_top: f64) -> Value {
    json!({
        "vertices": {
            "v0": [0.0, 0.0, 0.0],
            "v1": [1.0, 0.0, 0.0],
            "v2": [0.0, 1.0, z_top]
        },
        "triangles": {
            "t0": {
                "vertices": ["v0", "v1", "v2"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            }
        },
        "material_slots": []
    })
}

fn quad_mesh(n_extra_z: f64) -> Value {
    json!({
        "vertices": {
            "v0": [0.0, 0.0, 0.0],
            "v1": [1.0, 0.0, 0.0],
            "v2": [1.0, 1.0, n_extra_z],
            "v3": [0.0, 1.0, 0.0]
        },
        "triangles": {
            "t0": {
                "vertices": ["v0", "v1", "v2"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            },
            "t1": {
                "vertices": ["v0", "v2", "v3"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            }
        },
        "material_slots": []
    })
}

fn create_mesh_asset(ws: &Workspace, p: &str, id: &str, asset: Value) {
    ws.ok("mesh.set_asset", p, &json!({"mesh": id, "asset": asset}));
}

fn vertex_pos(res: &Value, index: usize) -> [f64; 3] {
    let verts = res["result"]["vertices"].as_array().unwrap();
    let entry = verts
        .iter()
        .find(|v| v["vertex"].as_u64() == Some(index as u64))
        .unwrap_or_else(|| panic!("vertex {index} missing from {verts:?}"));
    let p = entry["position"].as_array().unwrap();
    [
        p[0].as_f64().unwrap(),
        p[1].as_f64().unwrap(),
        p[2].as_f64().unwrap(),
    ]
}

fn assert_vec3_close(got: [f64; 3], expected: [f64; 3], tol: f64) {
    for i in 0..3 {
        assert!(
            (got[i] - expected[i]).abs() <= tol,
            "axis {i}: got {got:?}, expected {expected:?}, tol {tol}"
        );
    }
}

#[test]
fn ac1_single_key_moves_vertex_by_weighted_delta() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.0));

    let created = ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "smile",
            "offsets": [
                {"vertex": 2, "delta": [0.0, 0.0, 0.01]},
                {"vertex": 0, "delta": [0.0, 0.0, 0.0]}
            ]
        }),
    );
    // Only non-zero delta stored in sparse binary asset.
    assert_eq!(created["result"]["delta_count"], 1);
    let sha = created["result"]["asset"].as_str().unwrap();
    let asset_bytes = fs::read(ws.project().join("assets").join(sha)).unwrap();
    assert_eq!(&asset_bytes[0..8], b"FORSKEY\0");
    assert_eq!(
        u32::from_le_bytes(asset_bytes[8..12].try_into().unwrap()),
        1
    );
    assert_eq!(
        u32::from_le_bytes(asset_bytes[12..16].try_into().unwrap()),
        3
    );
    assert_eq!(
        u32::from_le_bytes(asset_bytes[16..20].try_into().unwrap()),
        1
    );
    assert_eq!(asset_bytes.len(), 20 + 28);

    ws.ok_cli(&[
        "shapekey",
        "set",
        "--project",
        &p,
        "--mesh",
        "body",
        "--key",
        "smile",
        "--value",
        "0.5",
    ]);

    let q = ws.ok_cli(&[
        "shapekey",
        "query",
        "--project",
        &p,
        "--mesh",
        "body",
        "--vertex",
        "2",
    ]);
    assert_vec3_close(vertex_pos(&q, 2), [0.0, 1.0, 0.005], 1e-9);
}

#[test]
fn ac2_two_keys_sum_linearly_on_same_vertex() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.0));

    ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "up",
            "value": 0.4,
            "offsets": [{"vertex": 1, "delta": [0.0, 0.0, 0.1]}]
        }),
    );
    ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "side",
            "value": 0.75,
            "offsets": [{"vertex": 1, "delta": [0.02, -0.04, 0.02]}]
        }),
    );

    let q = ws.ok("shapekey.query", &p, &json!({"mesh": "body", "vertex": 1}));
    let expected = [
        1.0 + 0.75 * 0.02,
        0.0 + 0.75 * -0.04,
        0.0 + 0.4 * 0.1 + 0.75 * 0.02,
    ];
    assert_vec3_close(vertex_pos(&q, 1), expected, 1e-9);

    // Muting one key removes its contribution cleanly.
    ws.ok(
        "shapekey.set",
        &p,
        &json!({"mesh": "body", "key": "side", "muted": true}),
    );
    let q_muted = ws.ok("shapekey.query", &p, &json!({"mesh": "body", "vertex": 1}));
    assert_vec3_close(vertex_pos(&q_muted, 1), [1.0, 0.0, 0.04], 1e-9);
}

#[test]
fn ac3_all_zero_weights_keep_basis_bit_identical() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.123456789));
    ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "smile",
            "offsets": [{"vertex": 2, "delta": [0.1, 0.2, 0.3]}]
        }),
    );
    let q = ws.ok("shapekey.query", &p, &json!({"mesh": "body", "vertex": 2}));
    assert_eq!(vertex_pos(&q, 2), [0.0, 1.0, 0.123456789]);
    let pos_bits: [u64; 3] = vertex_pos(&q, 2).map(f64::to_bits);
    let expected_bits: [u64; 3] = [
        0.0_f64.to_bits(),
        1.0_f64.to_bits(),
        0.123456789_f64.to_bits(),
    ];
    assert_eq!(pos_bits, expected_bits);
}

#[test]
fn ac4_value_out_of_range_rejected_without_revision_change() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.0));
    ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "smile",
            "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.01]}]
        }),
    );
    let rev_before = ws.revision();

    let (exit, err) = ws.err(
        "shapekey.set",
        &p,
        &json!({"mesh": "body", "key": "smile", "value": 2.0}),
    );
    assert_eq!(exit, 1);
    assert_eq!(err["error"]["code"], "shapekey.value_out_of_range");
    assert_eq!(ws.revision(), rev_before);

    // Bounds outside [-10, 10] and min > max also rejected.
    let (_, err_bound) = ws.err(
        "shapekey.set",
        &p,
        &json!({"mesh": "body", "key": "smile", "max": 10.5}),
    );
    assert_eq!(err_bound["error"]["code"], "shapekey.value_out_of_range");
    let (_, err_order) = ws.err(
        "shapekey.set",
        &p,
        &json!({"mesh": "body", "key": "smile", "min": 0.8, "max": 0.2}),
    );
    assert_eq!(err_order["error"]["code"], "shapekey.value_out_of_range");
    assert_eq!(ws.revision(), rev_before);

    // Valid expanded range within [-10, 10] works.
    ws.ok(
        "shapekey.set",
        &p,
        &json!({"mesh": "body", "key": "smile", "min": -2.0, "max": 5.0, "value": 2.0}),
    );
    let q = ws.ok("shapekey.query", &p, &json!({"mesh": "body", "vertex": 2}));
    assert_vec3_close(vertex_pos(&q, 2), [0.0, 1.0, 0.02], 1e-9);
}

#[test]
fn ac5_linear_keyframe_animation_at_half_second() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.0));
    ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "smile",
            "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.01]}]
        }),
    );
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "expr", "fps": 30, "start": 0, "end": 1, "loop": false}),
    );
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "expr",
            "target": "/shape_keys/body/keys/smile/value",
            "keys": [
                {"time": 0.0, "value": 0.0, "interpolation": "linear"},
                {"time": 1.0, "value": 1.0, "interpolation": "linear"}
            ]
        }),
    );

    let q = ws.ok_cli(&[
        "shapekey",
        "query",
        "--project",
        &p,
        "--mesh",
        "body",
        "--vertex",
        "2",
        "--action",
        "expr",
        "--time",
        "0.5",
    ]);
    assert_vec3_close(vertex_pos(&q, 2), [0.0, 1.0, 0.005], 1e-9);
    assert!((q["result"]["keys"][0]["effective_value"].as_f64().unwrap() - 0.5).abs() < 1e-9);
}

#[test]
fn ac6_shapekey_runs_before_skinning_so_delta_rotates_90_degrees() {
    // Rotate every vertex 90 degrees around the +X axis: (x, y, z) -> (x, -z, y).
    fn rotate_90_x(
        _scene: &Scene,
        evaluated: &mut EvaluatedScene,
    ) -> formora::operation::Result<()> {
        for mesh in evaluated.meshes.values_mut() {
            let asset = mesh.mesh.make_mut()?;
            for pos in asset.vertices.values_mut() {
                let [x, y, z] = *pos;
                *pos = [x, -z, y];
            }
        }
        Ok(())
    }

    let mut reg = formora::operations::registry().unwrap();
    // Register skinning AFTER registration of shapekey evaluator; stage order guarantees
    // Stage::ShapeKey executes strictly before Stage::Skinning.
    reg.add_evaluator(Evaluator {
        stage: Stage::Skinning,
        name: "test_rot90x",
        run: rotate_90_x,
    })
    .unwrap();

    let mut scene = Scene::default();
    let base_mesh = reg
        .run(
            "mesh.set_asset",
            json!({"mesh": "body", "asset": triangle_mesh(0.0)}),
            Some(Project::of(&scene)),
        )
        .unwrap()
        .scene
        .unwrap();
    scene = base_mesh;

    // Evaluate basis through skinning only.
    let eval_basis = reg.evaluate(&scene).unwrap();
    let basis_v2 = eval_basis.meshes["body"].mesh.get().unwrap().vertices["v2"];
    assert_vec3_close(basis_v2, [0.0, 0.0, 1.0], 1e-9);

    // Add shape key with delta (0, 0, 0.01) at value 1.0.
    scene = reg
        .run(
            "shapekey.create",
            json!({
                "mesh": "body",
                "key": "lift",
                "value": 1.0,
                "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.01]}]
            }),
            Some(Project::of(&scene)),
        )
        .unwrap()
        .scene
        .unwrap();

    let eval_deformed = reg.evaluate(&scene).unwrap();
    let deformed_v2 = eval_deformed.meshes["body"].mesh.get().unwrap().vertices["v2"];
    let displacement = [
        deformed_v2[0] - basis_v2[0],
        deformed_v2[1] - basis_v2[1],
        deformed_v2[2] - basis_v2[2],
    ];
    // (0, 0, 0.01) rotated +90 deg around +X -> (0, -0.01, 0).
    assert_vec3_close(displacement, [0.0, -0.01, 0.0], 1e-6);

    // Also verify all-zero weight keeps identical basis handle inside evaluated scene.
    let scene_zero = reg
        .run(
            "shapekey.set",
            json!({"mesh": "body", "key": "lift", "value": 0.0}),
            Some(Project::of(&scene)),
        )
        .unwrap()
        .scene
        .unwrap();
    let eval_zero = reg.evaluate(&scene_zero).unwrap();
    let zero_v2 = eval_zero.meshes["body"].mesh.get().unwrap().vertices["v2"];
    assert_eq!(zero_v2, basis_v2);
}

#[test]
fn target_mesh_creation_and_mismatch_errors() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "basis", triangle_mesh(0.0));
    create_mesh_asset(&ws, &p, "target", triangle_mesh(0.05));
    create_mesh_asset(&ws, &p, "other_topo", quad_mesh(0.0));

    let created = ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "basis",
            "key": "tall",
            "value": 0.5,
            "target_mesh": "target"
        }),
    );
    assert_eq!(created["result"]["delta_count"], 1);
    let q = ws.ok("shapekey.query", &p, &json!({"mesh": "basis", "vertex": 2}));
    assert_vec3_close(vertex_pos(&q, 2), [0.0, 1.0, 0.025], 1e-9);

    // Different vertex count / topology -> shapekey.vertex_count_mismatch.
    let (_, err) = ws.err(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "basis",
            "key": "bad",
            "target_mesh": "other_topo"
        }),
    );
    assert_eq!(err["error"]["code"], "shapekey.vertex_count_mismatch");
}

#[test]
fn stale_topology_detection_and_error_codes_and_limits() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.0));

    ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "smile",
            "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.01]}]
        }),
    );

    // Name conflict.
    let (_, err) = ws.err(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "smile",
            "offsets": [{"vertex": 0, "delta": [0.0, 0.0, 0.01]}]
        }),
    );
    assert_eq!(err["error"]["code"], "shapekey.name_conflict");

    // Vertex out of range.
    let (_, err) = ws.err(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "oor",
            "offsets": [{"vertex": 3, "delta": [0.0, 0.0, 0.01]}]
        }),
    );
    assert_eq!(err["error"]["code"], "shapekey.vertex_out_of_range");

    // Missing key on set/remove.
    let (_, err) = ws.err(
        "shapekey.set",
        &p,
        &json!({"mesh": "body", "key": "nope", "value": 0.5}),
    );
    assert_eq!(err["error"]["code"], "shapekey.not_found");
    let (_, err) = ws.err(
        "shapekey.remove",
        &p,
        &json!({"mesh": "body", "key": "nope"}),
    );
    assert_eq!(err["error"]["code"], "shapekey.not_found");

    // Non-topology vertex position edit keeps shape keys valid!
    ws.ok(
        "mesh.set_vertices",
        &p,
        &json!({"mesh": "body", "positions": {"v2": [0.0, 1.0, 0.5]}}),
    );
    ws.ok(
        "shapekey.set",
        &p,
        &json!({"mesh": "body", "key": "smile", "value": 1.0}),
    );
    let q = ws.ok("shapekey.query", &p, &json!({"mesh": "body", "vertex": 2}));
    assert_vec3_close(vertex_pos(&q, 2), [0.0, 1.0, 0.51], 1e-9);

    // Topology change (different vertex count) marks keys stale -> shapekey.stale.
    create_mesh_asset(&ws, &p, "body", quad_mesh(0.0));
    let (_, err_q) = ws.err("shapekey.query", &p, &json!({"mesh": "body"}));
    assert_eq!(err_q["error"]["code"], "shapekey.stale");
    let (_, err_s) = ws.err(
        "shapekey.set",
        &p,
        &json!({"mesh": "body", "key": "smile", "value": 0.2}),
    );
    assert_eq!(err_s["error"]["code"], "shapekey.stale");
    let (_, err_c) = ws.err(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "extra",
            "offsets": [{"vertex": 0, "delta": [0.0, 0.0, 0.01]}]
        }),
    );
    assert_eq!(err_c["error"]["code"], "shapekey.stale");

    // Removal still works on stale keys so agents can clean up.
    ws.ok(
        "shapekey.remove",
        &p,
        &json!({"mesh": "body", "key": "smile"}),
    );
    assert!(ws.project_json().get("shape_keys").is_none());
}

#[test]
fn limit_256_keys_per_mesh() {
    let reg = formora::operations::registry().unwrap();
    let mut scene = Scene::default();
    scene = reg
        .run(
            "mesh.set_asset",
            json!({"mesh": "body", "asset": triangle_mesh(0.0)}),
            Some(Project::of(&scene)),
        )
        .unwrap()
        .scene
        .unwrap();
    for i in 0..256 {
        scene = reg
            .run(
                "shapekey.create",
                json!({
                    "mesh": "body",
                    "key": format!("k{i:03}"),
                    "offsets": [{"vertex": 0, "delta": [0.001, 0.0, 0.0]}]
                }),
                Some(Project::of(&scene)),
            )
            .unwrap()
            .scene
            .unwrap();
    }
    let err = reg
        .run(
            "shapekey.create",
            json!({
                "mesh": "body",
                "key": "k256",
                "offsets": [{"vertex": 0, "delta": [0.001, 0.0, 0.0]}]
            }),
            Some(Project::of(&scene)),
        )
        .unwrap_err();
    assert_eq!(err.code.as_str(), "shapekey.limit_exceeded");
}

#[test]
fn driver_references_rename_and_undo_roundtrip() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.0));
    ws.ok("scene.create", &p, &json!({"id": "ctrl", "kind": "cube"}));
    ws.ok(
        "scene.set_transform",
        &p,
        &json!({"id": "ctrl", "translation": [0.8, 0.0, 0.0]}),
    );
    let baseline = ws.project_bytes();

    ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "smile",
            "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.1]}]
        }),
    );
    ws.ok(
        "anim.driver_set",
        &p,
        &json!({
            "target": "/shape_keys/body/keys/smile/value",
            "expression": "clamp(x, 0, 1)",
            "variables": {"x": "/entities/ctrl/translation/0"}
        }),
    );

    // Driver drives shape key during query.
    let q = ws.ok("shapekey.query", &p, &json!({"mesh": "body", "vertex": 2}));
    assert_vec3_close(vertex_pos(&q, 2), [0.0, 1.0, 0.08], 1e-9);

    // Cannot remove key while referenced by driver -> scene.in_use.
    let (_, err_rm) = ws.err(
        "shapekey.remove",
        &p,
        &json!({"mesh": "body", "key": "smile"}),
    );
    assert_eq!(err_rm["error"]["code"], "scene.in_use");

    // Cannot delete mesh while shape key is referenced by driver -> scene.in_use.
    let (_, err_del) = ws.err("mesh.delete_asset", &p, &json!({"mesh": "body"}));
    assert_eq!(err_del["error"]["code"], "scene.in_use");

    // Renaming mesh updates shape_keys map AND driver pointer!
    ws.ok(
        "scene.rename",
        &p,
        &json!({"of": "meshes", "id": "body", "new_id": "head"}),
    );
    let doc = ws.project_json();
    assert!(doc["shape_keys"].get("head").is_some());
    assert!(doc["shape_keys"].get("body").is_none());
    assert!(
        doc["drivers"]
            .get("/shape_keys/head/keys/smile/value")
            .is_some()
    );

    // Undo driver, rename, shapekey.create -> matches baseline bytes except revision.
    ws.ok("history.undo", &p, &json!({"steps": 3}));
    let mut after_undo = ws.project_json();
    let baseline_json: Value = serde_json::from_slice(&baseline).unwrap();
    after_undo["revision"] = baseline_json["revision"].clone();
    assert_eq!(after_undo, baseline_json);
}

#[test]
fn query_pagination_is_deterministic() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.0));
    for name in ["c_key", "a_key", "b_key"] {
        ws.ok(
            "shapekey.create",
            &p,
            &json!({
                "mesh": "body",
                "key": name,
                "offsets": [{"vertex": 0, "delta": [0.01, 0.0, 0.0]}]
            }),
        );
    }
    let page1 = ws.ok(
        "shapekey.query",
        &p,
        &json!({"mesh": "body", "offset": 0, "limit": 2}),
    );
    assert_eq!(page1["result"]["total"], 3);
    let names1: Vec<&str> = page1["result"]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["key"].as_str().unwrap())
        .collect();
    assert_eq!(names1, vec!["a_key", "b_key"]);

    let page2 = ws.ok(
        "shapekey.query",
        &p,
        &json!({"mesh": "body", "offset": 2, "limit": 2}),
    );
    let names2: Vec<&str> = page2["result"]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["key"].as_str().unwrap())
        .collect();
    assert_eq!(names2, vec!["c_key"]);
}

#[test]
fn review_351_corrupt_mesh_asset_propagates_and_duplicate_zero_offset_rejected() {
    let ws = Workspace::new();
    let p = ws.init();
    create_mesh_asset(&ws, &p, "body", triangle_mesh(0.0));
    create_mesh_asset(&ws, &p, "other", triangle_mesh(0.05));

    // Bug 2: duplicate vertex index must be rejected regardless of zero delta ordering.
    for offsets in [
        json!([{"vertex": 0, "delta": [0.0, 0.0, 0.0]}, {"vertex": 0, "delta": [0.0, 0.0, 0.01]}]),
        json!([{"vertex": 0, "delta": [0.0, 0.0, 0.01]}, {"vertex": 0, "delta": [0.0, 0.0, 0.0]}]),
    ] {
        let (_, err) = ws.err(
            "shapekey.create",
            &p,
            &json!({"mesh": "body", "key": "dup", "offsets": offsets}),
        );
        assert_eq!(err["error"]["code"], "input.invalid", "offsets={offsets}");
    }

    // Create a valid shape key before corrupting mesh assets.
    ws.ok(
        "shapekey.create",
        &p,
        &json!({
            "mesh": "body",
            "key": "smile",
            "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.01]}]
        }),
    );

    // Bug 1a: corrupt target_mesh asset must propagate project.corrupt on shapekey.create.
    let doc = ws.project_json();
    let other_sha = doc["mesh_assets"]["other"]["asset"].as_str().unwrap();
    let other_path = ws.project().join("assets").join(other_sha);
    let orig_other = fs::read(&other_path).unwrap();
    fs::write(&other_path, b"corrupted").unwrap();
    let (_, err_target) = ws.err(
        "shapekey.create",
        &p,
        &json!({"mesh": "body", "key": "from_bad", "target_mesh": "other"}),
    );
    assert_eq!(err_target["error"]["code"], "project.corrupt");
    assert_eq!(err_target["error"]["path"], format!("/assets/{other_sha}"));
    fs::write(&other_path, orig_other).unwrap();

    // Bug 1b: corrupt basis mesh asset must propagate project.corrupt on query, set, and create.
    let body_sha = doc["mesh_assets"]["body"]["asset"].as_str().unwrap();
    let body_path = ws.project().join("assets").join(body_sha);
    fs::write(&body_path, b"corrupted").unwrap();
    for (op, input) in [
        ("shapekey.query", json!({"mesh": "body"})),
        (
            "shapekey.set",
            json!({"mesh": "body", "key": "smile", "value": 0.5}),
        ),
        (
            "shapekey.create",
            json!({"mesh": "body", "key": "another", "offsets": [{"vertex": 0, "delta": [0.0, 0.0, 0.01]}]}),
        ),
    ] {
        let (_, err) = ws.err(op, &p, &input);
        assert_eq!(err["error"]["code"], "project.corrupt", "{op}: {err}");
        assert_eq!(
            err["error"]["path"],
            format!("/assets/{body_sha}"),
            "{op}: {err}"
        );
    }
}
