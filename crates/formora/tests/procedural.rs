//! Integration tests for #141 procedural JSON node graphs.
use formora::mesh::MeshHandle;
use formora::mesh::topology::Domain;
use formora::operations::registry;
use formora::scene::Scene;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_formora")
}

struct TempProject {
    dir: PathBuf,
    project: PathBuf,
}

impl TempProject {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("formora-proc-test-{name}-{pid}-{id}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("scene.formora");
        let out = Command::new(bin())
            .args([
                "ops",
                "run",
                "project.init",
                "--project",
                project.to_str().unwrap(),
                "--input",
                "{}",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "project.init failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Self { dir, project }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(bin()).args(args).output().unwrap()
    }

    fn ops_ok(&self, op: &str, input: &Value) -> Value {
        let out = self.run(&[
            "ops",
            "run",
            op,
            "--project",
            self.project.to_str().unwrap(),
            "--input",
            &input.to_string(),
        ]);
        let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "{op} bad json ({e}): stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert!(
            out.status.success() && body["ok"] == true,
            "{op} failed: exit={:?} body={body}",
            out.status.code()
        );
        body
    }

    fn ops_err(&self, op: &str, input: &Value) -> Value {
        let out = self.run(&[
            "ops",
            "run",
            op,
            "--project",
            self.project.to_str().unwrap(),
            "--input",
            &input.to_string(),
        ]);
        let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "{op} bad json ({e}): stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert_eq!(out.status.code(), Some(1), "{op} expected exit 1: {body}");
        assert_eq!(body["ok"], false, "{op} expected ok=false: {body}");
        body["error"].clone()
    }

    fn revision(&self) -> u64 {
        let text = std::fs::read_to_string(self.project.join("project.json")).unwrap();
        let doc: Value = serde_json::from_str(&text).unwrap();
        doc["revision"].as_u64().unwrap()
    }

    fn load_scene(&self) -> Scene {
        let text = std::fs::read_to_string(self.project.join("project.json")).unwrap();
        let mut doc: Value = serde_json::from_str(&text).unwrap();
        doc["schema_version"] = json!(1);
        let meshes = doc
            .as_object_mut()
            .unwrap()
            .remove("mesh_assets")
            .unwrap_or_else(|| json!({}));
        let mut scene: Scene = serde_json::from_value(doc).unwrap();
        if let Some(map) = meshes.as_object() {
            for (id, entry) in map {
                let sha = entry["asset"].as_str().unwrap();
                let bytes = std::fs::read(self.project.join("assets").join(sha)).unwrap();
                let mesh = formora::mesh::topology::Mesh::decode(&bytes).unwrap();
                let handle = MeshHandle::from_topology(mesh, None);
                scene.mesh_assets.insert(id.clone(), handle);
            }
        }
        scene
    }

    fn write_json(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.dir.join(name);
        std::fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        path
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn ops_no_project_ok(op: &str, input: &Value) -> Value {
    let out = Command::new(bin())
        .args(["ops", "run", op, "--input", &input.to_string()])
        .output()
        .unwrap();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{op} bad json ({e}): stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert!(
        out.status.success() && body["ok"] == true,
        "{op} failed: {body}"
    );
    body
}

#[test]
fn grid_10x10_instances_100_cubes_and_realizes_800_vertices() {
    let tp = TempProject::new("grid-cubes");
    tp.ops_ok("scene.create", &json!({"id": "fence", "kind": "empty"}));

    let graph = json!({
        "graph": "fence",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "grid", "type": "grid", "inputs": { "size_x": 10.0, "size_y": 10.0, "vertices_x": 10, "vertices_y": 10 } },
            { "id": "cube", "type": "cube", "inputs": { "size": [0.5, 0.5, 0.5] } },
            { "id": "inst", "type": "instance_on_points" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "grid", "from_socket": "geometry", "to_node": "inst", "to_socket": "points" },
            { "from_node": "cube", "from_socket": "geometry", "to_node": "inst", "to_socket": "instance" },
            { "from_node": "inst", "from_socket": "instances", "to_node": "out", "to_socket": "geometry" }
        ]
    });

    tp.ops_ok("procedural.set_graph", &graph);

    let eval = tp.ops_ok("procedural.evaluate", &json!({"graph": "fence"}));
    assert_eq!(eval["result"]["instances"], 100);

    tp.ops_ok(
        "procedural.bind",
        &json!({"entity": "fence", "graph": "fence"}),
    );

    // Verify EvaluatedScene evaluator generates 100 instance child elements.
    let scene = tp.load_scene();
    let reg = registry().unwrap();
    let evaluated = reg.evaluate(&scene).unwrap();
    let child_count = evaluated
        .elements
        .range("fence/".to_string().."fence0".to_string())
        .count();
    assert_eq!(child_count, 100, "EvaluatedScene must emit 100 instances");

    let realized = tp.ops_ok("procedural.realize", &json!({"entity": "fence"}));
    assert_eq!(realized["result"]["vertices"], 800);
    assert_eq!(realized["result"]["faces"], 600);
    assert_eq!(realized["result"]["realized_instances"], 100);

    // Verify binding is cleared after realize and concrete mesh has 800 vertices.
    let scene_after = tp.load_scene();
    assert!(!scene_after.procedural_bindings.contains_key("fence"));
    let handle = &scene_after.mesh_assets["fence"];
    let (mesh, _) = handle.topology().unwrap();
    assert_eq!(mesh.count(Domain::Vertex), 800);
}

#[test]
fn distribute_points_seed_determinism() {
    let tp = TempProject::new("scatter-seed");

    let graph = json!({
        "graph": "scatter",
        "version": 1,
        "inputs": {
            "count": { "type": "int", "default": 1000 },
            "seed": { "type": "int", "default": 42 }
        },
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "count_in", "type": "graph_input", "inputs": { "name": "count" } },
            { "id": "seed_in", "type": "graph_input", "inputs": { "name": "seed" } },
            { "id": "plane", "type": "plane", "inputs": { "size_x": 1.0, "size_y": 1.0 } },
            { "id": "dist", "type": "distribute_points_on_faces" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "plane", "from_socket": "geometry", "to_node": "dist", "to_socket": "geometry" },
            { "from_node": "count_in", "from_socket": "value", "to_node": "dist", "to_socket": "count" },
            { "from_node": "seed_in", "from_socket": "value", "to_node": "dist", "to_socket": "seed" },
            { "from_node": "dist", "from_socket": "points", "to_node": "out", "to_socket": "geometry" }
        ]
    });

    tp.ops_ok("procedural.set_graph", &graph);

    let r1 = tp.ops_ok(
        "procedural.evaluate",
        &json!({"graph": "scatter", "params": {"count": 1000, "seed": 42}}),
    );
    let r2 = tp.ops_ok(
        "procedural.evaluate",
        &json!({"graph": "scatter", "params": {"count": 1000, "seed": 42}}),
    );
    let r3 = tp.ops_ok(
        "procedural.evaluate",
        &json!({"graph": "scatter", "params": {"count": 1000, "seed": 99}}),
    );

    assert_eq!(r1["result"]["points"], 1000);
    assert_eq!(r1["result"]["sha256"], r2["result"]["sha256"]);
    assert_ne!(r1["result"]["sha256"], r3["result"]["sha256"]);
}

