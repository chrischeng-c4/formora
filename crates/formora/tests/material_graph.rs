//! Acceptance tests for issue #148: material node graph (JSON) -> WGSL and layered PBR.
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Workspace(PathBuf);

impl Workspace {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formora-material-graph-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .expect("run formora binary")
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
        );
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON stdout for {args:?}: {e}\nstdout: {stdout}"))
    }

    fn fail(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected exit 1 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
        );
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON stdout for {args:?}: {e}\nstdout: {stdout}"))
    }

    fn scene(&self, project: &str) -> Value {
        let bytes = fs::read(self.0.join(project).join("project.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn validate_wgsl(wgsl: &str) {
    let module = naga::front::wgsl::parse_str(wgsl).unwrap_or_else(|err| {
        panic!(
            "WGSL parse failed:\n{}\n\nSource:\n{wgsl}",
            err.emit_to_string(wgsl)
        )
    });
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    );
    validator
        .validate(&module)
        .unwrap_or_else(|err| panic!("WGSL validation failed: {err:?}\n\nSource:\n{wgsl}"));
}

#[test]
fn create_set_graph_compile_and_validate_every_node_type_with_naga() {
    let ws = Workspace::new("all-nodes");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    ws.ok(&[
        "material",
        "create",
        "--project",
        "scene.formora",
        "--id",
        "all_nodes",
        "--input",
        r#"{"model":"layered"}"#,
    ]);

    let graph = json!({
        "id": "all_nodes",
        "functions": {
            "boost": {
                "inputs": { "x": "float" },
                "nodes": {
                    "k": { "type": "constant", "params": { "value": 0.5 } },
                    "res": { "type": "add", "inputs": { "a": "arg:x", "b": "k" } }
                },
                "output": "res"
            }
        },
        "nodes": {
            "c_scalar": { "type": "constant", "params": { "value": 0.25 } },
            "c_vec3": { "type": "constant", "params": { "value": [0.2, 0.4, 0.8] } },
            "p_tint": { "type": "param", "params": { "name": "tint", "default": [0.8, 0.7, 0.6] } },
            "uv": { "type": "uv" },
            "pos": { "type": "position" },
            "nrm": { "type": "normal" },
            "vcol": { "type": "vertex_color" },
            "u": { "type": "separate", "inputs": { "value": "uv" }, "params": { "channel": "x" } },
            "v": { "type": "separate", "inputs": { "value": "uv" }, "params": { "channel": "y" } },
            "comb": { "type": "combine", "inputs": { "x": "u", "y": "v", "z": "c_scalar" } },
            "n_add": { "type": "add", "inputs": { "a": "c_vec3", "b": "comb" } },
            "n_sub": { "type": "sub", "inputs": { "a": "n_add", "b": "c_scalar" } },
            "n_mul": { "type": "mul", "inputs": { "a": "n_sub", "b": "p_tint" } },
            "n_div": { "type": "div", "inputs": { "a": "n_mul", "b": "c_scalar" } },
            "n_mix": { "type": "mix", "inputs": { "a": "c_vec3", "b": "n_div", "t": "u" } },
            "zero": { "type": "constant", "params": { "value": 0.0 } },
            "one": { "type": "constant", "params": { "value": 1.0 } },
            "n_clamp": { "type": "clamp", "inputs": { "value": "n_mix", "min": "zero", "max": "one" } },
            "n_pow": { "type": "pow", "inputs": { "base": "u", "exp": "c_scalar" } },
            "n_nrm": { "type": "normalize", "inputs": { "value": "nrm" } },
            "n_pos_nrm": { "type": "normalize", "inputs": { "value": "pos" } },
            "n_dot": { "type": "dot", "inputs": { "a": "n_nrm", "b": "n_pos_nrm" } },
            "n_ior": { "type": "constant", "params": { "value": 1.5 } },
            "n_fresnel": { "type": "fresnel", "inputs": { "normal": "n_nrm", "view": "n_pos_nrm", "ior": "n_ior" } },
            "n_call": { "type": "call", "params": { "function": "boost" }, "inputs": { "x": "n_pow" } },
            "vcol_r": { "type": "separate", "inputs": { "value": "vcol" }, "params": { "channel": "r" } },
            "n_rough": { "type": "clamp", "inputs": { "value": "n_call", "min": "zero", "max": "one" } },
            "n_metal": { "type": "clamp", "inputs": { "value": "n_dot", "min": "zero", "max": "one" } },
            "n_coat": { "type": "clamp", "inputs": { "value": "n_fresnel", "min": "zero", "max": "one" } },
            "n_emit": { "type": "mul", "inputs": { "a": "c_vec3", "b": "vcol_r" } }
        },
        "outputs": {
            "base_color": "n_clamp",
            "metallic": "n_metal",
            "roughness": "n_rough",
            "ior": "n_ior",
            "normal": "n_nrm",
            "emission": "n_emit",
            "opacity": "one",
            "coat": "n_coat",
            "coat_roughness": "c_scalar",
            "sheen": "zero",
            "transmission": "zero"
        }
    });

    ws.ok(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        "scene.formora",
        "--input",
        &graph.to_string(),
    ]);

    let compiled = ws.ok(&[
        "material",
        "compile",
        "--project",
        "scene.formora",
        "--id",
        "all_nodes",
    ]);
    let wgsl = compiled["result"]["wgsl"]
        .as_str()
        .expect("compiled.result.wgsl must be a string");
    assert!(compiled["result"]["node_count"].as_u64().unwrap() >= 20);
    validate_wgsl(wgsl);
}

