//! End-to-end tests for issue #129: measure.*, validate.run, diff.revisions, diff.images.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-feedback-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        // Avoid Linux/Windows argv length limits when passing large JSON via --input.
        let mut owned: Vec<String> = Vec::with_capacity(args.len());
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--input"
                && i + 1 < args.len()
                && args[i + 1].trim_start().starts_with('{')
            {
                let input_name = "_test_input.json";
                std::fs::write(self.path(input_name), args[i + 1]).unwrap();
                owned.push("--input".to_owned());
                owned.push(input_name.to_owned());
                i += 2;
            } else {
                owned.push(args[i].to_owned());
                i += 1;
            }
        }
        let output: Output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(&owned)
            .current_dir(&self.0)
            .output()
            .unwrap();
        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            let stderr = String::from_utf8_lossy(&output.stderr);
            panic!("invalid JSON (exit {code}): {e}\nstdout: {stdout}\nstderr: {stderr}");
        });
        (code, doc)
    }

    fn init_project(&self, name: &str) {
        let (code, doc) = self.run(&["project", "init", "--project", name]);
        assert_eq!(code, 0, "{doc}");
        assert_eq!(doc["ok"], true);
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: expected {expected}, got {actual} (diff {diff} > {tol})"
    );
}

fn write_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) {
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgba).unwrap();
}

/// Builds a regular icosahedron MeshAsset JSON with exact edge length 1.0 and outward normals.
fn regular_icosahedron_asset() -> Value {
    // Standard icosahedron has vertices at cyclic permutations of (0, ±1, ±phi) with edge length 2.
    // Scaling by 0.5 gives exact edge length 1.0.
    let phi = (1.0 + 5.0_f64.sqrt()) / 2.0;
    let s = 0.5;
    let raw = [
        [-s, phi * s, 0.0],
        [s, phi * s, 0.0],
        [-s, -phi * s, 0.0],
        [s, -phi * s, 0.0],
        [0.0, -s, phi * s],
        [0.0, s, phi * s],
        [0.0, -s, -phi * s],
        [0.0, s, -phi * s],
        [phi * s, 0.0, -s],
        [phi * s, 0.0, s],
        [-phi * s, 0.0, -s],
        [-phi * s, 0.0, s],
    ];
    let faces: [[usize; 3]; 20] = [
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    let mut vertices = BTreeMap::new();
    for (i, pos) in raw.iter().enumerate() {
        vertices.insert(format!("v{i:02}"), *pos);
    }
    let mut triangles = BTreeMap::new();
    for (i, [a, b, c]) in faces.iter().enumerate() {
        triangles.insert(
            format!("t{i:02}"),
            json!({
                "vertices": [format!("v{a:02}"), format!("v{b:02}"), format!("v{c:02}")],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            }),
        );
    }
    json!({
        "vertices": vertices,
        "triangles": triangles,
        "material_slots": []
    })
}

#[test]
fn box_2x3x4_bounds_area_volume_and_rotated_30_deg() {
    let dir = TestDir::new();
    dir.init_project("p.formora");
    let (code, doc) = dir.run(&[
        "scene",
        "create",
        "--project",
        "p.formora",
        "--id",
        "box",
        "--kind",
        "cube",
        "--size",
        "2,3,4",
    ]);
    assert_eq!(code, 0, "{doc}");

    let (code, bounds) = dir.run(&[
        "measure",
        "bounds",
        "--project",
        "p.formora",
        "--ids",
        "box",
    ]);
    assert_eq!(code, 0, "{bounds}");
    assert_eq!(bounds["ok"], true);
    let size = bounds["result"]["size"].as_array().unwrap();
    assert_close(size[0].as_f64().unwrap(), 2.0, 1e-9, "bounds.x");
    assert_close(size[1].as_f64().unwrap(), 3.0, 1e-9, "bounds.y");
    assert_close(size[2].as_f64().unwrap(), 4.0, 1e-9, "bounds.z");

    let (code, mesh) = dir.run(&["measure", "mesh", "--project", "p.formora", "--ids", "box"]);
    assert_eq!(code, 0, "{mesh}");
    assert_close(
        mesh["result"]["volume"].as_f64().unwrap(),
        24.0,
        1e-9,
        "vol",
    );
    assert_close(mesh["result"]["area"].as_f64().unwrap(), 52.0, 1e-9, "area");
    assert_eq!(mesh["result"]["closed"], true);
    assert_eq!(mesh["result"]["euler_characteristic"], 2);
    assert_eq!(mesh["warnings"].as_array().unwrap().len(), 0);

    // Rotate 30 degrees around Z and re-check volume & area invariance
    let (code, doc) = dir.run(&[
        "scene",
        "set-transform",
        "--project",
        "p.formora",
        "--id",
        "box",
        "--rotation-euler-degrees",
        "0,0,30",
    ]);
    assert_eq!(code, 0, "{doc}");

    let (code, mesh_rot) = dir.run(&["measure", "mesh", "--project", "p.formora", "--ids", "box"]);
    assert_eq!(code, 0, "{mesh_rot}");
    assert_close(
        mesh_rot["result"]["volume"].as_f64().unwrap(),
        24.0,
        1e-9,
        "rotated vol",
    );
    assert_close(
        mesh_rot["result"]["area"].as_f64().unwrap(),
        52.0,
        1e-9,
        "rotated area",
    );
}

#[test]
fn regular_icosahedron_edge_1_volume_area_euler() {
    let dir = TestDir::new();
    dir.init_project("p.formora");
    let set_input = json!({"mesh": "ico", "asset": regular_icosahedron_asset()}).to_string();
    let (code, doc) = dir.run(&[
        "ops",
        "run",
        "mesh.set_asset",
        "--project",
        "p.formora",
        "--input",
        &set_input,
    ]);
    assert_eq!(code, 0, "{doc}");
    let (code, doc) = dir.run(&[
        "scene",
        "create",
        "--project",
        "p.formora",
        "--id",
        "ico_ent",
        "--kind",
        "mesh",
        "--mesh",
        "ico",
    ]);
    assert_eq!(code, 0, "{doc}");

    let (code, mesh) = dir.run(&[
        "measure",
        "mesh",
        "--project",
        "p.formora",
        "--ids",
        "ico_ent",
    ]);
    assert_eq!(code, 0, "{mesh}");
    assert_close(
        mesh["result"]["volume"].as_f64().unwrap(),
        2.181694990624912,
        1e-9,
        "icosahedron volume",
    );
    assert_close(
        mesh["result"]["area"].as_f64().unwrap(),
        8.660254037844386,
        1e-9,
        "icosahedron area",
    );
    assert_eq!(mesh["result"]["vertices"], 12);
    assert_eq!(mesh["result"]["edges"], 30);
    assert_eq!(mesh["result"]["faces"], 20);
    assert_eq!(mesh["result"]["triangles"], 20);
    assert_eq!(mesh["result"]["euler_characteristic"], 2);
    assert_eq!(mesh["result"]["closed"], true);
}

#[test]
fn measure_mesh_open_warns_and_multi_object_sums_volume() {
    let dir = TestDir::new();
    dir.init_project("p.formora");
    let (code, _) = dir.run(&[
        "scene",
        "create",
        "--project",
        "p.formora",
        "--id",
        "sheet",
        "--kind",
        "plane",
        "--size",
        "2,3",
    ]);
    assert_eq!(code, 0);

    let (code, open) = dir.run(&[
        "measure",
        "mesh",
        "--project",
        "p.formora",
        "--ids",
        "sheet",
    ]);
    assert_eq!(code, 0, "{open}");
    assert_eq!(open["result"]["volume"], Value::Null);
    assert_eq!(open["result"]["closed"], false);
    assert_close(
        open["result"]["area"].as_f64().unwrap(),
        6.0,
        1e-9,
        "plane area",
    );
    let warnings = open["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "mesh.not_closed"),
        "expected mesh.not_closed warning: {open}"
    );

    // Two overlapping 2x3x4 boxes sum volumes (48), no boolean union
    for id in ["b1", "b2"] {
        let (code, _) = dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            id,
            "--kind",
            "cube",
            "--size",
            "2,3,4",
        ]);
        assert_eq!(code, 0);
    }
    let (code, sum) = dir.run(&[
        "measure",
        "mesh",
        "--project",
        "p.formora",
        "--ids",
        "b1,b2",
    ]);
    assert_eq!(code, 0, "{sum}");
    assert_close(
        sum["result"]["volume"].as_f64().unwrap(),
        48.0,
        1e-9,
        "sum volume",
    );
}

