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
        if formora::adapter::require_gpu_enabled() {
            panic!(
                "render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping GPU render: {}",
                failure(&out)
            );
        }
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

// The tests below read the picture, not only the report.

const RED: [f32; 4] = [0.8, 0.05, 0.05, 1.0];

/// A GLB made of boxes, each with its own node and material.
#[derive(Default)]
struct Scene {
    bin: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
    nodes: Vec<Value>,
    meshes: Vec<Value>,
    materials: Vec<Value>,
}

impl Scene {
    fn view(&mut self, data: &[u8]) -> usize {
        while self.bin.len() % 4 != 0 {
            self.bin.push(0);
        }
        self.views
            .push(json!({ "buffer": 0, "byteOffset": self.bin.len(), "byteLength": data.len() }));
        self.bin.extend_from_slice(data);
        self.views.len() - 1
    }

    fn accessor(&mut self, values: &[f32], components: usize, kind: &str) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = self.view(&bytes);
        self.accessors.push(json!({
            "bufferView": view, "componentType": 5126,
            "count": values.len() / components, "type": kind
        }));
        self.accessors.len() - 1
    }

    /// A box with its own vertices on every face, so that normals stay flat.
    /// `size` is in glTF axes: Y is up.
    fn add_box(&mut self, name: &str, size: [f32; 3], node: Value, color: [f32; 4]) {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        for axis in 0..3 {
            for side in [-0.5f32, 0.5] {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let first = (positions.len() / 3) as u32;
                for (a, b) in [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
                    let mut p = [0.0f32; 3];
                    p[axis] = side * size[axis];
                    p[u] = a * size[u];
                    p[v] = b * size[v];
                    positions.extend(p);
                }
                let order = if side > 0.0 {
                    [0, 1, 2, 0, 2, 3]
                } else {
                    [0, 2, 1, 0, 3, 2]
                };
                indices.extend(order.map(|i| first + i));
            }
        }
        let position = self.accessor(&positions, 3, "VEC3");
        let bytes: Vec<u8> = indices.iter().flat_map(|i: &u32| i.to_le_bytes()).collect();
        let view = self.view(&bytes);
        self.accessors.push(json!({
            "bufferView": view, "componentType": 5125,
            "count": indices.len(), "type": "SCALAR"
        }));
        self.materials.push(json!({
            "name": name,
            "pbrMetallicRoughness": {
                "baseColorFactor": color, "metallicFactor": 0.0, "roughnessFactor": 0.8
            }
        }));
        self.meshes.push(json!({ "primitives": [{
            "attributes": { "POSITION": position },
            "indices": self.accessors.len() - 1,
            "material": self.materials.len() - 1
        }] }));
        let mut node = node;
        node["name"] = json!(name);
        node["mesh"] = json!(self.meshes.len() - 1);
        self.nodes.push(node);
    }

    fn glb(&self, extra: Value) -> Vec<u8> {
        let mut gltf = json!({
            "asset": { "version": "2.0" },
            "nodes": self.nodes,
            "meshes": self.meshes,
            "materials": self.materials,
            "bufferViews": self.views,
            "accessors": self.accessors,
            "buffers": [{ "byteLength": self.bin.len() }]
        });
        for (key, value) in extra.as_object().unwrap() {
            gltf[key] = value.clone();
        }
        let mut text = serde_json::to_vec(&gltf).unwrap();
        while text.len() % 4 != 0 {
            text.push(b' ');
        }
        let mut bin = self.bin.clone();
        while bin.len() % 4 != 0 {
            bin.push(0);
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
}

struct Image {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    report: Value,
}

impl Image {
    fn pixel(&self, x: usize, y: usize) -> [i32; 3] {
        let at = (y * self.width + x) * 4;
        std::array::from_fn(|k| i32::from(self.rgba[at + k]))
    }

    fn centre(&self) -> [i32; 3] {
        self.pixel(self.width / 2, self.height / 2)
    }

    fn corner(&self) -> [i32; 3] {
        self.pixel(2, 2)
    }

    /// Pixels that differ clearly from the same pixel of `other`.
    fn differing(&self, other: &Image) -> usize {
        self.rgba
            .chunks_exact(4)
            .zip(other.rgba.chunks_exact(4))
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 8))
            .count()
    }
}