#[test]
fn changing_count_param_doubles_instance_count() {
    let tp = TempProject::new("count-double");

    let graph = json!({
        "graph": "row",
        "version": 1,
        "inputs": {
            "count": { "type": "int", "default": 10 }
        },
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "count_in", "type": "graph_input", "inputs": { "name": "count" } },
            { "id": "line", "type": "line", "inputs": { "start": [0.0, 0.0, 0.0], "end": [10.0, 0.0, 0.0] } },
            { "id": "cube", "type": "cube", "inputs": { "size": [0.2, 0.2, 0.2] } },
            { "id": "inst", "type": "instance_on_points" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "count_in", "from_socket": "value", "to_node": "line", "to_socket": "count" },
            { "from_node": "line", "from_socket": "geometry", "to_node": "inst", "to_socket": "points" },
            { "from_node": "cube", "from_socket": "geometry", "to_node": "inst", "to_socket": "instance" },
            { "from_node": "inst", "from_socket": "instances", "to_node": "out", "to_socket": "geometry" }
        ]
    });

    tp.ops_ok("procedural.set_graph", &graph);

    let r10 = tp.ops_ok(
        "procedural.evaluate",
        &json!({"graph": "row", "params": {"count": 10}}),
    );
    let r20 = tp.ops_ok(
        "procedural.evaluate",
        &json!({"graph": "row", "params": {"count": 20}}),
    );

    assert_eq!(r10["result"]["instances"], 10);
    assert_eq!(r20["result"]["instances"], 20);
}

