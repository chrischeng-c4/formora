//! Integration and acceptance tests for #160 (`rig.*` operations, LBS/DQS, heat-diffusion weights,
//! `Stage::Skinning` after `Stage::ShapeKey`, and `#159` bone animation/driver integration).
use formora::operation::Project;
use formora::scene::Scene;
use serde_json::{Value, json};
use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-rig-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn init(&self) -> String {
        let path = self.0.join("hero.formora");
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

    fn run_json(&self, op: &str, project: &str, input: &Value) -> Output {
        let input_path = self.0.join("op-input.json");
        fs::write(&input_path, input.to_string()).unwrap();
        self.run(&[
            "ops",
            "run",
            op,
            "--project",
            project,
            "--input",
            input_path.to_str().unwrap(),
        ])
    }

    fn ok(&self, op: &str, project: &str, input: &Value) -> Value {
        let out = self.run_json(op, project, input);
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

    fn err_code(&self, op: &str, project: &str, input: &Value) -> String {
        let out = self.run_json(op, project, input);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{op} expected exit 1, got {:?}: stdout={} stderr={}",
            out.status.code(),
            stdout(&out),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["ok"], false, "{val}");
        val["error"]["code"].as_str().unwrap().to_owned()
    }

    fn revision(&self, project: &str) -> u64 {
        let doc: Value =
            serde_json::from_slice(&fs::read(PathBuf::from(project).join("project.json")).unwrap())
                .unwrap();
        doc["revision"].as_u64().unwrap()
    }

    fn mesh_asset_sha(&self, project: &str, mesh_id: &str) -> String {
        let doc: Value =
            serde_json::from_slice(&fs::read(PathBuf::from(project).join("project.json")).unwrap())
                .unwrap();
        doc["mesh_assets"][mesh_id]["asset"]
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

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Builds a closed Z-aligned cylinder mesh asset from `z = 0` to `z = height` with `rings` height
/// subdivisions and `segments` radial divisions, returning its vertices and triangles as JSON.
fn cylinder_mesh_json(radius: f64, height: f64, segments: usize, rings: usize) -> Value {
    let mut vertices = serde_json::Map::new();
    let mut triangles = serde_json::Map::new();

    for r in 0..=rings {
        let z = height * (r as f64 / rings as f64);
        for s in 0..segments {
            let theta = 2.0 * PI * (s as f64 / segments as f64);
            let x = radius * theta.cos();
            let y = radius * theta.sin();
            vertices.insert(format!("r{r:02}_s{s:02}"), json!([x, y, z]));
        }
    }
    vertices.insert("cap_bot".into(), json!([0.0, 0.0, 0.0]));
    vertices.insert("cap_top".into(), json!([0.0, 0.0, height]));

    let mut t = 0usize;
    let mut push_tri = |a: String, b: String, c: String| {
        triangles.insert(
            format!("t{t:04}"),
            json!({
                "vertices": [a, b, c],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            }),
        );
        t += 1;
    };

    for r in 0..rings {
        for s in 0..segments {
            let next = (s + 1) % segments;
            let a = format!("r{r:02}_s{s:02}");
            let b = format!("r{r:02}_s{next:02}");
            let c = format!("r{:02}_s{next:02}", r + 1);
            let d = format!("r{:02}_s{s:02}", r + 1);
            push_tri(a.clone(), b.clone(), c.clone());
            push_tri(a, c, d);
        }
    }
    for s in 0..segments {
        let next = (s + 1) % segments;
        push_tri(
            "cap_bot".into(),
            format!("r00_s{next:02}"),
            format!("r00_s{s:02}"),
        );
        push_tri(
            "cap_top".into(),
            format!("r{rings:02}_s{s:02}"),
            format!("r{rings:02}_s{next:02}"),
        );
    }

    json!({
        "vertices": vertices,
        "triangles": triangles,
        "material_slots": []
    })
}

fn vec3(v: &Value) -> [f64; 3] {
    [
        v[0].as_f64().unwrap(),
        v[1].as_f64().unwrap(),
        v[2].as_f64().unwrap(),
    ]
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn setup_two_bone_cylinder(ws: &Workspace, p: &str, method: &str, rings: usize) {
    ws.ok(
        "mesh.set_asset",
        p,
        &json!({
            "mesh": "cyl",
            "asset": cylinder_mesh_json(0.2, 2.0, 16, rings)
        }),
    );
    ws.ok("rig.create", p, &json!({"rig": "arm"}));
    ws.ok(
        "rig.bone_set",
        p,
        &json!({
            "rig": "arm",
            "bone": "b1",
            "head": [0.0, 0.0, 0.0],
            "tail": [0.0, 0.0, 1.0]
        }),
    );
    ws.ok(
        "rig.bone_set",
        p,
        &json!({
            "rig": "arm",
            "bone": "b2",
            "parent": "b1",
            "head": [0.0, 0.0, 1.0],
            "tail": [0.0, 0.0, 2.0]
        }),
    );
    ws.ok(
        "rig.bind",
        p,
        &json!({"rig": "arm", "mesh": "cyl", "method": method}),
    );
}

#[test]
fn ac1_two_bone_cylinder_tip_rigid_rotation_within_1e6() {
    let ws = Workspace::new();
    let p = ws.init();
    setup_two_bone_cylinder(&ws, &p, "linear", 4);

    // Assign weight 1.0 to b2 for the tip vertex and ring 4 vertices, 1.0 to b1 elsewhere.
    let mut b1_map = serde_json::Map::new();
    let mut b2_map = serde_json::Map::new();
    b1_map.insert("cap_bot".into(), json!(1.0));
    b2_map.insert("cap_top".into(), json!(1.0));
    for r in 0..=4 {
        for s in 0..16 {
            let vid = format!("r{r:02}_s{s:02}");
            if r == 4 {
                b2_map.insert(vid, json!(1.0));
            } else {
                b1_map.insert(vid, json!(1.0));
            }
        }
    }
    ws.ok(
        "paint.weight",
        &p,
        &json!({"mesh": "cyl", "group": "b1", "weights": b1_map}),
    );
    ws.ok(
        "paint.weight",
        &p,
        &json!({"mesh": "cyl", "group": "b2", "weights": b2_map}),
    );

    // Rotate b2 by 90 degrees about local X axis (since b2 points along +Z, its local X is world +X).
    ws.ok(
        "rig.pose_set",
        &p,
        &json!({
            "rig": "arm",
            "bones": {
                "b2": { "rotation_euler_degrees": [90.0, 0.0, 0.0] }
            }
        }),
    );

    let q = ws.ok(
        "rig.query",
        &p,
        &json!({"rig": "arm", "mesh": "cyl", "select": "vertices"}),
    );
    let verts = q["result"]["vertices"].as_object().unwrap();

    // Analytical rigid rotation of point (x, y, z) by +90° about X through pivot (0, 0, 1):
    // (x, y, z) -> (x, -(z - 1), 1 + y)
    let tip = vec3(&verts["cap_top"]);
    let expected_tip = [0.0, -1.0, 1.0];
    assert!(
        dist3(tip, expected_tip) < 1e-6,
        "tip={tip:?} expected={expected_tip:?}"
    );
    for s in 0..16 {
        let theta = 2.0 * PI * (s as f64 / 16.0);
        let x = 0.2 * theta.cos();
        let y = 0.2 * theta.sin();
        let vid = format!("r04_s{s:02}");
        let got = vec3(&verts[&vid]);
        let expected = [x, -1.0, 1.0 + y];
        assert!(
            dist3(got, expected) < 1e-6,
            "{vid}: got={got:?} expected={expected:?}"
        );
    }
    // Root vertices with b1=1 must stay unmoved.
    assert!(dist3(vec3(&verts["cap_bot"]), [0.0, 0.0, 0.0]) < 1e-6);
}

#[test]
fn ac2_rest_pose_matches_original_mesh_both_methods() {
    let ws = Workspace::new();
    for method in ["linear", "dual_quaternion"] {
        let p = ws.0.join(format!("rest_{method}.formora"));
        let p = p.to_str().unwrap().to_owned();
        assert_eq!(
            ws.run(&["project", "init", "--project", &p]).status.code(),
            Some(0)
        );
        setup_two_bone_cylinder(&ws, &p, method, 4);
        ws.ok(
            "rig.weights_auto",
            &p,
            &json!({"mesh": "cyl", "rig": "arm", "max_influences": 4}),
        );
        let orig = cylinder_mesh_json(0.2, 2.0, 16, 4);
        let orig_verts = orig["vertices"].as_object().unwrap();

        let q = ws.ok(
            "rig.query",
            &p,
            &json!({"rig": "arm", "mesh": "cyl", "select": "vertices"}),
        );
        let got_verts = q["result"]["vertices"].as_object().unwrap();
        assert_eq!(got_verts.len(), orig_verts.len());
        for (vid, orig_pos) in orig_verts {
            let err = dist3(vec3(&got_verts[vid]), vec3(orig_pos));
            assert!(err < 1e-6, "{method} {vid}: rest error={err}");
        }
    }
}

#[test]
fn ac3_and_ac6_weights_auto_normalized_bounded_and_byte_identical() {
    let ws = Workspace::new();
    let p1 = ws.0.join("det1.formora").to_str().unwrap().to_owned();
    let p2 = ws.0.join("det2.formora").to_str().unwrap().to_owned();
    for p in [&p1, &p2] {
        assert_eq!(
            ws.run(&["project", "init", "--project", p]).status.code(),
            Some(0)
        );
        setup_two_bone_cylinder(&ws, p, "linear", 6);
        ws.ok(
            "rig.weights_auto",
            p,
            &json!({"mesh": "cyl", "max_influences": 4}),
        );
    }

    let q = ws.ok(
        "rig.query",
        &p1,
        &json!({"rig": "arm", "mesh": "cyl", "select": "weights"}),
    );
    let weights = q["result"]["weights"].as_object().unwrap();
    assert!(!weights.is_empty());
    for (vid, map) in weights {
        let map = map.as_object().unwrap();
        let mut sum = 0.0;
        let mut nonzero = 0usize;
        for (bone, val) in map {
            let w = val.as_f64().unwrap();
            assert!(w >= 0.0, "{vid}/{bone} negative weight {w}");
            if w > 0.0 {
                nonzero += 1;
            }
            sum += w;
        }
        assert!((sum - 1.0).abs() < 1e-6, "{vid} weight sum {sum} != 1.0");
        assert!(nonzero <= 4, "{vid} has {nonzero} nonzero influences (> 4)");
    }

    // Running weights_auto twice on identical inputs yields byte-identical mesh asset files.
    let sha1 = ws.mesh_asset_sha(&p1, "cyl");
    let sha2 = ws.mesh_asset_sha(&p2, "cyl");
    assert_eq!(
        sha1, sha2,
        "weights_auto must be byte-identical across runs"
    );
    let b1 = fs::read(PathBuf::from(&p1).join("assets").join(&sha1)).unwrap();
    let b2 = fs::read(PathBuf::from(&p2).join("assets").join(&sha2)).unwrap();
    assert_eq!(b1, b2);

    // Re-running on p1 directly must also keep the exact same SHA.
    ws.ok(
        "rig.weights_auto",
        &p1,
        &json!({"mesh": "cyl", "max_influences": 4}),
    );
    assert_eq!(ws.mesh_asset_sha(&p1, "cyl"), sha1);
}

#[test]
fn ac4_twist_170_degrees_linear_vs_dual_quaternion_radius() {
    let r = 0.2;
    let angle_deg = 170.0;
    let expected_lbs = r * ((angle_deg * 0.5) * PI / 180.0).cos();

    for (method, expected_r) in [("linear", expected_lbs), ("dual_quaternion", r)] {
        let ws = Workspace::new();
        let p = ws.init();
        setup_two_bone_cylinder(&ws, &p, method, 2);

        // Ring 1 (z = 1.0) gets exact 0.5 / 0.5 weights between b1 and b2.
        let mut b1 = serde_json::Map::new();
        let mut b2 = serde_json::Map::new();
        b1.insert("cap_bot".into(), json!(1.0));
        b2.insert("cap_top".into(), json!(1.0));
        for s in 0..16 {
            b1.insert(format!("r00_s{s:02}"), json!(1.0));
            b1.insert(format!("r01_s{s:02}"), json!(0.5));
            b2.insert(format!("r01_s{s:02}"), json!(0.5));
            b2.insert(format!("r02_s{s:02}"), json!(1.0));
        }
        ws.ok(
            "paint.weight",
            &p,
            &json!({"mesh": "cyl", "group": "b1", "weights": b1}),
        );
        ws.ok(
            "paint.weight",
            &p,
            &json!({"mesh": "cyl", "group": "b2", "weights": b2}),
        );

        // Twist b2 around its bone axis (+Y local = +Z world).
        ws.ok(
            "rig.pose_set",
            &p,
            &json!({
                "rig": "arm",
                "bones": {
                    "b2": { "rotation_euler_degrees": [0.0, angle_deg, 0.0] }
                }
            }),
        );

        let q = ws.ok(
            "rig.query",
            &p,
            &json!({"rig": "arm", "mesh": "cyl", "select": "vertices"}),
        );
        let verts = q["result"]["vertices"].as_object().unwrap();
        for s in 0..16 {
            let p_mid = vec3(&verts[&format!("r01_s{s:02}")]);
            let rad = (p_mid[0] * p_mid[0] + p_mid[1] * p_mid[1]).sqrt();
            let rel_err = (rad - expected_r).abs() / expected_r;
            assert!(
                rel_err < 1e-4,
                "{method} s={s}: radius={rad} expected={expected_r} rel_err={rel_err}"
            );
        }
    }
}

#[test]
fn ac5_symmetric_weights_and_mirror_edit() {
    let ws = Workspace::new();
    let p = ws.init();
    // Cylinder centered along Z; symmetric left (+X) and right (-X) bones.
    ws.ok(
        "mesh.set_asset",
        &p,
        &json!({
            "mesh": "sym",
            "asset": cylinder_mesh_json(0.3, 1.0, 16, 4)
        }),
    );
    ws.ok("rig.create", &p, &json!({"rig": "symrig"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "symrig", "bone": "core", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 0.5]}),
    );
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "symrig", "bone": "arm.L", "parent": "core", "head": [0.1, 0.0, 0.5], "tail": [0.2, 0.0, 0.9]}),
    );
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "symrig", "bone": "arm.R", "parent": "core", "head": [-0.1, 0.0, 0.5], "tail": [-0.2, 0.0, 0.9]}),
    );
    ws.ok(
        "rig.bind",
        &p,
        &json!({"rig": "symrig", "mesh": "sym", "method": "linear"}),
    );
    ws.ok(
        "rig.weights_auto",
        &p,
        &json!({"mesh": "sym", "rig": "symrig", "max_influences": 4}),
    );

    let check_symmetry = |label: &str| {
        let q = ws.ok(
            "rig.query",
            &p,
            &json!({"rig": "symrig", "mesh": "sym", "select": "weights"}),
        );
        let weights = q["result"]["weights"].as_object().unwrap();
        // For 16 segments: s=0 is (+r,0), s=8 is (-r,0); mirror of s is (8 - s) mod 16.
        for r in 0..=4 {
            for s in 0..16 {
                let m = (24 - s) % 16;
                let a = format!("r{r:02}_s{s:02}");
                let b = format!("r{r:02}_s{m:02}");
                let wa = weights[&a].as_object().unwrap();
                let wb = weights[&b].as_object().unwrap();
                let wl_a = wa.get("arm.L").and_then(Value::as_f64).unwrap_or(0.0);
                let wr_b = wb.get("arm.R").and_then(Value::as_f64).unwrap_or(0.0);
                let wc_a = wa.get("core").and_then(Value::as_f64).unwrap_or(0.0);
                let wc_b = wb.get("core").and_then(Value::as_f64).unwrap_or(0.0);
                assert!(
                    (wl_a - wr_b).abs() < 1e-4,
                    "{label} {a}.L={wl_a} vs {b}.R={wr_b}"
                );
                assert!(
                    (wc_a - wc_b).abs() < 1e-4,
                    "{label} {a}.core={wc_a} vs {b}.core={wc_b}"
                );
            }
        }
    };
    check_symmetry("weights_auto");

    // Break arm.R weight on one vertex, then mirror from .L to restore exact symmetry.
    ws.ok(
        "paint.weight",
        &p,
        &json!({"mesh": "sym", "group": "arm.R", "weights": {"r03_s08": 0.99}}),
    );
    ws.ok(
        "rig.weights_edit",
        &p,
        &json!({"mesh": "sym", "mode": "mirror", "from": ".L", "axis": "x"}),
    );
    check_symmetry("weights_mirror");
}

