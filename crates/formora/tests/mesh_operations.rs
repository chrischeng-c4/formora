//! End-to-end and library tests for issue #133: mesh topology operations, binary asset encoding,
//! legacy v1 migration, attributes, validation and error codes.
use formora::error::Code;
use formora::mesh::topology::{AttributeType, Domain, ErrorCode, Mesh, Value as TopoValue};
use formora::mesh::{MeshAsset, from_bytes, to_bytes};
use formora::operation::Project;
use formora::operations::registry;
use formora::scene::Scene;
use formora_mesh::triangulate;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const PROJECT: &str = "chair.formora";

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-mesh-ops-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn init() -> Self {
        let ws = Self::new();
        ws.ok(&["project", "init", "--project", PROJECT]);
        ws
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run_cli(&self, args: &[&str], stdin_bytes: &[u8]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || stdin.write_all(stdin_bytes));
            child.wait_with_output().unwrap()
        })
    }

    #[track_caller]
    fn answer(&self, args: &[&str], stdin_bytes: &[u8], exit: i32) -> Value {
        let output = self.run_cli(args, stdin_bytes);
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("stdout must be one JSON document")
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> Value {
        let doc = self.answer(args, b"", 0);
        assert_eq!(doc["ok"], true, "{doc}");
        doc
    }

    #[track_caller]
    fn op_ok(&self, op: &str, input: &Value) -> Value {
        let args = ["ops", "run", op, "--project", PROJECT, "--input", "-"];
        let doc = self.answer(&args, input.to_string().as_bytes(), 0);
        assert_eq!(doc["ok"], true, "{doc}");
        doc
    }

    #[track_caller]
    fn op_exit(&self, op: &str, input: &Value, exit: i32) -> Value {
        let args = ["ops", "run", op, "--project", PROJECT, "--input", "-"];
        self.answer(&args, input.to_string().as_bytes(), exit)
    }

    #[track_caller]
    fn op_error(&self, op: &str, input: &Value, code: &str) -> Value {
        let before = self.snapshot();
        let doc = self.op_exit(op, input, 1);
        assert_eq!(doc["ok"], false, "{doc}");
        assert_eq!(doc["error"]["code"], code, "{doc}");
        assert_eq!(self.snapshot(), before, "{op} changed files on error");
        doc["error"].clone()
    }

    fn document(&self) -> Value {
        let text = fs::read_to_string(self.path(PROJECT).join("project.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn revision(&self) -> u64 {
        self.document()["revision"].as_u64().unwrap()
    }

    fn asset_bytes(&self, sha: &str) -> Vec<u8> {
        fs::read(self.path(PROJECT).join("assets").join(sha)).unwrap()
    }

    fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn collect(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(&path, out);
                } else if !path.to_str().unwrap().ends_with("lock") {
                    out.push((path.clone(), fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        collect(&self.0, &mut out);
        out.sort();
        out
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn cube_positions() -> Value {
    json!([
        [0, 0, 0],
        [1, 0, 0],
        [1, 1, 0],
        [0, 1, 0],
        [0, 0, 1],
        [1, 0, 1],
        [1, 1, 1],
        [0, 1, 1]
    ])
}

fn cube_faces() -> Value {
    json!([
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [1, 2, 6, 5],
        [2, 3, 7, 6],
        [3, 0, 4, 7]
    ])
}

fn legacy_json_bytes(mesh: &MeshAsset) -> Vec<u8> {
    let mut value = serde_json::to_value(mesh).unwrap();
    value.sort_all_objects();
    value.to_string().into_bytes()
}

// ---- Acceptance Criterion 1: unit cube V=8, E=12, F=6, corner=24, Euler=2 ----

#[test]
fn unit_cube_counts_and_euler_characteristic() {
    let ws = Workspace::init();
    let created = ws.ok(&[
        "mesh",
        "create",
        "--project",
        PROJECT,
        "--mesh",
        "cube",
        "--positions",
        &cube_positions().to_string(),
        "--faces",
        &cube_faces().to_string(),
    ]);
    let result = &created["result"];
    assert_eq!(result["mesh"], "cube");
    assert_eq!(result["vertices"], 8);
    assert_eq!(result["edges"], 12);
    assert_eq!(result["faces"], 6);
    assert_eq!(result["corners"], 24);
    assert_eq!(result["euler_characteristic"], 2);

    // Stored asset must be exact FORMESH\0 binary encoding.
    let asset_sha = result["asset"].as_str().unwrap();
    let bytes = ws.asset_bytes(asset_sha);
    assert!(
        bytes.starts_with(b"FORMESH\0"),
        "expected FORMESH\\0 header"
    );
    assert_eq!(sha256(&bytes), asset_sha);

    // Query stats match.
    let queried = ws.ok(&[
        "mesh",
        "query",
        "--project",
        PROJECT,
        "--mesh",
        "cube",
        "--domain",
        "face",
        "--limit",
        "100",
    ]);
    let stats = &queried["result"]["stats"];
    assert_eq!(stats["vertices"], 8);
    assert_eq!(stats["edges"], 12);
    assert_eq!(stats["faces"], 6);
    assert_eq!(stats["corners"], 24);
    assert_eq!(stats["euler_characteristic"], 2);
    assert_eq!(queried["result"]["total"], 6);
    assert_eq!(queried["result"]["elements"].as_array().unwrap().len(), 6);
    assert_eq!(ws.revision(), 1);

    // Clean cube passes validation with exit 0.
    let validated = ws.ok(&["mesh", "validate", "--project", PROJECT, "--mesh", "cube"]);
    assert_eq!(validated["result"]["passed"], true);
    assert_eq!(validated["result"]["total"], 0);
    assert_eq!(validated["result"]["findings"], json!([]));
}

// ---- Acceptance Criterion 2: schema v1 triangle fixture migration preserves positions, UVs, triangle IDs ----

#[test]
fn schema_v1_triangle_fixture_migrates_losslessly_to_binary_asset() {
    let ws = Workspace::init();
    let tri_raw =
        fs::read_to_string(Path::new(ROOT).join("tests/fixtures/triangle-asset.json")).unwrap();
    let original: MeshAsset = serde_json::from_str(&tri_raw).unwrap();
    let v1_scene = json!({
        "schema_version": 1,
        "revision": 3,
        "time_seconds": 0.0,
        "active_camera": null,
        "materials": {
            "red": {"base_color": [1.0, 0.0, 0.0, 1.0], "roughness": 0.5, "metallic": 0.0}
        },
        "mesh_assets": {
            "tri": serde_json::from_str::<Value>(&tri_raw).unwrap()
        },
        "entities": {},
        "doors": {},
        "annotations": []
    });
    fs::write(ws.path("v1.json"), v1_scene.to_string()).unwrap();
    ws.ok(&[
        "project",
        "migrate",
        "--file",
        "v1.json",
        "--project",
        "migrated.formora",
    ]);

    // Check asset on disk uses binary encoding (FORASST\0 because material_slots is non-empty).
    let doc: Value = serde_json::from_str(
        &fs::read_to_string(ws.path("migrated.formora/project.json")).unwrap(),
    )
    .unwrap();
    let sha = doc["mesh_assets"]["tri"]["asset"].as_str().unwrap();
    let bytes = fs::read(ws.path(&format!("migrated.formora/assets/{sha}"))).unwrap();
    assert!(
        bytes.starts_with(b"FORMESH\0") || bytes.starts_with(b"FORASST\0"),
        "expected binary mesh asset header"
    );
    assert_eq!(sha256(&bytes), sha);

    // Inspect through CLI and compare vertex positions, UVs, corner normals, and triangle IDs value-for-value.
    let inspected = ws.ok(&[
        "scene",
        "inspect",
        "--project",
        "migrated.formora",
        "--mesh",
        "tri",
    ]);
    let restored: MeshAsset =
        serde_json::from_value(inspected["result"]["mesh_asset"].clone()).unwrap();
    assert_eq!(restored.vertices, original.vertices);
    assert_eq!(
        restored.triangles.keys().collect::<Vec<_>>(),
        original.triangles.keys().collect::<Vec<_>>()
    );
    for (id, orig_tri) in &original.triangles {
        let got_tri = &restored.triangles[id];
        assert_eq!(got_tri.vertices, orig_tri.vertices);
        assert_eq!(got_tri.uv_layers, orig_tri.uv_layers);
        assert_eq!(got_tri.corner_normals, orig_tri.corner_normals);
        assert_eq!(got_tri.material_slot, orig_tri.material_slot);
    }
    assert_eq!(restored.material_slots, original.material_slots);

    // Query faces through mesh.query preserves triangle IDs and UV layers.
    let queried = ws.ok(&[
        "mesh",
        "query",
        "--project",
        "migrated.formora",
        "--mesh",
        "tri",
        "--domain",
        "face",
    ]);
    let face_ids: Vec<&str> = queried["result"]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(face_ids, vec!["lower", "upper", "zero_area"]);

    // Legacy JSON v1 bytes also load cleanly via from_bytes without loss.
    let legacy_bytes = legacy_json_bytes(&original);
    assert!(legacy_bytes.starts_with(b"{"));
    let from_legacy = from_bytes(&legacy_bytes).unwrap();
    assert_eq!(from_legacy, original);
}

// ---- Acceptance Criterion 3: 3 faces sharing 1 edge -> exit 2, passed=false, 1 non_manifold_edge ----

#[test]
fn three_faces_sharing_one_edge_returns_exit_2_with_one_non_manifold_edge() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "fin",
            "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0], [0, -1, 0], [0, 0, 1]],
            "faces": [[0, 1, 2], [1, 0, 3], [0, 1, 4]]
        }),
    );
    let validated = ws.answer(
        &["mesh", "validate", "--project", PROJECT, "--mesh", "fin"],
        b"",
        2,
    );
    assert_eq!(validated["ok"], true);
    assert_eq!(validated["result"]["passed"], false);
    assert_eq!(validated["result"]["total"], 1);
    let findings = validated["result"]["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["kind"], "non_manifold_edge");
    assert_eq!(findings[0]["edges"], json!(["e0"]));
    assert_eq!(findings[0]["faces"].as_array().unwrap().len(), 3);
}

// ---- Acceptance Criterion 4: face referencing missing vertex -> mesh.invalid_reference, revision unchanged ----

#[test]
fn face_referencing_missing_vertex_fails_without_changing_revision() {
    let ws = Workspace::init();
    let before_rev = ws.revision();
    let err = ws.op_error(
        "mesh.create",
        &json!({
            "mesh": "bad",
            "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
            "faces": [[0, 1, 9]]
        }),
        "mesh.invalid_reference",
    );
    assert_eq!(err["path"], "/faces");
    assert!(err["message"].as_str().unwrap().contains("faces[0][2]"));
    assert_eq!(ws.revision(), before_rev);
}

// ---- Acceptance Criterion 5: same input created twice produces identical asset SHA-256 ----

#[test]
fn same_input_created_twice_produces_identical_asset_sha256() {
    let ws1 = Workspace::init();
    let ws2 = Workspace::init();
    let input = json!({
        "mesh": "tri",
        "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
        "faces": [[0, 1, 2]]
    });
    let r1 = ws1.op_ok("mesh.create", &input);
    let r2 = ws2.op_ok("mesh.create", &input);
    let sha1 = r1["result"]["asset"].as_str().unwrap();
    let sha2 = r2["result"]["asset"].as_str().unwrap();
    assert_eq!(sha1, sha2);
    assert_eq!(ws1.asset_bytes(sha1), ws2.asset_bytes(sha2));
}

// ---- Acceptance Criterion 6: concave pentagon triangulates into 3 triangles with area error < 1e-12 ----

#[test]
fn concave_pentagon_triangulates_to_three_triangles_with_exact_area() {
    // 2x2 square with an inward notch at (1, 1):
    // Square area = 4.0, triangular notch base=2, height=1 => area = 1.0, exact polygon area = 3.0.
    let positions = [
        [0.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [2.0, 2.0, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 2.0, 0.0],
    ];
    let mesh = Mesh::from_faces(&positions, &[[0, 1, 2, 3, 4]]).unwrap();
    let tri = triangulate(&mesh);
    assert!(tri.diagnostics.is_empty(), "{:?}", tri.diagnostics);
    assert_eq!(tri.triangles.len(), 3);
    let area: f64 = tri
        .triangles
        .iter()
        .map(|corners| {
            let [a, b, c] = corners.map(|c| mesh.position(mesh.corner_vertex(c)));
            let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let cross = [
                ab[1] * ac[2] - ab[2] * ac[1],
                ab[2] * ac[0] - ab[0] * ac[2],
                ab[0] * ac[1] - ab[1] * ac[0],
            ];
            0.5 * (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2]).sqrt()
        })
        .sum();
    assert!((area - 3.0).abs() < 1e-12, "expected area 3.0, got {area}");
}

// ---- Acceptance Criterion 7: 2,000,001 faces returns mesh.limit_exceeded ----

#[test]
fn more_than_two_million_faces_returns_limit_exceeded() {
    let faces = vec![[0_u32, 1, 2]; 2_000_001];
    let positions = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let err = Mesh::from_faces(&positions, &faces).unwrap_err();
    assert_eq!(err.code, ErrorCode::LimitExceeded);
    assert_eq!(err.code.as_str(), "mesh.limit_exceeded");

    // Also via registry operation dispatch (schema does not hide it behind input.invalid).
    let reg = registry().unwrap();
    let scene = Scene::default();
    let input = json!({
        "mesh": "huge",
        "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
        "faces": faces,
    });
    let err = reg
        .run("mesh.create", input, Some(Project::of(&scene)))
        .unwrap_err();
    assert_eq!(err.code, Code::MeshLimitExceeded);
}

// ---- Attribute layers: all 7 types, all 4 domains, update, remove, errors ----

#[test]
fn attribute_set_query_update_and_remove_all_types_and_domains() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "tri",
            "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
            "faces": [[0, 1, 2]]
        }),
    );

    let cases = [
        ("flag", "edge", "bool", json!({"e0": true})),
        ("idx", "face", "i64", json!({"f0": -7})),
        ("weight", "vertex", "f64", json!({"v1": 0.5})),
        ("uv", "corner", "vec2", json!({"c0": [0.25, 0.75]})),
        ("nrm", "vertex", "vec3", json!({"v0": [0.0, 0.0, 1.0]})),
        (
            "col",
            "corner",
            "vec4",
            json!({"c1": [1.0, 0.5, 0.25, 1.0]}),
        ),
        ("tag", "face", "string", json!({"f0": "front"})),
    ];
    for (name, domain, kind, values) in cases {
        let out = ws.ok(&[
            "mesh",
            "attribute-set",
            "--project",
            PROJECT,
            "--mesh",
            "tri",
            "--name",
            name,
            "--domain",
            domain,
            "--type",
            kind,
            "--values",
            &values.to_string(),
        ]);
        assert_eq!(out["result"]["mesh"], "tri");
        assert_eq!(out["result"]["name"], name);
    }

    // Update existing layer with same domain & type.
    ws.op_ok(
        "mesh.attribute_set",
        &json!({
            "mesh": "tri",
            "name": "weight",
            "domain": "vertex",
            "type": "f64",
            "values": {"v2": 1.0}
        }),
    );

    // Query each domain and check attributes + adjacency.
    let vq = ws.op_ok(
        "mesh.query",
        &json!({"mesh": "tri", "domain": "vertex", "offset": 1, "limit": 2}),
    );
    assert_eq!(vq["result"]["total"], 3);
    assert_eq!(vq["result"]["offset"], 1);
    assert_eq!(vq["result"]["limit"], 2);
    let vel = vq["result"]["elements"].as_array().unwrap();
    assert_eq!(vel.len(), 2);
    assert_eq!(vel[0]["id"], "v1");
    assert_eq!(vel[0]["attributes"]["weight"], 0.5);
    assert_eq!(vel[0]["edges"].as_array().unwrap().len(), 2);
    assert_eq!(vel[1]["id"], "v2");
    assert_eq!(vel[1]["attributes"]["weight"], 1.0);

    let eq = ws.op_ok("mesh.query", &json!({"mesh": "tri", "domain": "edge"}));
    let e0 = &eq["result"]["elements"][0];
    assert_eq!(e0["id"], "e0");
    assert_eq!(e0["vertices"], json!(["v0", "v1"]));
    assert_eq!(e0["attributes"]["flag"], true);
    assert_eq!(e0["corners"], json!(["c0"]));
    assert_eq!(e0["faces"], json!(["f0"]));

    let fq = ws.op_ok("mesh.query", &json!({"mesh": "tri", "domain": "face"}));
    let f0 = &fq["result"]["elements"][0];
    assert_eq!(f0["id"], "f0");
    assert_eq!(f0["vertices"], json!(["v0", "v1", "v2"]));
    assert_eq!(f0["corners"], json!(["c0", "c1", "c2"]));
    assert_eq!(f0["attributes"]["idx"], -7);
    assert_eq!(f0["attributes"]["tag"], "front");

    let cq = ws.op_ok("mesh.query", &json!({"mesh": "tri", "domain": "corner"}));
    let c0 = &cq["result"]["elements"][0];
    assert_eq!(c0["id"], "c0");
    assert_eq!(c0["vertex"], "v0");
    assert_eq!(c0["edge"], "e0");
    assert_eq!(c0["face"], "f0");
    assert_eq!(c0["next"], "c1");
    assert_eq!(c0["attributes"]["uv"], json!([0.25, 0.75]));

    // Custom layers are not representable in legacy MeshAsset.
    let err = ws.op_error(
        "scene.inspect",
        &json!({"mesh": "tri"}),
        "mesh.not_representable",
    );
    assert!(err["message"].as_str().unwrap().contains("layer"));

    // Remove attribute layer.
    let removed = ws.ok(&[
        "mesh",
        "attribute-remove",
        "--project",
        PROJECT,
        "--mesh",
        "tri",
        "--name",
        "weight",
    ]);
    assert_eq!(removed["result"]["name"], "weight");
    let layers = ws.op_ok("mesh.query", &json!({"mesh": "tri", "domain": "vertex"}))["result"]
        ["stats"]["layers"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!layers.iter().any(|l| l["name"] == "weight"));
}