fn distance(a: [i32; 3], b: [i32; 3]) -> i32 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum()
}

fn is_red(p: [i32; 3]) -> bool {
    p[0] > 60 && p[0] > p[1] * 3 / 2 && p[0] > p[2] * 3 / 2
}

impl Fixture {
    /// Render 160x100. `None` when this machine has no GPU adapter.
    fn render(&self, glb: &[u8], extra: &[&str]) -> Option<Image> {
        fs::write(self.0.join("scene.glb"), glb).unwrap();
        let mut args = vec![
            "render-glb",
            "--glb",
            "scene.glb",
            "--output",
            "scene.png",
            "--width",
            "160",
            "--height",
            "100",
        ];
        args.extend_from_slice(extra);
        let out = self.run(&args);
        if out.status.code() == Some(1) && failure(&out).contains("GPU adapter") {
            if formora::adapter::require_gpu_enabled() {
                panic!(
                    "render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping GPU render: {}",
                    failure(&out)
                );
            }
            eprintln!("skipped GPU render: no adapter");
            return None;
        }
        assert!(out.status.success(), "{out:?}");
        let file = fs::File::open(self.0.join("scene.png")).unwrap();
        let mut reader = png::Decoder::new(std::io::BufReader::new(file))
            .read_info()
            .unwrap();
        let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut rgba).unwrap();
        Some(Image {
            width: 160,
            height: 100,
            rgba,
            report: report(&out),
        })
    }
}

fn red_box(side: f32, node: Value) -> Vec<u8> {
    let mut scene = Scene::default();
    scene.add_box("box", [side; 3], node, RED);
    scene.glb(json!({}))
}

#[test]
fn the_mesh_is_drawn_in_its_material_colour() {
    let f = Fixture::new();
    // A mirrored node must not be culled away or drawn inside out.
    for node in [json!({}), json!({ "scale": [-1, 1, 1] })] {
        let Some(image) = f.render(&red_box(2.0, node), &[]) else {
            return;
        };
        assert!(is_red(image.centre()), "centre {:?}", image.centre());
        assert!(!is_red(image.corner()), "corner {:?}", image.corner());
        assert!(distance(image.centre(), image.corner()) > 60);
    }
}

#[test]
fn a_one_centimetre_scene_fills_the_frame_like_a_large_one() {
    let f = Fixture::new();
    let Some(large) = f.render(&red_box(2.0, json!({})), &[]) else {
        return;
    };
    let small = f.render(&red_box(0.01, json!({})), &[]).unwrap();
    let fill = small.report["max_ndc_fill"].as_f64().unwrap();
    assert!((0.8..=0.89).contains(&fill), "fill {fill}");
    assert!(is_red(small.centre()), "centre {:?}", small.centre());
    // Shading and shadows scale with the scene, so the pictures nearly agree.
    let differing = small.differing(&large);
    assert!(differing < 800, "{differing} of 16000 pixels differ");
}

#[test]
fn a_scene_far_from_the_origin_looks_like_one_at_the_origin() {
    let f = Fixture::new();
    for extra in [&[][..], &["--ocean-horizon"][..]] {
        let near = red_box(0.5, json!({ "translation": [0, 1, 0] }));
        let Some(near) = f.render(&near, extra) else {
            return;
        };
        // glTF X and Z are the ground plane: the water stays 1.08 m below.
        let far = red_box(0.5, json!({ "translation": [4_000_000, 1, 500_000] }));
        let far = f.render(&far, extra).unwrap();
        let differing = far.differing(&near);
        assert!(differing < 160, "{extra:?}: {differing} pixels differ");
    }
}

