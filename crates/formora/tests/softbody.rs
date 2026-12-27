//! End-to-end CLI tests covering all 5 acceptance criteria of #173 (`0.5-08`: soft body),
//! plus validation, limits, checkpoint resume, staleness, and `EvaluatedScene` render smoke.
use formora::mesh::{MeshAsset, Triangle};
use formora::project::AssetId;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-softbody-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ws = Self(dir);
        let init = ws.run(&["project", "init", "--project", "scene.formora"]);
        assert_eq!(init.0, 0, "project init failed: {}", init.1);
        ws
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run formora");
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
        let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json (exit {code}): {e}\nstdout: {stdout}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, json)
    }

    fn op(&self, name: &str, input: Value) -> (i32, Value) {
        let input_str = serde_json::to_string(&input).unwrap();
        self.run(&[
            "ops",
            "run",
            name,
            "--project",
            "scene.formora",
            "--input",
            &input_str,
        ])
    }

    fn ok(&self, name: &str, input: Value) -> Value {
        let (code, body) = self.op(name, input);
        assert_eq!(code, 0, "{name} failed (exit {code}): {body}");
        assert_eq!(body["ok"], true, "{name} not ok: {body}");
        body
    }

    fn project_json(&self) -> Value {
        let path = self.0.join("scene.formora/project.json");
        serde_json::from_slice(&fs::read(path).expect("read project.json"))
            .expect("parse project.json")
    }

    fn write_project_json(&self, doc: &Value) {
        let path = self.0.join("scene.formora/project.json");
        let bytes = serde_json::to_vec_pretty(doc).expect("serialize project.json");
        fs::write(path, bytes).expect("write project.json");
    }

    fn revision(&self) -> u64 {
        self.project_json()["revision"].as_u64().unwrap()
    }

    fn add_mesh_entity(
        &self,
        entity_id: &str,
        mesh_id: &str,
        asset: MeshAsset,
        translation: [f64; 3],
    ) -> String {
        let mesh_bytes = formora::mesh::to_bytes(&asset);
        let hash = AssetId::of(&mesh_bytes).to_string();
        let asset_dir = self.0.join("scene.formora/assets");
        fs::create_dir_all(&asset_dir).expect("create assets dir");
        fs::write(asset_dir.join(&hash), &mesh_bytes).expect("write mesh asset");

        let mut doc = self.project_json();
        if !doc.get("mesh_assets").is_some_and(Value::is_object) {
            doc["mesh_assets"] = json!({});
        }
        doc["mesh_assets"][mesh_id] = json!({ "asset": hash });
        doc["entities"][entity_id] = json!({
            "name": entity_id,
            "parent": null,
            "transform": {
                "translation": translation,
                "rotation": [0.0, 0.0, 0.0, 1.0],
                "scale": [1.0, 1.0, 1.0]
            },
            "content": {
                "kind": "mesh",
                "geometry": { "kind": "asset", "id": mesh_id },
                "material": null
            }
        });
        doc["revision"] = json!(doc["revision"].as_u64().unwrap_or(0) + 1);
        self.write_project_json(&doc);
        hash
    }

    fn add_ground_plane(&self, id: &str) {
        self.ok(
            "scene.create",
            json!({"id": id, "kind": "cube", "translation": [0.0, 0.0, -0.5], "scale": [20.0, 20.0, 1.0]}),
        );
        self.ok("physics.body_set", json!({"entity": id, "kind": "static"}));
        self.ok(
            "physics.collider_set",
            json!({"entity": id, "shape": {"type": "box", "half_extents": [10.0, 10.0, 0.5]}}),
        );
    }

    fn frame_positions(&self, cache: &str, entity: &str, frame: u32) -> Vec<[f64; 3]> {
        let doc = self.project_json();
        let hash = doc["sim_caches"][cache]["frames"][frame.to_string()]["vertex_positions"]
            .as_str()
            .unwrap_or_else(|| panic!("missing vertex_positions hash for frame {frame}"));
        let bytes = fs::read(self.0.join("scene.formora/assets").join(hash))
            .expect("read vertex_positions asset");
        assert!(
            bytes.len() >= 56 && &bytes[0..4] == b"FSMC",
            "bad FSMC header"
        );
        let kind = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        assert_eq!(kind, 2, "expected vertex_positions kind=2");
        let payload = &bytes[56..];
        let mut pos = 0usize;
        let read_u32 = |pos: &mut usize| {
            let v = u32::from_le_bytes([
                payload[*pos],
                payload[*pos + 1],
                payload[*pos + 2],
                payload[*pos + 3],
            ]);
            *pos += 4;
            v
        };
        let read_f64 = |pos: &mut usize| {
            let mut b = [0u8; 8];
            b.copy_from_slice(&payload[*pos..*pos + 8]);
            *pos += 8;
            f64::from_le_bytes(b)
        };
        let count = read_u32(&mut pos) as usize;
        for _ in 0..count {
            let id_len = read_u32(&mut pos) as usize;
            let id = std::str::from_utf8(&payload[pos..pos + id_len]).unwrap();
            pos += id_len;
            let vc = read_u32(&mut pos) as usize;
            let mut verts = Vec::with_capacity(vc);
            for _ in 0..vc {
                verts.push([read_f64(&mut pos), read_f64(&mut pos), read_f64(&mut pos)]);
            }
            if id == entity {
                return verts;
            }
        }
        panic!("entity {entity} not found in frame {frame} vertex_positions");
    }

    fn frame_vp_hash(&self, cache: &str, frame: u32) -> String {
        let doc = self.project_json();
        doc["sim_caches"][cache]["frames"][frame.to_string()]["vertex_positions"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tri(a: &str, b: &str, c: &str) -> Triangle {
    Triangle {
        vertices: [a.into(), b.into(), c.into()],
        uv_layers: BTreeMap::new(),
        corner_normals: None,
        corner_colors: None,
        material_slot: None,
    }
}

/// Build a closed outward-facing unit cube centered at the origin (volume = 1.0 m³).
fn unit_cube_asset() -> MeshAsset {
    let mut m = MeshAsset::default();
    let coords = [
        ("v0", [-0.5, -0.5, -0.5]),
        ("v1", [0.5, -0.5, -0.5]),
        ("v2", [-0.5, 0.5, -0.5]),
        ("v3", [0.5, 0.5, -0.5]),
        ("v4", [-0.5, -0.5, 0.5]),
        ("v5", [0.5, -0.5, 0.5]),
        ("v6", [-0.5, 0.5, 0.5]),
        ("v7", [0.5, 0.5, 0.5]),
    ];
    for (k, p) in coords {
        m.vertices.insert(k.into(), p);
    }
    let tris = [
        ("t00", "v0", "v2", "v3"),
        ("t01", "v0", "v3", "v1"),
        ("t02", "v4", "v5", "v7"),
        ("t03", "v4", "v7", "v6"),
        ("t04", "v0", "v1", "v5"),
        ("t05", "v0", "v5", "v4"),
        ("t06", "v2", "v6", "v7"),
        ("t07", "v2", "v7", "v3"),
        ("t08", "v0", "v4", "v6"),
        ("t09", "v0", "v6", "v2"),
        ("t10", "v1", "v3", "v7"),
        ("t11", "v1", "v7", "v5"),
    ];
    for (k, a, b, c) in tris {
        m.triangles.insert(k.into(), tri(a, b, c));
    }
    m
}

/// Build an open box (missing +Z top face) -> non-manifold boundary edges.
fn open_box_asset() -> MeshAsset {
    let mut m = unit_cube_asset();
    m.triangles.remove("t02");
    m.triangles.remove("t03");
    m
}

/// Build a closed cube with an extra interior fin sharing an existing edge -> non-manifold edge.
fn non_manifold_fin_asset() -> MeshAsset {
    let mut m = unit_cube_asset();
    m.vertices.insert("v8".into(), [0.0, 0.0, 0.0]);
    m.triangles.insert("t_fin".into(), tri("v0", "v1", "v8"));
    m
}

/// Build a closed subdivided octahedron (approximating a sphere of radius `r`).
fn sphere_approx_asset(r: f64) -> MeshAsset {
    let norm = |p: [f64; 3]| -> [f64; 3] {
        let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        [p[0] / l * r, p[1] / l * r, p[2] / l * r]
    };
    let mut verts = vec![
        [0.0, 0.0, r],
        [r, 0.0, 0.0],
        [0.0, r, 0.0],
        [-r, 0.0, 0.0],
        [0.0, -r, 0.0],
        [0.0, 0.0, -r],
    ];
    let faces = vec![
        [0, 1, 2],
        [0, 2, 3],
        [0, 3, 4],
        [0, 4, 1],
        [5, 2, 1],
        [5, 3, 2],
        [5, 4, 3],
        [5, 1, 4],
    ];
    let mut mid_cache: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut sub_faces = Vec::new();
    for [a, b, c] in faces {
        let mut mid = |u: usize, v: usize| -> usize {
            let key = if u < v { (u, v) } else { (v, u) };
            if let Some(&idx) = mid_cache.get(&key) {
                return idx;
            }
            let p = norm([
                0.5 * (verts[u][0] + verts[v][0]),
                0.5 * (verts[u][1] + verts[v][1]),
                0.5 * (verts[u][2] + verts[v][2]),
            ]);
            let idx = verts.len();
            verts.push(p);
            mid_cache.insert(key, idx);
            idx
        };
        let ab = mid(a, b);
        let bc = mid(b, c);
        let ca = mid(c, a);
        sub_faces.push([a, ab, ca]);
        sub_faces.push([b, bc, ab]);
        sub_faces.push([c, ca, bc]);
        sub_faces.push([ab, bc, ca]);
    }
    let mut m = MeshAsset::default();
    for (i, p) in verts.into_iter().enumerate() {
        m.vertices.insert(format!("v{i:03}"), p);
    }
    for (i, [a, b, c]) in sub_faces.into_iter().enumerate() {
        m.triangles.insert(
            format!("t{i:03}"),
            tri(
                &format!("v{a:03}"),
                &format!("v{b:03}"),
                &format!("v{c:03}"),
            ),
        );
    }
    m
}

#[test]
fn ac1_ac3_unit_cube_drop_preserves_volume_and_never_penetrates_ground() {
    let ws = Workspace::new();
    ws.add_ground_plane("ground");
    let source_hash = ws.add_mesh_entity("jelly", "jelly_mesh", unit_cube_asset(), [0.0, 0.0, 1.5]);

    ws.ok(
        "softbody.set",
        json!({
            "entity": "jelly",
            "stiffness": 0.5,
            "volume_preservation": 1.0,
            "resolution": 8
        }),
    );

    // Bake 120 frames under gravity.
    let bake = ws.ok(
        "sim.bake",
        json!({
            "ids": ["jelly"],
            "start": 1,
            "end": 120,
            "seed": 1
        }),
    );
    assert_eq!(bake["result"]["end_frame"], 120);

    // Source mesh asset must remain completely unmodified.
    assert_eq!(
        ws.project_json()["mesh_assets"]["jelly_mesh"]["asset"],
        source_hash
    );

    let mut min_z_ever = f64::INFINITY;
    let mut max_z_end = f64::NEG_INFINITY;
    for frame in 1..=120 {
        let verts = ws.frame_positions("main", "jelly", frame);
        assert_eq!(verts.len(), 8);
        for p in &verts {
            min_z_ever = min_z_ever.min(p[2]);
            assert!(
                p[2] >= -0.001,
                "AC3 failed at frame {frame}: vertex dropped to z={} (< -0.001)",
                p[2]
            );
        }
        if frame == 120 {
            for p in &verts {
                max_z_end = max_z_end.max(p[2]);
            }
        }
        let insp = ws.ok("cloth.inspect", json!({"entity": "jelly", "frame": frame}));
        let vol = insp["result"]["volume"].as_f64().unwrap();
        assert!(
            (0.95..=1.05).contains(&vol),
            "AC1 failed at frame {frame}: volume={vol} outside 1.0 ± 5%"
        );
        assert_eq!(
            insp["result"]["penetrations"].as_u64().unwrap(),
            0,
            "AC3 failed at frame {frame}: penetrations > 0: {}",
            insp["result"]
        );
    }
    // Cube must have actually fallen onto the ground (started with bottom at z = 1.0).
    assert!(
        min_z_ever < 0.05,
        "cube did not reach the ground plane: min_z_ever={min_z_ever}"
    );
    assert!(
        max_z_end < 1.5,
        "cube did not settle below initial center: max_z_end={max_z_end}"
    );

    // Check cloth.inspect reports all required softbody fields cleanly.
    let insp120 = ws.ok("cloth.inspect", json!({"entity": "jelly", "frame": 120}));
    let res = &insp120["result"];
    assert!(res["volume"].as_f64().unwrap().is_finite());
    assert!(res["max_stretch_ratio"].as_f64().unwrap().is_finite());
    assert!(res["penetrations"].as_u64().is_some());
    assert!(res["kinetic_energy"].as_f64().unwrap().is_finite());
}

#[test]
fn ac2_zero_gravity_120_frames_has_sub_nanometer_drift() {
    let ws = Workspace::new();
    ws.add_mesh_entity("jelly", "jelly_mesh", unit_cube_asset(), [0.0, 0.0, 2.0]);
    ws.ok(
        "softbody.set",
        json!({
            "entity": "jelly",
            "stiffness": 0.5,
            "volume_preservation": 1.0,
            "resolution": 6
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "ids": ["jelly"],
            "start": 1,
            "end": 120,
            "seed": 1,
            "gravity": [0.0, 0.0, 0.0]
        }),
    );

    let rest = ws.frame_positions("main", "jelly", 1);
    let f120 = ws.frame_positions("main", "jelly", 120);
    // Expected rest positions are cube corners translated by (0, 0, 2.0).
    let asset = unit_cube_asset();
    let expected: Vec<[f64; 3]> = asset
        .vertices
        .values()
        .map(|p| [p[0], p[1], p[2] + 2.0])
        .collect();
    for (i, ((r, e), end)) in rest.iter().zip(&expected).zip(&f120).enumerate() {
        let d_rest = ((r[0] - e[0]).powi(2) + (r[1] - e[1]).powi(2) + (r[2] - e[2]).powi(2)).sqrt();
        let d_end =
            ((end[0] - e[0]).powi(2) + (end[1] - e[1]).powi(2) + (end[2] - e[2]).powi(2)).sqrt();
        assert!(
            d_rest < 1e-9 && d_end < 1e-9,
            "AC2 failed at vertex {i}: d_rest={d_rest}, d_end={d_end}"
        );
    }
}

#[test]
fn ac4_one_thread_and_eight_threads_produce_bit_identical_hashes() {
    let ws = Workspace::new();
    ws.add_ground_plane("ground");
    ws.add_mesh_entity("jelly", "jelly_mesh", unit_cube_asset(), [0.0, 0.0, 1.2]);
    ws.ok(
        "softbody.set",
        json!({
            "entity": "jelly",
            "stiffness": 0.5,
            "volume_preservation": 1.0,
            "resolution": 8
        }),
    );

    ws.ok(
        "sim.bake",
        json!({
            "cache": "t1",
            "ids": ["jelly"],
            "start": 1,
            "end": 30,
            "seed": 7,
            "threads": 1
        }),
    );
    ws.ok(
        "sim.bake",
        json!({
            "cache": "t8",
            "ids": ["jelly"],
            "start": 1,
            "end": 30,
            "seed": 7,
            "threads": 8
        }),
    );

    for frame in 1..=30 {
        assert_eq!(
            ws.frame_vp_hash("t1", frame),
            ws.frame_vp_hash("t8", frame),
            "AC4 failed: hash mismatch at frame {frame} between threads=1 and threads=8"
        );
    }
}

#[test]
fn ac5_non_manifold_meshes_rejected_without_changing_revision() {
    let ws = Workspace::new();
    ws.ok(
        "scene.create",
        json!({"id": "open_plane", "kind": "plane", "size": [1.0, 1.0]}),
    );
    ws.add_mesh_entity(
        "open_box",
        "open_box_mesh",
        open_box_asset(),
        [0.0, 0.0, 1.0],
    );
    ws.add_mesh_entity(
        "fin_box",
        "fin_box_mesh",
        non_manifold_fin_asset(),
        [2.0, 0.0, 1.0],
    );

    let rev_before = ws.revision();
    for entity in ["open_plane", "open_box", "fin_box"] {
        let (code, body) = ws.op(
            "softbody.set",
            json!({
                "entity": entity,
                "stiffness": 0.5,
                "volume_preservation": 1.0,
                "resolution": 4
            }),
        );
        assert_eq!(code, 1, "expected exit 1 for {entity}: {body}");
        assert_eq!(
            body["error"]["code"], "softbody.non_manifold",
            "expected softbody.non_manifold for {entity}: {body}"
        );
        assert_eq!(
            ws.revision(),
            rev_before,
            "revision changed on error for {entity}"
        );
    }
}

#[test]
fn validation_errors_and_vertex_limit_checked_before_allocation() {
    let ws = Workspace::new();
    ws.add_mesh_entity("jelly", "jelly_mesh", unit_cube_asset(), [0.0, 0.0, 1.0]);
    let rev_before = ws.revision();

    for bad_input in [
        json!({"entity": "jelly", "stiffness": -0.1}),
        json!({"entity": "jelly", "stiffness": 1.5}),
        json!({"entity": "jelly", "volume_preservation": -0.01}),
        json!({"entity": "jelly", "volume_preservation": 1.2}),
        json!({"entity": "jelly", "resolution": 1}),
        json!({"entity": "jelly", "resolution": 65}),
        json!({"entity": "jelly", "substeps": 0}),
        json!({"entity": "jelly", "substeps": 65}),
        json!({"entity": "missing_entity"}),
    ] {
        let (code, body) = ws.op("softbody.set", bad_input.clone());
        assert_eq!(code, 1, "expected exit 1 for {bad_input}: {body}");
        assert_eq!(
            body["error"]["code"], "softbody.invalid_value",
            "expected softbody.invalid_value for {bad_input}: {body}"
        );
        assert_eq!(ws.revision(), rev_before);
    }

    // resolution 64 on unit cube -> 65^3 = 274,625 internal vertices > 100,000 limit.
    let (code, body) = ws.op("softbody.set", json!({"entity": "jelly", "resolution": 64}));
    assert_eq!(code, 1, "expected exit 1 for limit_exceeded: {body}");
    assert_eq!(
        body["error"]["code"], "softbody.limit_exceeded",
        "expected softbody.limit_exceeded: {body}"
    );
    assert_eq!(ws.revision(), rev_before);

    // Removing non-existent softbody returns softbody.not_found.
    let (code, body) = ws.op("softbody.set", json!({"entity": "jelly", "remove": true}));
    assert_eq!(code, 1);
    assert_eq!(body["error"]["code"], "softbody.not_found");
    assert_eq!(ws.revision(), rev_before);
}

#[test]
fn checkpoint_resume_and_evaluated_render_smoke_and_staleness() {
    let ws = Workspace::new();
    ws.add_ground_plane("ground");
    ws.add_mesh_entity("jelly", "jelly_mesh", unit_cube_asset(), [0.0, 0.0, 1.2]);
    ws.ok(
        "softbody.set",
        json!({
            "entity": "jelly",
            "stiffness": 0.5,
            "volume_preservation": 1.0,
            "resolution": 4
        }),
    );

    // Single uninterrupted bake 1..=20 (ids omitted -> bakes rigid ground + softbody).
    ws.ok(
        "sim.bake",
        json!({"cache": "full", "start": 1, "end": 20, "seed": 3}),
    );

    // Split bake: 1..=10 then resume 11..=20.
    ws.ok(
        "sim.bake",
        json!({"cache": "split", "start": 1, "end": 10, "seed": 3}),
    );
    let resumed = ws.ok(
        "sim.bake",
        json!({"cache": "split", "start": 11, "end": 20, "seed": 3}),
    );
    assert_eq!(resumed["result"]["resumed_from"], 10);

    for frame in 1..=20 {
        assert_eq!(
            ws.frame_vp_hash("full", frame),
            ws.frame_vp_hash("split", frame),
            "resume mismatch at frame {frame}"
        );
    }

    // EvaluatedScene render smoke (CPU rasterizer headless).
    let out_png = ws.0.join("frame20.png");
    let render = ws.ok(
        "render.image",
        json!({
            "view": "iso",
            "width": 64,
            "height": 64,
            "cache": "full",
            "frame": 20,
            "output": out_png.to_string_lossy()
        }),
    );
    assert_eq!(render["ok"], true);
    assert!(out_png.exists() && fs::metadata(&out_png).unwrap().len() > 0);

    // Modifying softbody stiffness marks existing cache stale.
    ws.ok("softbody.set", json!({"entity": "jelly", "stiffness": 0.8}));
    let (code, body) = ws.op(
        "cloth.inspect",
        json!({"entity": "jelly", "frame": 20, "cache": "full"}),
    );
    assert_eq!(code, 1);
    assert_eq!(body["error"]["code"], "sim.cache_stale");
}

#[test]
fn curved_closed_mesh_voxelizes_and_preserves_ground_clearance() {
    let ws = Workspace::new();
    ws.add_ground_plane("ground");
    let sphere = sphere_approx_asset(0.5);
    ws.add_mesh_entity("ball", "ball_mesh", sphere, [0.0, 0.0, 1.0]);
    ws.ok(
        "softbody.set",
        json!({
            "entity": "ball",
            "stiffness": 0.6,
            "volume_preservation": 1.0,
            "resolution": 6
        }),
    );
    ws.ok(
        "sim.bake",
        json!({"ids": ["ball"], "start": 1, "end": 40, "seed": 5}),
    );

    let rest_insp = ws.ok("cloth.inspect", json!({"entity": "ball", "frame": 0}));
    let v0 = rest_insp["result"]["volume"].as_f64().unwrap();
    assert!(v0 > 0.3 && v0 < 0.6, "unexpected sphere volume: {v0}");

    for frame in [1, 10, 20, 30, 40] {
        let verts = ws.frame_positions("main", "ball", frame);
        for p in &verts {
            assert!(
                p[2] >= -0.001,
                "curved softbody penetrated ground at frame {frame}: z={}",
                p[2]
            );
        }
        let insp = ws.ok("cloth.inspect", json!({"entity": "ball", "frame": frame}));
        let vol = insp["result"]["volume"].as_f64().unwrap();
        assert!(
            vol >= v0 * 0.90 && vol <= v0 * 1.10,
            "curved softbody volume drifted at frame {frame}: vol={vol}, v0={v0}"
        );
    }
}