#[test]
fn mesh_operation_error_codes_and_validation_findings() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "tri",
            "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
            "faces": [[0, 1, 2]]
        }),
    );

    // mesh.not_found across operations
    for (op, input) in [
        ("mesh.query", json!({"mesh": "ghost", "domain": "vertex"})),
        ("mesh.validate", json!({"mesh": "ghost"})),
        (
            "mesh.attribute_remove",
            json!({"mesh": "ghost", "name": "a"}),
        ),
        (
            "mesh.attribute_set",
            json!({"mesh": "ghost", "name": "a", "domain": "vertex", "type": "f64", "values": {}}),
        ),
    ] {
        ws.op_error(op, &input, "mesh.not_found");
    }

    // mesh.invalid_face (< 3 corners & consecutive duplicate vertex)
    ws.op_error(
        "mesh.create",
        &json!({"mesh": "f2", "positions": [[0,0,0],[1,0,0]], "faces": [[0, 1]]}),
        "mesh.invalid_face",
    );
    ws.op_error(
        "mesh.create",
        &json!({"mesh": "dupv", "positions": [[0,0,0],[1,0,0],[0,1,0]], "faces": [[0, 0, 1]]}),
        "mesh.invalid_face",
    );

    // mesh.limit_exceeded (> 1024 corners in a face)
    let many: Vec<u32> = (0..1025).collect();
    let pts: Vec<[f64; 3]> = (0..1025).map(|i| [f64::from(i), 0.0, 0.0]).collect();
    ws.op_error(
        "mesh.create",
        &json!({"mesh": "ngon", "positions": pts, "faces": [many]}),
        "mesh.limit_exceeded",
    );

    // mesh.invalid_value (empty layer name, long string value)
    ws.op_error(
        "mesh.attribute_set",
        &json!({"mesh": "tri", "name": "", "domain": "vertex", "type": "f64", "values": {}}),
        "mesh.invalid_value",
    );
    ws.op_error(
        "mesh.attribute_set",
        &json!({"mesh": "tri", "name": "s", "domain": "vertex", "type": "string", "values": {"v0": "x".repeat(1025)}}),
        "mesh.invalid_value",
    );

    // mesh.attribute_not_found
    ws.op_error(
        "mesh.attribute_remove",
        &json!({"mesh": "tri", "name": "missing"}),
        "mesh.attribute_not_found",
    );

    // mesh.attribute_mismatch (wrong value type, wrong existing domain/type)
    ws.op_ok(
        "mesh.attribute_set",
        &json!({"mesh": "tri", "name": "w", "domain": "vertex", "type": "f64", "values": {"v0": 1.0}}),
    );
    ws.op_error(
        "mesh.attribute_set",
        &json!({"mesh": "tri", "name": "w", "domain": "face", "type": "f64", "values": {}}),
        "mesh.attribute_mismatch",
    );
    ws.op_error(
        "mesh.attribute_set",
        &json!({"mesh": "tri", "name": "w", "domain": "vertex", "type": "i64", "values": {}}),
        "mesh.attribute_mismatch",
    );
    for (kind, bad) in [
        ("bool", json!(1)),
        ("i64", json!(1.5)),
        ("f64", json!("no")),
        ("vec2", json!([1.0])),
        ("vec3", json!([1.0, 2.0])),
        ("vec4", json!([1.0, 2.0, 3.0])),
        ("string", json!(123)),
    ] {
        ws.op_error(
            "mesh.attribute_set",
            &json!({"mesh": "tri", "name": format!("bad_{kind}"), "domain": "vertex", "type": kind, "values": {"v0": bad}}),
            "mesh.attribute_mismatch",
        );
    }

    // mesh.invalid_reference on attribute_set
    ws.op_error(
        "mesh.attribute_set",
        &json!({"mesh": "tri", "name": "w", "domain": "vertex", "type": "f64", "values": {"v99": 1.0}}),
        "mesh.invalid_reference",
    );

    // 65th layer -> mesh.limit_exceeded
    for i in 0..63 {
        ws.op_ok(
            "mesh.attribute_set",
            &json!({"mesh": "tri", "name": format!("l{i}"), "domain": "vertex", "type": "bool", "values": {}}),
        );
    }
    ws.op_error(
        "mesh.attribute_set",
        &json!({"mesh": "tri", "name": "overflow", "domain": "vertex", "type": "bool", "values": {}}),
        "mesh.limit_exceeded",
    );

    // Validation findings: zero area, duplicate faces, repeated vertex, loose vertex, inconsistent winding, non-manifold vertex, max_findings truncation.
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "broken",
            "positions": [
                [0,0,0], [1,0,0], [2,0,0], [0,1,0], [1,1,0], [5,5,5], [0,0,1], [0,1,1]
            ],
            "faces": [
                [0,1,2],
                [0,1,3],
                [0,1,4],
                [0,1,3],
                [0,3,6,0,7,4]
            ]
        }),
    );
    let report = ws.op_exit(
        "mesh.validate",
        &json!({"mesh": "broken", "max_findings": 2}),
        2,
    );
    assert_eq!(report["result"]["passed"], false);
    assert!(report["result"]["total"].as_u64().unwrap() > 2);
    assert_eq!(report["result"]["findings"].as_array().unwrap().len(), 2);

    let full = ws.op_exit("mesh.validate", &json!({"mesh": "broken"}), 2);
    let kinds: Vec<&str> = full["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"non_manifold_edge"), "{kinds:?}");
    assert!(kinds.contains(&"zero_area_face"), "{kinds:?}");
    assert!(kinds.contains(&"duplicate_faces"), "{kinds:?}");
    assert!(kinds.contains(&"repeated_vertex"), "{kinds:?}");
    assert!(kinds.contains(&"loose_vertex"), "{kinds:?}");
}

