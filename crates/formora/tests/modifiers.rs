//! End-to-end acceptance tests for issue #140: non-destructive modifier stack.
use formora::mesh::topology::{Domain, Mesh};
use formora::scene::Scene;
use serde_json::{Value, json};
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const PROJECT: &str = "mod.formora";

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-modifiers-{}-{}",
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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_formora"));
        cmd.args(args)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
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
        let text = input.to_string();
        let doc = self.answer(
            &["ops", "run", op, "--project", PROJECT, "--input", &text],
            b"",
            0,
        );
        assert_eq!(doc["ok"], true, "{op}: {doc}");
        doc["result"].clone()
    }

    #[track_caller]
    fn op_err(&self, op: &str, input: &Value, expected_code: &str) -> Value {
        let text = input.to_string();
        let doc = self.answer(
            &["ops", "run", op, "--project", PROJECT, "--input", &text],
            b"",
            1,
        );
        assert_eq!(doc["ok"], false, "{op}: {doc}");
        assert_eq!(doc["error"]["code"], expected_code, "{op}: {doc}");
        doc["error"].clone()
    }

    fn load_scene(&self) -> Scene {
        let doc_path = self.path(PROJECT).join("project.json");
        let text = fs::read_to_string(doc_path).unwrap();
        let mut doc: Value = serde_json::from_str(&text).unwrap();
        doc["mesh_assets"] = json!({});
        doc["schema_version"] = json!(1);
        serde_json::from_value(doc).unwrap()
    }

    fn load_mesh(&self, mesh_id: &str) -> Mesh {
        let doc_path = self.path(PROJECT).join("project.json");
        let text = fs::read_to_string(doc_path).unwrap();
        let doc: Value = serde_json::from_str(&text).unwrap();
        let asset_hash = doc["mesh_assets"][mesh_id]["asset"]
            .as_str()
            .expect("mesh asset hash");
        let bytes = fs::read(self.path(PROJECT).join("assets").join(asset_hash)).unwrap();
        formora_core::mesh::topology_from_bytes(&bytes).unwrap().0
    }

    fn base_asset_hash(&self, mesh_id: &str) -> String {
        let doc_path = self.path(PROJECT).join("project.json");
        let text = fs::read_to_string(doc_path).unwrap();
        let doc: Value = serde_json::from_str(&text).unwrap();
        doc["mesh_assets"][mesh_id]["asset"]
            .as_str()
            .expect("mesh asset hash")
            .to_owned()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_cube(ws: &Workspace, id: &str, size: [f64; 3], translation: [f64; 3]) {
    ws.op_ok(
        "mesh.primitive_cube",
        &json!({"mesh": id, "size": size, "translation": translation}),
    );
}

/// Open half-cube covering x in [0, 1], y in [-1, 1], z in [-1, 1] (missing the x=0 face).
fn create_open_half_cube(ws: &Workspace, id: &str) {
    let positions = json!([
        [0.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [0.0, 1.0, -1.0],
        [0.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [0.0, 1.0, 1.0],
    ]);
    // 5 faces (omit x=0 cap). Outward CCW winding.
    let faces = json!([
        [1, 2, 6, 5], // +X
        [3, 2, 1, 0], // -Z
        [4, 5, 6, 7], // +Z
        [0, 1, 5, 4], // -Y
        [2, 3, 7, 6], // +Y
    ]);
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": id, "positions": positions, "faces": faces}),
    );
    ws.op_ok(
        "scene.create",
        &json!({"id": id, "kind": "mesh", "mesh": id}),
    );
}

/// Closed half-cube covering x in [0, 1], y in [-1, 1], z in [-1, 1].
fn create_closed_half_cube(ws: &Workspace, id: &str) {
    let positions = json!([
        [0.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [0.0, 1.0, -1.0],
        [0.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [0.0, 1.0, 1.0],
    ]);
    let faces = json!([
        [1, 2, 6, 5], // +X
        [0, 4, 7, 3], // -X (cap at x=0)
        [3, 2, 1, 0], // -Z
        [4, 5, 6, 7], // +Z
        [0, 1, 5, 4], // -Y
        [2, 3, 7, 6], // +Y
    ]);
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": id, "positions": positions, "faces": faces}),
    );
    ws.op_ok(
        "scene.create",
        &json!({"id": id, "kind": "mesh", "mesh": id}),
    );
}

fn hausdorff_sphere_error(mesh: &Mesh, radius: f64) -> f64 {
    let mut max_err = 0.0_f64;
    for v in mesh.vertices() {
        let p = mesh.position(v);
        let r = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        max_err = max_err.max((r - radius).abs());
    }
    max_err
}

fn approx_eq(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

// ---- AC 1: Catmull-Clark subdivision ----

#[test]
fn ac1_cube_subdivision_level_1_exact_5_9() {
    let ws = Workspace::init();
    create_cube(&ws, "cube", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    let base_hash = ws.base_asset_hash("cube");

    let added = ws.op_ok(
        "modifier.add",
        &json!({"entity": "cube", "type": "subdivision", "params": {"levels": 1}}),
    );
    assert_eq!(added["modifier"], "m1");

    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "cube"}));
    assert_eq!(eval["vertices"], 26);
    assert_eq!(eval["faces"], 24);
    assert_eq!(eval["non_manifold_edges"], 0);
    // Base mesh asset must remain untouched.
    assert_eq!(ws.base_asset_hash("cube"), base_hash);

    // Apply and verify exact original corner positions |coord| == 5/9 within 1e-12.
    ws.op_ok("modifier.apply", &json!({"entity": "cube"}));
    let mesh = ws.load_mesh("cube");
    assert_eq!(mesh.count(Domain::Vertex), 26);
    assert_eq!(mesh.count(Domain::Face), 24);

    let expected = 5.0_f64 / 9.0_f64;
    let corners: Vec<_> = mesh.vertices().take(8).map(|v| mesh.position(v)).collect();
    for p in corners {
        for axis in 0..3 {
            assert!(
                approx_eq(p[axis].abs(), expected, 1e-12),
                "expected |coord|={expected}, got {p:?}"
            );
        }
    }
}

#[test]
fn subdivision_edge_crease_and_boundary_rules() {
    let ws = Workspace::init();
    create_cube(&ws, "cube", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    // Set crease = 1.0 on all edges so subdivided cube keeps sharp corners at |coord| = 1.0.
    let base = ws.load_mesh("cube");
    let mut values = serde_json::Map::new();
    for e in base.edges() {
        values.insert(base.id(e), json!(1.0));
    }
    ws.op_ok(
        "mesh.attribute_set",
        &json!({
            "mesh": "cube",
            "name": "crease",
            "domain": "edge",
            "type": "f64",
            "values": values
        }),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "cube", "type": "subdivision", "params": {"levels": 1}}),
    );
    ws.op_ok("modifier.apply", &json!({"entity": "cube"}));
    let mesh = ws.load_mesh("cube");
    for v in mesh.vertices().take(8) {
        let p = mesh.position(v);
        for axis in 0..3 {
            assert!(approx_eq(p[axis].abs(), 1.0, 1e-12), "sharp corner {p:?}");
        }
    }
}

// ---- AC 2: Mirror ----

#[test]
fn ac2_mirror_open_half_cube_matches_full_cube() {
    let ws = Workspace::init();
    create_open_half_cube(&ws, "half");

    ws.op_ok(
        "modifier.add",
        &json!({"entity": "half", "type": "mirror", "params": {"axes": [true, false, false]}}),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "half"}));
    // Half-cube (8 verts, 4 on x=0 seam) mirrored & welded matches the symmetric full cube:
    // V = 2 * 8 - 4 = 12, F = 10, E = 20, Euler = 2, 0 non-manifold edges.
    assert_eq!(eval["vertices"], 12);
    assert_eq!(eval["faces"], 10);
    assert_eq!(eval["euler_characteristic"], 2);
    assert_eq!(eval["non_manifold_edges"], 0);
    // Full cube [-1,1]^3 has volume 8.0 (2 * half volume 4.0).
    let vol = eval["volume"].as_f64().expect("closed volume");
    assert!(approx_eq(vol, 8.0, 1e-9), "volume={vol}");
}

