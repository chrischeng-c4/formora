//! Integration tests for issue #154: render passes, multi-layer OpenEXR, and color management.
use formora_render::exr_io::{
    ExrChannelData, ExrLayer, MAX_IMAGE_PIXELS, MultiLayerExr, decode_multilayer_exr,
    encode_multilayer_exr, write_multilayer_exr,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

fn formora_bin() -> &'static str {
    env!("CARGO_BIN_EXE_formora")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("formora-154-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_json(args: &[&str]) -> (i32, Value) {
    let out = Command::new(formora_bin()).args(args).output().unwrap();
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "failed to parse JSON for {:?} (exit {code}): {e}\nstdout: {stdout}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, doc)
}

fn run_ok(args: &[&str]) -> Value {
    let (code, doc) = run_json(args);
    assert_eq!(code, 0, "expected exit 0 for {args:?}, got {code}: {doc}");
    assert_eq!(doc["ok"], true, "expected ok=true for {args:?}: {doc}");
    doc
}

fn decode_png_rgba8(path: &Path) -> (u32, u32, Vec<u8>) {
    let bytes = std::fs::read(path).unwrap();
    let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

/// Build a deterministic 3-object scene with a camera and directional light.
fn setup_three_object_project(dir: &Path) -> PathBuf {
    let proj = dir.join("scene.formora");
    run_ok(&["project", "init", "--project", proj.to_str().unwrap()]);
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        &json!({
            "id": "obj_a",
            "kind": "cube",
            "transform": { "translation": [-1.2, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "scale": [0.8, 0.8, 0.8] }
        })
        .to_string(),
    ]);
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        &json!({
            "id": "obj_b",
            "kind": "cube",
            "transform": { "translation": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "scale": [0.8, 0.8, 0.8] }
        })
        .to_string(),
    ]);
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        &json!({
            "id": "obj_c",
            "kind": "cube",
            "transform": { "translation": [1.2, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "scale": [0.8, 0.8, 0.8] }
        })
        .to_string(),
    ]);
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        &json!({
            "id": "main",
            "kind": "camera",
            "vertical_fov_degrees": 50.0,
            "near": 0.1,
            "far": 100.0,
            "transform": { "translation": [0.0, -5.0, 0.0], "rotation": [std::f64::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f64::consts::FRAC_1_SQRT_2], "scale": [1.0, 1.0, 1.0] }
        })
        .to_string(),
    ]);
    run_ok(&[
        "light",
        "add",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        &json!({
            "id": "sun",
            "type": "directional",
            "irradiance": 3.0,
            "direction": [0.2, 1.0, -0.3],
            "color": [1.0, 0.98, 0.95]
        })
        .to_string(),
    ]);
    proj
}

/// AC1: linear 0.18 converted with standard at exposure 0 -> 118±1; at exposure +1 -> 162±1.
#[test]
fn ac1_standard_transfer_and_exposure() {
    let dir = TempDir::new("ac1");
    let exr_path = dir.path().join("midgrey.exr");
    let png0 = dir.path().join("exp0.png");
    let png1 = dir.path().join("exp1.png");

    let n = 16 * 16;
    let img = MultiLayerExr {
        width: 16,
        height: 16,
        layers: vec![ExrLayer {
            name: "color".into(),
            channels: vec![
                ExrChannelData {
                    name: "R".into(),
                    data: vec![0.18f32; n],
                },
                ExrChannelData {
                    name: "G".into(),
                    data: vec![0.18f32; n],
                },
                ExrChannelData {
                    name: "B".into(),
                    data: vec![0.18f32; n],
                },
                ExrChannelData {
                    name: "A".into(),
                    data: vec![1.0f32; n],
                },
            ],
        }],
    };
    write_multilayer_exr(&exr_path, &img).unwrap();

    run_ok(&[
        "image",
        "convert",
        "--file",
        exr_path.to_str().unwrap(),
        "--layer",
        "color",
        "--transform",
        "standard",
        "--exposure",
        "0",
        "--output",
        png0.to_str().unwrap(),
    ]);
    let (w, h, rgba0) = decode_png_rgba8(&png0);
    assert_eq!((w, h), (16, 16));
    for (c, &byte) in rgba0.iter().enumerate().take(3) {
        let v = byte as i32;
        assert!(
            (v - 118).abs() <= 1,
            "expected 118±1 at exposure 0 channel {c}, got {v}"
        );
    }

    run_ok(&[
        "image",
        "convert",
        "--file",
        exr_path.to_str().unwrap(),
        "--layer",
        "color",
        "--transform",
        "standard",
        "--exposure",
        "1",
        "--output",
        png1.to_str().unwrap(),
    ]);
    let (_, _, rgba1) = decode_png_rgba8(&png1);
    for (c, &byte) in rgba1.iter().enumerate().take(3) {
        let v = byte as i32;
        assert!(
            (v - 162).abs() <= 1,
            "expected 162±1 at exposure +1 channel {c}, got {v}"
        );
    }
}