#[test]
fn measure_distance_and_angle() {
    let dir = TestDir::new();
    dir.init_project("p.formora");
    let (code, _) = dir.run(&[
        "scene",
        "create",
        "--project",
        "p.formora",
        "--id",
        "a",
        "--kind",
        "cube",
        "--size",
        "2,2,2",
        "--translation",
        "0,0,0",
    ]);
    assert_eq!(code, 0);
    let (code, _) = dir.run(&[
        "scene",
        "create",
        "--project",
        "p.formora",
        "--id",
        "b",
        "--kind",
        "cube",
        "--size",
        "2,2,2",
        "--translation",
        "5,0,0",
        "--rotation-euler-degrees",
        "0,0,90",
    ]);
    assert_eq!(code, 0);

    // Origin distance = 5.0
    let (code, dist_origin) = dir.run(&[
        "measure",
        "distance",
        "--project",
        "p.formora",
        "--from",
        "a",
        "--to",
        "b",
        "--mode",
        "origin",
    ]);
    assert_eq!(code, 0, "{dist_origin}");
    assert_close(
        dist_origin["result"]["distance"].as_f64().unwrap(),
        5.0,
        1e-9,
        "origin distance",
    );

    // Bounds distance = 3.0 (a is [-1,1], b is [4,6])
    let (code, dist_bounds) = dir.run(&[
        "measure",
        "distance",
        "--project",
        "p.formora",
        "--from",
        "a",
        "--to",
        "b",
        "--mode",
        "bounds",
    ]);
    assert_eq!(code, 0, "{dist_bounds}");
    assert_close(
        dist_bounds["result"]["distance"].as_f64().unwrap(),
        3.0,
        1e-9,
        "bounds distance",
    );

    // Point distance
    let (code, dist_pts) = dir.run(&[
        "measure",
        "distance",
        "--project",
        "p.formora",
        "--points",
        "[[0,0,0],[3,4,0]]",
    ]);
    assert_eq!(code, 0, "{dist_pts}");
    assert_close(
        dist_pts["result"]["distance"].as_f64().unwrap(),
        5.0,
        1e-9,
        "point distance",
    );

    // Angle between 3 points = 90 degrees
    let (code, ang_pts) = dir.run(&[
        "measure",
        "angle",
        "--project",
        "p.formora",
        "--points",
        "[[1,0,0],[0,0,0],[0,1,0]]",
    ]);
    assert_eq!(code, 0, "{ang_pts}");
    assert_close(
        ang_pts["result"]["degrees"].as_f64().unwrap(),
        90.0,
        1e-9,
        "angle degrees",
    );
    assert_close(
        ang_pts["result"]["radians"].as_f64().unwrap(),
        std::f64::consts::FRAC_PI_2,
        1e-9,
        "angle radians",
    );

    // Angle between object axes (a has identity, b is rotated 90 deg around Z)
    let (code, ang_obj) = dir.run(&[
        "measure",
        "angle",
        "--project",
        "p.formora",
        "--from",
        "a",
        "--to",
        "b",
    ]);
    assert_eq!(code, 0, "{ang_obj}");
    assert_close(
        ang_obj["result"]["degrees"].as_f64().unwrap(),
        90.0,
        1e-9,
        "object axis angle",
    );
}