#[test]
fn permuting_json_key_order_yields_byte_identical_wgsl() {
    let ws = Workspace::new("determinism");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    for id in ["mat_a", "mat_b"] {
        ws.ok(&[
            "material",
            "create",
            "--project",
            "scene.formora",
            "--id",
            id,
            "--input",
            r#"{"model":"layered"}"#,
        ]);
    }

    let g1 = r#"{
        "id": "mat_a",
        "nodes": {
            "z_mix": {"type":"mix","inputs":{"t":"u","b":"b_col","a":"a_col"}},
            "u": {"type":"separate","params":{"channel":"x"},"inputs":{"value":"uv"}},
            "uv": {"type":"uv"},
            "a_col": {"type":"constant","params":{"value":[0.1,0.2,0.3]}},
            "b_col": {"type":"constant","params":{"value":[0.9,0.8,0.7]}}
        },
        "outputs": {"roughness":"u","base_color":"z_mix"}
    }"#;
    let g2 = r#"{
        "id": "mat_b",
        "outputs": {"base_color":"z_mix","roughness":"u"},
        "nodes": {
            "a_col": {"params":{"value":[0.1,0.2,0.3]},"type":"constant"},
            "b_col": {"params":{"value":[0.9,0.8,0.7]},"type":"constant"},
            "uv": {"type":"uv"},
            "u": {"inputs":{"value":"uv"},"type":"separate","params":{"channel":"x"}},
            "z_mix": {"inputs":{"a":"a_col","b":"b_col","t":"u"},"type":"mix"}
        }
    }"#;

    ws.ok(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        "scene.formora",
        "--input",
        g1,
    ]);
    ws.ok(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        "scene.formora",
        "--input",
        g2,
    ]);

    let w1 = ws.ok(&[
        "material",
        "compile",
        "--project",
        "scene.formora",
        "--id",
        "mat_a",
    ])["result"]["wgsl"]
        .as_str()
        .unwrap()
        .to_owned();
    let w2 = ws.ok(&[
        "material",
        "compile",
        "--project",
        "scene.formora",
        "--id",
        "mat_b",
    ])["result"]["wgsl"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        w1, w2,
        "WGSL must be byte-identical regardless of JSON key order"
    );
    validate_wgsl(&w1);
}