/// AC2: Multi-layer EXR round-trip preserves every f32 bit-identically and preserves layer names & order.
#[test]
fn ac2_multilayer_exr_bit_identical_round_trip_and_layer_order() {
    let dir = TempDir::new("ac2");
    let exr_path = dir.path().join("multi.exr");

    // Deliberately non-alphabetical layer order to verify order preservation.
    let original = MultiLayerExr {
        width: 4,
        height: 4,
        layers: vec![
            ExrLayer {
                name: "emission".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: (0..16).map(|i| i as f32 * 0.125).collect(),
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: (0..16).map(|i| i as f32 * 0.25).collect(),
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: (0..16).map(|i| i as f32 * 0.5).collect(),
                    },
                ],
            },
            ExrLayer {
                name: "depth".into(),
                channels: vec![ExrChannelData {
                    name: "Z".into(),
                    data: (0..16)
                        .map(|i| {
                            if i % 3 == 0 {
                                f32::INFINITY
                            } else {
                                1.5 + i as f32 * 0.375
                            }
                        })
                        .collect(),
                }],
            },
            ExrLayer {
                name: "color".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: vec![0.18f32; 16],
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: vec![1.234_567_9f32; 16],
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: vec![-0.0f32; 16],
                    },
                    ExrChannelData {
                        name: "A".into(),
                        data: vec![1.0f32; 16],
                    },
                ],
            },
            ExrLayer {
                name: "albedo".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: vec![0.8f32; 16],
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: vec![0.2f32; 16],
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: vec![0.1f32; 16],
                    },
                ],
            },
        ],
    };

    let bytes = encode_multilayer_exr(&original).unwrap();
    std::fs::write(&exr_path, &bytes).unwrap();
    let decoded = decode_multilayer_exr(&bytes, &exr_path, "/file", MAX_IMAGE_PIXELS).unwrap();

    assert_eq!(decoded.width, original.width);
    assert_eq!(decoded.height, original.height);
    let orig_names: Vec<_> = original.layers.iter().map(|l| l.name.as_str()).collect();
    let dec_names: Vec<_> = decoded.layers.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(
        dec_names, orig_names,
        "layer names and order must match exactly"
    );

    for (ol, dl) in original.layers.iter().zip(decoded.layers.iter()) {
        assert_eq!(dl.channels.len(), ol.channels.len(), "layer {}", ol.name);
        for oc in &ol.channels {
            let dc = dl
                .channels
                .iter()
                .find(|c| c.name == oc.name)
                .unwrap_or_else(|| panic!("missing channel {}.{}", ol.name, oc.name));
            for (i, (&ov, &dv)) in oc.data.iter().zip(dc.data.iter()).enumerate() {
                assert_eq!(
                    dv.to_bits(),
                    ov.to_bits(),
                    "bit mismatch at {}.{}[{i}]: orig={ov} dec={dv}",
                    ol.name,
                    oc.name
                );
            }
        }
    }

    // Also verify image.info reports exact layer order and dimensions.
    let info = run_ok(&["image", "info", "--file", exr_path.to_str().unwrap()]);
    assert_eq!(info["result"]["width"], 4);
    assert_eq!(info["result"]["height"], 4);
    assert_eq!(info["result"]["format"], "exr");
    let info_layers: Vec<_> = info["result"]["layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["name"].as_str().unwrap())
        .collect();
    assert_eq!(info_layers, orig_names);
}