#[test]
fn focus_core_frames_the_scene_without_the_backdrop() {
    let f = Fixture::new();
    let mut scene = Scene::default();
    scene.add_box("box", [1.0; 3], json!({}), RED);
    scene.add_box(
        "backdrop",
        [100.0, 0.1, 100.0],
        json!({ "translation": [0, -0.55, 0] }),
        [0.2, 0.2, 0.2, 1.0],
    );
    let glb = scene.glb(json!({}));
    let Some(all) = f.render(&glb, &[]) else {
        return;
    };
    let core = f.render(&glb, &["--focus-core"]).unwrap();
    let distance = |i: &Image| i.report["camera_distance"].as_f64().unwrap();
    assert!(distance(&core) * 20.0 < distance(&all));
    assert!(is_red(core.centre()), "centre {:?}", core.centre());
    assert!(!is_red(all.centre()), "centre {:?}", all.centre());
}

#[test]
fn no_ssao_removes_the_shading_in_corners() {
    let f = Fixture::new();
    let mut scene = Scene::default();
    let grey = [0.5, 0.5, 0.5, 1.0];
    scene.add_box("floor", [3.0, 0.2, 3.0], json!({}), grey);
    for (name, x) in [("left", -0.55), ("right", 0.55)] {
        scene.add_box(name, [1.0; 3], json!({ "translation": [x, 0.6, 0] }), grey);
    }
    let glb = scene.glb(json!({}));
    let Some(with) = f.render(&glb, &[]) else {
        return;
    };
    let without = f.render(&glb, &["--no-ssao"]).unwrap();
    let light = |i: &Image| i.rgba.iter().map(|&v| u64::from(v)).sum::<u64>();
    assert!(light(&without) > light(&with));
    assert!(without.differing(&with) > 100);
}

#[test]
fn the_studio_backdrop_is_dark_behind_the_same_mesh() {
    let f = Fixture::new();
    let glb = red_box(2.0, json!({}));
    let Some(sky) = f.render(&glb, &[]) else {
        return;
    };
    let studio = f.render(&glb, &["--backdrop", "studio"]).unwrap();
    let light = |p: [i32; 3]| p.iter().sum::<i32>();
    assert!(light(studio.corner()) * 4 < light(sky.corner()) * 3);
    assert!(is_red(studio.centre()));
}

#[test]
fn each_texture_slot_has_its_own_sampler() {
    let f = Fixture::new();
    // A metallic-roughness texture: a smooth metal texel, then a rough one.
    let mut texture = Vec::new();
    let mut encoder = png::Encoder::new(&mut texture, 2, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&[0, 20, 255, 255, 0, 255, 0, 255])
        .unwrap();
    writer.finish().unwrap();

    let render = |wrap: u32| {
        let mut scene = Scene::default();
        scene.add_box("box", [2.0; 3], json!({}), [0.8, 0.6, 0.1, 1.0]);
        // Every vertex reads past the right edge: repeat gives the first texel,
        // clamp gives the last one.
        let uv = scene.accessor(&[1.25, 0.5].repeat(24), 2, "VEC2");
        scene.meshes[0]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(uv);
        let image = scene.view(&texture);
        let pbr = &mut scene.materials[0]["pbrMetallicRoughness"];
        pbr["metallicFactor"] = json!(1.0);
        pbr["roughnessFactor"] = json!(1.0);
        pbr["metallicRoughnessTexture"] = json!({ "index": 0 });
        let glb = scene.glb(json!({
            "images": [{ "bufferView": image }],
            "samplers": [{ "wrapS": wrap, "wrapT": wrap }],
            "textures": [{ "source": 0, "sampler": 0 }]
        }));
        f.render(&glb, &[])
    };
    let Some(repeat) = render(10497) else {
        return;
    };
    let clamp = render(33071).unwrap();
    let differing = repeat.differing(&clamp);
    assert!(differing > 1000, "{differing} pixels differ");
}