#[test]
fn set_position_z_equals_sin_x_within_1e_12() {
    let tp = TempProject::new("sin-x");
    tp.ops_ok("scene.create", &json!({"id": "wave", "kind": "empty"}));

    let graph = json!({
        "graph": "wave",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "grid", "type": "grid", "inputs": { "size_x": std::f64::consts::TAU, "size_y": 2.0, "vertices_x": 17, "vertices_y": 5 } },
            { "id": "pos", "type": "position" },
            { "id": "sep", "type": "separate_xyz" },
            { "id": "sin_x", "type": "math", "inputs": { "operation": "sin" } },
            { "id": "comb", "type": "combine_xyz" },
            { "id": "set_p", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "grid", "from_socket": "geometry", "to_node": "set_p", "to_socket": "geometry" },
            { "from_node": "pos", "from_socket": "position", "to_node": "sep", "to_socket": "vector" },
            { "from_node": "sep", "from_socket": "x", "to_node": "sin_x", "to_socket": "a" },
            { "from_node": "sep", "from_socket": "x", "to_node": "comb", "to_socket": "x" },
            { "from_node": "sep", "from_socket": "y", "to_node": "comb", "to_socket": "y" },
            { "from_node": "sin_x", "from_socket": "value", "to_node": "comb", "to_socket": "z" },
            { "from_node": "comb", "from_socket": "vector", "to_node": "set_p", "to_socket": "position" },
            { "from_node": "set_p", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    });

    tp.ops_ok("procedural.set_graph", &graph);
    tp.ops_ok(
        "procedural.bind",
        &json!({"entity": "wave", "graph": "wave"}),
    );
    tp.ops_ok("procedural.realize", &json!({"entity": "wave"}));

    let scene = tp.load_scene();
    let (mesh, _) = scene.mesh_assets["wave"].topology().unwrap();
    assert_eq!(mesh.count(Domain::Vertex), 85);
    for v in mesh.vertices() {
        let [x, _y, z] = mesh.position(v);
        let expected = x.sin();
        assert!(
            (z - expected).abs() < 1e-12,
            "vertex x={x}: got z={z}, expected sin(x)={expected}"
        );
    }
}

#[test]
fn cycle_graph_fails_without_changing_revision() {
    let tp = TempProject::new("cycle");
    let rev_before = tp.revision();

    let cyclic = json!({
        "graph": "cyc",
        "version": 1,
        "inputs": {},
        "outputs": {},
        "nodes": [
            { "id": "a", "type": "math", "inputs": { "operation": "add" } },
            { "id": "b", "type": "math", "inputs": { "operation": "add" } }
        ],
        "links": [
            { "from_node": "a", "from_socket": "value", "to_node": "b", "to_socket": "a" },
            { "from_node": "b", "from_socket": "value", "to_node": "a", "to_socket": "a" }
        ]
    });

    let err = tp.ops_err("procedural.set_graph", &cyclic);
    assert_eq!(err["code"], "procedural.cycle");
    assert_eq!(tp.revision(), rev_before);
}

