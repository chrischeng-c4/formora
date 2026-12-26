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
    tp.ops_ok(
        "scene.create",
        &json!({"id": "fence", "kind": "empty"}),
    );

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
            { "id": "grid", "type": "grid", "inputs": { "size_x": 6.283185307179586, "size_y": 2.0, "vertices_x": 17, "vertices_y": 5 } },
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
