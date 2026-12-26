//! Acceptance and CLI integration tests for paint operations (#145).
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-paint-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let project = self.path(name);
        let out = self.run(&["project", "init", "--project", project.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "project init failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        project
    }

    fn ok(&self, project: &Path, op: &str, input: Value) -> Value {
        let input_str = input.to_string();
        let out = self.run(&[
            "ops",
            "run",
            op,
            "--project",
            project.to_str().unwrap(),
            "--input",
            &input_str,
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{op} failed: stdout={stdout} stderr={stderr}"
        );
        let v: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(v["ok"], true, "{op}: {v}");
        v["result"].clone()
    }

    fn err(&self, project: &Path, op: &str, input: Value) -> String {
        let input_str = input.to_string();
        let out = self.run(&[
            "ops",
            "run",
            op,
            "--project",
            project.to_str().unwrap(),
            "--input",
            &input_str,
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{op} expected exit 1: {stdout}");
        let v: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(v["ok"], false, "{op}: {v}");
        v["error"]["code"].as_str().unwrap().to_owned()
    }

    fn query_corners(&self, project: &Path, mesh: &str) -> Vec<Value> {
        let res = self.ok(
            project,
            "mesh.query",
            json!({"mesh": mesh, "domain": "corner", "limit": 1000}),
        );
        res["elements"].as_array().unwrap().clone()
    }

    fn query_vertices(&self, project: &Path, mesh: &str) -> Vec<Value> {
        let res = self.ok(
            project,
            "mesh.query",
            json!({"mesh": mesh, "domain": "vertex", "limit": 1000}),
        );
        res["elements"].as_array().unwrap().clone()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn decode_png_rgba(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    (info.width, info.height, buf)
}

#[test]
fn ac1_top_face_vertex_color_fill_preserves_unselected_corners_bit_identical() {
    let ws = Workspace::new();
    let p = ws.init_project("ac1.formora");
    ws.ok(
        &p,
        "mesh.primitive_cube",
        json!({"mesh": "seat", "size": [1.0, 1.0, 1.0]}),
    );
    // Seed an existing color with specific bit patterns on all corners.
    let base = [0.123456789, 0.234567891, 0.345678912, 0.87654321];
    ws.ok(
        &p,
        "paint.vertex_color",
        json!({"mesh": "seat", "layer": "color", "color": base}),
    );
    let before = ws.query_corners(&p, "seat");
    assert_eq!(before.len(), 24);

    // Fill only the top (+Z) face.
    let fill: [f64; 4] = [0.4, 0.2, 0.1, 1.0];
    let res = ws.ok(
        &p,
        "paint.vertex_color",
        json!({
            "mesh": "seat",
            "layer": "color",
            "select": {
                "domain": "face",
                "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1.0}}
            },
            "color": fill
        }),
    );
    assert_eq!(res["corners_modified"], 4);

    let top_face = ws.ok(
        &p,
        "mesh.select",
        json!({
            "mesh": "seat",
            "domain": "face",
            "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 1.0}}
        }),
    );
    let top_id = top_face["ids"][0].as_str().unwrap();

    let after = ws.query_corners(&p, "seat");
    for (b, a) in before.iter().zip(after.iter()) {
        let col = a["attributes"]["color"].as_array().unwrap();
        let got = [
            col[0].as_f64().unwrap(),
            col[1].as_f64().unwrap(),
            col[2].as_f64().unwrap(),
            col[3].as_f64().unwrap(),
        ];
        if a["face"] == top_id {
            for k in 0..4 {
                assert_eq!(got[k].to_bits(), fill[k].to_bits(), "top corner mismatch");
            }
        } else {
            let old = b["attributes"]["color"].as_array().unwrap();
            for k in 0..4 {
                assert_eq!(
                    got[k].to_bits(),
                    old[k].as_f64().unwrap().to_bits(),
                    "unselected corner changed"
                );
            }
        }
    }
}

#[test]
fn ac2_linear_falloff_half_radius_and_outside_bit_identical() {
    let ws = Workspace::new();
    let p = ws.init_project("ac2.formora");
    // 3 vertices on X axis: x = 0.0 (d=0), x = 0.5 (d=r/2), x = 1.0 (d=r), x = 2.0 (d>r).
    ws.ok(
        &p,
        "mesh.create",
        json!({
            "mesh": "strip",
            "positions": [
                [0.0, 0.0, 0.0],
                [0.5, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [2.0, 0.0, 0.0],
                [0.0, 1.0, 0.0]
            ],
            "faces": [[0, 1, 4], [1, 2, 4], [2, 3, 4]]
        }),
    );
    let init = [0.0, 0.0, 0.0, 1.0];
    ws.ok(
        &p,
        "paint.vertex_color",
        json!({"mesh": "strip", "color": init}),
    );
    ws.ok(
        &p,
        "paint.vertex_color",
        json!({
            "mesh": "strip",
            "strokes": [{
                "points": [[0.0, 0.0, 0.0]],
                "radius": 1.0,
                "falloff": "linear",
                "blend": "mix",
                "strength": 1.0,
                "color": [1.0, 0.0, 0.0, 1.0]
            }]
        }),
    );
    let corners = ws.query_corners(&p, "strip");
    for c in corners {
        let vid = c["vertex"].as_str().unwrap();
        let col = c["attributes"]["color"].as_array().unwrap();
        let r = col[0].as_f64().unwrap();
        let a = col[3].as_f64().unwrap();
        assert!((a - 1.0).abs() <= 1e-12);
        match vid {
            "v0" => assert!((r - 1.0).abs() <= 1e-6, "v0 got {r}"),
            "v1" => assert!((r - 0.5).abs() <= 1e-6, "v1 (d=r/2) got {r}"),
            "v2" | "v3" | "v4" => {
                assert_eq!(r.to_bits(), 0.0_f64.to_bits(), "{vid} changed to {r}")
            }
            _ => panic!("unexpected vertex {vid}"),
        }
    }
}

#[test]
fn ac3_weight_normalize_caps_influences_and_sums_to_one() {
    let ws = Workspace::new();
    let p = ws.init_project("ac3.formora");
    ws.ok(
        &p,
        "mesh.create",
        json!({
            "mesh": "organic",
            "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0], [1, 1, 0]],
            "faces": [[0, 1, 2], [1, 3, 2]]
        }),
    );
    // Assign 6 groups to v0, 2 groups to v1, 0 groups to v2, 1 group to v3.
    let weights: [(&str, f64); 6] = [
        ("spine", 0.9),
        ("chest", 0.7),
        ("neck", 0.5),
        ("shoulder_l", 0.5),
        ("shoulder_r", 0.4),
        ("head", 0.2),
    ];
    for (group, w) in weights {
        ws.ok(
            &p,
            "paint.weight",
            json!({"mesh": "organic", "group": group, "weights": {"v0": w}}),
        );
    }
    ws.ok(
        &p,
        "paint.weight",
        json!({"mesh": "organic", "group": "spine", "weights": {"v1": 0.3, "v3": 0.4}}),
    );
    ws.ok(
        &p,
        "paint.weight",
        json!({"mesh": "organic", "group": "chest", "weights": {"v1": 0.1}}),
    );

    let res = ws.ok(
        &p,
        "paint.weight_normalize",
        json!({"mesh": "organic", "max_influences": 4}),
    );
    assert_eq!(res["vertices_normalized"], 3);
    assert_eq!(res["weights_pruned"], 2);

    let verts = ws.query_vertices(&p, "organic");
    for v in verts {
        let id = v["id"].as_str().unwrap();
        let attrs = v["attributes"].as_object().unwrap();
        let mut nonzero: BTreeMap<String, f64> = BTreeMap::new();
        for (k, val) in attrs {
            if let Some(g) = k.strip_prefix("weight:") {
                let w = val.as_f64().unwrap();
                if w > 0.0 {
                    nonzero.insert(g.to_owned(), w);
                }
            }
        }
        if id == "v2" {
            assert!(nonzero.is_empty(), "unweighted v2 stayed 0");
            continue;
        }
        let sum: f64 = nonzero.values().sum();
        assert!((sum - 1.0).abs() <= 1e-9, "{id} sum={sum}");
        assert!(nonzero.len() <= 4, "{id} influences={}", nonzero.len());
        if id == "v0" {
            // Deterministic tie-break: neck (0.5) and shoulder_l (0.5) both kept; shoulder_r and head pruned.
            assert_eq!(nonzero.len(), 4);
            assert!(nonzero.contains_key("spine"));
            assert!(nonzero.contains_key("chest"));
            assert!(nonzero.contains_key("neck"));
            assert!(nonzero.contains_key("shoulder_l"));
            assert!(!nonzero.contains_key("shoulder_r"));
            assert!(!nonzero.contains_key("head"));
        }
    }
}

#[test]
fn ac4_unit_plane_red_fill_64x64_all_4096_pixels_exact() {
    let ws = Workspace::new();
    let p = ws.init_project("ac4.formora");
    ws.ok(
        &p,
        "mesh.primitive_plane",
        json!({"mesh": "plane", "size": [1.0, 1.0]}),
    );
    ws.ok(
        &p,
        "uv.project",
        json!({"mesh": "plane", "method": "planar", "axis": "z", "layer": "uv"}),
    );
    ws.ok(
        &p,
        "paint.image_create",
        json!({"image": "tex", "width": 64, "height": 64, "color": [1.0, 1.0, 1.0, 1.0]}),
    );
    let res = ws.ok(
        &p,
        "paint.texture",
        json!({
            "mesh": "plane",
            "image": "tex",
            "layer": "uv",
            "color": [1.0, 0.0, 0.0, 1.0],
            "bleed": 4
        }),
    );
    assert_eq!(res["pixels_modified"], 4096);

    let out_png = ws.path("red.png");
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "tex", "output": out_png.to_str().unwrap()}),
    );
    let (w, h, px) = decode_png_rgba(&out_png);
    assert_eq!((w, h), (64, 64));
    assert_eq!(px.len(), 4096 * 4);
    for (i, chunk) in px.chunks_exact(4).enumerate() {
        assert_eq!(chunk, &[255, 0, 0, 255], "pixel {i} mismatch");
    }
}

#[test]
fn ac5_3d_stroke_crossing_uv_seam_matches_both_sides_within_2_over_255() {
    let ws = Workspace::new();
    let p = ws.init_project("ac5.formora");
    // Two adjacent quads sharing edge x = 0.0 in 3D, separated in UV space into two disjoint islands:
    // Left face f0: x in [-1, 0], y in [0, 1] -> UV u in [0.05, 0.40], v in [0.25, 0.75]
    // Right face f1: x in [0, 1], y in [0, 1] -> UV u in [0.60, 0.95], v in [0.25, 0.75]
    ws.ok(
        &p,
        "mesh.create",
        json!({
            "mesh": "seam_mesh",
            "positions": [
                [-1.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [-1.0, 1.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0]
            ],
            "faces": [[0, 1, 2, 3], [1, 4, 5, 2]]
        }),
    );
    ws.ok(
        &p,
        "mesh.attribute_set",
        json!({
            "mesh": "seam_mesh",
            "name": "uv",
            "domain": "corner",
            "type": "vec2",
            "values": {
                "c0": [0.05, 0.25],
                "c1": [0.40, 0.25],
                "c2": [0.40, 0.75],
                "c3": [0.05, 0.75],
                "c4": [0.60, 0.25],
                "c5": [0.95, 0.25],
                "c6": [0.95, 0.75],
                "c7": [0.60, 0.75]
            }
        }),
    );
    ws.ok(
        &p,
        "paint.image_create",
        json!({"image": "seam_tex", "width": 128, "height": 128, "color": [0.1, 0.1, 0.1, 1.0]}),
    );
    // Stroke runs straight across the 3D seam at x = 0, y = 0.5.
    ws.ok(
        &p,
        "paint.texture",
        json!({
            "mesh": "seam_mesh",
            "image": "seam_tex",
            "layer": "uv",
            "bleed": 4,
            "strokes": [{
                "points": [[-0.5, 0.5, 0.0], [0.5, 0.5, 0.0]],
                "radius": 0.3,
                "falloff": "linear",
                "blend": "mix",
                "strength": 1.0,
                "color": [0.0, 0.8, 0.2, 1.0]
            }]
        }),
    );

    let out_png = ws.path("seam.png");
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "seam_tex", "output": out_png.to_str().unwrap()}),
    );
    let (w, h, px) = decode_png_rgba(&out_png);
    let sample = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    // Rightmost interior pixel of left island (u ≈ 0.40) vs leftmost interior pixel of right island (u ≈ 0.60).
    let py = h / 2;
    let left_x = (0.40_f64 * w as f64).floor() as u32 - 1;
    let right_x = (0.60_f64 * w as f64).ceil() as u32;
    let pl = sample(left_x, py);
    let pr = sample(right_x, py);
    // Sanity check that the stroke actually painted green there.
    assert!(pl[1] > pl[0] + 50, "stroke did not hit left seam: {pl:?}");
    for c in 0..4 {
        let diff = pl[c].abs_diff(pr[c]);
        assert!(
            diff <= 2,
            "seam channel {c} mismatch: left={pl:?} right={pr:?} diff={diff}"
        );
    }
}

#[test]
fn ac6_image_create_over_8192_fails_without_allocating() {
    let ws = Workspace::new();
    let p = ws.init_project("ac6.formora");
    assert_eq!(
        ws.err(
            &p,
            "paint.image_create",
            json!({"image": "huge", "width": 100000, "height": 64}),
        ),
        "paint.limit_exceeded"
    );
    assert_eq!(
        ws.err(
            &p,
            "paint.image_create",
            json!({"image": "huge2", "width": 64, "height": 8193}),
        ),
        "paint.limit_exceeded"
    );
    assert_eq!(
        ws.err(
            &p,
            "paint.image_create",
            json!({"image": "zero", "width": 0, "height": 64}),
        ),
        "paint.invalid_value"
    );
}

#[test]
fn ac7_repeated_texture_strokes_produce_byte_identical_png() {
    let ws = Workspace::new();
    let stroke = json!([{
        "points": [[-0.25, -0.25, 0.0], [0.25, 0.25, 0.0]],
        "radius": 0.35,
        "falloff": "linear",
        "blend": "mix",
        "strength": 0.85,
        "color": [0.2, 0.5, 0.9, 1.0]
    }]);

    let run_once = |name: &str| -> Vec<u8> {
        let p = ws.init_project(name);
        ws.ok(
            &p,
            "mesh.primitive_plane",
            json!({"mesh": "pl", "size": [1.0, 1.0]}),
        );
        ws.ok(
            &p,
            "uv.project",
            json!({"mesh": "pl", "method": "planar", "axis": "z"}),
        );
        ws.ok(
            &p,
            "paint.image_create",
            json!({"image": "wood", "width": 64, "height": 64, "color": [0.8, 0.7, 0.6, 1.0]}),
        );
        ws.ok(
            &p,
            "paint.texture",
            json!({"mesh": "pl", "image": "wood", "layer": "uv", "strokes": stroke}),
        );
        let out_png = ws.path(&format!("{name}.png"));
        ws.ok(
            &p,
            "paint.image_export",
            json!({"image": "wood", "output": out_png.to_str().unwrap()}),
        );
        fs::read(&out_png).unwrap()
    };

    let bytes_a = run_once("det_a.formora");
    let bytes_b = run_once("det_b.formora");
    assert_eq!(bytes_a, bytes_b, "PNG bytes differed across identical runs");
}

#[test]
fn paint_errors_and_undo_redo_preserve_assets() {
    let ws = Workspace::new();
    let p = ws.init_project("undo.formora");
    ws.ok(
        &p,
        "mesh.primitive_plane",
        json!({"mesh": "pl", "size": [1.0, 1.0]}),
    );
    ws.ok(
        &p,
        "paint.image_create",
        json!({"image": "img", "width": 16, "height": 16, "color": [1.0, 1.0, 1.0, 1.0]}),
    );
    assert_eq!(
        ws.err(
            &p,
            "paint.image_create",
            json!({"image": "img", "width": 16, "height": 16}),
        ),
        "paint.image_exists"
    );
    assert_eq!(
        ws.err(
            &p,
            "paint.texture",
            json!({"mesh": "pl", "image": "missing", "color": [1, 0, 0, 1]}),
        ),
        "paint.image_not_found"
    );
    assert_eq!(
        ws.err(
            &p,
            "paint.texture",
            json!({"mesh": "pl", "image": "img", "layer": "missing_uv", "color": [1, 0, 0, 1]}),
        ),
        "uv.layer_not_found"
    );
    assert_eq!(
        ws.err(
            &p,
            "paint.weight",
            json!({"mesh": "pl", "group": "bend", "weight": 1.5}),
        ),
        "paint.invalid_value"
    );
    assert_eq!(
        ws.err(
            &p,
            "paint.weight_normalize",
            json!({"mesh": "pl", "max_influences": 0}),
        ),
        "paint.invalid_value"
    );

    ws.ok(
        &p,
        "uv.project",
        json!({"mesh": "pl", "method": "planar", "axis": "z"}),
    );
    ws.ok(
        &p,
        "paint.texture",
        json!({"mesh": "pl", "image": "img", "layer": "uv", "color": [0.0, 0.0, 1.0, 1.0]}),
    );
    let blue_png = ws.path("blue.png");
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "img", "output": blue_png.to_str().unwrap()}),
    );
    assert_eq!(
        ws.err(
            &p,
            "paint.image_export",
            json!({"image": "img", "output": blue_png.to_str().unwrap()}),
        ),
        "io.output_exists"
    );
    // Exporting inside project folder is refused.
    assert_eq!(
        ws.err(
            &p,
            "paint.image_export",
            json!({"image": "img", "output": p.join("inside.png").to_str().unwrap()}),
        ),
        "input.invalid"
    );
    // Overwrite and nested parent directory creation succeed.
    let nested_png = ws.path("sub/dir/blue.png");
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "img", "output": nested_png.to_str().unwrap()}),
    );
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "img", "output": blue_png.to_str().unwrap(), "overwrite": true}),
    );
    // Exporting to an existing directory fails with project.io.
    assert_eq!(
        ws.err(
            &p,
            "paint.image_export",
            json!({"image": "img", "output": ws.path("sub").to_str().unwrap(), "overwrite": true}),
        ),
        "project.io"
    );
    // Exporting beneath an existing regular file fails create_dir_all with project.io.
    assert_eq!(
        ws.err(
            &p,
            "paint.image_export",
            json!({"image": "img", "output": blue_png.join("child.png").to_str().unwrap(), "overwrite": true}),
        ),
        "project.io"
    );

    // Undo restores the original white PNG asset intact!
    ws.ok(&p, "history.undo", json!({"steps": 1}));
    let white_png = ws.path("white.png");
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "img", "output": white_png.to_str().unwrap()}),
    );
    let (_, _, white_px) = decode_png_rgba(&white_png);
    assert_eq!(&white_px[0..4], &[255, 255, 255, 255]);

    // Redo restores the blue PNG asset intact!
    ws.ok(&p, "history.redo", json!({"steps": 1}));
    let redo_png = ws.path("redo.png");
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "img", "output": redo_png.to_str().unwrap()}),
    );
    assert_eq!(fs::read(&blue_png).unwrap(), fs::read(&redo_png).unwrap());
}