#[test]
fn validate_clean_demo_room_and_all_seven_bad_data_cases() {
    let dir = TestDir::new();

    // 0. Clean demo room -> 0 issues, exit 0
    let room = formora::scene::room_demo().unwrap();
    let room_json = dir.path("demo.scene.json");
    room.save(&room_json).unwrap();
    let (code, doc) = dir.run(&[
        "project",
        "migrate",
        "--file",
        room_json.to_str().unwrap(),
        "--project",
        "room.formora",
    ]);
    assert_eq!(code, 0, "{doc}");
    let (code, val) = dir.run(&["validate", "--project", "room.formora"]);
    assert_eq!(code, 0, "{val}");
    assert_eq!(val["ok"], true);
    assert_eq!(val["result"]["passed"], true);
    assert_eq!(val["result"]["total"], 0);
    assert_eq!(val["result"]["truncated"], false);

    // Helper to check a specific problem code on a project
    let expect_code = |proj: &str, extra: &[&str], expected_code: &str| {
        let mut args = vec!["validate", "--project", proj];
        args.extend_from_slice(extra);
        let (code, doc) = dir.run(&args);
        assert_eq!(code, 2, "expected exit 2 for {expected_code}: {doc}");
        assert_eq!(doc["ok"], true);
        assert_eq!(doc["result"]["passed"], false);
        let problems = doc["result"]["problems"].as_array().unwrap();
        assert!(
            problems.iter().any(|p| p["code"] == expected_code),
            "expected problem {expected_code} in {doc}"
        );
        for p in problems {
            assert!(p.get("code").is_some());
            assert!(p.get("entity").is_some());
            assert!(p.get("element").is_some());
            assert!(p.get("severity").is_some());
        }
    };

    // 1. broken_reference
    dir.init_project("broken.formora");
    let (code, _) = dir.run(&[
        "scene",
        "create",
        "--project",
        "broken.formora",
        "--id",
        "box",
        "--kind",
        "cube",
    ]);
    assert_eq!(code, 0);
    let doc_path = dir.path("broken.formora/project.json");
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&doc_path).unwrap()).unwrap();
    raw["entities"]["box"]["parent"] = json!("missing_parent");
    std::fs::write(&doc_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
    expect_code("broken.formora", &[], "broken_reference");

    // 2. non_manifold_edge (3 triangles sharing edge v0-v1)
    dir.init_project("nm.formora");
    let nm_asset = json!({
        "mesh": "nm",
        "asset": {
            "vertices": {
                "v0": [0, 0, 0], "v1": [1, 0, 0],
                "v2": [0, 1, 0], "v3": [0, -1, 0], "v4": [0, 0, 1]
            },
            "triangles": {
                "t0": {"vertices": ["v0", "v1", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t1": {"vertices": ["v1", "v0", "v3"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t2": {"vertices": ["v0", "v1", "v4"], "uv_layers": {}, "corner_normals": null, "material_slot": null}
            },
            "material_slots": []
        }
    })
    .to_string();
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "nm.formora",
            "--input",
            &nm_asset
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "nm.formora",
            "--id",
            "m",
            "--kind",
            "mesh",
            "--mesh",
            "nm"
        ])
        .0,
        0
    );
    expect_code("nm.formora", &[], "non_manifold_edge");

    // 3. inconsistent_winding (2 triangles sharing v0->v1 in the same direction)
    dir.init_project("wind.formora");
    let wind_asset = json!({
        "mesh": "wind",
        "asset": {
            "vertices": {"v0": [0, 0, 0], "v1": [1, 0, 0], "v2": [0, 1, 0], "v3": [0, -1, 0]},
            "triangles": {
                "t0": {"vertices": ["v0", "v1", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t1": {"vertices": ["v0", "v1", "v3"], "uv_layers": {}, "corner_normals": null, "material_slot": null}
            },
            "material_slots": []
        }
    })
    .to_string();
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "wind.formora",
            "--input",
            &wind_asset
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "wind.formora",
            "--id",
            "m",
            "--kind",
            "mesh",
            "--mesh",
            "wind"
        ])
        .0,
        0
    );
    expect_code("wind.formora", &[], "inconsistent_winding");

    // 4. inverted_normals (closed tetrahedron with inward-pointing faces -> negative signed volume)
    dir.init_project("inv.formora");
    let inv_asset = json!({
        "mesh": "inv",
        "asset": {
            "vertices": {"v0": [0, 0, 0], "v1": [1, 0, 0], "v2": [0, 1, 0], "v3": [0, 0, 1]},
            "triangles": {
                "t0": {"vertices": ["v0", "v1", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t1": {"vertices": ["v0", "v3", "v1"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t2": {"vertices": ["v1", "v3", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t3": {"vertices": ["v2", "v3", "v0"], "uv_layers": {}, "corner_normals": null, "material_slot": null}
            },
            "material_slots": []
        }
    })
    .to_string();
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "inv.formora",
            "--input",
            &inv_asset
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "inv.formora",
            "--id",
            "m",
            "--kind",
            "mesh",
            "--mesh",
            "inv"
        ])
        .0,
        0
    );
    expect_code("inv.formora", &[], "inverted_normals");

    // 5. degenerate_triangle (collinear vertices -> area 0)
    dir.init_project("deg.formora");
    let deg_asset = json!({
        "mesh": "deg",
        "asset": {
            "vertices": {"v0": [0, 0, 0], "v1": [1, 0, 0], "v2": [2, 0, 0]},
            "triangles": {
                "t0": {"vertices": ["v0", "v1", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null}
            },
            "material_slots": []
        }
    })
    .to_string();
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "deg.formora",
            "--input",
            &deg_asset
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "deg.formora",
            "--id",
            "m",
            "--kind",
            "mesh",
            "--mesh",
            "deg"
        ])
        .0,
        0
    );
    expect_code("deg.formora", &[], "degenerate_triangle");

    // 6. uv_overlap (two triangles with overlapping UV interiors)
    dir.init_project("uv.formora");
    let uv_asset = json!({
        "mesh": "uv",
        "asset": {
            "vertices": {
                "v0": [0, 0, 0], "v1": [1, 0, 0], "v2": [0, 1, 0],
                "v3": [2, 0, 0], "v4": [3, 0, 0], "v5": [2, 1, 0]
            },
            "triangles": {
                "t0": {
                    "vertices": ["v0", "v1", "v2"],
                    "uv_layers": {"uv0": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]},
                    "corner_normals": null, "material_slot": null
                },
                "t1": {
                    "vertices": ["v3", "v4", "v5"],
                    "uv_layers": {"uv0": [[0.1, 0.1], [0.8, 0.1], [0.1, 0.8]]},
                    "corner_normals": null, "material_slot": null
                }
            },
            "material_slots": []
        }
    })
    .to_string();
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "uv.formora",
            "--input",
            &uv_asset
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "uv.formora",
            "--id",
            "m",
            "--kind",
            "mesh",
            "--mesh",
            "uv"
        ])
        .0,
        0
    );
    expect_code("uv.formora", &[], "uv_overlap");

    // 7. budget_exceeded (cube has 12 triangles, max-triangles 10)
    dir.init_project("budget.formora");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "budget.formora",
            "--id",
            "box",
            "--kind",
            "cube"
        ])
        .0,
        0
    );
    expect_code(
        "budget.formora",
        &["--max-triangles", "10"],
        "budget_exceeded",
    );
}