#[test]
fn vec3_to_bool_type_mismatch_points_to_exact_link() {
    let tp = TempProject::new("type-mismatch");
    let rev_before = tp.revision();

    let graph = json!({
        "graph": "bad",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "cube", "type": "cube" },
            { "id": "pos", "type": "position" },
            { "id": "set_p", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "cube", "from_socket": "geometry", "to_node": "set_p", "to_socket": "geometry" },
            { "from_node": "pos", "from_socket": "position", "to_node": "set_p", "to_socket": "selection" },
            { "from_node": "set_p", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    });

    let err = tp.ops_err("procedural.set_graph", &graph);
    assert_eq!(err["code"], "procedural.type_mismatch");
    assert_eq!(err["path"], "/links/1");
    assert_eq!(tp.revision(), rev_before);
}

#[test]
fn every_node_in_catalog_has_executable_example_that_passes() {
    let tp = TempProject::new("catalog-examples");
    let list = ops_no_project_ok("procedural.nodes", &json!({}));
    let nodes = list["result"]["nodes"].as_array().unwrap();
    assert!(
        nodes.len() >= 30,
        "expected at least 30 nodes, got {}",
        nodes.len()
    );

    for node in nodes {
        let node_type = node["type"].as_str().unwrap();
        let example = node["example"].clone();
        assert!(
            example.is_object(),
            "node {node_type} missing executable example object"
        );
        let mut set_input = example;
        let graph_id = format!("ex_{node_type}");
        set_input["graph"] = json!(graph_id);
        tp.ops_ok("procedural.set_graph", &set_input);
        let eval = tp.ops_ok("procedural.evaluate", &json!({"graph": graph_id}));
        assert!(
            eval["result"]["sha256"].as_str().unwrap().len() == 64,
            "node {node_type} example did not return sha256"
        );
    }

    // Verify search filter works (e.g. "scatter" finds distribute_points_on_faces).
    let filtered = ops_no_project_ok("procedural.nodes", &json!({"search": "scatter"}));
    let matches = filtered["result"]["nodes"].as_array().unwrap();
    assert!(
        matches
            .iter()
            .any(|n| n["type"] == "distribute_points_on_faces"),
        "search 'scatter' should return distribute_points_on_faces: {matches:?}"
    );
}

#[test]
fn cli_alias_set_graph_from_file_and_limits_enforced() {
    let tp = TempProject::new("cli-and-limits");
    let graph_file = tp.write_json(
        "over_repeat.json",
        &json!({
            "version": 1,
            "inputs": {},
            "outputs": { "geometry": { "type": "geometry" } },
            "nodes": [
                { "id": "c", "type": "cube" },
                { "id": "r", "type": "repeat", "inputs": { "iterations": 1001 } },
                { "id": "o", "type": "group_output" }
            ],
            "links": [
                { "from_node": "c", "from_socket": "geometry", "to_node": "r", "to_socket": "geometry" },
                { "from_node": "r", "from_socket": "geometry", "to_node": "o", "to_socket": "geometry" }
            ]
        }),
    );

    let out = tp.run(&[
        "procedural",
        "set-graph",
        "--project",
        tp.project.to_str().unwrap(),
        "--graph",
        "too_many",
        "--input",
        graph_file.to_str().unwrap(),
    ]);
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(body["error"]["code"], "procedural.limit_exceeded");

    // Unknown node type
    let unk = tp.ops_err(
        "procedural.set_graph",
        &json!({
            "graph": "unk",
            "version": 1,
            "inputs": {},
            "outputs": {},
            "nodes": [{ "id": "n0", "type": "no_such_node" }],
            "links": []
        }),
    );
    assert_eq!(unk["code"], "procedural.unknown_node");

    // Face / instance limit checked before allocation (1001 x 1001 = 1,002,001 instances > 1,000,000).
    let over_inst = json!({
        "graph": "over_inst",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "grid", "inputs": { "vertices_x": 1001, "vertices_y": 1001 } },
            { "id": "c", "type": "cube" },
            { "id": "i", "type": "instance_on_points" },
            { "id": "o", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "i", "to_socket": "points" },
            { "from_node": "c", "from_socket": "geometry", "to_node": "i", "to_socket": "instance" },
            { "from_node": "i", "from_socket": "instances", "to_node": "o", "to_socket": "geometry" }
        ]
    });
    tp.ops_ok("procedural.set_graph", &over_inst);
    let err = tp.ops_err("procedural.evaluate", &json!({"graph": "over_inst"}));
    assert_eq!(err["code"], "procedural.limit_exceeded");
}