#[test]
fn ac2_mirror_closed_half_cube_doubles_volume_without_internal_face() {
    let ws = Workspace::init();
    create_closed_half_cube(&ws, "half_closed");
    let base_eval = ws.op_ok(
        "modifier.evaluate",
        &json!({"entity": "half_closed", "source": "base"}),
    );
    let half_vol = base_eval["volume"].as_f64().expect("half volume");
    assert!(approx_eq(half_vol, 4.0, 1e-9));

    ws.op_ok(
        "modifier.add",
        &json!({"entity": "half_closed", "type": "mirror", "params": {"axes": [true, false, false]}}),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "half_closed"}));
    assert_eq!(eval["vertices"], 12);
    assert_eq!(eval["faces"], 10);
    assert_eq!(eval["euler_characteristic"], 2);
    assert_eq!(eval["non_manifold_edges"], 0);
    let vol = eval["volume"].as_f64().expect("full volume");
    assert!(approx_eq(vol, 2.0 * half_vol, 1e-9), "volume={vol}");
}

// ---- AC 3: Array ----

#[test]
fn ac3_array_count_5_offset_2_bounds_x_9() {
    let ws = Workspace::init();
    create_cube(&ws, "box", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.op_ok(
        "modifier.add",
        &json!({
            "entity": "box",
            "type": "array",
            "params": {"count": 5, "offset": [2.0, 0.0, 0.0]}
        }),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "box"}));
    let size_x = eval["bounds"]["size"][0].as_f64().unwrap();
    assert!(approx_eq(size_x, 9.0, 1e-12), "size_x={size_x}");
    assert_eq!(eval["vertices"], 40);
    assert_eq!(eval["faces"], 30);

    // Evaluator integration: measure.bounds sees the evaluated array by default.
    let measured = ws.op_ok("measure.bounds", &json!({"ids": ["box"]}));
    let measured_x = measured["size"][0].as_f64().unwrap();
    assert!(approx_eq(measured_x, 9.0, 1e-12), "measured_x={measured_x}");
}