#[test]
fn diff_revisions_single_moved_entity_and_unavailable() {
    let dir = TestDir::new();
    dir.init_project("p.formora");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "a",
            "--kind",
            "cube"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "b",
            "--kind",
            "cube"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "set-transform",
            "--project",
            "p.formora",
            "--id",
            "a",
            "--translation",
            "1,2,3"
        ])
        .0,
        0
    );

    // Move 1 entity (rev 2 -> rev 3): only "a" listed, exit 2
    let (code, diff) = dir.run(&[
        "diff",
        "revisions",
        "--project",
        "p.formora",
        "--from",
        "2",
        "--to",
        "3",
    ]);
    assert_eq!(code, 2, "{diff}");
    assert_eq!(diff["ok"], true);
    assert_eq!(diff["result"]["passed"], false);
    assert_eq!(
        diff["result"]["changes"],
        json!({"entities": {"changed": ["a"]}})
    );

    // Identical revision -> exit 0, passed true
    let (code, same) = dir.run(&[
        "diff",
        "revisions",
        "--project",
        "p.formora",
        "--from",
        "3",
        "--to",
        "3",
    ]);
    assert_eq!(code, 0, "{same}");
    assert_eq!(same["result"]["passed"], true);
    assert_eq!(same["result"]["changes"], json!({}));

    // Out-of-range revision -> history.unavailable, exit 1
    let (code, err) = dir.run(&[
        "diff",
        "revisions",
        "--project",
        "p.formora",
        "--from",
        "0",
        "--to",
        "99",
    ]);
    assert_eq!(code, 1, "{err}");
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "history.unavailable");
}