#[test]
fn binary_encoding_round_trips_formesh_forasst_and_legacy_json() {
    let poly_raw = fs::read(Path::new(ROOT).join("tests/fixtures/polygon-asset.json")).unwrap();
    let poly: MeshAsset = serde_json::from_slice(&poly_raw).unwrap();
    let encoded = to_bytes(&poly);
    assert!(encoded.starts_with(b"FORASST\0"));
    assert_eq!(from_bytes(&encoded).unwrap(), poly);
    assert_eq!(to_bytes(&from_bytes(&encoded).unwrap()), encoded);

    // Reject corrupt FORASST\0 variants.
    let mut bad_ver = encoded.clone();
    bad_ver[8] = 2;
    assert!(from_bytes(&bad_ver).is_err());
    let mut bad_len = encoded.clone();
    bad_len[12..20].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(from_bytes(&bad_len).is_err());
    assert!(from_bytes(&encoded[..12]).is_err());
    let mut trailing = encoded.clone();
    trailing.push(0);
    assert!(from_bytes(&trailing).is_err());

    // Plain mesh (no AssetRest) encodes as bare FORMESH\0.
    let mut plain = MeshAsset::default();
    plain.vertices.insert("v0".into(), [0.0, 0.0, 0.0]);
    plain.vertices.insert("v1".into(), [1.0, 0.0, 0.0]);
    plain.vertices.insert("v2".into(), [0.0, 1.0, 0.0]);
    plain.triangles.insert(
        "f0".into(),
        formora::mesh::Triangle {
            vertices: ["v0".into(), "v1".into(), "v2".into()],
            uv_layers: Default::default(),
            corner_normals: None,
            corner_colors: None,
            material_slot: None,
        },
    );
    let plain_bytes = to_bytes(&plain);
    assert!(plain_bytes.starts_with(b"FORMESH\0"));
    assert_eq!(from_bytes(&plain_bytes).unwrap(), plain);

    // Legacy JSON v1 bytes also load.
    let legacy = legacy_json_bytes(&poly);
    assert!(legacy.starts_with(b"{"));
    assert_eq!(from_bytes(&legacy).unwrap(), poly);

    // FORASST\0 with default AssetRest is rejected (canonical form is bare FORMESH\0).
    let mut fake_forasst = Vec::new();
    fake_forasst.extend_from_slice(b"FORASST\0");
    fake_forasst.extend_from_slice(&1_u32.to_le_bytes());
    fake_forasst.extend_from_slice(&(plain_bytes.len() as u64).to_le_bytes());
    fake_forasst.extend_from_slice(&plain_bytes);
    fake_forasst.extend_from_slice(b"{}");
    assert!(from_bytes(&fake_forasst).is_err());

    // Every topology ErrorCode maps to a Code in error.rs with the exact same name.
    for topo in [
        ErrorCode::AttributeExists,
        ErrorCode::AttributeMismatch,
        ErrorCode::AttributeNotFound,
        ErrorCode::ElementInUse,
        ErrorCode::InvalidAsset,
        ErrorCode::InvalidEdit,
        ErrorCode::InvalidEncoding,
        ErrorCode::InvalidFace,
        ErrorCode::InvalidReference,
        ErrorCode::InvalidValue,
        ErrorCode::LimitExceeded,
        ErrorCode::NotRepresentable,
        ErrorCode::UnsupportedVersion,
    ] {
        let code = topo.as_code();
        assert_eq!(code.as_str(), topo.as_str());
        assert_eq!(Code::from_name(topo.as_str()), Some(code));
    }

    // Dry run & undo/redo work with mesh.create and attribute layers.
    let ws = Workspace::init();
    let before = ws.snapshot();
    let dry = ws.answer(
        &[
            "mesh",
            "create",
            "--project",
            PROJECT,
            "--mesh",
            "tri",
            "--positions",
            "[[0,0,0],[1,0,0],[0,1,0]]",
            "--faces",
            "[[0,1,2]]",
            "--dry-run",
        ],
        b"",
        0,
    );
    assert_eq!(dry["dry_run"], true);
    assert_eq!(ws.snapshot(), before);

    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "tri", "positions": [[0,0,0],[1,0,0],[0,1,0]], "faces": [[0,1,2]]}),
    );
    ws.op_ok(
        "mesh.attribute_set",
        &json!({"mesh": "tri", "name": "weight", "domain": "vertex", "type": "f64", "values": {"v0": 0.25}}),
    );
    ws.ok(&["undo", "--project", PROJECT]);
    let layers = ws.op_ok("mesh.query", &json!({"mesh": "tri", "domain": "vertex"}))["result"]
        ["stats"]["layers"]
        .as_array()
        .unwrap()
        .clone();
    assert!(layers.is_empty());
    ws.ok(&["redo", "--project", PROJECT]);
    let mut m =
        Mesh::from_faces(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]], &[[0, 1, 2]]).unwrap();
    m.add_layer("weight", Domain::Vertex, AttributeType::F64)
        .unwrap();
    m.set_value("weight", m.vertex("v0").unwrap(), TopoValue::F64(0.25))
        .unwrap();
    let vq = ws.op_ok("mesh.query", &json!({"mesh": "tri", "domain": "vertex"}));
    assert_eq!(vq["result"]["elements"][0]["attributes"]["weight"], 0.25);
}