#[test]
fn ac7_parent_cycle_and_error_codes_preserve_revision() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok("rig.create", &p, &json!({"rig": "hero"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "hero", "bone": "a", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]}),
    );
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "hero", "bone": "b", "parent": "a", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 2.0]}),
    );

    let rev = ws.revision(&p);
    assert_eq!(
        ws.err_code(
            "rig.bone_set",
            &p,
            &json!({"rig": "hero", "bone": "a", "parent": "b", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]})
        ),
        "rig.parent_cycle"
    );
    assert_eq!(ws.revision(&p), rev);

    // Zero-length bone.
    assert_eq!(
        ws.err_code(
            "rig.bone_set",
            &p,
            &json!({"rig": "hero", "bone": "zero", "head": [1.0, 2.0, 3.0], "tail": [1.0, 2.0, 3.0]})
        ),
        "rig.bone_zero_length"
    );
    assert_eq!(ws.revision(&p), rev);

    // Non-uniform bone scale with dual_quaternion.
    ws.ok(
        "mesh.set_asset",
        &p,
        &json!({"mesh": "cyl", "asset": cylinder_mesh_json(0.2, 2.0, 8, 2)}),
    );
    ws.ok(
        "rig.bind",
        &p,
        &json!({"rig": "hero", "mesh": "cyl", "method": "dual_quaternion"}),
    );
    ws.ok(
        "rig.pose_set",
        &p,
        &json!({"rig": "hero", "bones": {"a": {"scale": [2.0, 1.0, 1.0]}}}),
    );
    assert_eq!(
        ws.err_code(
            "rig.query",
            &p,
            &json!({"rig": "hero", "mesh": "cyl", "select": "vertices"})
        ),
        "rig.scale_unsupported"
    );

    // Topology mutation after bind makes binding stale.
    ws.ok("rig.pose_set", &p, &json!({"rig": "hero", "reset": true}));
    ws.ok(
        "mesh.set_asset",
        &p,
        &json!({"mesh": "cyl", "asset": cylinder_mesh_json(0.2, 2.0, 10, 2)}),
    );
    assert_eq!(
        ws.err_code(
            "rig.query",
            &p,
            &json!({"rig": "hero", "mesh": "cyl", "select": "vertices"})
        ),
        "rig.binding_stale"
    );
    // rig.validate exits 2 with passed=false on stale binding.
    let val_out = ws.run(&[
        "rig",
        "validate",
        "--project",
        &p,
        "--rig",
        "hero",
        "--mesh",
        "cyl",
    ]);
    assert_eq!(val_out.status.code(), Some(2), "{}", stdout(&val_out));
    let val_json: Value = serde_json::from_slice(&val_out.stdout).unwrap();
    assert_eq!(val_json["ok"], true);
    assert_eq!(val_json["result"]["passed"], false);
}