#[test]
fn review_noise_large_scale_does_not_overflow_or_nan() {
    let tp = TempProject::new("rev-noise-overflow");
    let graph = json!({
        "graph": "big_noise",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "p", "type": "plane" },
            { "id": "n", "type": "noise_texture", "inputs": { "scale": 1e20, "detail": 8, "seed": 7 } },
            { "id": "comb", "type": "combine_xyz" },
            { "id": "sp", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "p", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "n", "from_socket": "fac", "to_node": "comb", "to_socket": "z" },
            { "from_node": "comb", "from_socket": "vector", "to_node": "sp", "to_socket": "offset" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    });
    tp.ops_ok("procedural.set_graph", &graph);
    let eval = tp.ops_ok("procedural.evaluate", &json!({"graph": "big_noise"}));
    assert_eq!(eval["result"]["vertices"], 4);
}

#[test]
fn review_repeat_array_caps_point_cloud_before_allocation() {
    let tp = TempProject::new("rev-repeat-pts");
    let graph = json!({
        "graph": "rep_pts",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "p", "type": "plane" },
            { "id": "d", "type": "distribute_points_on_faces", "inputs": { "count": 2000, "seed": 1 } },
            { "id": "r", "type": "repeat", "inputs": { "iterations": 600, "mode": "array", "translation": [1.0, 0.0, 0.0] } },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "p", "from_socket": "geometry", "to_node": "d", "to_socket": "geometry" },
            { "from_node": "d", "from_socket": "points", "to_node": "r", "to_socket": "geometry" },
            { "from_node": "r", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    });
    tp.ops_ok("procedural.set_graph", &graph);
    let err = tp.ops_err("procedural.evaluate", &json!({"graph": "rep_pts"}));
    assert_eq!(err["code"], "procedural.limit_exceeded");
}

#[test]
fn review_params_validate_unknown_keys_and_types_with_path() {
    let tp = TempProject::new("rev-params");
    let graph = json!({
        "graph": "pg",
        "version": 1,
        "inputs": { "count": { "type": "int", "default": 4 } },
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "c", "type": "cube" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "c", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    });
    tp.ops_ok("procedural.set_graph", &graph);

    let err_unknown = tp.ops_err(
        "procedural.evaluate",
        &json!({"graph": "pg", "params": {"bogus": 1}}),
    );
    assert_eq!(err_unknown["code"], "procedural.invalid_graph");
    assert_eq!(err_unknown["path"], "/params/bogus");

    // Declared param not even linked to a graph_input node must still be type-checked.
    let err_type = tp.ops_err(
        "procedural.evaluate",
        &json!({"graph": "pg", "params": {"count": "not_an_int"}}),
    );
    assert_eq!(err_type["code"], "procedural.type_mismatch");
    assert_eq!(err_type["path"], "/params/count");
}