#[test]
fn diff_images_identical_modified_and_size_mismatch() {
    let dir = TestDir::new();
    let img_a = dir.path("a.png");
    let img_b = dir.path("b.png");
    let img_small = dir.path("small.png");

    let base = vec![
        100, 120, 140, 255, 50, 60, 70, 255, // row 0
        10, 20, 30, 255, 200, 210, 220, 255, // row 1
    ];
    let mut modified = base.clone();
    modified[0] += 10; // 1 pixel changed by 10

    write_rgba_png(&img_a, 2, 2, &base);
    write_rgba_png(&img_b, 2, 2, &modified);
    write_rgba_png(&img_small, 1, 1, &[100, 120, 140, 255]);

    // Same PNG -> 0 different pixels, exit 0
    let (code, same) = dir.run(&[
        "diff",
        "images",
        "--a",
        img_a.to_str().unwrap(),
        "--b",
        img_a.to_str().unwrap(),
        "--tolerance",
        "2",
    ]);
    assert_eq!(code, 0, "{same}");
    assert_eq!(same["ok"], true);
    assert_eq!(same["result"]["passed"], true);
    assert_eq!(same["result"]["different_pixels"], 0);
    assert_eq!(same["result"]["max_diff"], 0);

    // 1 pixel changed by 10, tolerance 2 -> 1 different pixel, exit 2, passed=false
    let (code, diff) = dir.run(&[
        "diff",
        "images",
        "--a",
        img_a.to_str().unwrap(),
        "--b",
        img_b.to_str().unwrap(),
        "--tolerance",
        "2",
    ]);
    assert_eq!(code, 2, "{diff}");
    assert_eq!(diff["ok"], true);
    assert_eq!(diff["result"]["passed"], false);
    assert_eq!(diff["result"]["different_pixels"], 1);
    assert_eq!(diff["result"]["max_diff"], 10);

    // Same 1 pixel changed by 10, tolerance 10 -> 0 different pixels, exit 0
    let (code, within) = dir.run(&[
        "diff",
        "images",
        "--a",
        img_a.to_str().unwrap(),
        "--b",
        img_b.to_str().unwrap(),
        "--tolerance",
        "10",
    ]);
    assert_eq!(code, 0, "{within}");
    assert_eq!(within["result"]["passed"], true);
    assert_eq!(within["result"]["different_pixels"], 0);

    // Size mismatch -> image.size_mismatch, exit 1
    let (code, mismatch) = dir.run(&[
        "diff",
        "images",
        "--a",
        img_a.to_str().unwrap(),
        "--b",
        img_small.to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "{mismatch}");
    assert_eq!(mismatch["ok"], false);
    assert_eq!(mismatch["error"]["code"], "image.size_mismatch");
}

#[test]
fn measure_edge_cases_and_errors() {
    let dir = TestDir::new();
    dir.init_project("p.formora");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "a",
            "--kind",
            "cube",
            "--size",
            "2,2,2",
            "--translation",
            "0,0,0"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "b",
            "--kind",
            "cube",
            "--size",
            "2,2,2",
            "--translation",
            "5,0,0"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "c",
            "--kind",
            "cube",
            "--size",
            "2,2,2",
            "--translation",
            "0.5,0,0"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "emp",
            "--kind",
            "empty"
        ])
        .0,
        0
    );

    // Collection + instance for measure.mesh instance expansion
    assert_eq!(
        dir.run(&[
            "collection",
            "create",
            "--project",
            "p.formora",
            "--id",
            "col"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "collection",
            "link",
            "--project",
            "p.formora",
            "--id",
            "col",
            "--add",
            "a"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "inst",
            "--kind",
            "instance",
            "--collection",
            "col",
            "--translation",
            "10,0,0"
        ])
        .0,
        0
    );

    // Polygon mesh with loose edge for measure.mesh
    let poly_asset = json!({
        "vertices": {
            "v0": [0, 0, 0], "v1": [2, 0, 0], "v2": [2, 2, 0], "v3": [0, 2, 0], "v4": [3, 0, 0]
        },
        "triangles": {},
        "polygons": {
            "p0": {
                "vertices": ["v0", "v1", "v2", "v3"],
                "uv_layers": {}, "corner_normals": null, "normal": null, "smooth": false, "material_slot": null
            }
        },
        "edges": {
            "e0": ["v0", "v1"], "e1": ["v1", "v2"], "e2": ["v2", "v3"], "e3": ["v3", "v0"],
            "loose": ["v1", "v4"]
        },
        "material_slots": []
    });
    let poly_asset = json!({"mesh": "poly_m", "asset": poly_asset}).to_string();
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "p.formora",
            "--input",
            &poly_asset
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "poly_e",
            "--kind",
            "mesh",
            "--mesh",
            "poly_m"
        ])
        .0,
        0
    );

    // measure.bounds: default (all visible), empty geometry, empty ids, unknown id
    let (code, all_bounds) = dir.run(&["measure", "bounds", "--project", "p.formora"]);
    assert_eq!(code, 0, "{all_bounds}");
    assert!(all_bounds["result"]["min"].is_array());
    let (code, emp_bounds) = dir.run(&[
        "measure",
        "bounds",
        "--project",
        "p.formora",
        "--ids",
        "emp",
    ]);
    assert_eq!(code, 0, "{emp_bounds}");
    assert_eq!(emp_bounds["result"]["min"], Value::Null);
    let (code, err) = dir.run(&[
        "ops",
        "run",
        "measure.bounds",
        "--project",
        "p.formora",
        "--input",
        "{\"ids\":[]}",
    ]);
    assert_eq!(code, 1);
    assert_eq!(err["error"]["code"], "input.invalid");
    let (code, err) = dir.run(&[
        "measure",
        "bounds",
        "--project",
        "p.formora",
        "--ids",
        "ghost",
    ]);
    assert_eq!(code, 1);
    assert_eq!(err["error"]["code"], "entity.not_found");

    // measure.distance: reversed bounds, overlapping bounds (0), and all error paths
    let (code, rev_dist) = dir.run(&[
        "measure",
        "distance",
        "--project",
        "p.formora",
        "--from",
        "b",
        "--to",
        "a",
        "--mode",
        "bounds",
    ]);
    assert_eq!(code, 0, "{rev_dist}");
    assert_close(
        rev_dist["result"]["distance"].as_f64().unwrap(),
        3.0,
        1e-9,
        "rev bounds",
    );
    let (code, overlap_dist) = dir.run(&[
        "measure",
        "distance",
        "--project",
        "p.formora",
        "--from",
        "a",
        "--to",
        "c",
        "--mode",
        "bounds",
    ]);
    assert_eq!(code, 0, "{overlap_dist}");
    assert_close(
        overlap_dist["result"]["distance"].as_f64().unwrap(),
        0.0,
        1e-9,
        "overlap bounds",
    );

    for (input, expected) in [
        (
            json!({"points": [[0,0,0],[1,0,0]], "from": "a"}),
            "input.invalid",
        ),
        (json!({}), "input.invalid"),
        (json!({"from": "a"}), "input.invalid"),
        (json!({"from": "ghost", "to": "a"}), "entity.not_found"),
        (
            json!({"from": "ghost", "to": "a", "mode": "bounds"}),
            "entity.not_found",
        ),
        (
            json!({"from": "emp", "to": "a", "mode": "bounds"}),
            "input.invalid",
        ),
    ] {
        let s = input.to_string();
        let (code, err) = dir.run(&[
            "ops",
            "run",
            "measure.distance",
            "--project",
            "p.formora",
            "--input",
            &s,
        ]);
        assert_eq!(code, 1, "{input}: {err}");
        assert_eq!(err["error"]["code"], expected, "{input}: {err}");
    }

    // measure.angle: axis y & z, and all error paths
    for axis in ["y", "z"] {
        let (code, ang) = dir.run(&[
            "measure",
            "angle",
            "--project",
            "p.formora",
            "--from",
            "a",
            "--to",
            "b",
            "--axis",
            axis,
        ]);
        assert_eq!(code, 0, "{ang}");
        assert_close(ang["result"]["degrees"].as_f64().unwrap(), 0.0, 1e-9, axis);
    }
    for (input, expected) in [
        (
            json!({"points": [[1,0,0],[0,0,0],[0,1,0]], "from": "a"}),
            "input.invalid",
        ),
        (json!({}), "input.invalid"),
        (json!({"from": "a"}), "input.invalid"),
        (json!({"from": "ghost", "to": "a"}), "entity.not_found"),
        (json!({"from": "a", "to": "ghost"}), "entity.not_found"),
        (
            json!({"points": [[0,0,0],[0,0,0],[1,0,0]]}),
            "input.invalid",
        ),
        (
            json!({"points": [[1,0,0],[0,0,0],[0,0,0]]}),
            "input.invalid",
        ),
    ] {
        let s = input.to_string();
        let (code, err) = dir.run(&[
            "ops",
            "run",
            "measure.angle",
            "--project",
            "p.formora",
            "--input",
            &s,
        ]);
        assert_eq!(code, 1, "{input}: {err}");
        assert_eq!(err["error"]["code"], expected, "{input}: {err}");
    }

    // measure.mesh: omitted ids, instance, polygon mesh, empty skipped, error paths
    let (code, all_mesh) = dir.run(&["measure", "mesh", "--project", "p.formora"]);
    assert_eq!(code, 0, "{all_mesh}");
    assert!(all_mesh["result"]["area"].as_f64().unwrap() > 0.0);
    let (code, inst_mesh) =
        dir.run(&["measure", "mesh", "--project", "p.formora", "--ids", "inst"]);
    assert_eq!(code, 0, "{inst_mesh}");
    assert_close(
        inst_mesh["result"]["volume"].as_f64().unwrap(),
        8.0,
        1e-9,
        "instance vol",
    );
    let (code, poly_mesh) = dir.run(&[
        "measure",
        "mesh",
        "--project",
        "p.formora",
        "--ids",
        "poly_e",
    ]);
    assert_eq!(code, 0, "{poly_mesh}");
    assert_close(
        poly_mesh["result"]["area"].as_f64().unwrap(),
        4.0,
        1e-9,
        "poly area",
    );
    assert_eq!(poly_mesh["result"]["edges"], 5);
    let (code, emp_mesh) = dir.run(&["measure", "mesh", "--project", "p.formora", "--ids", "emp"]);
    assert_eq!(code, 0, "{emp_mesh}");
    assert_eq!(emp_mesh["result"]["closed"], false);
    let (code, err) = dir.run(&[
        "ops",
        "run",
        "measure.mesh",
        "--project",
        "p.formora",
        "--input",
        "{\"ids\":[]}",
    ]);
    assert_eq!(code, 1);
    assert_eq!(err["error"]["code"], "input.invalid");
    let (code, err) = dir.run(&[
        "measure",
        "mesh",
        "--project",
        "p.formora",
        "--ids",
        "ghost",
    ]);
    assert_eq!(code, 1);
    assert_eq!(err["error"]["code"], "entity.not_found");
}