#[test]
fn graph_cycle_and_validation_errors_leave_revision_unchanged() {
    let ws = Workspace::new("errors");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    let created = ws.ok(&[
        "material",
        "create",
        "--project",
        "scene.formora",
        "--id",
        "paint",
        "--input",
        r#"{"model":"layered"}"#,
    ]);
    let rev_before = created["revision"].as_u64().unwrap();

    let check_err = |input: Value, expected_code: &str| {
        let out = ws.fail(&[
            "ops",
            "run",
            "material.set_graph",
            "--project",
            "scene.formora",
            "--input",
            &input.to_string(),
        ]);
        assert_eq!(
            out["error"]["code"].as_str(),
            Some(expected_code),
            "unexpected error: {out}"
        );
        let path = out["error"]["path"].as_str().unwrap_or("");
        assert!(
            !path.is_empty(),
            "error path must point to node/field: {out}"
        );
        let rev_after = ws.scene("scene.formora")["revision"].as_u64().unwrap();
        assert_eq!(
            rev_after, rev_before,
            "revision must stay unchanged on error"
        );
    };

    // Cycle: a -> b -> a
    check_err(
        json!({
            "id": "paint",
            "nodes": {
                "a": { "type": "add", "inputs": { "a": "b", "b": "b" } },
                "b": { "type": "add", "inputs": { "a": "a", "b": "a" } }
            },
            "outputs": { "roughness": "a" }
        }),
        "material.graph_cycle",
    );

    // Type mismatch: vec2 + vec3 (only float auto-splats)
    check_err(
        json!({
            "id": "paint",
            "nodes": {
                "v2": { "type": "constant", "params": { "value": [1.0, 2.0] } },
                "v3": { "type": "constant", "params": { "value": [1.0, 2.0, 3.0] } },
                "bad": { "type": "add", "inputs": { "a": "v2", "b": "v3" } }
            },
            "outputs": { "base_color": "bad" }
        }),
        "material.type_mismatch",
    );

    // Unknown node type
    check_err(
        json!({
            "id": "paint",
            "nodes": {
                "bogus": { "type": "magic_noise" }
            },
            "outputs": { "roughness": "bogus" }
        }),
        "material.unknown_node",
    );

    // Missing input
    check_err(
        json!({
            "id": "paint",
            "nodes": {
                "c": { "type": "constant", "params": { "value": 0.5 } },
                "incomplete": { "type": "add", "inputs": { "a": "c" } }
            },
            "outputs": { "roughness": "incomplete" }
        }),
        "material.missing_input",
    );

    // Limit exceeded: > 256 nodes
    let mut nodes = serde_json::Map::new();
    for i in 0..257 {
        nodes.insert(
            format!("n{i:03}"),
            json!({ "type": "constant", "params": { "value": 0.5 } }),
        );
    }
    check_err(
        json!({
            "id": "paint",
            "nodes": nodes,
            "outputs": { "roughness": "n000" }
        }),
        "material.limit_exceeded",
    );

    // Limit exceeded: function call depth > 8
    let mut funcs = serde_json::Map::new();
    for i in 0..10 {
        if i == 0 {
            funcs.insert(
                format!("f{i}"),
                json!({
                    "inputs": { "x": "float" },
                    "nodes": { "k": { "type": "constant", "params": { "value": 1.0 } } },
                    "output": "k"
                }),
            );
        } else {
            funcs.insert(
                format!("f{i}"),
                json!({
                    "inputs": { "x": "float" },
                    "nodes": {
                        "c": {
                            "type": "call",
                            "params": { "function": format!("f{}", i - 1) },
                            "inputs": { "x": "arg:x" }
                        }
                    },
                    "output": "c"
                }),
            );
        }
    }
    check_err(
        json!({
            "id": "paint",
            "functions": funcs,
            "nodes": {
                "zero": { "type": "constant", "params": { "value": 0.0 } },
                "root": { "type": "call", "params": { "function": "f9" }, "inputs": { "x": "zero" } }
            },
            "outputs": { "roughness": "root" }
        }),
        "material.limit_exceeded",
    );
}

#[test]
fn material_instance_overrides_param_without_mutating_parent_and_rejects_unknown_param() {
    let ws = Workspace::new("instance");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    ws.ok(&[
        "material",
        "create",
        "--project",
        "scene.formora",
        "--id",
        "paint",
        "--input",
        r#"{"model":"layered"}"#,
    ]);
    ws.ok(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        "scene.formora",
        "--input",
        &json!({
            "id": "paint",
            "nodes": {
                "tint": { "type": "param", "params": { "name": "tint", "default": [0.1, 0.2, 0.3] } },
                "uv": { "type": "uv" },
                "u": { "type": "separate", "inputs": { "value": "uv" }, "params": { "channel": "x" } },
                "color": { "type": "mul", "inputs": { "a": "tint", "b": "u" } }
            },
            "outputs": {
                "base_color": "color",
                "roughness": "u"
            }
        })
        .to_string(),
    ]);

    let parent_before = ws.ok(&[
        "material",
        "evaluate",
        "--project",
        "scene.formora",
        "--id",
        "paint",
        "--uv",
        "0.5,0.5",
    ]);

    ws.ok(&[
        "material",
        "instance",
        "--project",
        "scene.formora",
        "--parent",
        "paint",
        "--id",
        "paint_red",
        "--input",
        r#"{"params":{"tint":[0.8,0.05,0.05]}}"#,
    ]);

    let parent_after = ws.ok(&[
        "material",
        "evaluate",
        "--project",
        "scene.formora",
        "--id",
        "paint",
        "--uv",
        "0.5,0.5",
    ]);
    assert_eq!(
        parent_before["result"]["base_color"],
        parent_after["result"]["base_color"]
    );

    let child = ws.ok(&[
        "material",
        "evaluate",
        "--project",
        "scene.formora",
        "--id",
        "paint_red",
        "--uv",
        "0.5,0.5",
    ]);
    let child_rgb = child["result"]["base_color"].as_array().unwrap();
    assert!((child_rgb[0].as_f64().unwrap() - 0.4).abs() < 1e-6);
    assert!((child_rgb[1].as_f64().unwrap() - 0.025).abs() < 1e-6);
    assert!((child_rgb[2].as_f64().unwrap() - 0.025).abs() < 1e-6);

    let err = ws.fail(&[
        "material",
        "instance",
        "--project",
        "scene.formora",
        "--parent",
        "paint",
        "--id",
        "paint_bad",
        "--input",
        r#"{"params":{"nonexistent":0.5}}"#,
    ]);
    assert_eq!(
        err["error"]["code"].as_str(),
        Some("material.unknown_parameter")
    );
}

