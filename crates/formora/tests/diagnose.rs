//! `scene diagnose` through the library, the CLI and MCP.
use formora::geometry;
use formora::headless::{DiagnoseRequest, diagnose};
use formora::mesh::{MeshAsset, Triangle};
use formora::scene::{Entity, EntityKind, Geometry, Material, Scene, Transform};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

fn entity(parent: Option<&str>, translation: [f64; 3], content: EntityKind) -> Entity {
    Entity {
        name: "Entity".into(),
        parent: parent.map(str::to_owned),
        transform: Transform {
            translation,
            ..Default::default()
        },
        content,
    }
}

fn scene() -> Scene {
    let mut scene = Scene::default();
    scene.materials.insert(
        "paint".into(),
        Material {
            base_color: [0.7, 0.2, 0.1, 1.0],
            roughness: 0.6,
            metallic: 0.0,
        },
    );
    let mut parent = entity(None, [3., 4., 5.], EntityKind::Empty);
    parent.transform.scale = [2., 1., 1.];
    scene.entities.insert("parent".into(), parent);
    let cube = EntityKind::Mesh {
        geometry: Geometry::Cube { size: [2.; 3] },
        material: Some("paint".into()),
    };
    scene
        .entities
        .insert("box".into(), entity(Some("parent"), [1., 0., 0.], cube));
    scene
}

fn full() -> DiagnoseRequest {
    DiagnoseRequest {
        geometry: true,
        world: true,
        ..Default::default()
    }
}

fn statuses(report: &Value) -> Vec<(&str, &str)> {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["name"].as_str().unwrap(), c["status"].as_str().unwrap()))
        .collect()
}

/// The one failed check and its code. No later check may run.
fn failure(report: &Value) -> (&str, &str) {
    assert_eq!(report["passed"], false);
    let checks = report["checks"].as_array().unwrap();
    let at = checks.iter().position(|c| c["status"] == "failed").unwrap();
    assert!(
        checks[at + 1..].iter().all(|c| c["status"] == "skipped"
            || (c["name"] == "geometry" && c["status"] == "not_requested"))
    );
    assert!(!checks[at]["error"]["message"].as_str().unwrap().is_empty());
    (
        checks[at]["name"].as_str().unwrap(),
        checks[at]["error"]["code"].as_str().unwrap(),
    )
}

fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
fn a_passed_report_has_the_matrices_bounds_counts_and_digests() {
    let scene = scene();
    let report = diagnose(&scene, &full());
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["passed"], true);
    assert_eq!(report["revision"], 0);
    assert_eq!(
        report["counts"],
        json!({"entities": 2, "mesh_assets": 0, "materials": 1, "annotations": 0})
    );
    assert_eq!(
        statuses(&report),
        [
            ("request", "passed"),
            ("validation", "passed"),
            ("transforms", "passed"),
            ("camera", "passed"),
            ("geometry", "passed"),
        ]
    );
    assert_eq!(
        report["world_matrices"]["box"],
        json!([
            [2.0, 0.0, 0.0, 5.0],
            [0.0, 1.0, 0.0, 4.0],
            [0.0, 0.0, 1.0, 5.0],
            [0.0, 0.0, 0.0, 1.0]
        ])
    );
    assert_eq!(report["camera"]["position"], json!([8.0, -10.0, 7.0]));
    let camera = geometry::camera(&scene, 1280, 800).unwrap();
    assert_eq!(
        report["camera"]["view_projection"],
        json!(camera.view_projection.transpose().to_cols_array_2d())
    );
    let geometry_report = &report["geometry"];
    assert_eq!(geometry_report["precision"], "f32_preview");
    assert_eq!(geometry_report["vertices"], 36);
    assert_eq!(geometry_report["triangles"], 12);
    assert_eq!(
        geometry_report["bounds"],
        json!({"min": [3.0, 3.0, 4.0], "max": [7.0, 5.0, 6.0]})
    );
    let vertices = geometry::vertices(&scene).unwrap();
    assert_eq!(
        geometry_report["sha256"],
        hex(bytemuck::cast_slice(&vertices))
    );
    let mut bytes = Vec::new();
    for (id, matrix) in geometry::world_transforms(&scene).unwrap() {
        bytes.extend_from_slice(id.as_bytes());
        bytes.push(0);
        for value in matrix.transpose().to_cols_array() {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    assert_eq!(report["world_sha256"], hex(&bytes));
}

#[test]
fn optional_parts_are_null_and_the_same_input_gives_the_same_report() {
    let report = diagnose(&scene(), &DiagnoseRequest::default());
    assert_eq!(report["passed"], true);
    assert!(report["world_matrices"].is_null());
    assert!(report["geometry"].is_null());
    assert_eq!(statuses(&report)[4], ("geometry", "not_requested"));
    assert_eq!(
        report["world_sha256"],
        diagnose(&scene(), &full())["world_sha256"]
    );
    assert_eq!(report, diagnose(&scene(), &DiagnoseRequest::default()));
    let empty = diagnose(&Scene::default(), &full());
    assert_eq!(empty["geometry"]["vertices"], 0);
    assert!(empty["geometry"]["bounds"].is_null());
}

#[test]
fn each_stage_fails_with_its_own_code() {
    let report = diagnose(&scene(), &DiagnoseRequest { width: 0, ..full() });
    assert_eq!(failure(&report), ("request", "diagnose.invalid_size"));

    let mut broken = scene();
    broken.entities.get_mut("box").unwrap().parent = Some("missing".into());
    let report = diagnose(&broken, &full());
    assert_eq!(failure(&report), ("validation", "diagnose.invalid_scene"));
    assert!(
        report["checks"][1]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("missing")
    );
    assert!(report["world_sha256"].is_null());
    assert!(report["camera"].is_null());

    let mut huge = scene();
    for entity in huge.entities.values_mut() {
        entity.transform.scale = [1e200; 3];
    }
    let report = diagnose(&huge, &full());
    assert_eq!(failure(&report), ("transforms", "diagnose.transform_range"));

    let mut flat = scene();
    let camera = EntityKind::Camera {
        vertical_fov_degrees: 50.,
        near: 0.1,
        far: 100.,
    };
    let mut camera = entity(None, [0.; 3], camera);
    camera.transform.scale = [0., 1., 1.];
    flat.entities.insert("camera".into(), camera);
    flat.active_camera = Some("camera".into());
    let report = diagnose(&flat, &full());
    assert_eq!(failure(&report), ("camera", "diagnose.camera_range"));
    assert!(report["geometry"].is_null());

    let mut far = scene();
    far.entities
        .get_mut("parent")
        .unwrap()
        .transform
        .translation[0] = f64::MAX / 8.;
    let report = diagnose(&far, &full());
    assert_eq!(failure(&report), ("geometry", "diagnose.geometry_range"));
    assert!(!report["world_sha256"].is_null());
}

#[test]
fn a_polygon_that_crosses_itself_has_its_own_geometry_code() {
    let mut scene = scene();
    let asset: MeshAsset = serde_json::from_value(json!({
        "vertices": {"a": [0,0,0], "b": [2,2,0], "c": [2,0,0], "d": [0,1,0]},
        "triangles": {}, "material_slots": [],
        "edges": {"e1": ["a","b"], "e2": ["b","c"], "e3": ["c","d"], "e4": ["d","a"]},
        "polygons": {"bow": {"vertices": ["a","b","c","d"], "uv_layers": {},
            "corner_normals": null, "normal": null, "smooth": false, "material_slot": null}}
    }))
    .unwrap();
    scene.mesh_assets.insert("bow".into(), asset.into());
    let content = EntityKind::Mesh {
        geometry: Geometry::Asset { id: "bow".into() },
        material: None,
    };
    scene
        .entities
        .insert("tie".into(), entity(None, [0.; 3], content));
    let report = diagnose(&scene, &full());
    assert_eq!(failure(&report), ("geometry", "diagnose.invalid_surface"));
    let message = report["checks"][4]["error"]["message"].as_str().unwrap();
    assert!(message.contains("bow"), "{message}");
    assert_eq!(
        diagnose(&scene, &DiagnoseRequest::default())["passed"],
        true
    );
}

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-diagnose-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn scene(&self, contents: &[u8]) -> PathBuf {
        let path = self.0.join("scene.json");
        std::fs::write(&path, contents).unwrap();
        path
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The process can exit before it reads, so a closed pipe is not a failure here.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn cli(path: &std::path::Path, extra: &[&str]) -> (Option<i32>, Value) {
    let mut args = vec!["scene", "diagnose", "--scene", path.to_str().unwrap()];
    args.extend(extra);
    let output = run(&args, "");
    let value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    (output.status.code(), value)
}

#[test]
fn the_cli_reports_without_writing_anything() {
    let directory = Directory::new();
    let raw = serde_json::to_vec(&scene()).unwrap();
    let path = directory.scene(&raw);
    let (code, report) = cli(&path, &["--geometry", "--world"]);
    assert_eq!(code, Some(0));
    assert_eq!(report, diagnose(&scene(), &full()));
    let (code, report) = cli(&path, &["--width", "64", "--height", "48"]);
    assert_eq!(code, Some(0));
    let camera = geometry::camera(&scene(), 64, 48).unwrap();
    assert_eq!(
        report["camera"]["view_projection"],
        json!(camera.view_projection.transpose().to_cols_array_2d())
    );
    assert_eq!(std::fs::read(&path).unwrap(), raw);
    // No lock file and no temporary file.
    assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 1);
}

#[test]
fn the_cli_exit_status_separates_findings_input_and_usage() {
    let directory = Directory::new();
    let mut broken = scene();
    broken.materials.clear();
    let path = directory.scene(&serde_json::to_vec(&broken).unwrap());
    let (code, report) = cli(&path, &[]);
    assert_eq!(code, Some(2));
    assert_eq!(failure(&report), ("validation", "diagnose.invalid_scene"));
    let (code, report) = cli(&path, &["--width", "0"]);
    assert_eq!(code, Some(2));
    assert_eq!(failure(&report), ("request", "diagnose.invalid_size"));
    for arguments in [
        ["--width", "x"],
        ["--height", "-1"],
        ["--width", "4294967296"],
    ] {
        assert_eq!(cli(&path, &arguments).0, Some(64), "{arguments:?}");
    }
    assert_eq!(cli(&path, &["--unknown"]).0, Some(64));
    for contents in [&b"{\"schema_version\":1"[..], b"[]", b"\xff"] {
        let (code, value) = cli(&directory.scene(contents), &[]);
        assert_eq!(code, Some(1));
        assert!(value["error"].is_string(), "{value}");
    }
    let (code, value) = cli(&directory.0.join("absent.json"), &[]);
    assert_eq!(code, Some(1));
    assert!(value["error"].is_string());
}

#[test]
fn mcp_lists_the_tool_and_a_failed_check_is_not_a_tool_error() {
    let directory = Directory::new();
    let mut scene = scene();
    let camera = EntityKind::Camera {
        vertical_fov_degrees: 50.,
        near: 0.1,
        far: 100.,
    };
    let mut camera = entity(None, [0.; 3], camera);
    camera.transform.scale = [0., 1., 1.];
    scene.entities.insert("camera".into(), camera);
    let good = scene.clone();
    scene.active_camera = Some("camera".into());
    let call = |id: u32, arguments: Value| {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"ops_run","arguments":{"operation":"scene.diagnose","input":arguments}}})
    };
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        call(3, json!({"geometry": true})),
        call(4, json!({"unknown": true})),
        call(5, json!({"width": -1})),
    ];
    let input: String = requests.iter().map(|r| r.to_string() + "\n").collect();
    for (scene, passed) in [(good, true), (scene, false)] {
        let path = directory.scene(&serde_json::to_vec(&scene).unwrap());
        let output = run(&["mcp", "--scene", path.to_str().unwrap()], &input);
        let replies: Vec<Value> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let tools = replies[1]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 6);
        assert!(tools.iter().any(|t| t["name"] == "ops_run"));
        let result = &replies[2]["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"]["ok"], true);
        assert_eq!(result["structuredContent"]["operation"], "scene.diagnose");
        assert_eq!(result["structuredContent"]["result"]["passed"], passed);
        let request = DiagnoseRequest {
            geometry: true,
            ..Default::default()
        };
        assert_eq!(
            result["structuredContent"]["result"],
            diagnose(&scene, &request)
        );
        assert_eq!(replies[3]["result"]["isError"], true);
        assert_eq!(replies[4]["result"]["isError"], true);
    }
}

