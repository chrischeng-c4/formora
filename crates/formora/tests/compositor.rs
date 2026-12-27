//! Acceptance tests for #191 (`0.8-03`: JSON compositor node graph).
use formora_render::exr_io::{ExrChannelData, ExrLayer, MultiLayerExr, write_multilayer_exr};
use png::{ColorType, Encoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-comp-test-{}-{}",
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

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {:?}\nstdout: {text}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(text.trim()).expect("stdout must be JSON")
    }

    fn run_exit(&self, args: &[&str], expected_code: i32) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "expected exit {expected_code} for {:?}\nstdout: {text}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(text.trim()).expect("stdout must be JSON")
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let project = self.path(name);
        self.ok(&["project", "init", "--project", project.to_str().unwrap()]);
        project
    }

    fn set_graph(&self, project: &Path, graph: &Value) -> Value {
        let input_path = self.path("graph_input.json");
        fs::write(&input_path, serde_json::to_vec_pretty(graph).unwrap()).unwrap();
        let at_arg = format!("@{}", input_path.display());
        self.ok(&[
            "ops",
            "run",
            "composite.set_graph",
            "--project",
            project.to_str().unwrap(),
            "--input",
            &at_arg,
        ])
    }

    fn set_graph_err(&self, project: &Path, graph: &Value) -> Value {
        let input_path = self.path("graph_err_input.json");
        fs::write(&input_path, serde_json::to_vec_pretty(graph).unwrap()).unwrap();
        let at_arg = format!("@{}", input_path.display());
        self.run_exit(
            &[
                "ops",
                "run",
                "composite.set_graph",
                "--project",
                project.to_str().unwrap(),
                "--input",
                &at_arg,
            ],
            1,
        )
    }

    fn sample(&self, file: &Path, x: u32, y: u32) -> Value {
        let xs = x.to_string();
        let ys = y.to_string();
        self.ok(&[
            "image",
            "sample",
            "--file",
            file.to_str().unwrap(),
            "--x",
            &xs,
            "--y",
            &ys,
        ])
    }

    fn sample_rect(&self, file: &Path, x: u32, y: u32, w: u32, h: u32) -> Value {
        let xs = x.to_string();
        let ys = y.to_string();
        let ws = w.to_string();
        let hs = h.to_string();
        self.ok(&[
            "image",
            "sample",
            "--file",
            file.to_str().unwrap(),
            "--x",
            &xs,
            "--y",
            &ys,
            "--width",
            &ws,
            "--height",
            &hs,
        ])
    }

    fn project_revision(&self, project: &Path) -> u64 {
        let raw = fs::read(project.join("project.json")).unwrap();
        let doc: Value = serde_json::from_slice(&raw).unwrap();
        doc["revision"].as_u64().unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).unwrap();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    format!("{:x}", hasher.finalize())
}

fn write_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let file = fs::File::create(path).unwrap();
    let mut encoder = Encoder::new(file, width, height);
    encoder.set_color(ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgba).unwrap();
}

fn write_test_exr(path: &Path, width: u32, height: u32, r: f32, g: f32, b: f32, a: f32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let n = (width * height) as usize;
    let exr = MultiLayerExr {
        width,
        height,
        layers: vec![ExrLayer {
            name: "color".into(),
            channels: vec![
                ExrChannelData {
                    name: "R".into(),
                    data: vec![r; n],
                },
                ExrChannelData {
                    name: "G".into(),
                    data: vec![g; n],
                },
                ExrChannelData {
                    name: "B".into(),
                    data: vec![b; n],
                },
                ExrChannelData {
                    name: "A".into(),
                    data: vec![a; n],
                },
            ],
        }],
    };
    write_multilayer_exr(path, &exr).unwrap();
}