#[test]
fn ac8_biped_template_bind_weights_auto_validates_cleanly() {
    let ws = Workspace::new();
    let p = ws.init();
    ws.ok(
        "rig.template",
        &p,
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    let q_bones = ws.ok("rig.query", &p, &json!({"rig": "hero", "select": "bones"}));
    let bones = q_bones["result"]["bones"].as_object().unwrap();
    assert!(bones.len() >= 15);
    for required in [
        "root",
        "hips",
        "spine",
        "chest",
        "neck",
        "head",
        "shoulder.L",
        "shoulder.R",
        "upper_arm.L",
        "upper_arm.R",
        "forearm.L",
        "forearm.R",
        "hand.L",
        "hand.R",
        "thigh.L",
        "thigh.R",
        "shin.L",
        "shin.R",
        "foot.L",
        "foot.R",
        "toe.L",
        "toe.R",
    ] {
        assert!(bones.contains_key(required), "missing bone {required}");
        let len = bones[required]["length"].as_f64().unwrap();
        assert!(len >= 0.02, "bone {required} too short: {len}");
    }

    ws.ok(
        "rig.bind",
        &p,
        &json!({"rig": "hero", "mesh": "body", "method": "linear"}),
    );
    let w = ws.ok(
        "rig.weights_auto",
        &p,
        &json!({"mesh": "body", "rig": "hero", "max_influences": 4}),
    );
    assert!(
        w["warnings"].as_array().unwrap().is_empty(),
        "unexpected warnings on connected biped: {}",
        w["warnings"]
    );
    let val = ws.ok("rig.validate", &p, &json!({"rig": "hero", "mesh": "body"}));
    assert_eq!(val["result"]["passed"], true, "{val}");
    assert_eq!(val["result"]["unbound_vertices"], 0, "{val}");

    // Scene entity `body` must exist for `io.export --ids body`.
    let sq = ws.ok("scene.query", &p, &json!({"of": "entities"}));
    let ids: Vec<&str> = sq["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"body"), "missing entity body in {ids:?}");
}

#[test]
fn shapekey_runs_before_skinning_and_anim_drives_bones_with_previous_positions() {
    let reg = formora::operations::registry().unwrap();
    let mut scene = Scene::default();
    let run = |s: &Scene, op: &str, input: Value| -> (Scene, Value) {
        let done = reg
            .run(op, input, Some(Project::of(s)))
            .unwrap_or_else(|e| panic!("{op} failed: {e}"));
        let next = done.scene.unwrap_or_else(|| s.clone());
        (next, done.result)
    };

    let cyl_orig = cylinder_mesh_json(0.2, 2.0, 16, 2);
    let cap_top_idx = cyl_orig["vertices"]
        .as_object()
        .unwrap()
        .keys()
        .position(|k| k == "cap_top")
        .unwrap() as u64;

    (scene, _) = run(
        &scene,
        "mesh.set_asset",
        json!({"mesh": "cyl", "asset": cyl_orig}),
    );
    (scene, _) = run(&scene, "rig.create", json!({"rig": "arm"}));
    (scene, _) = run(
        &scene,
        "rig.bone_set",
        json!({"rig": "arm", "bone": "b1", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]}),
    );
    (scene, _) = run(
        &scene,
        "rig.bone_set",
        json!({"rig": "arm", "bone": "b2", "parent": "b1", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 2.0]}),
    );
    (scene, _) = run(
        &scene,
        "rig.bind",
        json!({"rig": "arm", "mesh": "cyl", "method": "linear"}),
    );
    (scene, _) = run(
        &scene,
        "paint.weight",
        json!({"mesh": "cyl", "group": "b2", "weights": {"cap_top": 1.0}}),
    );
    (scene, _) = run(
        &scene,
        "shapekey.create",
        json!({
            "mesh": "cyl",
            "key": "stretch",
            "value": 1.0,
            "offsets": [{"vertex": cap_top_idx, "delta": [0.0, 0.0, 0.01]}]
        }),
    );

    // Animate b2 rotation X from 0 deg (t=0) to 90 deg (t=1) via #159 action.
    (scene, _) = run(
        &scene,
        "anim.action_create",
        json!({"action": "bend", "fps": 30, "start": 0.0, "end": 1.0, "loop": false}),
    );
    (scene, _) = run(
        &scene,
        "anim.key_set",
        json!({
            "action": "bend",
            "target": "/rigs/arm/bones/b2/rotation_euler_degrees/0",
            "keys": [
                {"time": 0.0, "value": 0.0, "interpolation": "linear"},
                {"time": 1.0, "value": 90.0, "interpolation": "linear"}
            ]
        }),
    );
    let (_, sample) = run(
        &scene,
        "anim.sample",
        json!({"action": "bend", "time": 1.0}),
    );
    assert!(
        (sample["values"]["/rigs/arm/bones/b2/rotation_euler_degrees/0"]
            .as_f64()
            .unwrap()
            - 90.0)
            .abs()
            < 1e-6
    );

    // Set bone pose to 90° X and evaluate through registry (`Stage::ShapeKey` -> `Stage::Skinning`).
    (scene, _) = run(
        &scene,
        "rig.pose_set",
        json!({"rig": "arm", "bones": {"b2": {"rotation_euler_degrees": [90.0, 0.0, 0.0]}}}),
    );
    let eval = reg.evaluate(&scene).unwrap();
    let eval_mesh = &eval.meshes["cyl"];
    let cur = eval_mesh.mesh.get().unwrap().vertices["cap_top"];
    // Local (0,0,2.01) rotated +90° about X around pivot (0,0,1) -> (0, -1.01, 1.0).
    assert!(
        dist3(cur, [0.0, -1.01, 1.0]) < 1e-6,
        "expected shape key delta rotated by skinning to [0, -1.01, 1], got {cur:?}"
    );
    // Without previous_time_seconds, previous_positions matches current deformed positions.
    let prev = eval_mesh.previous_positions.as_ref().unwrap()["cap_top"];
    assert!(dist3(prev, cur) < 1e-12);

    // With a driver targeting bone rotation from an entity translation, evaluate through registry.
    (scene, _) = run(&scene, "rig.pose_set", json!({"rig": "arm", "reset": true}));
    (scene, _) = run(
        &scene,
        "scene.create",
        json!({"id": "ctrl", "kind": "empty", "translation": [90.0, 0.0, 0.0]}),
    );
    (scene, _) = run(
        &scene,
        "anim.driver_set",
        json!({
            "target": "/rigs/arm/bones/b2/rotation_euler_degrees/0",
            "expression": "ang",
            "variables": {"ang": "/entities/ctrl/translation/0"}
        }),
    );
    scene.time_seconds = 1.0;
    let eval_drv = reg.evaluate(&scene).unwrap();
    let cur_drv = eval_drv.meshes["cyl"].mesh.get().unwrap().vertices["cap_top"];
    assert!(
        dist3(cur_drv, [0.0, -1.01, 1.0]) < 1e-6,
        "driver bone rotation failed: {cur_drv:?}"
    );
}