/// AC3: Under --engine path, color == direct + indirect + emission within rel error <= 1e-4.
#[test]
fn ac3_path_energy_decomposition() {
    let dir = TempDir::new("ac3");
    let proj = setup_three_object_project(dir.path());
    let exr_path = dir.path().join("pt_aov.exr");

    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "camera:main",
        "--engine",
        "path",
        "--width",
        "32",
        "--height",
        "32",
        "--spp",
        "4",
        "--max-bounces",
        "2",
        "--seed",
        "42",
        "--passes",
        "color,depth,direct,indirect,emission",
        "--output",
        exr_path.to_str().unwrap(),
    ]);

    let bytes = std::fs::read(&exr_path).unwrap();
    let exr = decode_multilayer_exr(&bytes, &exr_path, "/file", MAX_IMAGE_PIXELS).unwrap();
    let layer = |name: &str| exr.layers.iter().find(|l| l.name == name).unwrap();
    let ch = |lname: &str, cname: &str| -> &[f32] {
        &layer(lname)
            .channels
            .iter()
            .find(|c| c.name == cname)
            .unwrap()
            .data
    };

    let depth = ch("depth", "Z");
    let mut non_bg = 0usize;
    for (i, &d) in depth.iter().enumerate() {
        if !d.is_finite() {
            continue;
        }
        non_bg += 1;
        for c in ["R", "G", "B"] {
            let color = ch("color", c)[i];
            let sum = ch("direct", c)[i] + ch("indirect", c)[i] + ch("emission", c)[i];
            let denom = color.abs().max(sum.abs()).max(1e-6);
            let rel = (color - sum).abs() / denom;
            assert!(
                rel <= 1e-4,
                "pixel {i} channel {c}: color={color} vs sum={sum} (rel={rel})"
            );
        }
    }
    assert!(non_bg > 0, "expected non-background pixels");
}

/// AC4: Real-time (cpu) vs path depth and normal agree at non-edge interior pixels (<= 1e-2 m, <= 2 deg).
#[test]
fn ac4_realtime_vs_path_depth_and_normal_agreement() {
    let dir = TempDir::new("ac4");
    let proj = setup_three_object_project(dir.path());
    let rt_exr = dir.path().join("rt.exr");
    let pt_exr = dir.path().join("pt.exr");

    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "camera:main",
        "--engine",
        "cpu",
        "--width",
        "48",
        "--height",
        "48",
        "--passes",
        "depth,normal",
        "--output",
        rt_exr.to_str().unwrap(),
    ]);
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "camera:main",
        "--engine",
        "path",
        "--width",
        "48",
        "--height",
        "48",
        "--spp",
        "2",
        "--seed",
        "7",
        "--passes",
        "depth,normal",
        "--output",
        pt_exr.to_str().unwrap(),
    ]);

    let rt = decode_multilayer_exr(
        &std::fs::read(&rt_exr).unwrap(),
        &rt_exr,
        "/a",
        MAX_IMAGE_PIXELS,
    )
    .unwrap();
    let pt = decode_multilayer_exr(
        &std::fs::read(&pt_exr).unwrap(),
        &pt_exr,
        "/b",
        MAX_IMAGE_PIXELS,
    )
    .unwrap();

    fn ch<'a>(exr: &'a MultiLayerExr, l: &str, c: &str) -> &'a [f32] {
        &exr.layers
            .iter()
            .find(|x| x.name == l)
            .unwrap()
            .channels
            .iter()
            .find(|x| x.name == c)
            .unwrap()
            .data
    }

    let (w, h) = (48usize, 48usize);
    let rt_d = ch(&rt, "depth", "Z");
    let pt_d = ch(&pt, "depth", "Z");
    let (rt_nx, rt_ny, rt_nz) = (
        ch(&rt, "normal", "X"),
        ch(&rt, "normal", "Y"),
        ch(&rt, "normal", "Z"),
    );
    let (pt_nx, pt_ny, pt_nz) = (
        ch(&pt, "normal", "X"),
        ch(&pt, "normal", "Y"),
        ch(&pt, "normal", "Z"),
    );

    let mut checked = 0usize;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let idx = y * w + x;
            // Skip background and edge pixels (where any 4-neighbor is background or depth jumps).
            let neighbors = [idx - 1, idx + 1, idx - w, idx + w];
            if !rt_d[idx].is_finite() || !pt_d[idx].is_finite() {
                continue;
            }
            if neighbors
                .iter()
                .any(|&n| !rt_d[n].is_finite() || (rt_d[n] - rt_d[idx]).abs() > 0.05)
            {
                continue;
            }
            let d_diff = (rt_d[idx] - pt_d[idx]).abs();
            assert!(
                d_diff <= 1e-2,
                "depth diff {d_diff} m at ({x},{y}): rt={} pt={}",
                rt_d[idx],
                pt_d[idx]
            );
            let dot = (rt_nx[idx] * pt_nx[idx] + rt_ny[idx] * pt_ny[idx] + rt_nz[idx] * pt_nz[idx])
                .clamp(-1.0, 1.0);
            let deg = f64::from(dot).acos().to_degrees();
            assert!(deg <= 2.0, "normal angle diff {deg}° at ({x},{y})");
            checked += 1;
        }
    }
    assert!(
        checked > 20,
        "expected >20 interior pixels checked, got {checked}"
    );
}