#[test]
fn validate_edge_cases_broken_refs_polygons_budgets_and_truncation() {
    let dir = TestDir::new();

    // 1. All broken_reference variants in one project
    dir.init_project("refs.formora");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "refs.formora",
            "--id",
            "box",
            "--kind",
            "cube"
        ])
        .0,
        0
    );
    let mesh_input = json!({
        "mesh": "m1",
        "asset": {
            "vertices": {"v0": [0,0,0], "v1": [1,0,0], "v2": [0,1,0]},
            "triangles": {"t0": {"vertices": ["v0","v1","v2"], "uv_layers": {}, "corner_normals": null, "material_slot": 0}},
            "material_slots": ["mat_ok"]
        }
    })
    .to_string();
    assert_eq!(
        dir.run(&[
            "material",
            "set",
            "--project",
            "refs.formora",
            "--id",
            "mat_ok",
            "--base-color",
            "1,1,1,1",
            "--roughness",
            "0.5",
            "--metallic",
            "0"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "refs.formora",
            "--input",
            &mesh_input
        ])
        .0,
        0
    );
    let doc_path = dir.path("refs.formora/project.json");
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&doc_path).unwrap()).unwrap();
    raw["active_camera"] = json!("missing_cam");
    raw["entities"]["box"]["content"]["material"] = json!("missing_mat");
    raw["entities"]["bad_mesh"] = json!({
        "name": "bad_mesh", "parent": null,
        "transform": {"translation": [0,0,0], "rotation": [0,0,0,1], "scale": [1,1,1]},
        "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "missing_mesh"}, "material": null}
    });
    raw["entities"]["bad_inst"] = json!({
        "name": "bad_inst", "parent": null,
        "transform": {"translation": [0,0,0], "rotation": [0,0,0,1], "scale": [1,1,1]},
        "content": {"kind": "instance", "collection": "missing_col"}
    });
    raw["collections"] = json!({"c1": {"entities": ["missing_ent"], "visible": true}});
    raw["doors"] = json!({"d1": {
        "entity": "missing_door_ent",
        "closed_rotation": [0,0,0,1], "open_rotation": [0,0,0,1],
        "duration_seconds": 1.0, "progress": 0.0, "target_open": false
    }});
    raw["annotations"] = json!([{"text": "hi", "entity": "missing_ann_ent", "position": [0,0,0]}]);
    raw["materials"] = json!({}); // makes mesh m1's material_slot[0] ("mat_ok") broken!
    std::fs::write(&doc_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

    let (code, doc) = dir.run(&["validate", "--project", "refs.formora"]);
    assert_eq!(code, 2, "{doc}");
    let problems = doc["result"]["problems"].as_array().unwrap();
    assert!(problems.len() >= 8, "expected >= 8 broken refs: {doc}");
    assert!(problems.iter().all(|p| p["code"] == "broken_reference"));

    // 2. Polygons: degenerate polygon, polygon UV overlap, and max_vertices / max_entities budgets
    dir.init_project("poly.formora");
    let poly_input = json!({
        "mesh": "pm",
        "asset": {
            "vertices": {
                "v0": [0,0,0], "v1": [1,0,0], "v2": [1,1,0], "v3": [0,1,0],
                "v4": [2,0,0], "v5": [3,0,0], "v6": [3,1,0], "v7": [2,1,0],
                "d0": [0,0,2], "d1": [1,0,2], "d2": [2,0,2], "d3": [3,0,2]
            },
            "triangles": {},
            "edges": {
                "e0": ["v0","v1"], "e1": ["v1","v2"], "e2": ["v2","v3"], "e3": ["v3","v0"],
                "e4": ["v4","v5"], "e5": ["v5","v6"], "e6": ["v6","v7"], "e7": ["v7","v4"],
                "e8": ["d0","d1"], "e9": ["d1","d2"], "e10": ["d2","d3"], "e11": ["d3","d0"]
            },
            "polygons": {
                "p0": {
                    "vertices": ["v0","v1","v2","v3"],
                    "uv_layers": {"uv0": [[0.0,0.0],[1.0,0.0],[1.0,1.0],[0.0,1.0]]},
                    "corner_normals": null, "normal": null, "smooth": false, "material_slot": null
                },
                "p1": {
                    "vertices": ["v4","v5","v6","v7"],
                    "uv_layers": {"uv0": [[0.2,0.2],[0.9,0.2],[0.9,0.9],[0.2,0.9]]},
                    "corner_normals": null, "normal": null, "smooth": false, "material_slot": null
                },
                "p_deg": {
                    "vertices": ["d0","d1","d2","d3"],
                    "uv_layers": {"uv0": [[2.0,2.0],[3.0,2.0],[3.0,3.0],[2.0,3.0]]},
                    "corner_normals": null, "normal": null, "smooth": false, "material_slot": null
                }
            },
            "uv_layout": {"layers": ["uv0"], "active": "uv0"},
            "material_slots": []
        }
    })
    .to_string();
    let (c, d) = dir.run(&[
        "ops",
        "run",
        "mesh.set_asset",
        "--project",
        "poly.formora",
        "--input",
        &poly_input,
    ]);
    assert_eq!(c, 0, "{d}");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "poly.formora",
            "--id",
            "pe",
            "--kind",
            "mesh",
            "--mesh",
            "pm"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "poly.formora",
            "--id",
            "pl",
            "--kind",
            "plane"
        ])
        .0,
        0
    );
    let (code, doc) = dir.run(&[
        "validate",
        "--project",
        "poly.formora",
        "--max-vertices",
        "1",
        "--max-entities",
        "1",
    ]);
    assert_eq!(code, 2, "{doc}");
    let codes: Vec<&str> = doc["result"]["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"degenerate_triangle"), "{doc}");
    assert!(codes.contains(&"uv_overlap"), "{doc}");
    assert!(codes.contains(&"budget_exceeded"), "{doc}");

    // 3. Truncation at 1000 problems
    dir.init_project("trunc.formora");
    let mut verts = BTreeMap::new();
    let mut tris = BTreeMap::new();
    for i in 0..1005 {
        let a = format!("a{i:04}");
        let b = format!("b{i:04}");
        let c = format!("c{i:04}");
        let y = i as f64;
        verts.insert(a.clone(), [0.0, y, 0.0]);
        verts.insert(b.clone(), [1.0, y, 0.0]);
        verts.insert(c.clone(), [2.0, y, 0.0]);
        tris.insert(
            format!("t{i:04}"),
            json!({"vertices": [a, b, c], "uv_layers": {}, "corner_normals": null, "material_slot": null}),
        );
    }
    let trunc_input = json!({
        "mesh": "many",
        "asset": {"vertices": verts, "triangles": tris, "material_slots": []}
    })
    .to_string();
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "trunc.formora",
            "--input",
            &trunc_input
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "trunc.formora",
            "--id",
            "e",
            "--kind",
            "mesh",
            "--mesh",
            "many"
        ])
        .0,
        0
    );
    let (code, doc) = dir.run(&["validate", "--project", "trunc.formora"]);
    assert_eq!(code, 2, "{doc}");
    assert_eq!(doc["result"]["truncated"], true);
    assert_eq!(doc["result"]["total"], 1005);
    assert_eq!(doc["result"]["problems"].as_array().unwrap().len(), 1000);
}