#[test]
fn review_416_regressions() {
    let ws = Workspace::new();
    let p = ws.init();

    // 1a. rig.bone_remove returns scene.in_use (with details.referenced_by) when referenced.
    ws.ok(
        "rig.template",
        &p,
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    ws.ok(
        "anim.action_create",
        &p,
        &json!({"action": "nod", "fps": 30, "start": 0.0, "end": 1.0, "loop": false}),
    );
    ws.ok(
        "anim.key_set",
        &p,
        &json!({
            "action": "nod",
            "target": "/rigs/hero/bones/neck/rotation_euler_degrees/0",
            "keys": [{"time": 0.0, "value": 10.0}]
        }),
    );
    let rm_out = ws.run_json(
        "rig.bone_remove",
        &p,
        &json!({"rig": "hero", "bone": "neck"}),
    );
    assert_eq!(rm_out.status.code(), Some(1), "{}", stdout(&rm_out));
    let rm_json: Value = serde_json::from_slice(&rm_out.stdout).unwrap();
    assert_eq!(rm_json["error"]["code"], "scene.in_use", "{rm_json}");
    assert!(
        rm_json["error"]["details"]["referenced_by"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "action/nod")),
        "{rm_json}"
    );

    // 1b. anim::validate rejects mixed quaternion + Euler channels on the same rig bone.
    let proj_json_path = PathBuf::from(&p).join("project.json");
    let orig_proj_bytes = fs::read(&proj_json_path).unwrap();
    let mut bad_doc: Value = serde_json::from_slice(&orig_proj_bytes).unwrap();
    bad_doc["actions"]["nod"]["channels"]["/rigs/hero/bones/neck/rotation/3"] =
        json!({"extrapolation": "hold", "keys": []});
    fs::write(
        &proj_json_path,
        serde_json::to_vec_pretty(&bad_doc).unwrap(),
    )
    .unwrap();
    let bad_load = ws.run(&["rig", "validate", "--project", &p, "--rig", "hero"]);
    assert_eq!(bad_load.status.code(), Some(1), "{}", stdout(&bad_load));
    let bad_load_json: Value = serde_json::from_slice(&bad_load.stdout).unwrap();
    assert_eq!(
        bad_load_json["error"]["code"], "scene.invalid",
        "{bad_load_json}"
    );
    fs::write(&proj_json_path, orig_proj_bytes).unwrap();

    // 2. rig.validate tracks per-mesh unbound counts independently (no false positive on clean mesh).
    ws.ok(
        "mesh.set_asset",
        &p,
        &json!({
            "mesh": "a_unbound",
            "asset": {
                "vertices": {
                    "v0": [0.0, 0.0, 0.0],
                    "v1": [0.1, 0.0, 0.0],
                    "v2": [0.0, 0.1, 0.0]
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
            }
        }),
    );
    ws.ok("rig.bind", &p, &json!({"rig": "hero", "mesh": "a_unbound"}));
    ws.ok("rig.bind", &p, &json!({"rig": "hero", "mesh": "body"}));
    ws.ok(
        "rig.weights_auto",
        &p,
        &json!({"mesh": "body", "rig": "hero", "max_influences": 4}),
    );
    let val_out = ws.run(&["rig", "validate", "--project", &p, "--rig", "hero"]);
    assert_eq!(val_out.status.code(), Some(2), "{}", stdout(&val_out));
    let val_json: Value = serde_json::from_slice(&val_out.stdout).unwrap();
    assert_eq!(val_json["result"]["unbound_vertices"], 3, "{val_json}");
    let issues = val_json["result"]["issues"].as_array().unwrap();
    assert!(
        !issues.iter().any(|i| i["path"] == "/mesh_assets/body"),
        "clean mesh body falsely flagged: {val_json}"
    );

    // 3a. DQS rejects negative/reflected scale with rig.scale_unsupported.
    ws.ok(
        "mesh.set_asset",
        &p,
        &json!({
            "mesh": "tri_dq",
            "asset": {
                "vertices": {
                    "v0": [0.0, 0.0, 0.0],
                    "v1": [1.0, 0.0, 0.0],
                    "v2": [0.0, 1.0, 0.0]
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
            }
        }),
    );
    ws.ok("rig.create", &p, &json!({"rig": "dq_rig"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "dq_rig", "bone": "root", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]}),
    );
    ws.ok(
        "rig.bind",
        &p,
        &json!({"rig": "dq_rig", "mesh": "tri_dq", "method": "dual_quaternion"}),
    );
    ws.ok(
        "paint.weight",
        &p,
        &json!({"mesh": "tri_dq", "group": "root", "weights": {"v0": 0.5, "v1": 0.5, "v2": 0.5}}),
    );
    // 3b. DQS normalizes scale blend by weight sum so unnormalized weight 0.5 at rest pose keeps v1=[1,0,0].
    let q_rest = ws.ok(
        "rig.query",
        &p,
        &json!({"rig": "dq_rig", "mesh": "tri_dq", "select": "vertices"}),
    );
    assert!(
        dist3(vec3(&q_rest["result"]["vertices"]["v1"]), [1.0, 0.0, 0.0]) < 1e-6,
        "DQS shrank v1 at rest pose: {}",
        q_rest["result"]["vertices"]["v1"]
    );
    for neg_scale in [[-1.0, 1.0, 1.0], [-1.0, -1.0, -1.0]] {
        ws.ok(
            "rig.pose_set",
            &p,
            &json!({"rig": "dq_rig", "bones": {"root": {"scale": neg_scale}}}),
        );
        assert_eq!(
            ws.err_code(
                "rig.query",
                &p,
                &json!({"rig": "dq_rig", "mesh": "tri_dq", "select": "vertices"})
            ),
            "rig.scale_unsupported",
            "expected rig.scale_unsupported for scale {neg_scale:?}"
        );
    }

    // 4. rig.query ignores binding belonging to a different rig.
    ws.ok("rig.create", &p, &json!({"rig": "rig_b"}));
    ws.ok(
        "rig.bone_set",
        &p,
        &json!({"rig": "rig_b", "bone": "hips", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]}),
    );
    ws.ok(
        "rig.pose_set",
        &p,
        &json!({"rig": "rig_b", "bones": {"hips": {"translation": [10.0, 0.0, 0.0]}}}),
    );
    let q_other = ws.ok(
        "rig.query",
        &p,
        &json!({"rig": "rig_b", "mesh": "body", "select": "bounds"}),
    );
    let max_x = q_other["result"]["bounds"][1][0].as_f64().unwrap();
    assert!(
        max_x < 2.0,
        "rig_b must not deform mesh bound to hero (max_x={max_x})"
    );

    // 5a. Overflow rest bone endpoints rejected at rig.bone_set with rig.invalid_value.
    assert_eq!(
        ws.err_code(
            "rig.bone_set",
            &p,
            &json!({
                "rig": "rig_b",
                "bone": "huge",
                "head": [1.5e308, 1.5e308, 0.0],
                "tail": [1.5e308, 1.5e308, 1.0],
                "roll_degrees": 45.0
            })
        ),
        "rig.invalid_value"
    );

    // 5b. Unbounded smooth iterations rejected with rig.invalid_value.
    assert_eq!(
        ws.err_code(
            "rig.weights_edit",
            &p,
            &json!({"mesh": "body", "mode": "smooth", "iterations": 100_000_000})
        ),
        "rig.invalid_value"
    );
}