// ---- AC 4: Solidify ----

#[test]
fn ac4_solidify_unit_plane_volume_and_euler() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "plane", "size": [1.0, 1.0]}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "plane", "type": "solidify", "params": {"thickness": 0.1}}),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "plane"}));
    let vol = eval["volume"].as_f64().expect("solid volume");
    assert!(approx_eq(vol, 0.1, 1e-9), "volume={vol}");
    assert_eq!(eval["euler_characteristic"], 2);
    assert_eq!(eval["non_manifold_edges"], 0);
}

// ---- AC 5: Decimate ----

#[test]
fn ac5_decimate_icosphere_ratio_025() {
    let ws = Workspace::init();
    // level 5 -> 20 * 4^4 = 5120 faces, radius 1.0.
    ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "ico", "radius": 1.0, "level": 5}),
    );
    let base_eval = ws.op_ok(
        "modifier.evaluate",
        &json!({"entity": "ico", "source": "base"}),
    );
    assert_eq!(base_eval["faces"], 5120);

    ws.op_ok(
        "modifier.add",
        &json!({"entity": "ico", "type": "decimate", "params": {"ratio": 0.25}}),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "ico"}));
    let faces = eval["faces"].as_u64().unwrap() as f64;
    let face_err = (faces - 1280.0).abs() / 1280.0;
    assert!(face_err <= 0.02, "faces={faces}, err={face_err}");

    ws.op_ok("modifier.apply", &json!({"entity": "ico"}));
    let mesh = ws.load_mesh("ico");
    let h_err = hausdorff_sphere_error(&mesh, 1.0);
    assert!(h_err < 0.03, "hausdorff_err={h_err}");
}

// ---- AC 6: Voxel Remesh ----

#[test]
fn ac6_remesh_unit_sphere_voxel_005() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "sphere", "radius": 1.0, "level": 4}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "sphere", "type": "remesh", "params": {"voxel_size": 0.05}}),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "sphere"}));
    let expected = 4.0 * std::f64::consts::PI / 3.0;
    let vol = eval["volume"].as_f64().expect("closed volume");
    let rel_err = (vol - expected).abs() / expected;
    assert!(
        rel_err < 0.03,
        "vol={vol}, expected={expected}, rel_err={rel_err}"
    );
    assert_eq!(eval["non_manifold_edges"], 0);
}