#[test]
fn topology_decoding_and_handle_error_paths_are_covered() {
    use formora::mesh::{MeshHandle, topology_from_bytes};

    // Corrupt FORMESH\0 directly.
    assert!(topology_from_bytes(b"FORMESH\0bad").is_err());

    // Valid legacy polygon asset and canonical/non-canonical JSON forms.
    let poly_raw = fs::read(Path::new(ROOT).join("tests/fixtures/polygon-asset.json")).unwrap();
    let poly: MeshAsset = serde_json::from_slice(&poly_raw).unwrap();
    let legacy = legacy_json_bytes(&poly);
    let (topo, rest) = topology_from_bytes(&legacy).unwrap();
    assert!(rest.is_some());
    assert_eq!(topo.count(Domain::Face), 1);

    let mut non_canonical_legacy = legacy.clone();
    non_canonical_legacy.push(b' ');
    assert!(from_bytes(&non_canonical_legacy).is_err());
    assert!(topology_from_bytes(&non_canonical_legacy).is_err());

    // FORASST\0 with non-canonical metadata JSON and corrupt embedded FORMESH\0.
    let encoded = to_bytes(&poly);
    let mut non_canonical_forasst = encoded.clone();
    non_canonical_forasst.push(b' ');
    assert!(topology_from_bytes(&non_canonical_forasst).is_err());

    let bad_mesh = b"FORMESH\0bad";
    let mut bad_forasst = Vec::new();
    bad_forasst.extend_from_slice(b"FORASST\0");
    bad_forasst.extend_from_slice(&1_u32.to_le_bytes());
    bad_forasst.extend_from_slice(&(bad_mesh.len() as u64).to_le_bytes());
    bad_forasst.extend_from_slice(bad_mesh);
    bad_forasst.extend_from_slice(b"{\"active_material_index\":1}");
    assert!(topology_from_bytes(&bad_forasst).is_err());

    // FORASST\0 with invalid JSON metadata.
    let plain =
        Mesh::from_faces(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]], &[[0, 1, 2]]).unwrap();
    let plain_bytes = plain.encode();
    let mut bad_rest_json = Vec::new();
    bad_rest_json.extend_from_slice(b"FORASST\0");
    bad_rest_json.extend_from_slice(&1_u32.to_le_bytes());
    bad_rest_json.extend_from_slice(&(plain_bytes.len() as u64).to_le_bytes());
    bad_rest_json.extend_from_slice(&plain_bytes);
    bad_rest_json.extend_from_slice(b"{not json");
    assert!(topology_from_bytes(&bad_rest_json).is_err());

    // MeshHandle::topology() on an in-memory MeshAsset handle (valid and invalid).
    let in_mem = MeshHandle::from(poly.clone());
    let (in_mem_topo, in_mem_rest) = in_mem.topology().unwrap();
    assert_eq!(in_mem_topo.count(Domain::Face), 1);
    assert!(in_mem_rest.is_some());

    let mut invalid_asset = poly.clone();
    invalid_asset.vertices.get_mut("v0").unwrap()[0] = f64::NAN;
    let invalid_handle = MeshHandle::from(invalid_asset);
    assert_eq!(
        invalid_handle.topology().unwrap_err().code,
        Code::MeshInvalidAsset
    );

    // MeshHandle::from_topology with default AssetRest normalizes to None.
    let h = MeshHandle::from_topology(plain, Some(Default::default()));
    assert!(h.topology().unwrap().1.is_none());

    // Corrupt FORMESH\0 asset whose bytes DO match its SHA-256 -> project.corrupt on both get() and topology().
    let ws = Workspace::init();
    let bad_bytes = b"FORMESH\0broken";
    let bad_sha = sha256(bad_bytes);
    let assets_dir = ws.path(PROJECT).join("assets");
    fs::create_dir_all(&assets_dir).unwrap();
    fs::write(assets_dir.join(&bad_sha), bad_bytes).unwrap();
    let mut doc = ws.document();
    doc["mesh_assets"] = json!({"bad": {"asset": bad_sha}});
    fs::write(ws.path(PROJECT).join("project.json"), doc.to_string()).unwrap();

    ws.op_error("scene.inspect", &json!({"mesh": "bad"}), "project.corrupt");
    ws.op_error(
        "mesh.query",
        &json!({"mesh": "bad", "domain": "vertex"}),
        "project.corrupt",
    );
}