#[test]
fn ac1_alpha_over_linear_premultiplied_red_over_blue() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    ws.set_graph(
        &project,
        &json!({
            "id": "over_test",
            "nodes": {
                "fg": {"type": "solid_color", "params": {"width": 4, "height": 4, "color": [1.0, 0.0, 0.0, 0.5]}},
                "bg": {"type": "solid_color", "params": {"width": 4, "height": 4, "color": [0.0, 0.0, 1.0, 1.0]}},
                "over": {"type": "alpha_over"},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "fg", "from_socket": "image", "to_node": "over", "to_socket": "fg"},
                {"from_node": "bg", "from_socket": "image", "to_node": "over", "to_socket": "bg"},
                {"from_node": "over", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let out_dir = ws.path("out_ac1");
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "over_test",
        "--start",
        "0",
        "--end",
        "0",
        "--format",
        "exr",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let s = ws.sample(&out_dir.join("000000.exr"), 2, 2);
    let lin = s["result"]["linear"].as_array().unwrap();
    let r = lin[0].as_f64().unwrap();
    let g = lin[1].as_f64().unwrap();
    let b = lin[2].as_f64().unwrap();
    let a = lin[3].as_f64().unwrap();
    assert!((r - 0.5).abs() < 1e-6, "r={r}");
    assert!((g - 0.0).abs() < 1e-6, "g={g}");
    assert!((b - 0.5).abs() < 1e-6, "b={b}");
    assert!((a - 1.0).abs() < 1e-6, "a={a}");
}

#[test]
fn ac2_exposure_plus_one_doubles_linear_quarter_to_half() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    ws.set_graph(
        &project,
        &json!({
            "id": "exp_test",
            "nodes": {
                "src": {"type": "solid_color", "params": {"width": 4, "height": 4, "color": [0.25, 0.25, 0.25, 1.0]}},
                "exp": {"type": "exposure", "params": {"stops": 1.0}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "src", "from_socket": "image", "to_node": "exp", "to_socket": "image"},
                {"from_node": "exp", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let out_dir = ws.path("out_ac2");
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "exp_test",
        "--start",
        "0",
        "--end",
        "0",
        "--format",
        "exr",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let s = ws.sample(&out_dir.join("000000.exr"), 1, 1);
    let lin = s["result"]["linear"].as_array().unwrap();
    for (ch, item) in lin.iter().enumerate().take(3) {
        let v = item.as_f64().unwrap();
        assert!((v - 0.5).abs() < 1e-6, "ch={ch} v={v}");
    }
    assert!((lin[3].as_f64().unwrap() - 1.0).abs() < 1e-6);
}

#[test]
fn ac3_gaussian_blur_conserves_impulse_energy() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let w = 33u32;
    let h = 33u32;
    let n = (w * h) as usize;
    let mut r = vec![0.0f32; n];
    let mut g = vec![0.0f32; n];
    let mut b = vec![0.0f32; n];
    let a = vec![1.0f32; n];
    let center = (16 * w + 16) as usize;
    r[center] = 10.0;
    g[center] = 5.0;
    b[center] = 2.0;
    let impulse_path = ws.path("impulse.exr");
    write_multilayer_exr(
        &impulse_path,
        &MultiLayerExr {
            width: w,
            height: h,
            layers: vec![ExrLayer {
                name: "color".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: r,
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: g,
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: b,
                    },
                    ExrChannelData {
                        name: "A".into(),
                        data: a,
                    },
                ],
            }],
        },
    )
    .unwrap();

    ws.set_graph(
        &project,
        &json!({
            "id": "blur_test",
            "nodes": {
                "src": {"type": "image_input", "params": {"path": impulse_path.to_str().unwrap()}},
                "blur": {"type": "gaussian_blur", "params": {"radius": 5.0}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "src", "from_socket": "image", "to_node": "blur", "to_socket": "image"},
                {"from_node": "blur", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let out_dir = ws.path("out_ac3");
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "blur_test",
        "--start",
        "0",
        "--end",
        "0",
        "--format",
        "exr",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let s = ws.sample_rect(&out_dir.join("000000.exr"), 0, 0, w, h);
    let lin = s["result"]["linear"].as_array().unwrap();
    let count = f64::from(w * h);
    let sum_r = lin[0].as_f64().unwrap() * count;
    let sum_g = lin[1].as_f64().unwrap() * count;
    let sum_b = lin[2].as_f64().unwrap() * count;
    assert!(((sum_r - 10.0) / 10.0).abs() < 0.001, "sum_r={sum_r}");
    assert!(((sum_g - 5.0) / 5.0).abs() < 0.001, "sum_g={sum_g}");
    assert!(((sum_b - 2.0) / 2.0).abs() < 0.001, "sum_b={sum_b}");
}

#[test]
fn ac4_chroma_key_green_screen_with_red_square() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let w = 16u32;
    let h = 16u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            if (5..11).contains(&x) && (5..11).contains(&y) {
                rgba[idx..idx + 4].copy_from_slice(&[255, 0, 0, 255]);
            } else {
                rgba[idx..idx + 4].copy_from_slice(&[0, 255, 0, 255]);
            }
        }
    }
    let plate = ws.path("greenscreen.png");
    write_rgba_png(&plate, w, h, &rgba);

    ws.set_graph(
        &project,
        &json!({
            "id": "key_test",
            "nodes": {
                "src": {"type": "image_input", "params": {"path": plate.to_str().unwrap()}},
                "key": {"type": "chroma_key", "params": {"key_color": [0.0, 1.0, 0.0], "low": 0.1, "high": 0.4}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "src", "from_socket": "image", "to_node": "key", "to_socket": "image"},
                {"from_node": "key", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let out_dir = ws.path("out_ac4");
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "key_test",
        "--start",
        "0",
        "--end",
        "0",
        "--format",
        "exr",
        "--output",
        out_dir.to_str().unwrap(),
    ]);

    let bg = ws.sample(&out_dir.join("000000.exr"), 1, 1);
    let fg = ws.sample(&out_dir.join("000000.exr"), 8, 8);
    assert!(
        bg["result"]["linear"][3].as_f64().unwrap() < 0.01,
        "bg={bg}"
    );
    assert!(
        fg["result"]["linear"][3].as_f64().unwrap() > 0.99,
        "fg={fg}"
    );
}

#[test]
fn ac5_color_balance_identity_matches_passthrough() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let w = 8u32;
    let h = 8u32;
    let n = (w * h) as usize;
    let mut r = Vec::with_capacity(n);
    let mut g = Vec::with_capacity(n);
    let mut b = Vec::with_capacity(n);
    let mut a = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f32 / (n as f32);
        r.push(t * 0.8 + 0.05);
        g.push((1.0 - t) * 0.7 + 0.1);
        b.push(((i * 7) % n) as f32 / n as f32);
        a.push(if i % 3 == 0 { 0.6 } else { 1.0 });
    }
    let src_path = ws.path("grad.exr");
    write_multilayer_exr(
        &src_path,
        &MultiLayerExr {
            width: w,
            height: h,
            layers: vec![ExrLayer {
                name: "color".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: r,
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: g,
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: b,
                    },
                    ExrChannelData {
                        name: "A".into(),
                        data: a,
                    },
                ],
            }],
        },
    )
    .unwrap();

    ws.set_graph(
        &project,
        &json!({
            "id": "direct",
            "nodes": {
                "src": {"type": "image_input", "params": {"path": src_path.to_str().unwrap()}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "src", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    ws.set_graph(
        &project,
        &json!({
            "id": "balanced",
            "nodes": {
                "src": {"type": "image_input", "params": {"path": src_path.to_str().unwrap()}},
                "cb": {"type": "color_balance", "params": {"lift": [0.0, 0.0, 0.0], "gamma": [1.0, 1.0, 1.0], "gain": [1.0, 1.0, 1.0]}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "src", "from_socket": "image", "to_node": "cb", "to_socket": "image"},
                {"from_node": "cb", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let out_direct = ws.path("out_direct");
    let out_bal = ws.path("out_bal");
    for (g, d) in [("direct", &out_direct), ("balanced", &out_bal)] {
        ws.ok(&[
            "composite",
            "render",
            "--project",
            project.to_str().unwrap(),
            "--graph",
            g,
            "--start",
            "0",
            "--end",
            "0",
            "--format",
            "exr",
            "--output",
            d.to_str().unwrap(),
        ]);
    }

    let img_a =
        formora_render::exr_io::read_multilayer_exr(&out_direct.join("000000.exr"), "/a").unwrap();
    let img_b =
        formora_render::exr_io::read_multilayer_exr(&out_bal.join("000000.exr"), "/b").unwrap();
    for (ca, cb) in img_a.layers[0]
        .channels
        .iter()
        .zip(img_b.layers[0].channels.iter())
    {
        for (i, (&va, &vb)) in ca.data.iter().zip(cb.data.iter()).enumerate() {
            assert!(
                (va - vb).abs() < 1e-6,
                "channel {} pixel {i}: {va} vs {vb}",
                ca.name
            );
        }
    }
}

#[test]
fn ac6_cycle_rejected_and_revision_unchanged() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let rev_before = ws.project_revision(&project);

    let err = ws.set_graph_err(
        &project,
        &json!({
            "id": "cyclic",
            "nodes": {
                "a": {"type": "exposure", "params": {"stops": 1.0}},
                "b": {"type": "exposure", "params": {"stops": -1.0}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "a", "from_socket": "image", "to_node": "b", "to_socket": "image"},
                {"from_node": "b", "from_socket": "image", "to_node": "a", "to_socket": "image"},
                {"from_node": "b", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "composite.cycle");
    let msg = err["error"]["message"].as_str().unwrap();
    assert!(msg.contains('a') && msg.contains('b'), "msg={msg}");
    assert_eq!(ws.project_revision(&project), rev_before);
}

#[test]
fn ac7_threads_one_and_eight_produce_identical_hashes() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let seq_dir = ws.path("seq_frames");
    for f in 0..8u32 {
        let v = (f as f32 + 1.0) / 10.0;
        write_test_exr(
            &seq_dir.join(format!("{f:06}.exr")),
            16,
            12,
            v,
            0.2,
            0.4,
            1.0,
        );
    }

    ws.set_graph(
        &project,
        &json!({
            "id": "det_test",
            "nodes": {
                "seq": {"type": "sequence_input", "params": {"dir": seq_dir.to_str().unwrap(), "pass": "color"}},
                "exp": {"type": "exposure", "params": {"stops": 0.5}},
                "blur": {"type": "gaussian_blur", "params": {"radius": 2.0}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "seq", "from_socket": "image", "to_node": "exp", "to_socket": "image"},
                {"from_node": "exp", "from_socket": "image", "to_node": "blur", "to_socket": "image"},
                {"from_node": "blur", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let out_1 = ws.path("out_t1");
    let out_8 = ws.path("out_t8");
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "det_test",
        "--start",
        "0",
        "--end",
        "7",
        "--threads",
        "1",
        "--output",
        out_1.to_str().unwrap(),
    ]);
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "det_test",
        "--start",
        "0",
        "--end",
        "7",
        "--threads",
        "8",
        "--output",
        out_8.to_str().unwrap(),
    ]);

    for f in 0..8 {
        let name = format!("{f:06}.png");
        assert_eq!(
            sha256_file(&out_1.join(&name)),
            sha256_file(&out_8.join(&name)),
            "hash mismatch on {name}"
        );
    }
}

#[test]
fn epic_step6_exr_sequence_exposure_and_transparent_png_overlay() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let exr_dir = ws.path("render_exr");
    let ov_dir = ws.path("overlay_png");

    // 96 frames (0..=95) with a red horizontal line overlay at y=10.
    let w = 32u32;
    let h = 24u32;
    let mut ov_rgba = vec![0u8; (w * h * 4) as usize];
    for x in 4..28u32 {
        let idx = ((10 * w + x) * 4) as usize;
        ov_rgba[idx..idx + 4].copy_from_slice(&[255, 0, 0, 255]);
    }
    for f in 0..96u32 {
        write_test_exr(
            &exr_dir.join(format!("{f:06}.exr")),
            w,
            h,
            0.2,
            0.3,
            0.4,
            1.0,
        );
        write_rgba_png(&ov_dir.join(format!("{f:06}.png")), w, h, &ov_rgba);
    }

    ws.set_graph(
        &project,
        &json!({
            "id": "grade",
            "nodes": {
                "bg": {"type": "sequence_input", "params": {"dir": exr_dir.to_str().unwrap(), "pass": "color"}},
                "exp": {"type": "exposure", "params": {"stops": 0.25}},
                "ov": {"type": "sequence_input", "params": {"dir": ov_dir.to_str().unwrap()}},
                "over": {"type": "alpha_over"},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "bg", "from_socket": "image", "to_node": "exp", "to_socket": "image"},
                {"from_node": "exp", "from_socket": "image", "to_node": "over", "to_socket": "bg"},
                {"from_node": "ov", "from_socket": "image", "to_node": "over", "to_socket": "fg"},
                {"from_node": "over", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let val = ws.ok(&[
        "composite",
        "validate",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "grade",
    ]);
    assert_eq!(val["result"]["passed"], true);

    let comp_out = ws.path("comp_out");
    let rendered = ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "grade",
        "--start",
        "0",
        "--end",
        "95",
        "--output",
        comp_out.to_str().unwrap(),
    ]);
    assert_eq!(rendered["result"]["frames"], 96);
    assert!(comp_out.join("000000.png").is_file());
    assert!(comp_out.join("000095.png").is_file());

    let s = ws.sample(&comp_out.join("000000.png"), 12, 10);
    assert!(s["result"]["linear"][0].as_f64().unwrap() > 0.9, "s={s}");
    assert!(s["result"]["linear"][1].as_f64().unwrap() < 0.1, "s={s}");
    assert!(s["result"]["srgb"][0].as_f64().unwrap() > 0.9, "s={s}");
    assert!(s["result"]["srgb"][1].as_f64().unwrap() < 0.1, "s={s}");
}

#[test]
fn validate_reports_missing_file_exit_2_and_node_types_lists_all_nodes() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");

    let types_res = ws.ok(&["composite", "node-types"]);
    let types: Vec<&str> = types_res["result"]["node_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["type"].as_str().unwrap())
        .collect();
    for expected in [
        "image_input",
        "sequence_input",
        "solid_color",
        "alpha_over",
        "mix",
        "exposure",
        "color_balance",
        "hue_saturation",
        "gaussian_blur",
        "transform",
        "chroma_key",
        "color_spill",
        "box_mask",
        "ellipse_mask",
        "id_mask",
        "output",
    ] {
        assert!(types.contains(&expected), "missing node type {expected}");
    }

    let missing = ws.path("does_not_exist.png");
    ws.set_graph(
        &project,
        &json!({
            "id": "missing_file_graph",
            "nodes": {
                "src": {"type": "image_input", "params": {"path": missing.to_str().unwrap()}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "src", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let val = ws.run_exit(
        &[
            "composite",
            "validate",
            "--project",
            project.to_str().unwrap(),
            "--graph",
            "missing_file_graph",
        ],
        2,
    );
    assert_eq!(val["ok"], true);
    assert_eq!(val["result"]["passed"], false);
    assert!(!val["result"]["issues"].as_array().unwrap().is_empty());
}

#[test]
fn validation_errors_reject_unknown_type_mismatch_missing_size_and_limits() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    let rev0 = ws.project_revision(&project);

    // unknown node
    let err = ws.set_graph_err(
        &project,
        &json!({
            "id": "g1",
            "nodes": {
                "x": {"type": "bogus_node"},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "x", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    assert_eq!(err["error"]["code"], "composite.unknown_node");

    // type mismatch (mask -> image)
    let err = ws.set_graph_err(
        &project,
        &json!({
            "id": "g2",
            "nodes": {
                "m": {"type": "box_mask", "params": {"width": 8, "height": 8}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "m", "from_socket": "mask", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    assert_eq!(err["error"]["code"], "composite.type_mismatch");

    // missing input
    let err = ws.set_graph_err(
        &project,
        &json!({
            "id": "g3",
            "nodes": {
                "out": {"type": "output"}
            },
            "links": []
        }),
    );
    assert_eq!(err["error"]["code"], "composite.missing_input");

    // size mismatch without transform
    let err = ws.set_graph_err(
        &project,
        &json!({
            "id": "g4",
            "nodes": {
                "fg": {"type": "solid_color", "params": {"width": 4, "height": 4, "color": [1.0, 0.0, 0.0, 1.0]}},
                "bg": {"type": "solid_color", "params": {"width": 8, "height": 8, "color": [0.0, 0.0, 1.0, 1.0]}},
                "over": {"type": "alpha_over"},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "fg", "from_socket": "image", "to_node": "over", "to_socket": "fg"},
                {"from_node": "bg", "from_socket": "image", "to_node": "over", "to_socket": "bg"},
                {"from_node": "over", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    assert_eq!(err["error"]["code"], "composite.size_mismatch");

    // > 256 nodes limit
    let mut nodes = serde_json::Map::new();
    for i in 0..256 {
        nodes.insert(
            format!("n{i}"),
            json!({"type": "solid_color", "params": {"width": 1, "height": 1}}),
        );
    }
    nodes.insert("out".into(), json!({"type": "output"}));
    let err = ws.set_graph_err(
        &project,
        &json!({
            "id": "too_many",
            "nodes": nodes,
            "links": [{"from_node": "n0", "from_socket": "image", "to_node": "out", "to_socket": "image"}]
        }),
    );
    assert_eq!(err["error"]["code"], "limit.exceeded");

    // > 8192 dimension limit
    let err = ws.set_graph_err(
        &project,
        &json!({
            "id": "too_wide",
            "nodes": {
                "s": {"type": "solid_color", "params": {"width": 8193, "height": 4}},
                "out": {"type": "output"}
            },
            "links": [{"from_node": "s", "from_socket": "image", "to_node": "out", "to_socket": "image"}]
        }),
    );
    assert_eq!(err["error"]["code"], "limit.exceeded");

    // invalid parameter
    let err = ws.set_graph_err(
        &project,
        &json!({
            "id": "bad_blur",
            "nodes": {
                "s": {"type": "solid_color", "params": {"width": 4, "height": 4}},
                "b": {"type": "gaussian_blur", "params": {"radius": 600.0}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "s", "from_socket": "image", "to_node": "b", "to_socket": "image"},
                {"from_node": "b", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    assert_eq!(err["error"]["code"], "composite.invalid_parameter");

    // Revision untouched after all rejected calls.
    assert_eq!(ws.project_revision(&project), rev0);

    // Not found on validate
    let err = ws.run_exit(
        &[
            "composite",
            "validate",
            "--project",
            project.to_str().unwrap(),
            "--graph",
            "nonexistent",
        ],
        1,
    );
    assert_eq!(err["error"]["code"], "composite.not_found");
}

#[test]
fn remaining_nodes_mix_hsv_spill_transform_and_masks_work() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");

    // Multi-layer EXR with object_id layer (left half = 1.0, right half = 2.0).
    let w = 8u32;
    let h = 8u32;
    let n = (w * h) as usize;
    let mut ids = vec![0.0f32; n];
    for y in 0..h {
        for x in 0..w {
            ids[(y * w + x) as usize] = if x < 4 { 1.0 } else { 2.0 };
        }
    }
    let id_exr = ws.path("ids.exr");
    write_multilayer_exr(
        &id_exr,
        &MultiLayerExr {
            width: w,
            height: h,
            layers: vec![
                ExrLayer {
                    name: "color".into(),
                    channels: vec![
                        ExrChannelData {
                            name: "R".into(),
                            data: vec![0.2; n],
                        },
                        ExrChannelData {
                            name: "G".into(),
                            data: vec![0.8; n],
                        },
                        ExrChannelData {
                            name: "B".into(),
                            data: vec![0.2; n],
                        },
                        ExrChannelData {
                            name: "A".into(),
                            data: vec![1.0; n],
                        },
                    ],
                },
                ExrLayer {
                    name: "object_id".into(),
                    channels: vec![ExrChannelData {
                        name: "ID".into(),
                        data: ids,
                    }],
                },
            ],
        },
    )
    .unwrap();

    ws.set_graph(
        &project,
        &json!({
            "id": "full_pipeline",
            "nodes": {
                "fg": {"type": "solid_color", "params": {"width": 4, "height": 4, "color": [1.0, 0.0, 0.0, 1.0]}},
                "rs": {"type": "transform", "params": {"width": 8, "height": 8, "scale_x": 2.0, "scale_y": 2.0}},
                "id_in": {"type": "image_input", "params": {"path": id_exr.to_str().unwrap(), "pass": "object_id"}},
                "imask": {"type": "id_mask", "params": {"object_id": 1}},
                "bmask": {"type": "box_mask", "params": {"width": 8, "height": 8, "size_x": 8.0, "size_y": 8.0}},
                "emask": {"type": "ellipse_mask", "params": {"width": 8, "height": 8, "radius_x": 4.0, "radius_y": 4.0}},
                "col_in": {"type": "image_input", "params": {"path": id_exr.to_str().unwrap(), "pass": "color"}},
                "spill": {"type": "color_spill", "params": {"channel": "green", "strength": 1.0}},
                "hsv": {"type": "hue_saturation", "params": {"hue_degrees": 0.0, "saturation": 1.0, "value": 1.0}},
                "mix": {"type": "mix", "params": {"mode": "add", "factor": 1.0}},
                "over": {"type": "alpha_over"},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "fg", "from_socket": "image", "to_node": "rs", "to_socket": "image"},
                {"from_node": "id_in", "from_socket": "image", "to_node": "imask", "to_socket": "image"},
                {"from_node": "col_in", "from_socket": "image", "to_node": "spill", "to_socket": "image"},
                {"from_node": "spill", "from_socket": "image", "to_node": "hsv", "to_socket": "image"},
                {"from_node": "hsv", "from_socket": "image", "to_node": "mix", "to_socket": "a"},
                {"from_node": "rs", "from_socket": "image", "to_node": "mix", "to_socket": "b"},
                {"from_node": "bmask", "from_socket": "mask", "to_node": "mix", "to_socket": "mask"},
                {"from_node": "rs", "from_socket": "image", "to_node": "over", "to_socket": "fg"},
                {"from_node": "mix", "from_socket": "image", "to_node": "over", "to_socket": "bg"},
                {"from_node": "imask", "from_socket": "mask", "to_node": "over", "to_socket": "mask"},
                {"from_node": "over", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let out_dir = ws.path("out_full");
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "full_pipeline",
        "--start",
        "0",
        "--end",
        "0",
        "--format",
        "exr",
        "--output",
        out_dir.to_str().unwrap(),
    ]);
    // Verify color spill suppressed green channel on right half (x=6, where id_mask=0).
    let right = ws.sample(&out_dir.join("000000.exr"), 6, 4);
    let g_right = right["result"]["linear"][1].as_f64().unwrap();
    assert!(
        (g_right - 0.2).abs() < 1e-4,
        "expected green suppressed to 0.2, got {g_right}"
    );
}

#[test]
fn regression_381_huge_frame_range_rejected() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    ws.set_graph(
        &project,
        &json!({
            "id": "solid_g",
            "nodes": {
                "s": {"type": "solid_color", "params": {"width": 2, "height": 2, "color": [1.0, 0.0, 0.0, 1.0]}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "s", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );

    let val_err = ws.run_exit(
        &[
            "composite",
            "validate",
            "--project",
            project.to_str().unwrap(),
            "--graph",
            "solid_g",
            "--start",
            "0",
            "--end",
            "1000001",
        ],
        1,
    );
    assert_eq!(val_err["error"]["code"], "limit.exceeded");

    let ren_err = ws.run_exit(
        &[
            "composite",
            "render",
            "--project",
            project.to_str().unwrap(),
            "--graph",
            "solid_g",
            "--start",
            "0",
            "--end",
            "1000001",
            "--output",
            ws.path("huge_out").to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(ren_err["error"]["code"], "limit.exceeded");
}

#[test]
fn regression_381_transform_extreme_coords_and_pattern_width_guard() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");

    // Pattern width > 32 must be rejected at set_graph time.
    let pat_err = ws.set_graph_err(
        &project,
        &json!({
            "id": "bad_pat",
            "nodes": {
                "seq": {"type": "sequence_input", "params": {"pattern": "f_{frame:0999999999999}.png"}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "seq", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    assert_eq!(pat_err["error"]["code"], "composite.invalid_parameter");

    let hash_err = ws.set_graph_err(
        &project,
        &json!({
            "id": "bad_hash_pat",
            "nodes": {
                "seq": {"type": "sequence_input", "params": {"pattern": "f_#################################.png"}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "seq", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    assert_eq!(hash_err["error"]["code"], "composite.invalid_parameter");
}

#[test]
fn regression_381_transform_extreme_coords_no_overflow() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");

    // Extreme translate_x / tiny scale_x must not overflow i32 in debug builds.
    ws.set_graph(
        &project,
        &json!({
            "id": "extreme_xform",
            "nodes": {
                "s": {"type": "solid_color", "params": {"width": 4, "height": 4, "color": [1.0, 0.0, 0.0, 1.0]}},
                "t": {"type": "transform", "params": {"translate_x": -1e20, "scale_x": 1e-20}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "s", "from_socket": "image", "to_node": "t", "to_socket": "image"},
                {"from_node": "t", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    let out_dir = ws.path("xform_out");
    ws.ok(&[
        "composite",
        "render",
        "--project",
        project.to_str().unwrap(),
        "--graph",
        "extreme_xform",
        "--start",
        "0",
        "--end",
        "0",
        "--format",
        "exr",
        "--output",
        out_dir.to_str().unwrap(),
    ]);
    let px = ws.sample(&out_dir.join("000000.exr"), 2, 2);
    assert_eq!(px["result"]["linear"][3].as_f64().unwrap(), 0.0);
}

#[test]
fn regression_381_render_output_inside_project_rejected() {
    let ws = Workspace::new();
    let project = ws.init_project("film.formora");
    ws.set_graph(
        &project,
        &json!({
            "id": "solid_p",
            "nodes": {
                "s": {"type": "solid_color", "params": {"width": 2, "height": 2, "color": [1.0, 0.0, 0.0, 1.0]}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "s", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    let inside = project.join("comp_inside");
    let err = ws.run_exit(
        &[
            "composite",
            "render",
            "--project",
            project.to_str().unwrap(),
            "--graph",
            "solid_p",
            "--start",
            "0",
            "--end",
            "0",
            "--output",
            inside.to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(err["error"]["code"], "input.invalid");
}