#[test]
fn legacy_material_migrates_to_constant_graph_for_compile_and_evaluate() {
    let ws = Workspace::new("legacy");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    ws.ok(&[
        "material",
        "set",
        "--project",
        "scene.formora",
        "--id",
        "brick",
        "--base-color",
        "0.5,0.15,0.1,0.9",
        "--roughness",
        "0.8",
        "--metallic",
        "0.1",
    ]);

    let eval = ws.ok(&[
        "material",
        "evaluate",
        "--project",
        "scene.formora",
        "--id",
        "brick",
        "--uv",
        "0.25,0.75",
    ]);
    let rgb = eval["result"]["base_color"].as_array().unwrap();
    assert!((rgb[0].as_f64().unwrap() - 0.5).abs() < 1e-6);
    assert!((rgb[1].as_f64().unwrap() - 0.15).abs() < 1e-6);
    assert!((rgb[2].as_f64().unwrap() - 0.1).abs() < 1e-6);
    assert!((eval["result"]["opacity"].as_f64().unwrap() - 0.9).abs() < 1e-6);
    assert!((eval["result"]["roughness"].as_f64().unwrap() - 0.8).abs() < 1e-6);
    assert!((eval["result"]["metallic"].as_f64().unwrap() - 0.1).abs() < 1e-6);
    assert!((eval["result"]["ior"].as_f64().unwrap() - 1.5).abs() < 1e-6);

    let compiled = ws.ok(&[
        "material",
        "compile",
        "--project",
        "scene.formora",
        "--id",
        "brick",
    ]);
    validate_wgsl(compiled["result"]["wgsl"].as_str().unwrap());
}

#[test]
fn review_function_arg_hyphen_underscore_collision_compiles_with_naga() {
    let ws = Workspace::new("arg-collision");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    ws.ok(&[
        "material",
        "create",
        "--project",
        "scene.formora",
        "--id",
        "fn_mat",
        "--input",
        r#"{"model":"layered"}"#,
    ]);
    ws.ok(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        "scene.formora",
        "--input",
        &json!({
            "id": "fn_mat",
            "functions": {
                "blend_two": {
                    "inputs": { "a-b": "float", "a_b": "float" },
                    "nodes": {
                        "sum": { "type": "add", "inputs": { "a": "arg:a-b", "b": "arg:a_b" } }
                    },
                    "output": "sum"
                }
            },
            "nodes": {
                "c1": { "type": "constant", "params": { "value": 0.2 } },
                "c2": { "type": "constant", "params": { "value": 0.3 } },
                "res": { "type": "call", "params": { "function": "blend_two" }, "inputs": { "a-b": "c1", "a_b": "c2" } }
            },
            "outputs": { "roughness": "res" }
        })
        .to_string(),
    ]);
    let compiled = ws.ok(&[
        "material",
        "compile",
        "--project",
        "scene.formora",
        "--id",
        "fn_mat",
    ]);
    validate_wgsl(compiled["result"]["wgsl"].as_str().unwrap());
}

