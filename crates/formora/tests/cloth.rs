//! End-to-end CLI and solver tests covering all 7 acceptance criteria of #168 (`0.5-03`: cloth).
use formora::mesh::{MeshAsset, Named, Triangle};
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
            "formora-cloth-{}-{}",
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

    fn add_mesh_entity(
        &self,
        entity_id: &str,
        mesh_id: &str,
        asset: MeshAsset,
        translation: [f64; 3],
    ) {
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
    }

    fn revision(&self) -> u64 {
        self.project_json()["revision"].as_u64().unwrap()
    }

    fn mesh_hash(&self, mesh_id: &str) -> String {
        self.project_json()["mesh_assets"][mesh_id]["asset"]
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

fn empty_mesh() -> MeshAsset {
    MeshAsset::default()
}

/// Builds a vertical XZ cloth sheet (`width` along X, `height` along Z) with `nx x nz` vertices.
/// Top row (`iz == nz - 1`) is placed in vertex group `pin_group` if provided.
fn build_vertical_grid(
    nx: usize,
    nz: usize,
    width: f64,
    height: f64,
    pin_group: Option<&str>,
) -> MeshAsset {
    let mut mesh = empty_mesh();
    let mut weights = Named::<Named<f64>>::default();
    if let Some(group) = pin_group {
        mesh.vertex_groups.push(group.into());
    }
    let vid = |ix: usize, iz: usize| format!("v_{iz:03}_{ix:03}");
    for iz in 0..nz {
        let z = (iz as f64 / (nz - 1) as f64) * height;
        for ix in 0..nx {
            let x = (ix as f64 / (nx - 1) as f64 - 0.5) * width;
            let id = vid(ix, iz);
            mesh.vertices.insert(id.clone(), [x, 0.0, z]);
            if let Some(group) = pin_group {
                if iz == nz - 1 {
                    let mut entry = Named::<f64>::default();
                    entry.0.insert(group.into(), 1.0);
                    weights.0.insert(id, entry);
                }
            }
        }
    }
    if !weights.0.is_empty() {
        mesh.vertex_weights = Some(weights);
    }
    let mut tid = 0usize;
    for iz in 0..nz - 1 {
        for ix in 0..nx - 1 {
            let a = vid(ix, iz);
            let b = vid(ix + 1, iz);
            let c = vid(ix + 1, iz + 1);
            let d = vid(ix, iz + 1);
            mesh.triangles.insert(
                format!("t_{tid:05}"),
                Triangle {
                    vertices: [a.clone(), b.clone(), c.clone()],
                    material_slot: None,
                    uv_layers: BTreeMap::new(),
                    corner_normals: None,
                    corner_colors: None,
                },
            );
            tid += 1;
            mesh.triangles.insert(
                format!("t_{tid:05}"),
                Triangle {
                    vertices: [a, c, d],
                    material_slot: None,
                    uv_layers: BTreeMap::new(),
                    corner_normals: None,
                    corner_colors: None,
                },
            );
            tid += 1;
        }
    }
    mesh
}

/// Builds a horizontal XY cloth sheet (`wx` along X, `wy` along Y) at local Z = 0.
fn build_horizontal_grid(nx: usize, ny: usize, wx: f64, wy: f64) -> MeshAsset {
    let mut mesh = empty_mesh();
    let vid = |ix: usize, iy: usize| format!("v_{iy:03}_{ix:03}");
    for iy in 0..ny {
        let y = (iy as f64 / (ny - 1) as f64 - 0.5) * wy;
        for ix in 0..nx {
            let x = (ix as f64 / (nx - 1) as f64 - 0.5) * wx;
            mesh.vertices.insert(vid(ix, iy), [x, y, 0.0]);
        }
    }
    let mut tid = 0usize;
    for iy in 0..ny - 1 {
        for ix in 0..nx - 1 {
            let a = vid(ix, iy);
            let b = vid(ix + 1, iy);
            let c = vid(ix + 1, iy + 1);
            let d = vid(ix, iy + 1);
            mesh.triangles.insert(
                format!("t_{tid:05}"),
                Triangle {
                    vertices: [a.clone(), b.clone(), c.clone()],
                    material_slot: None,
                    uv_layers: BTreeMap::new(),
                    corner_normals: None,
                    corner_colors: None,
                },
            );
            tid += 1;
            mesh.triangles.insert(
                format!("t_{tid:05}"),
                Triangle {
                    vertices: [a, c, d],
                    material_slot: None,
                    uv_layers: BTreeMap::new(),
                    corner_normals: None,
                    corner_colors: None,
                },
            );
            tid += 1;
        }
    }
    mesh
}

/// Builds a closed triangulated UV sphere of radius `r` centered at origin.
fn build_closed_sphere(radius: f64, lat_segs: usize, lon_segs: usize) -> MeshAsset {
    let mut mesh = empty_mesh();
    mesh.vertices.insert("v_north".into(), [0.0, 0.0, radius]);
    mesh.vertices.insert("v_south".into(), [0.0, 0.0, -radius]);
    let ring_vid = |i: usize, j: usize| format!("v_{i:02}_{j:02}");
    for i in 1..lat_segs {
        let phi = std::f64::consts::PI * (i as f64 / lat_segs as f64);
        let z = radius * phi.cos();
        let r = radius * phi.sin();
        for j in 0..lon_segs {
            let theta = 2.0 * std::f64::consts::PI * (j as f64 / lon_segs as f64);
            let x = r * theta.cos();
            let y = r * theta.sin();
            mesh.vertices.insert(ring_vid(i, j), [x, y, z]);
        }
    }
    let mut tid = 0usize;
    let mut add_tri = |a: String, b: String, c: String| {
        mesh.triangles.insert(
            format!("t_{tid:05}"),
            Triangle {
                vertices: [a, b, c],
                material_slot: None,
                uv_layers: BTreeMap::new(),
                corner_normals: None,
                corner_colors: None,
            },
        );
        tid += 1;
    };
    // North cap (outward CCW when viewed from +Z)
    for j in 0..lon_segs {
        let next = (j + 1) % lon_segs;
        add_tri("v_north".into(), ring_vid(1, j), ring_vid(1, next));
    }
    // Middle quads
    for i in 1..lat_segs - 1 {
        for j in 0..lon_segs {
            let next = (j + 1) % lon_segs;
            let a = ring_vid(i, j);
            let b = ring_vid(i + 1, j);
            let c = ring_vid(i + 1, next);
            let d = ring_vid(i, next);
            add_tri(a.clone(), b, c.clone());
            add_tri(a, c, d);
        }
    }
    // South cap
    for j in 0..lon_segs {
        let next = (j + 1) % lon_segs;
        add_tri(
            "v_south".into(),
            ring_vid(lat_segs - 1, next),
            ring_vid(lat_segs - 1, j),
        );
    }
    mesh
}

fn closed_volume(mesh: &MeshAsset) -> f64 {
    let mut sum = 0.0;
    for tri in mesh.triangles.values() {
        let a = mesh.vertices[&tri.vertices[0]];
        let b = mesh.vertices[&tri.vertices[1]];
        let c = mesh.vertices[&tri.vertices[2]];
        let cx = b[1] * c[2] - b[2] * c[1];
        let cy = b[2] * c[0] - b[0] * c[2];
        let cz = b[0] * c[1] - b[1] * c[0];
        sum += a[0] * cx + a[1] * cy + a[2] * cz;
    }
    (sum / 6.0).abs()
}

#[test]
fn ac1_and_ac2_pinned_cloth_stretch_and_pin_drift() {
    let ws = Workspace::new();
    let sheet = build_vertical_grid(21, 21, 1.0, 1.0, Some("top"));
    ws.add_mesh_entity("flag", "flag_mesh", sheet, [0.0, 0.0, 0.5]);
    let before_mesh_hash = ws.mesh_hash("flag_mesh");

    // Add wind field to exercise force-field coupling as well.
    ws.ok(
        "physics.field_set",
        json!({"id": "wind", "type": "uniform", "force": [2.0, 0.5, 0.0]}),
    );
    ws.ok(
        "cloth.set",
        json!({
            "entity": "flag",
            "preset": "cotton",
            "pins": {"vertex_group": "top"},
            "thickness": 0.005
        }),
    );

    ws.ok(
        "sim.bake",
        json!({"ids": ["flag"], "start": 1, "end": 300, "seed": 1}),
    );

    // Original mesh asset must never be mutated.
    assert_eq!(ws.mesh_hash("flag_mesh"), before_mesh_hash);

    let inspect = ws.ok("cloth.inspect", json!({"entity": "flag", "frame": 300}));
    let max_stretch = inspect["result"]["max_stretch_ratio"].as_f64().unwrap();
    let max_pin_disp = inspect["result"]["max_pin_displacement"].as_f64().unwrap();
    assert!(
        max_stretch < 0.03,
        "AC1 failed: max_stretch_ratio {max_stretch} >= 0.03"
    );
    assert!(
        max_pin_disp < 1e-12,
        "AC2 failed: max_pin_displacement {max_pin_disp} >= 1e-12"
    );
}

#[test]
fn ac3_cloth_draped_on_sphere_collider() {
    let ws = Workspace::new();
    // Static sphere collider centered at origin with radius 0.5 m.
    ws.ok(
        "scene.create",
        json!({"id": "ball", "kind": "cube", "translation": [0.0, 0.0, 0.0]}),
    );
    ws.ok(
        "physics.body_set",
        json!({"entity": "ball", "kind": "static"}),
    );
    ws.ok(
        "physics.collider_set",
        json!({"entity": "ball", "shape": {"type": "sphere", "radius": 0.5}, "friction": 0.6}),
    );

    let sheet = build_horizontal_grid(17, 17, 1.4, 1.4);
    ws.add_mesh_entity("drape", "drape_mesh", sheet, [0.0, 0.0, 0.65]);
    ws.ok(
        "cloth.set",
        json!({
            "entity": "drape",
            "preset": "silk",
            "thickness": 0.005
        }),
    );
    ws.ok(
        "sim.bake",
        json!({"ids": ["drape"], "start": 1, "end": 90, "seed": 2}),
    );

    let inspect = ws.ok("cloth.inspect", json!({"entity": "drape", "frame": 90}));
    let min_center_dist = inspect["result"]["min_collider_distance"].as_f64().unwrap();
    assert!(
        min_center_dist >= 0.503,
        "AC3 failed: min vertex distance to sphere center {min_center_dist} < 0.503"
    );
    assert_eq!(inspect["result"]["penetrations"].as_u64().unwrap(), 0);
}

#[test]
fn ac4_ribbon_self_collision_on_floor() {
    let ws = Workspace::new();
    // Static floor with top surface at Z = 0.0.
    ws.ok(
        "scene.create",
        json!({"id": "floor", "kind": "cube", "translation": [0.0, 0.0, -0.5], "scale": [6.0, 6.0, 1.0]}),
    );
    ws.ok(
        "physics.body_set",
        json!({"entity": "floor", "kind": "static"}),
    );
    ws.ok(
        "physics.collider_set",
        json!({"entity": "floor", "shape": {"type": "box", "half_extents": [3.0, 3.0, 0.5]}}),
    );

    // Tall vertical ribbon falling straight down onto floor so it folds over itself.
    let ribbon = build_vertical_grid(5, 25, 0.2, 0.8, None);
    ws.add_mesh_entity("ribbon", "ribbon_mesh", ribbon, [0.0, 0.0, 0.02]);
    let thickness = 0.008;
    ws.ok(
        "cloth.set",
        json!({
            "entity": "ribbon",
            "preset": "cotton",
            "self_collision": true,
            "thickness": thickness
        }),
    );
    ws.ok(
        "sim.bake",
        json!({"ids": ["ribbon"], "start": 1, "end": 90, "seed": 3}),
    );

    let inspect = ws.ok("cloth.inspect", json!({"entity": "ribbon", "frame": 90}));
    let min_self = inspect["result"]["min_self_distance"].as_f64().unwrap();
    assert!(
        min_self >= 0.5 * thickness,
        "AC4 failed: min_self_distance {min_self} < {}",
        0.5 * thickness
    );
    assert_eq!(inspect["result"]["self_intersections"].as_u64().unwrap(), 0);
}

#[test]
fn ac5_closed_sphere_pressure_target_volume() {
    let ws = Workspace::new();
    let sphere = build_closed_sphere(0.5, 10, 16);
    let initial_volume = closed_volume(&sphere);
    ws.add_mesh_entity("balloon", "balloon_mesh", sphere, [0.0, 0.0, 0.0]);
    ws.ok(
        "cloth.set",
        json!({
            "entity": "balloon",
            "preset": "rubber",
            "pressure": 1.2,
            "thickness": 0.005
        }),
    );
    ws.ok(
        "sim.bake",
        json!({
            "ids": ["balloon"],
            "start": 1,
            "end": 120,
            "gravity": [0.0, 0.0, 0.0],
            "seed": 4
        }),
    );

    let inspect = ws.ok("cloth.inspect", json!({"entity": "balloon", "frame": 120}));
    let final_volume = inspect["result"]["volume"].as_f64().unwrap();
    let target = initial_volume * 1.2;
    let rel_err = (final_volume - target).abs() / target;
    assert!(
        rel_err <= 0.05,
        "AC5 failed: final_volume {final_volume}, target {target}, rel_err {rel_err}"
    );
}

#[test]
fn ac6_thread_count_determinism() {
    let ws = Workspace::new();
    let sheet = build_vertical_grid(11, 11, 1.0, 1.0, Some("top"));
    ws.add_mesh_entity("flag", "flag_mesh", sheet, [0.0, 0.0, 0.5]);
    ws.ok(
        "cloth.set",
        json!({
            "entity": "flag",
            "preset": "cotton",
            "pins": {"vertex_group": "top"},
            "self_collision": true,
            "thickness": 0.005
        }),
    );

    ws.ok(
        "sim.bake",
        json!({"cache": "t1", "ids": ["flag"], "start": 1, "end": 30, "seed": 7, "threads": 1}),
    );
    ws.ok(
        "sim.bake",
        json!({"cache": "t8", "ids": ["flag"], "start": 1, "end": 30, "seed": 7, "threads": 8}),
    );

    let h1 = ws.ok(
        "cloth.inspect",
        json!({"entity": "flag", "cache": "t1", "frame": 30}),
    )["result"]["vertex_positions_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    let h8 = ws.ok(
        "cloth.inspect",
        json!({"entity": "flag", "cache": "t8", "frame": 30}),
    )["result"]["vertex_positions_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        h1, h8,
        "AC6 failed: 1-thread and 8-thread cache hashes differ"
    );

    // Also verify exact resume matches continuous bake bit-for-bit.
    ws.ok(
        "sim.bake",
        json!({"cache": "resumed", "ids": ["flag"], "start": 1, "end": 15, "seed": 7, "threads": 1}),
    );
    ws.ok(
        "sim.bake",
        json!({"cache": "resumed", "ids": ["flag"], "start": 16, "end": 30, "seed": 7, "threads": 8}),
    );
    let hr = ws.ok(
        "cloth.inspect",
        json!({"entity": "flag", "cache": "resumed", "frame": 30}),
    )["result"]["vertex_positions_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(h1, hr, "resumed cloth bake hash must match continuous bake");
}

#[test]
fn ac7_missing_pin_vertex_group_fails_without_changing_revision() {
    let ws = Workspace::new();
    let sheet = build_vertical_grid(5, 5, 1.0, 1.0, None);
    ws.add_mesh_entity("flag", "flag_mesh", sheet, [0.0, 0.0, 0.5]);
    let rev_before = ws.revision();

    let (code, body) = ws.op(
        "cloth.set",
        json!({
            "entity": "flag",
            "preset": "cotton",
            "pins": {"vertex_group": "missing_group"}
        }),
    );
    assert_eq!(code, 1, "AC7 failed: expected exit 1, got {code}: {body}");
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"], "cloth.group_not_found");
    assert_eq!(ws.revision(), rev_before, "AC7 failed: revision changed");
}

#[test]
fn regression_moving_rigid_collider_updates_cloth_and_inspect() {
    let ws = Workspace::new();
    // Dynamic ball starting high (z = 2.0) falling straight down onto a horizontal cloth sheet at z = 0.0.
    // The ball reaches z ~ 0.77 at frame 30; if obstacles were frozen at z = 2.0, the ball never collides
    // with the cloth and never moves in cloth.inspect.
    ws.ok(
        "scene.create",
        json!({"id": "ball", "kind": "cube", "translation": [0.0, 0.0, 0.8]}),
    );
    ws.ok(
        "physics.body_set",
        json!({"entity": "ball", "kind": "dynamic"}),
    );
    ws.ok(
        "physics.collider_set",
        json!({"entity": "ball", "shape": {"type": "sphere", "radius": 0.25}}),
    );

    let sheet = build_horizontal_grid(9, 9, 1.0, 1.0);
    ws.add_mesh_entity("net", "net_mesh", sheet, [0.0, 0.0, 0.2]);
    ws.ok(
        "cloth.set",
        json!({"entity": "net", "preset": "cotton", "thickness": 0.005}),
    );

    // Combined bake of BOTH ball and cloth with zero gravity on cloth would differ,
    // here normal gravity: ball moves down faster than cloth or hits floor; wait — set
    // initial downward velocity on ball so it plunges straight down into the cloth!
    ws.ok(
        "physics.body_set",
        json!({"entity": "ball", "kind": "dynamic", "linear_velocity": [0.0, 0.0, -4.0]}),
    );
    ws.ok(
        "sim.bake",
        json!({"cache": "combo", "ids": ["ball", "net"], "start": 1, "end": 12, "gravity": [0.0, 0.0, 0.0], "seed": 1}),
    );

    let frame_info = ws.ok(
        "sim.frame_get",
        json!({"cache": "combo", "frame": 12, "channel": "rigid_bodies", "entity": "ball"}),
    );
    let ball_z = frame_info["result"]["items"][0]["position"][2]
        .as_f64()
        .unwrap();
    assert!(
        ball_z < 0.25,
        "ball should have fallen below z=0.25, got {ball_z}"
    );

    let inspect = ws.ok(
        "cloth.inspect",
        json!({"entity": "net", "cache": "combo", "frame": 12}),
    );
    assert_eq!(
        inspect["result"]["penetrations"].as_u64().unwrap(),
        0,
        "cloth must not penetrate the moving rigid ball at frame 12 (ball_z={ball_z})"
    );
    let ke = inspect["result"]["kinetic_energy"].as_f64().unwrap();
    assert!(
        ke > 1e-6,
        "moving rigid ball must displace zero-gravity cloth (kinetic_energy={ke})"
    );
}

#[test]
fn regression_sim_bake_empty_ids_narrowed_resume_and_primitive_staleness() {
    let ws = Workspace::new();
    ws.ok(
        "scene.create",
        json!({"id": "sheet", "kind": "plane", "size": [1.0, 1.0], "translation": [0.0, 0.0, 1.0]}),
    );
    ws.ok("cloth.set", json!({"entity": "sheet", "preset": "cotton"}));

    // Empty --ids list must fail with input.invalid.
    let (code, body) = ws.op(
        "sim.bake",
        json!({"cache": "empty", "ids": [], "start": 1, "end": 2}),
    );
    assert_eq!(code, 1, "empty ids should exit 1: {body}");
    assert_eq!(body["error"]["code"], "input.invalid");

    // Bake primitive plane cloth, then resize it -> cache must become stale.
    ws.ok(
        "sim.bake",
        json!({"cache": "prim", "ids": ["sheet"], "start": 1, "end": 2, "seed": 1}),
    );
    let mut doc = ws.project_json();
    doc["entities"]["sheet"]["content"]["geometry"]["size"] = json!([2.0, 2.0]);
    doc["revision"] = json!(doc["revision"].as_u64().unwrap() + 1);
    ws.write_project_json(&doc);
    let status = ws.ok("sim.status", json!({"cache": "prim"}));
    assert_eq!(
        status["result"]["caches"][0]["stale"], true,
        "resizing primitive cloth plane must mark cache stale"
    );

    // Narrowed --ids resume must restart cleanly instead of mixing schemas in one cache.
    let ws2 = Workspace::new();
    ws2.ok(
        "scene.create",
        json!({"id": "a", "kind": "plane", "size": [1.0, 1.0]}),
    );
    ws2.ok(
        "scene.create",
        json!({"id": "b", "kind": "plane", "size": [1.0, 1.0], "translation": [2.0, 0.0, 0.0]}),
    );
    ws2.ok("cloth.set", json!({"entity": "a", "preset": "cotton"}));
    ws2.ok("cloth.set", json!({"entity": "b", "preset": "cotton"}));
    ws2.ok(
        "sim.bake",
        json!({"cache": "mix", "ids": ["a", "b"], "start": 1, "end": 2, "seed": 1}),
    );
    let resumed = ws2.ok(
        "sim.bake",
        json!({"cache": "mix", "ids": ["a"], "start": 3, "end": 4, "seed": 1}),
    );
    assert!(
        resumed["result"]["resumed_from"].is_null(),
        "narrowed --ids resume must restart instead of mixing schemas: {resumed}"
    );
}