#[test]
fn parity_knows_the_operation() {
    let operations = formora::parity::operations();
    assert!(operations.contains("scene.diagnose"));
}

#[test]
fn geometry_above_the_triangle_limit_is_refused_before_it_is_built() {
    let mut mesh = MeshAsset::default();
    for (id, point) in [
        ("a", [0., 0., 0.]),
        ("b", [1., 0., 0.]),
        ("c", [0., 1., 0.]),
    ] {
        mesh.vertices.insert(id.into(), point);
    }
    let face = Triangle {
        vertices: ["a", "b", "c"].map(str::to_owned),
        uv_layers: Default::default(),
        corner_normals: None,
        corner_colors: None,
        material_slot: None,
    };
    for i in 0..2000 {
        mesh.triangles.insert(format!("t{i}"), face.clone());
    }
    let mut scene = Scene::default();
    scene.mesh_assets.insert("mesh".into(), mesh.into());
    // 2001 instances of 2000 triangles: 2000 more than the limit.
    for i in 0..2001 {
        let content = EntityKind::Mesh {
            geometry: Geometry::Asset { id: "mesh".into() },
            material: None,
        };
        scene
            .entities
            .insert(format!("e{i}"), entity(None, [0.; 3], content));
    }
    let report = diagnose(&scene, &full());
    assert_eq!(failure(&report), ("geometry", "diagnose.geometry_limit"));
    let message = report["checks"][4]["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("4002000") && message.contains("4000000"),
        "{message}"
    );
    assert!(report["geometry"].is_null());
}