// ---- AC 7: Cycle detection ----

#[test]
fn ac7_shrinkwrap_cycle_returns_modifier_cycle() {
    let ws = Workspace::init();
    create_cube(&ws, "a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    create_cube(&ws, "b", [1.0, 1.0, 1.0], [2.0, 0.0, 0.0]);

    ws.op_ok(
        "modifier.add",
        &json!({"entity": "a", "type": "shrinkwrap", "params": {"target": "b"}}),
    );
    ws.op_err(
        "modifier.add",
        &json!({"entity": "b", "type": "shrinkwrap", "params": {"target": "a"}}),
        "modifier.cycle",
    );
}

#[test]
fn boolean_self_and_mutual_cycle_returns_modifier_cycle() {
    let ws = Workspace::init();
    create_cube(&ws, "a", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    create_cube(&ws, "b", [1.0, 1.0, 1.0], [0.5, 0.0, 0.0]);

    ws.op_err(
        "modifier.add",
        &json!({"entity": "a", "type": "boolean", "params": {"target": "a", "operation": "union"}}),
        "modifier.cycle",
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "a", "type": "boolean", "params": {"target": "b", "operation": "difference"}}),
    );
    ws.op_err(
        "modifier.add",
        &json!({"entity": "b", "type": "shrinkwrap", "params": {"target": "a"}}),
        "modifier.cycle",
    );
}

// ---- AC 8: Non-destructive & deterministic hash ----

#[test]
fn ac8_modify_param_and_revert_keeps_hash_and_base_asset() {
    let ws = Workspace::init();
    create_cube(&ws, "cube", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    let base_hash = ws.base_asset_hash("cube");

    ws.op_ok(
        "modifier.add",
        &json!({"entity": "cube", "type": "subdivision", "params": {"levels": 1}}),
    );
    let eval1 = ws.op_ok("modifier.evaluate", &json!({"entity": "cube"}));
    let hash1 = eval1["content_hash"].as_str().unwrap().to_owned();

    ws.op_ok(
        "modifier.set",
        &json!({"entity": "cube", "modifier": "m1", "params": {"levels": 2}}),
    );
    let eval2 = ws.op_ok("modifier.evaluate", &json!({"entity": "cube"}));
    assert_ne!(eval2["content_hash"].as_str().unwrap(), hash1);
    assert_eq!(eval2["faces"], 96);

    ws.op_ok(
        "modifier.set",
        &json!({"entity": "cube", "modifier": "m1", "params": {"levels": 1}}),
    );
    let eval3 = ws.op_ok("modifier.evaluate", &json!({"entity": "cube"}));
    assert_eq!(eval3["content_hash"].as_str().unwrap(), hash1);
    assert_eq!(ws.base_asset_hash("cube"), base_hash);
}

// ---- Remaining operations & modifier types ----

#[test]
fn modifier_move_remove_enable_and_apply_through() {
    let ws = Workspace::init();
    create_cube(&ws, "cube", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);

    ws.op_ok(
        "modifier.add",
        &json!({"entity": "cube", "id": "sub", "type": "subdivision", "params": {"levels": 1}}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "cube", "id": "tri", "type": "triangulate", "params": {}}),
    );
    // Move tri before sub -> triangulate (12 tris) then subdivide (36 quads).
    ws.op_ok(
        "modifier.move",
        &json!({"entity": "cube", "modifier": "tri", "index": 0}),
    );
    let eval_reordered = ws.op_ok("modifier.evaluate", &json!({"entity": "cube"}));
    assert_eq!(eval_reordered["faces"], 36);

    // Disable tri -> only sub runs (24 quads).
    ws.op_ok(
        "modifier.set",
        &json!({"entity": "cube", "modifier": "tri", "enabled": false}),
    );
    let eval_disabled = ws.op_ok("modifier.evaluate", &json!({"entity": "cube"}));
    assert_eq!(eval_disabled["faces"], 24);

    // Re-enable tri, then apply only through tri (base becomes 12 triangles; sub stays in stack).
    ws.op_ok(
        "modifier.set",
        &json!({"entity": "cube", "modifier": "tri", "enabled": true}),
    );
    ws.op_ok(
        "modifier.apply",
        &json!({"entity": "cube", "through": "tri"}),
    );
    let base_after = ws.load_mesh("cube");
    assert_eq!(base_after.count(Domain::Face), 12);
    let scene = ws.load_scene();
    assert_eq!(scene.modifiers["cube"].len(), 1);
    assert_eq!(scene.modifiers["cube"][0].id, "sub");

    // Remove remaining modifier.
    ws.op_ok(
        "modifier.remove",
        &json!({"entity": "cube", "modifier": "sub"}),
    );
    let scene_empty = ws.load_scene();
    assert!(!scene_empty.modifiers.contains_key("cube"));
}

