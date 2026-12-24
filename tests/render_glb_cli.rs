//! `formora render-glb` and `preview-glb` as an agent calls them.
//! No window opens: `preview-glb` only gets input that fails before one.
#![cfg(feature = "preview")]

use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "formora-glb-it-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("triangle.glb"), triangle()).unwrap();
        fs::write(root.join("broken.glb"), &triangle()[..40]).unwrap();
        Self(root)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn triangle() -> Vec<u8> {
    let bin: Vec<u8> = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let mut text = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }],
        "bufferViews": [{ "buffer": 0, "byteLength": 36 }],
        "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" }],
        "buffers": [{ "byteLength": 36 }]
    }))
    .unwrap();
    while text.len() % 4 != 0 {
        text.push(b' ');
    }
    let mut out = b"glTF".to_vec();
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&((28 + text.len() + bin.len()) as u32).to_le_bytes());
    for (kind, data) in [(0x4E4F_534Au32, &text), (0x004E_4942, &bin)] {
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

/// stdout must be exactly one JSON value.
fn report(output: &Output) -> Value {
    let text = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&text).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON value ({e}): {text:?}; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn failure(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    report(output)["error"].as_str().unwrap().to_string()
}

#[test]
fn renders_a_generated_glb_to_png() {
    let f = Fixture::new();
    let out = f.run(&[
        "render-glb",
        "--glb",
        "triangle.glb",
        "--output",
        "out/a.png",
        "--width",
        "64",
        "--height",
        "48",
    ]);
    if out.status.code() == Some(1) && failure(&out).contains("GPU adapter") {
        eprintln!("skipped GPU render: no adapter");
        return;
    }
    assert!(out.status.success(), "{out:?}");
    let report = report(&out);
    assert_eq!(report["width"], 64);
    assert_eq!(report["height"], 48);
    assert_eq!(report["triangles"], 1);
    assert!(
        fs::read(f.0.join("out/a.png"))
            .unwrap()
            .starts_with(b"\x89PNG")
    );
}

#[test]
fn broken_input_is_one_json_error_and_exit_1() {
    let f = Fixture::new();
    let out = f.run(&["render-glb", "--glb", "broken.glb", "--output", "a.png"]);
    assert!(failure(&out).contains("truncated"));
    let out = f.run(&["render-glb", "--glb", "missing.glb", "--output", "a.png"]);
    assert!(failure(&out).contains("not found"));
    let out = f.run(&["preview-glb", "--glb", "broken.glb"]);
    assert!(failure(&out).contains("truncated"));
    assert!(!f.0.join("a.png").exists());
}

#[test]
fn the_output_must_not_overwrite_the_input() {
    let f = Fixture::new();
    let out = f.run(&[
        "render-glb",
        "--glb",
        "triangle.glb",
        "--output",
        "./triangle.glb",
    ]);
    assert!(failure(&out).contains("same file"));
    assert_eq!(fs::read(f.0.join("triangle.glb")).unwrap(), triangle());
}

#[test]
fn usage_errors_exit_64() {
    let f = Fixture::new();
    let base = ["render-glb", "--glb", "triangle.glb", "--output", "a.png"];
    for extra in [
        ["--width", "0"],
        ["--width", "8193"],
        ["--height", "abc"],
        ["--azimuth", "NaN"],
        ["--exposure", "inf"],
        ["--backdrop", "space"],
        ["--unknown", "1"],
    ] {
        let out = f.run(&[&base[..], &extra[..]].concat());
        assert_eq!(out.status.code(), Some(64), "{extra:?}: {out:?}");
    }
    assert_eq!(f.run(&["render-glb"]).status.code(), Some(64));
    assert_eq!(
        f.run(&["preview-glb", "--output", "a.png"]).status.code(),
        Some(64)
    );
    assert!(!f.0.join("a.png").exists());
}