#[test]
fn review_small_and_negative_zero_floats_and_overflow_eval_stay_valid_and_finite() {
    let ws = Workspace::new("float-edge");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    ws.ok(&[
        "material",
        "create",
        "--project",
        "scene.formora",
        "--id",
        "edge",
        "--input",
        r#"{"model":"layered"}"#,
    ]);
    ws.ok(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        "scene.formora",
        "--input",
        &json!({
            "id": "edge",
            "nodes": {
                "tiny": { "type": "constant", "params": { "value": 1e-8 } },
                "neg_tiny": { "type": "constant", "params": { "value": -1e-9 } },
                "ten": { "type": "constant", "params": { "value": 10.0 } },
                "big_exp": { "type": "constant", "params": { "value": 400.0 } },
                "overflow": { "type": "pow", "inputs": { "base": "ten", "exp": "big_exp" } },
                "rgb": { "type": "combine", "inputs": { "x": "overflow", "y": "tiny", "z": "neg_tiny" } },
                "nrm": { "type": "normalize", "inputs": { "value": "rgb" } }
            },
            "outputs": {
                "base_color": "rgb",
                "emission": "rgb",
                "normal": "nrm"
            }
        })
        .to_string(),
    ]);
    let compiled = ws.ok(&[
        "material",
        "compile",
        "--project",
        "scene.formora",
        "--id",
        "edge",
    ]);
    let wgsl = compiled["result"]["wgsl"].as_str().unwrap();
    assert!(
        !wgsl.contains("-0.0;") && !wgsl.contains("-0.0,") && !wgsl.contains("-0.0)"),
        "WGSL must not emit literal -0.0:\n{wgsl}"
    );
    assert!(
        wgsl.contains("-0.000000001") || wgsl.contains("-1e-9"),
        "WGSL must preserve -1e-9 precision:\n{wgsl}"
    );
    assert!(
        wgsl.contains("1e-8") || wgsl.contains("0.00000001"),
        "WGSL must preserve small float precision:\n{wgsl}"
    );
    validate_wgsl(wgsl);

    let eval = ws.ok(&[
        "material",
        "evaluate",
        "--project",
        "scene.formora",
        "--id",
        "edge",
        "--uv",
        "0.5,0.5",
    ]);
    for field in ["base_color", "emission", "normal"] {
        for item in eval["result"][field].as_array().unwrap() {
            assert!(
                item.as_f64().is_some_and(f64::is_finite),
                "channel {field} contained non-finite value: {eval}"
            );
        }
    }
}

#[test]
fn review_set_graph_rejects_breaking_dependent_instance_with_unknown_parameter() {
    let ws = Workspace::new("dep-instance");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    ws.ok(&[
        "material",
        "create",
        "--project",
        "scene.formora",
        "--id",
        "parent_mat",
        "--input",
        r#"{"model":"layered"}"#,
    ]);
    ws.ok(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        "scene.formora",
        "--input",
        &json!({
            "id": "parent_mat",
            "nodes": {
                "tint": { "type": "param", "params": { "name": "tint", "default": [0.1, 0.2, 0.3] } }
            },
            "outputs": { "base_color": "tint" }
        })
        .to_string(),
    ]);
    let inst = ws.ok(&[
        "material",
        "instance",
        "--project",
        "scene.formora",
        "--parent",
        "parent_mat",
        "--id",
        "child_mat",
        "--input",
        r#"{"params":{"tint":[0.9,0.1,0.1]}}"#,
    ]);
    let rev_before = inst["revision"].as_u64().unwrap();

    // Dropping `tint` from parent must fail with material.unknown_parameter (not scene.invalid).
    let err = ws.fail(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        "scene.formora",
        "--input",
        &json!({
            "id": "parent_mat",
            "nodes": {
                "flat": { "type": "constant", "params": { "value": [0.4, 0.4, 0.4] } }
            },
            "outputs": { "base_color": "flat" }
        })
        .to_string(),
    ]);
    assert_eq!(
        err["error"]["code"].as_str(),
        Some("material.unknown_parameter"),
        "expected material.unknown_parameter, got {err}"
    );
    assert_eq!(
        ws.scene("scene.formora")["revision"].as_u64().unwrap(),
        rev_before
    );
}

#[test]
fn review_material_set_overwrites_stale_material_graph() {
    let ws = Workspace::new("set-overwrite");
    ws.ok(&["project", "init", "--project", "scene.formora"]);
    ws.ok(&[
        "material",
        "create",
        "--project",
        "scene.formora",
        "--id",
        "m",
        "--input",
        r#"{"model":"layered"}"#,
    ]);
    ws.ok(&[
        "material",
        "set",
        "--project",
        "scene.formora",
        "--id",
        "m",
        "--base-color",
        "0.9,0.2,0.1,0.75",
        "--roughness",
        "0.2",
        "--metallic",
        "0.8",
    ]);
    let eval = ws.ok(&[
        "material",
        "evaluate",
        "--project",
        "scene.formora",
        "--id",
        "m",
        "--uv",
        "0.5,0.5",
    ]);
    let rgb = eval["result"]["base_color"].as_array().unwrap();
    assert!(
        (rgb[0].as_f64().unwrap() - 0.9).abs() < 1e-6,
        "material.evaluate returned stale graph color: {eval}"
    );
    assert!((eval["result"]["roughness"].as_f64().unwrap() - 0.2).abs() < 1e-6);
    assert!((eval["result"]["metallic"].as_f64().unwrap() - 0.8).abs() < 1e-6);
    assert!((eval["result"]["opacity"].as_f64().unwrap() - 0.75).abs() < 1e-6);
}