#[test]
fn displace_constant_attribute_and_seeded_noise() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_plane",
        &json!({"mesh": "p", "size": [2.0, 2.0], "cuts": [2, 2]}),
    );
    // Constant displace along +Z by 0.5.
    ws.op_ok(
        "modifier.add",
        &json!({
            "entity": "p",
            "id": "d",
            "type": "displace",
            "params": {"mode": "constant", "strength": 0.5, "midlevel": 0.0, "direction": "z"}
        }),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "p"}));
    assert!(approx_eq(
        eval["bounds"]["min"][2].as_f64().unwrap(),
        0.5,
        1e-12
    ));

    // Seeded noise determinism.
    ws.op_ok(
        "modifier.set",
        &json!({
            "entity": "p",
            "modifier": "d",
            "params": {"mode": "noise", "strength": 0.25, "seed": 42, "frequency": 1.5}
        }),
    );
    let h1 = ws.op_ok("modifier.evaluate", &json!({"entity": "p"}))["content_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    let h2 = ws.op_ok("modifier.evaluate", &json!({"entity": "p"}))["content_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(h1, h2);

    // Different seed changes hash.
    ws.op_ok(
        "modifier.set",
        &json!({"entity": "p", "modifier": "d", "params": {"seed": 99}}),
    );
    let h3 = ws.op_ok("modifier.evaluate", &json!({"entity": "p"}))["content_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(h1, h3);

    // Attribute mode displaces by vertex layer.
    let base = ws.load_mesh("p");
    let first_v = base.id(base.vertices().next().unwrap());
    ws.op_ok(
        "mesh.attribute_set",
        &json!({
            "mesh": "p",
            "name": "height",
            "domain": "vertex",
            "type": "f64",
            "values": { first_v: 2.0 }
        }),
    );
    ws.op_ok(
        "modifier.set",
        &json!({
            "entity": "p",
            "modifier": "d",
            "params": {"mode": "attribute", "attribute": "height", "strength": 0.5, "midlevel": 0.0, "direction": "z"}
        }),
    );
    let eval_attr = ws.op_ok("modifier.evaluate", &json!({"entity": "p"}));
    assert!(approx_eq(
        eval_attr["bounds"]["max"][2].as_f64().unwrap(),
        1.0,
        1e-12
    ));
}

#[test]
fn shrinkwrap_boolean_and_weld_modifiers() {
    let ws = Workspace::init();
    create_cube(&ws, "body", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    create_cube(&ws, "cutter", [1.0, 1.0, 1.0], [1.0, 0.0, 0.0]);

    // Boolean difference modifier.
    ws.op_ok(
        "modifier.add",
        &json!({
            "entity": "body",
            "type": "boolean",
            "params": {"target": "cutter", "operation": "difference"}
        }),
    );
    let eval_bool = ws.op_ok("modifier.evaluate", &json!({"entity": "body"}));
    let vol = eval_bool["volume"].as_f64().unwrap();
    // 2^3 - (0.5 * 1.0 * 1.0) = 8.0 - 0.5 = 7.5
    assert!(approx_eq(vol, 7.5, 1e-6), "vol={vol}");

    // Weld modifier merges near-duplicate vertices.
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "dup",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1e-6, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]],
            "faces": [[0, 1, 2], [3, 5, 4]]
        }),
    );
    ws.op_ok(
        "scene.create",
        &json!({"id": "dup", "kind": "mesh", "mesh": "dup"}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "dup", "type": "weld", "params": {"distance": 1e-4}}),
    );
    let eval_weld = ws.op_ok("modifier.evaluate", &json!({"entity": "dup"}));
    assert_eq!(eval_weld["vertices"], 4);

    // Shrinkwrap nearest_vertex snaps inner cube vertices onto outer cube surface.
    create_cube(&ws, "inner", [0.5, 0.5, 0.5], [0.0, 0.0, 0.0]);
    create_cube(&ws, "outer", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    ws.op_ok(
        "modifier.add",
        &json!({
            "entity": "inner",
            "type": "shrinkwrap",
            "params": {"target": "outer", "mode": "nearest_vertex"}
        }),
    );
    let eval_sw = ws.op_ok("modifier.evaluate", &json!({"entity": "inner"}));
    assert!(approx_eq(
        eval_sw["bounds"]["size"][0].as_f64().unwrap(),
        2.0,
        1e-9
    ));
}