#[test]
fn review_397_batch_image_create_and_consecutive_texture_paints() {
    let ws = Workspace::new();
    let p = ws.init_project("batch_paint.formora");
    ws.ok(
        &p,
        "mesh.primitive_plane",
        json!({"mesh": "pl", "size": [1.0, 1.0]}),
    );
    ws.ok(
        &p,
        "uv.project",
        json!({"mesh": "pl", "method": "planar", "axis": "z"}),
    );

    // 1. image_create + fill + stroke inside one atomic batch.run.
    ws.ok(
        &p,
        "batch.run",
        json!({
            "operations": [
                {
                    "operation": "paint.image_create",
                    "input": {"image": "tex", "width": 16, "height": 16, "color": [1.0, 1.0, 1.0, 1.0]}
                },
                {
                    "operation": "paint.texture",
                    "input": {"mesh": "pl", "image": "tex", "layer": "uv", "color": [1.0, 0.0, 0.0, 1.0]}
                },
                {
                    "operation": "paint.texture",
                    "input": {
                        "mesh": "pl",
                        "image": "tex",
                        "layer": "uv",
                        "strokes": [{
                            "points": [[0.0, 0.0, 0.0]],
                            "radius": 0.25,
                            "falloff": "constant",
                            "color": [0.0, 1.0, 0.0, 1.0]
                        }]
                    }
                }
            ]
        }),
    );

    let out1 = ws.path("batch1.png");
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "tex", "output": out1.to_str().unwrap()}),
    );
    let (w, h, px) = decode_png_rgba(&out1);
    assert_eq!((w, h), (16, 16));
    assert_eq!(&px[0..4], &[255, 0, 0, 255]);
    let mid = ((h / 2) * w + (w / 2)) as usize * 4;
    assert_eq!(&px[mid..mid + 4], &[0, 255, 0, 255]);

    // 2. Two consecutive paint.texture steps in a second batch on an existing saved image.
    ws.ok(
        &p,
        "batch.run",
        json!({
            "operations": [
                {
                    "operation": "paint.texture",
                    "input": {"mesh": "pl", "image": "tex", "layer": "uv", "color": [0.0, 0.0, 1.0, 1.0]}
                },
                {
                    "operation": "paint.texture",
                    "input": {
                        "mesh": "pl",
                        "image": "tex",
                        "layer": "uv",
                        "strokes": [{
                            "points": [[0.0, 0.0, 0.0]],
                            "radius": 0.25,
                            "falloff": "constant",
                            "color": [1.0, 1.0, 0.0, 1.0]
                        }]
                    }
                }
            ]
        }),
    );
    let out2 = ws.path("batch2.png");
    ws.ok(
        &p,
        "paint.image_export",
        json!({"image": "tex", "output": out2.to_str().unwrap()}),
    );
    let (_, _, px2) = decode_png_rgba(&out2);
    assert_eq!(&px2[0..4], &[0, 0, 255, 255]);
    assert_eq!(&px2[mid..mid + 4], &[255, 255, 0, 255]);
}