/// AC5: --transform raw PNG equals round(clamp(linear, 0.0, 1.0) * 255.0) exactly.
#[test]
fn ac5_raw_transform_exact() {
    let dir = TempDir::new("ac5");
    let exr_path = dir.path().join("ramp.exr");
    let png_path = dir.path().join("raw.png");

    let vals: Vec<f32> = vec![
        -0.5, 0.0, 0.05, 0.18, 0.25, 0.36, 0.5, 0.73, 0.99, 1.0, 1.5, 10.0, 0.001, 0.333, 0.666,
        0.999,
    ];
    let img = MultiLayerExr {
        width: 4,
        height: 4,
        layers: vec![ExrLayer {
            name: "color".into(),
            channels: vec![
                ExrChannelData {
                    name: "R".into(),
                    data: vals.clone(),
                },
                ExrChannelData {
                    name: "G".into(),
                    data: vals.iter().copied().rev().collect(),
                },
                ExrChannelData {
                    name: "B".into(),
                    data: vals.iter().map(|v| v * 0.5).collect(),
                },
                ExrChannelData {
                    name: "A".into(),
                    data: vec![1.0f32; 16],
                },
            ],
        }],
    };
    write_multilayer_exr(&exr_path, &img).unwrap();

    run_ok(&[
        "image",
        "convert",
        "--file",
        exr_path.to_str().unwrap(),
        "--transform",
        "raw",
        "--output",
        png_path.to_str().unwrap(),
    ]);
    let (_, _, rgba) = decode_png_rgba8(&png_path);
    for i in 0..16 {
        let er =
            (f64::from(img.layers[0].channels[0].data[i]).clamp(0.0, 1.0) * 255.0).round() as u8;
        let eg =
            (f64::from(img.layers[0].channels[1].data[i]).clamp(0.0, 1.0) * 255.0).round() as u8;
        let eb =
            (f64::from(img.layers[0].channels[2].data[i]).clamp(0.0, 1.0) * 255.0).round() as u8;
        assert_eq!(rgba[i * 4], er, "pixel {i} R");
        assert_eq!(rgba[i * 4 + 1], eg, "pixel {i} G");
        assert_eq!(rgba[i * 4 + 2], eb, "pixel {i} B");
    }
}

/// AC6: object_id pass has distinct non-background ID count == 3 matching JSON lookup table.
#[test]
fn ac6_object_id_pass_distinct_count_and_lookup_table() {
    let dir = TempDir::new("ac6");
    let proj = setup_three_object_project(dir.path());
    let exr_path = dir.path().join("ids.exr");

    let doc = run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "camera:main",
        "--engine",
        "path",
        "--width",
        "64",
        "--height",
        "32",
        "--spp",
        "1",
        "--passes",
        "color,object_id",
        "--output",
        exr_path.to_str().unwrap(),
    ]);

    let table = doc["result"]["object_ids"].as_object().unwrap();
    assert_eq!(
        table.len(),
        3,
        "expected 3 objects in lookup table: {table:?}"
    );

    let exr = decode_multilayer_exr(
        &std::fs::read(&exr_path).unwrap(),
        &exr_path,
        "/file",
        MAX_IMAGE_PIXELS,
    )
    .unwrap();
    let id_ch = &exr
        .layers
        .iter()
        .find(|l| l.name == "object_id")
        .unwrap()
        .channels
        .iter()
        .find(|c| c.name == "ID")
        .unwrap()
        .data;
    let distinct: BTreeSet<u32> = id_ch
        .iter()
        .copied()
        .filter(|&v| v > 0.0)
        .map(|v| v as u32)
        .collect();
    assert_eq!(
        distinct.len(),
        3,
        "expected 3 distinct non-background IDs, got {distinct:?}"
    );
    for id in &distinct {
        assert!(
            table.contains_key(&id.to_string()),
            "ID {id} missing from object_ids lookup table {table:?}"
        );
    }
}