// ---- Limits & errors ----

#[test]
fn modifier_limits_and_error_codes() {
    let ws = Workspace::init();
    create_cube(&ws, "cube", [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    ws.op_ok("scene.create", &json!({"id": "empty", "kind": "empty"}));

    // Non-mesh entity -> modifier.invalid_type.
    ws.op_err(
        "modifier.add",
        &json!({"entity": "empty", "type": "triangulate"}),
        "modifier.invalid_type",
    );
    // Missing entity -> entity.not_found.
    ws.op_err(
        "modifier.add",
        &json!({"entity": "nope", "type": "triangulate"}),
        "entity.not_found",
    );
    // Unknown modifier -> modifier.not_found.
    ws.op_err(
        "modifier.remove",
        &json!({"entity": "cube", "modifier": "missing"}),
        "modifier.not_found",
    );
    // Missing target entity -> modifier.target_not_found.
    ws.op_err(
        "modifier.add",
        &json!({"entity": "cube", "type": "shrinkwrap", "params": {"target": "ghost"}}),
        "modifier.target_not_found",
    );
    // Invalid parameter -> modifier.invalid_parameter.
    ws.op_err(
        "modifier.add",
        &json!({"entity": "cube", "type": "subdivision", "params": {"levels": 7}}),
        "modifier.invalid_parameter",
    );
    ws.op_err(
        "modifier.add",
        &json!({"entity": "cube", "type": "subdivision", "params": {"bogus": 1}}),
        "modifier.invalid_parameter",
    );

    // Duplicate modifier ID -> modifier.exists.
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "cube", "id": "dup_id", "type": "triangulate"}),
    );
    ws.op_err(
        "modifier.add",
        &json!({"entity": "cube", "id": "dup_id", "type": "triangulate"}),
        "modifier.exists",
    );

    // Array resulting in > 4,000,000 faces -> modifier.limit_exceeded without allocating.
    ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "big", "radius": 1.0, "level": 5}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "big", "type": "array", "params": {"count": 1000}}),
    );
    ws.op_err(
        "modifier.evaluate",
        &json!({"entity": "big"}),
        "modifier.limit_exceeded",
    );

    // Max 32 modifiers per entity -> 33rd fails with modifier.limit_exceeded.
    for i in 1..32 {
        ws.op_ok(
            "modifier.add",
            &json!({"entity": "cube", "id": format!("k{i}"), "type": "triangulate"}),
        );
    }
    ws.op_err(
        "modifier.add",
        &json!({"entity": "cube", "id": "k32", "type": "triangulate"}),
        "modifier.limit_exceeded",
    );
}

// ---- Review #90 regression tests ----