#[test]
fn diff_revisions_across_undo_and_redo() {
    let dir = TestDir::new();
    dir.init_project("p.formora");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "a",
            "--kind",
            "cube"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "p.formora",
            "--id",
            "b",
            "--kind",
            "cube"
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "set-transform",
            "--project",
            "p.formora",
            "--id",
            "a",
            "--translation",
            "2,0,0"
        ])
        .0,
        0
    );
    // Undo rev 3 -> now at rev 4 (state of rev 2), redo stack has rev 3
    assert_eq!(dir.run(&["undo", "--project", "p.formora"]).0, 0);

    // rev 4 vs rev 2 -> identical (exit 0)
    let (code, same) = dir.run(&[
        "diff",
        "revisions",
        "--project",
        "p.formora",
        "--from",
        "4",
        "--to",
        "2",
    ]);
    assert_eq!(code, 0, "{same}");
    assert_eq!(same["result"]["passed"], true);

    // rev 0 vs rev 3 (walks undo to 0, and redo to 3!) -> exit 2
    let (code, diff) = dir.run(&[
        "diff",
        "revisions",
        "--project",
        "p.formora",
        "--from",
        "0",
        "--to",
        "3",
    ]);
    assert_eq!(code, 2, "{diff}");
    assert_eq!(diff["result"]["passed"], false);
    assert_eq!(
        diff["result"]["changes"]["entities"]["added"],
        json!(["a", "b"])
    );
}

#[test]
fn diff_revisions_after_undo_from_single_edit_and_post_undo_branch() {
    let dir = TestDir::new();

    // Case 1: rev 0 -> rev 1 (create box) -> undo (rev 2; undo=[], redo=[step(rev=1)], current=rev 0)
    dir.init_project("single.formora");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "single.formora",
            "--id",
            "box",
            "--kind",
            "cube",
        ])
        .0,
        0
    );
    assert_eq!(dir.run(&["undo", "--project", "single.formora"]).0, 0);
    let (code, diff) = dir.run(&[
        "diff",
        "revisions",
        "--project",
        "single.formora",
        "--from",
        "0",
        "--to",
        "1",
    ]);
    assert_eq!(code, 2, "{diff}");
    assert_eq!(diff["result"]["passed"], false);
    assert_eq!(
        diff["result"]["changes"]["entities"]["added"],
        json!(["box"])
    );

    // Case 2: rev 0 -> rev 1 -> rev 2 -> undo (rev 3, state=rev 1) -> create b (rev 4)
    dir.init_project("branch.formora");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "branch.formora",
            "--id",
            "a",
            "--kind",
            "cube",
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "branch.formora",
            "--id",
            "tmp",
            "--kind",
            "cube",
        ])
        .0,
        0
    );
    assert_eq!(dir.run(&["undo", "--project", "branch.formora"]).0, 0);
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "branch.formora",
            "--id",
            "b",
            "--kind",
            "cube",
        ])
        .0,
        0
    );
    let (code, diff) = dir.run(&[
        "diff",
        "revisions",
        "--project",
        "branch.formora",
        "--from",
        "3",
        "--to",
        "4",
    ]);
    assert_eq!(code, 2, "{diff}");
    assert_eq!(diff["result"]["passed"], false);
    assert_eq!(diff["result"]["changes"]["entities"]["added"], json!(["b"]));
}