#[test]
fn review_chained_point_attrs_and_realize_preserves_wire_edges_and_attrs() {
    let tp = TempProject::new("rev-attrs-wire");
    tp.ops_ok("scene.create", &json!({"id": "wire", "kind": "empty"}));
    let wire_graph = json!({
        "graph": "wire_g",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "l", "type": "line", "inputs": { "count": 5, "start": [0.0, 0.0, 0.0], "end": [0.0, 0.0, 4.0] } },
            { "id": "st", "type": "store_named_attribute", "inputs": { "name": "weight", "domain": "vertex", "data_type": "float", "value": 2.5 } },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "l", "from_socket": "geometry", "to_node": "st", "to_socket": "geometry" },
            { "from_node": "st", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    });
    tp.ops_ok("procedural.set_graph", &wire_graph);
    tp.ops_ok(
        "procedural.bind",
        &json!({"entity": "wire", "graph": "wire_g"}),
    );
    let realized = tp.ops_ok("procedural.realize", &json!({"entity": "wire"}));
    assert_eq!(realized["result"]["vertices"], 5);
    assert_eq!(realized["result"]["edges"], 4);
    let scene = tp.load_scene();
    let (mesh, _) = scene.mesh_assets["wire"].topology().unwrap();
    assert!(
        mesh.layers().iter().any(|l| l.name == "weight"),
        "realize must preserve stored attribute layers"
    );

    // Chained point attributes: store "dz" = 3.0 on points, read it back in store_named_attribute and translate_instances.
    let pt_attr_graph = json!({
        "graph": "pt_attr",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "p", "type": "plane" },
            { "id": "pts", "type": "mesh_to_points" },
            { "id": "st1", "type": "store_named_attribute", "inputs": { "name": "dz", "domain": "point", "data_type": "float", "value": 3.0 } },
            { "id": "na", "type": "named_attribute", "inputs": { "name": "dz", "data_type": "float" } },
            { "id": "c", "type": "cube", "inputs": { "size": [1.0, 1.0, 1.0] } },
            { "id": "inst", "type": "instance_on_points" },
            { "id": "comb", "type": "combine_xyz" },
            { "id": "tr", "type": "translate_instances" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "p", "from_socket": "geometry", "to_node": "pts", "to_socket": "geometry" },
            { "from_node": "pts", "from_socket": "points", "to_node": "st1", "to_socket": "geometry" },
            { "from_node": "st1", "from_socket": "geometry", "to_node": "inst", "to_socket": "points" },
            { "from_node": "c", "from_socket": "geometry", "to_node": "inst", "to_socket": "instance" },
            { "from_node": "inst", "from_socket": "instances", "to_node": "tr", "to_socket": "instances" },
            { "from_node": "na", "from_socket": "attribute", "to_node": "comb", "to_socket": "z" },
            { "from_node": "comb", "from_socket": "vector", "to_node": "tr", "to_socket": "translation" },
            { "from_node": "tr", "from_socket": "instances", "to_node": "out", "to_socket": "geometry" }
        ]
    });
    tp.ops_ok("procedural.set_graph", &pt_attr_graph);
    let eval = tp.ops_ok("procedural.evaluate", &json!({"graph": "pt_attr"}));
    let min_z = eval["result"]["bounds"][0][2].as_f64().unwrap();
    assert!(
        (min_z - 2.5).abs() < 1e-9,
        "expected instance min_z=2.5 (3.0 - 0.5), got {min_z}"
    );
}

#[test]
fn review_bind_instance_only_clears_old_mesh_and_realize_guards_overwrite() {
    let tp = TempProject::new("rev-bind-realize");
    tp.ops_ok("scene.create", &json!({"id": "holder", "kind": "cube"}));
    tp.ops_ok(
        "mesh.primitive_cube",
        &json!({"mesh": "other_mesh", "size": [1.0, 1.0, 1.0]}),
    );
    let inst_only = json!({
        "graph": "inst_only",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "grid", "inputs": { "vertices_x": 2, "vertices_y": 2 } },
            { "id": "c", "type": "cube", "inputs": { "size": [0.2, 0.2, 0.2] } },
            { "id": "i", "type": "instance_on_points" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "i", "to_socket": "points" },
            { "from_node": "c", "from_socket": "geometry", "to_node": "i", "to_socket": "instance" },
            { "from_node": "i", "from_socket": "instances", "to_node": "out", "to_socket": "geometry" }
        ]
    });
    tp.ops_ok("procedural.set_graph", &inst_only);
    tp.ops_ok(
        "procedural.bind",
        &json!({"entity": "holder", "graph": "inst_only"}),
    );

    let scene = tp.load_scene();
    let reg = registry().unwrap();
    let evaluated = reg.evaluate(&scene).unwrap();
    assert!(
        matches!(
            evaluated.elements["holder"].content,
            formora::scene::EntityKind::Empty
        ),
        "instance-only graph must clear pre-binding mesh on entity"
    );

    let err = tp.ops_err(
        "procedural.realize",
        &json!({"entity": "holder", "mesh": "other_mesh"}),
    );
    assert_eq!(err["code"], "mesh.already_exists");
    assert_eq!(err["path"], "/mesh");
}