#[test]
fn review_weld_and_displace_large_coords_no_overflow_panic() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.create",
        &json!({
            "mesh": "huge",
            "positions": [
                [1.0e18, 0.0, 0.0],
                [1.0e18 + 1000.0, 0.0, 0.0],
                [1.0e18, 1000.0, 0.0]
            ],
            "faces": [[0, 1, 2]]
        }),
    );
    ws.op_ok(
        "scene.create",
        &json!({"id": "huge", "kind": "mesh", "mesh": "huge"}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "huge", "type": "weld", "params": {"distance": 1.0e-5}}),
    );
    let eval_w = ws.op_ok("modifier.evaluate", &json!({"entity": "huge"}));
    assert_eq!(eval_w["vertices"], 3);

    ws.op_ok(
        "modifier.add",
        &json!({
            "entity": "huge",
            "type": "displace",
            "params": {"mode": "noise", "strength": 1.0, "frequency": 1.0e20, "seed": 7}
        }),
    );
    let eval_d = ws.op_ok("modifier.evaluate", &json!({"entity": "huge"}));
    assert_eq!(eval_d["vertices"], 3);
    let min_z = eval_d["bounds"]["min"][2].as_f64().unwrap();
    assert!(min_z.is_finite(), "min_z must be finite, got {min_z}");
}

#[test]
fn review_apply_preserves_shared_asset_and_long_primitive_id() {
    let ws = Workspace::init();
    create_cube(&ws, "shared", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    ws.op_ok(
        "scene.create",
        &json!({"id": "other", "kind": "mesh", "mesh": "shared"}),
    );
    let shared_hash_before = ws.base_asset_hash("shared");

    ws.op_ok(
        "modifier.add",
        &json!({"entity": "shared", "type": "subdivision", "params": {"levels": 1}}),
    );
    let applied = ws.op_ok("modifier.apply", &json!({"entity": "shared"}));
    let new_mesh_id = applied["mesh"].as_str().unwrap().to_owned();
    assert_ne!(
        new_mesh_id, "shared",
        "apply must not overwrite shared mesh asset"
    );
    assert_eq!(ws.base_asset_hash("shared"), shared_hash_before);
    assert_eq!(ws.load_mesh("shared").count(Domain::Vertex), 8);
    assert_eq!(ws.load_mesh(&new_mesh_id).count(Domain::Vertex), 26);

    // Long primitive entity ID (126 bytes) must get a valid <= 128-byte unique mesh ID on apply.
    let long_id = "p".repeat(126);
    ws.op_ok(
        "scene.create",
        &json!({"id": long_id, "kind": "cube", "size": [1.0, 1.0, 1.0]}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": long_id, "type": "subdivision", "params": {"levels": 1}}),
    );
    let applied_long = ws.op_ok("modifier.apply", &json!({"entity": long_id}));
    let long_mesh = applied_long["mesh"].as_str().unwrap();
    assert!(
        long_mesh.len() <= 128,
        "mesh id too long: {}",
        long_mesh.len()
    );
    assert_eq!(ws.load_mesh(long_mesh).count(Domain::Vertex), 26);
}

#[test]
fn review_unrelated_failing_entity_does_not_block_evaluate_or_apply() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "aaa_bad", "radius": 1.0, "level": 5}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "aaa_bad", "type": "array", "params": {"count": 1000}}),
    );
    create_cube(&ws, "zzz_good", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "zzz_good", "type": "subdivision", "params": {"levels": 1}}),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "zzz_good"}));
    assert_eq!(eval["vertices"], 26);
    let applied = ws.op_ok("modifier.apply", &json!({"entity": "zzz_good"}));
    assert_eq!(applied["applied"], 1);
}

#[test]
fn review_shrinkwrap_cache_key_includes_world_scale() {
    let ws = Workspace::init();
    ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "sw_a", "radius": 1.0, "level": 2}),
    );
    ws.op_ok(
        "mesh.primitive_ico_sphere",
        &json!({"mesh": "sw_b", "radius": 1.0, "level": 2}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({
            "entity": "sw_a",
            "type": "shrinkwrap",
            "params": {"target": "sw_b", "mode": "nearest_surface", "offset": 0.5}
        }),
    );
    // At scale 1.0, world radius 1.0 + offset 0.5 -> local radius ~1.5 (size ~3.0).
    let eval1 = ws.op_ok("modifier.evaluate", &json!({"entity": "sw_a"}));
    let size1 = eval1["bounds"]["size"][0].as_f64().unwrap();
    assert!(size1 > 2.7, "size1={size1}");

    // Uniformly scale BOTH entities by 2.0 so relative matrix stays identity!
    ws.op_ok(
        "scene.set_transform",
        &json!({"id": "sw_a", "scale": [2.0, 2.0, 2.0]}),
    );
    ws.op_ok(
        "scene.set_transform",
        &json!({"id": "sw_b", "scale": [2.0, 2.0, 2.0]}),
    );
    // At scale 2.0, world radius 2.0 + offset 0.5 = 2.5 -> local radius ~1.25 (size ~2.5).
    // Stale cache would return size1 (~3.0) instead of ~2.5!
    let eval2 = ws.op_ok("modifier.evaluate", &json!({"entity": "sw_a"}));
    let size2 = eval2["bounds"]["size"][0].as_f64().unwrap();
    assert!((size2 - size1).abs() > 0.3, "size1={size1}, size2={size2}");
}