/// Error codes: unsupported pass, unsupported format, invalid color view settings.
#[test]
fn error_codes_and_color_set_view() {
    let dir = TempDir::new("errs");
    let proj = setup_three_object_project(dir.path());

    // Unsupported format (.bmp) -> render.unsupported_format
    let (code, doc) = run_json(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--width",
        "32",
        "--height",
        "32",
        "--output",
        dir.path().join("bad.bmp").to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert_eq!(doc["error"]["code"], "render.unsupported_format");

    // Unsupported pass on real-time engine (direct) -> render.pass_unsupported
    let (code, doc) = run_json(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--engine",
        "cpu",
        "--width",
        "32",
        "--height",
        "32",
        "--passes",
        "direct",
        "--output",
        dir.path().join("bad.exr").to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert_eq!(doc["error"]["code"], "render.pass_unsupported");

    // Unsupported pass on path engine (wireframe) -> render.pass_unsupported
    let (code, doc) = run_json(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--engine",
        "path",
        "--width",
        "32",
        "--height",
        "32",
        "--passes",
        "wireframe",
        "--output",
        dir.path().join("bad2.exr").to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert_eq!(doc["error"]["code"], "render.pass_unsupported");

    // Valid color.set_view
    let doc = run_ok(&[
        "color",
        "set-view",
        "--project",
        proj.to_str().unwrap(),
        "--transform",
        "agx",
        "--exposure",
        "1.5",
        "--white-balance-kelvin",
        "5500",
    ]);
    assert_eq!(doc["result"]["transform"], "agx");
    assert_eq!(doc["result"]["exposure"], 1.5);

    // Invalid exposure -> render.invalid_setting
    let (code, doc) = run_json(&[
        "color",
        "set-view",
        "--project",
        proj.to_str().unwrap(),
        "--exposure",
        "40",
    ]);
    assert_eq!(code, 1);
    assert_eq!(doc["error"]["code"], "render.invalid_setting");
}

/// Regression test (#182): real-time EXR and view-transformed PNG must reflect physical lighting.
#[test]
fn regression_realtime_aovs_reflect_physical_lighting() {
    let dir = TempDir::new("reg_lit");
    let proj_dim = dir.path().join("dim.formora");
    let proj_bright = dir.path().join("bright.formora");
    for (proj, irr) in [(&proj_dim, 0.2), (&proj_bright, 8.0)] {
        run_ok(&["project", "init", "--project", proj.to_str().unwrap()]);
        run_ok(&[
            "scene",
            "create",
            "--project",
            proj.to_str().unwrap(),
            "--input",
            &json!({
                "id": "cube",
                "kind": "cube",
                "transform": { "translation": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0] }
            })
            .to_string(),
        ]);
        run_ok(&[
            "scene",
            "create",
            "--project",
            proj.to_str().unwrap(),
            "--input",
            &json!({
                "id": "main",
                "kind": "camera",
                "vertical_fov_degrees": 50.0,
                "near": 0.1,
                "far": 100.0,
                "transform": { "translation": [0.0, -3.5, 0.0], "rotation": [std::f64::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f64::consts::FRAC_1_SQRT_2], "scale": [1.0, 1.0, 1.0] }
            })
            .to_string(),
        ]);
        run_ok(&[
            "light",
            "add",
            "--project",
            proj.to_str().unwrap(),
            "--input",
            &json!({
                "id": "sun",
                "type": "directional",
                "irradiance": irr,
                "direction": [0.0, 1.0, 0.0],
                "color": [1.0, 1.0, 1.0]
            })
            .to_string(),
        ]);
        run_ok(&[
            "color",
            "set-view",
            "--project",
            proj.to_str().unwrap(),
            "--transform",
            "standard",
            "--exposure",
            "0.5",
        ]);
    }

    let dim_exr = dir.path().join("dim.exr");
    let bright_exr = dir.path().join("bright.exr");
    let dim_png = dir.path().join("dim.png");
    let bright_png = dir.path().join("bright.png");
    for (proj, exr, png) in [
        (&proj_dim, &dim_exr, &dim_png),
        (&proj_bright, &bright_exr, &bright_png),
    ] {
        run_ok(&[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--view",
            "camera:main",
            "--engine",
            "cpu",
            "--width",
            "32",
            "--height",
            "32",
            "--passes",
            "color",
            "--output",
            exr.to_str().unwrap(),
        ]);
        run_ok(&[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--view",
            "camera:main",
            "--engine",
            "cpu",
            "--width",
            "32",
            "--height",
            "32",
            "--passes",
            "color",
            "--output",
            png.to_str().unwrap(),
        ]);
    }

    let dim_ml = decode_multilayer_exr(
        &std::fs::read(&dim_exr).unwrap(),
        &dim_exr,
        "/a",
        MAX_IMAGE_PIXELS,
    )
    .unwrap();
    let bright_ml = decode_multilayer_exr(
        &std::fs::read(&bright_exr).unwrap(),
        &bright_exr,
        "/b",
        MAX_IMAGE_PIXELS,
    )
    .unwrap();
    let center = 16 * 32 + 16;
    let dim_r = dim_ml.layers[0]
        .channels
        .iter()
        .find(|c| c.name == "R")
        .unwrap()
        .data[center];
    let bright_r = bright_ml.layers[0]
        .channels
        .iter()
        .find(|c| c.name == "R")
        .unwrap()
        .data[center];
    assert!(
        bright_r > dim_r * 5.0,
        "expected bright EXR center ({bright_r}) >> dim ({dim_r})"
    );

    let (_, _, dim_rgba) = decode_png_rgba8(&dim_png);
    let (_, _, bright_rgba) = decode_png_rgba8(&bright_png);
    assert!(
        bright_rgba[center * 4] > dim_rgba[center * 4],
        "expected bright PNG center ({}) > dim ({})",
        bright_rgba[center * 4],
        dim_rgba[center * 4]
    );
}

/// Regression test (#182): --engine path single non-color pass to PNG must not output color pass.
#[test]
fn regression_path_single_pass_png_uses_requested_pass() {
    let dir = TempDir::new("reg_pt_png");
    let proj = setup_three_object_project(dir.path());
    let color_png = dir.path().join("color.png");
    let em_png = dir.path().join("emission.png");

    for (pass, out) in [("color", &color_png), ("emission", &em_png)] {
        run_ok(&[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--view",
            "camera:main",
            "--engine",
            "path",
            "--width",
            "32",
            "--height",
            "32",
            "--spp",
            "1",
            "--passes",
            pass,
            "--output",
            out.to_str().unwrap(),
        ]);
    }

    let (_, _, c_rgba) = decode_png_rgba8(&color_png);
    let (_, _, e_rgba) = decode_png_rgba8(&em_png);
    let max_c = c_rgba
        .chunks_exact(4)
        .map(|p| p[0].max(p[1]).max(p[2]))
        .max()
        .unwrap_or(0);
    let max_e = e_rgba
        .chunks_exact(4)
        .map(|p| p[0].max(p[1]).max(p[2]))
        .max()
        .unwrap_or(0);
    assert!(max_c > 0, "expected lit pixels in color.png");
    assert_eq!(
        max_e, 0,
        "expected zero emission in emission.png for non-emissive cubes, got {max_e}"
    );
}

/// Regression test (#182): duplicate --passes entries must be rejected with input.invalid.
#[test]
fn regression_duplicate_passes_rejected() {
    let dir = TempDir::new("reg_dup");
    let proj = setup_three_object_project(dir.path());
    let (code, doc) = run_json(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--engine",
        "cpu",
        "--width",
        "32",
        "--height",
        "32",
        "--passes",
        "color,color",
        "--output",
        dir.path().join("dup.exr").to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert_eq!(doc["error"]["code"], "input.invalid");
    assert_eq!(doc["error"]["path"], "/passes");
}