#[test]
fn validate_uv_overlap_sets_truncated_when_over_1000() {
    let dir = TestDir::new();
    dir.init_project("uvtrunc.formora");
    // 46 identically-overlapping UV triangles produce 46 * 45 / 2 = 1035 UV overlap warnings.
    let mut verts = BTreeMap::new();
    let mut tris = BTreeMap::new();
    for i in 0..46 {
        let a = format!("a{i:02}");
        let b = format!("b{i:02}");
        let c = format!("c{i:02}");
        let z = i as f64;
        verts.insert(a.clone(), [0.0, 0.0, z]);
        verts.insert(b.clone(), [1.0, 0.0, z]);
        verts.insert(c.clone(), [0.0, 1.0, z]);
        tris.insert(
            format!("t{i:02}"),
            json!({
                "vertices": [a, b, c],
                "uv_layers": {"uv0": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]},
                "corner_normals": null,
                "material_slot": null
            }),
        );
    }
    let input = json!({
        "mesh": "uv_many",
        "asset": {
            "vertices": verts,
            "triangles": tris,
            "uv_layout": {"layers": ["uv0"], "active": "uv0"},
            "material_slots": []
        }
    })
    .to_string();
    let (c, d) = dir.run(&[
        "ops",
        "run",
        "mesh.set_asset",
        "--project",
        "uvtrunc.formora",
        "--input",
        &input,
    ]);
    assert_eq!(c, 0, "{d}");
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "uvtrunc.formora",
            "--id",
            "e",
            "--kind",
            "mesh",
            "--mesh",
            "uv_many",
        ])
        .0,
        0
    );
    let (code, doc) = dir.run(&["validate", "--project", "uvtrunc.formora"]);
    assert_eq!(code, 2, "{doc}");
    assert_eq!(doc["result"]["problems"].as_array().unwrap().len(), 1000);
    assert!(
        doc["result"]["total"].as_u64().unwrap() > 1000,
        "expected total > 1000: {doc}"
    );
    assert_eq!(doc["result"]["truncated"], true, "{doc}");
}

#[test]
fn validate_checks_mesh_and_budget_even_with_broken_reference() {
    let dir = TestDir::new();
    dir.init_project("both.formora");
    // Inverted-normal closed tetrahedron (negative signed volume) + a cube (12 tris) + broken active_camera
    let inv_asset = json!({
        "mesh": "inv",
        "asset": {
            "vertices": {"v0": [0, 0, 0], "v1": [1, 0, 0], "v2": [0, 1, 0], "v3": [0, 0, 1]},
            "triangles": {
                "t0": {"vertices": ["v0", "v1", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t1": {"vertices": ["v0", "v3", "v1"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t2": {"vertices": ["v1", "v3", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
                "t3": {"vertices": ["v2", "v3", "v0"], "uv_layers": {}, "corner_normals": null, "material_slot": null}
            },
            "material_slots": []
        }
    })
    .to_string();
    assert_eq!(
        dir.run(&[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            "both.formora",
            "--input",
            &inv_asset,
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "both.formora",
            "--id",
            "m",
            "--kind",
            "mesh",
            "--mesh",
            "inv",
        ])
        .0,
        0
    );
    assert_eq!(
        dir.run(&[
            "scene",
            "create",
            "--project",
            "both.formora",
            "--id",
            "box",
            "--kind",
            "cube",
        ])
        .0,
        0
    );
    let doc_path = dir.path("both.formora/project.json");
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&doc_path).unwrap()).unwrap();
    raw["active_camera"] = json!("missing_cam");
    std::fs::write(&doc_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

    let (code, doc) = dir.run(&[
        "validate",
        "--project",
        "both.formora",
        "--max-triangles",
        "5",
    ]);
    assert_eq!(code, 2, "{doc}");
    let codes: Vec<&str> = doc["result"]["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"broken_reference"), "{doc}");
    assert!(codes.contains(&"inverted_normals"), "{doc}");
    assert!(codes.contains(&"budget_exceeded"), "{doc}");
}

#[test]
fn validate_invalid_mesh_asset_does_not_panic() {
    use sha2::{Digest, Sha256};

    let dir = TestDir::new();
    dir.init_project("badmesh.formora");
    // Build a syntactically valid MeshAsset JSON whose triangle references a missing vertex ID.
    let bad_asset = json!({
        "vertices": {"v0": [0.0, 0.0, 0.0], "v1": [1.0, 0.0, 0.0]},
        "triangles": {
            "t0": {
                "vertices": ["v0", "v1", "v_missing"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            }
        },
        "material_slots": []
    });
    let bytes = serde_json::to_vec(&bad_asset).unwrap();
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let assets_dir = dir.path("badmesh.formora/assets");
    std::fs::create_dir_all(&assets_dir).unwrap();
    std::fs::write(assets_dir.join(&hash), &bytes).unwrap();

    let doc_path = dir.path("badmesh.formora/project.json");
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&doc_path).unwrap()).unwrap();
    raw["mesh_assets"] = json!({"m_bad": {"asset": hash}});
    raw["entities"] = json!({
        "e_bad": {
            "name": "e_bad",
            "parent": null,
            "transform": {"translation": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0]},
            "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "m_bad"}, "material": null}
        }
    });
    std::fs::write(&doc_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

    let (code, doc) = dir.run(&["validate", "--project", "badmesh.formora"]);
    assert_eq!(code, 2, "{doc}");
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["result"]["passed"], false);
    let problems = doc["result"]["problems"].as_array().unwrap();
    assert!(
        problems.iter().any(|p| p["code"] == "broken_reference"
            && p["entity"] == "e_bad"
            && p["element"] == "mesh:m_bad"),
        "expected broken_reference for e_bad / mesh:m_bad: {doc}"
    );
}