#[test]
fn review_mirror_clip_clamps_near_plane_vertices() {
    let ws = Workspace::init();
    // Seam vertices slightly off x=0 (at x=0.002).
    let positions = json!([
        [0.002, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [0.002, 1.0, -1.0],
        [0.002, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [0.002, 1.0, 1.0],
    ]);
    let faces = json!([
        [1, 2, 6, 5],
        [3, 2, 1, 0],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
    ]);
    ws.op_ok(
        "mesh.create",
        &json!({"mesh": "clip_half", "positions": positions, "faces": faces}),
    );
    ws.op_ok(
        "scene.create",
        &json!({"id": "clip_half", "kind": "mesh", "mesh": "clip_half"}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({
            "entity": "clip_half",
            "type": "mirror",
            "params": {"axes": [true, false, false], "merge_threshold": 0.01, "clip": true}
        }),
    );
    ws.op_ok("modifier.apply", &json!({"entity": "clip_half"}));
    let mesh = ws.load_mesh("clip_half");
    assert_eq!(mesh.count(Domain::Vertex), 12);
    // Seam vertices must be clamped strictly to x = 0.0.
    let mut seam_count = 0usize;
    for v in mesh.vertices() {
        let p = mesh.position(v);
        if p[0].abs() < 0.1 {
            assert!(
                p[0].abs() <= 1e-12,
                "expected clipped seam vertex at x=0, got {p:?}"
            );
            seam_count += 1;
        }
    }
    assert_eq!(seam_count, 4);
}

#[test]
fn review_triangulate_preserves_attributes() {
    let ws = Workspace::init();
    create_cube(&ws, "attr_cube", [2.0, 2.0, 2.0], [0.0, 0.0, 0.0]);
    let base = ws.load_mesh("attr_cube");
    let v0 = base.id(base.vertices().next().unwrap());
    let f0 = base.id(base.faces().next().unwrap());
    ws.op_ok(
        "mesh.attribute_set",
        &json!({
            "mesh": "attr_cube",
            "name": "height",
            "domain": "vertex",
            "type": "f64",
            "values": { v0: 2.0 }
        }),
    );
    ws.op_ok(
        "mesh.attribute_set",
        &json!({
            "mesh": "attr_cube",
            "name": "tag",
            "domain": "face",
            "type": "f64",
            "values": { f0: 7.0 }
        }),
    );
    ws.op_ok(
        "modifier.add",
        &json!({"entity": "attr_cube", "type": "triangulate"}),
    );
    ws.op_ok(
        "modifier.add",
        &json!({
            "entity": "attr_cube",
            "type": "displace",
            "params": {"mode": "attribute", "attribute": "height", "strength": 0.5, "direction": "z"}
        }),
    );
    let eval = ws.op_ok("modifier.evaluate", &json!({"entity": "attr_cube"}));
    assert_eq!(eval["faces"], 12);
    // Apply only triangulate and check vertex & face layers survived.
    ws.op_ok(
        "modifier.apply",
        &json!({"entity": "attr_cube", "through": "m1"}),
    );
    let tri_mesh = ws.load_mesh("attr_cube");
    let layer_names: Vec<String> = tri_mesh.layers().into_iter().map(|l| l.name).collect();
    assert!(
        layer_names.contains(&"height".to_owned()),
        "{layer_names:?}"
    );
    assert!(layer_names.contains(&"tag".to_owned()), "{layer_names:?}");
}
