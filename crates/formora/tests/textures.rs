use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_formora")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("formora-tex-{pid}-{id}-{label}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_json(args: &[&str]) -> (i32, Value) {
    let output = Command::new(bin())
        .args(args)
        .output()
        .expect("run formora binary");
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let json: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("invalid JSON stdout ({e}):\nstdout={stdout}\nstderr={stderr}"));
    (code, json)
}

fn init_project(dir: &TempDir) -> PathBuf {
    let project = dir.path().join("scene.formora");
    let (code, res) = run_json(&[
        "ops",
        "run",
        "project.init",
        "--project",
        project.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "project.init failed: {res}");
    assert_eq!(res["ok"], true, "project.init ok: {res}");
    project
}

fn write_rgba_png(path: &Path, width: u32, height: u32, pixels: &[u8]) {
    let file = fs::File::create(path).expect("create png");
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("write png header");
    writer.write_image_data(pixels).expect("write png data");
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn write_fake_png_header(path: &Path, width: u32, height: u32) {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    let crc = crc32(&ihdr);
    bytes.extend_from_slice(&(13u32).to_be_bytes());
    bytes.extend_from_slice(&ihdr);
    bytes.extend_from_slice(&crc.to_be_bytes());
    // Minimal IEND
    let iend = b"IEND";
    let iend_crc = crc32(iend);
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes.extend_from_slice(iend);
    bytes.extend_from_slice(&iend_crc.to_be_bytes());
    fs::write(path, bytes).expect("write fake png");
}

#[test]
fn checker_2x2_srgb_mip1_is_linear_half() {
    let dir = TempDir::new("mip1");
    let project = init_project(&dir);
    let png_path = dir.path().join("checker2x2.png");
    // 2x2 black & white checkerboard
    let pixels = [
        0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 255,
    ];
    write_rgba_png(&png_path, 2, 2, &pixels);

    let (code, imp) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "chk",
        "--file",
        png_path.to_str().unwrap(),
        "--color-space",
        "srgb",
    ]);
    assert_eq!(code, 0, "import failed: {imp}");
    assert_eq!(imp["result"]["mip_count"], 2);

    let (code, sample) = run_json(&[
        "texture",
        "sample",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "chk",
        "--uv",
        "0.5,0.5",
        "--mip",
        "1",
    ]);
    assert_eq!(code, 0, "sample failed: {sample}");
    let r_lin = sample["result"]["linear"][0].as_f64().unwrap();
    let r_srgb = sample["result"]["srgb"][0].as_u64().unwrap();
    assert!(
        (r_lin - 0.5).abs() < 0.01,
        "expected linear ~0.5, got {r_lin}"
    );
    assert!(
        (187..=189).contains(&r_srgb),
        "expected srgb 188+-1, got {r_srgb}"
    );
}

#[test]
fn generate_same_seed_same_hash_different_seed_different_hash() {
    let dir = TempDir::new("seed");
    let project = init_project(&dir);

    let input_a = json!({"id": "n1", "type": "noise", "size": [64, 64], "scale": 8.0, "seed": 42})
        .to_string();
    let input_b = json!({"id": "n2", "type": "noise", "size": [64, 64], "scale": 8.0, "seed": 42})
        .to_string();
    let input_c = json!({"id": "n3", "type": "noise", "size": [64, 64], "scale": 8.0, "seed": 43})
        .to_string();

    let (c1, r1) = run_json(&[
        "ops",
        "run",
        "texture.generate",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &input_a,
    ]);
    let (c2, r2) = run_json(&[
        "ops",
        "run",
        "texture.generate",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &input_b,
    ]);
    let (c3, r3) = run_json(&[
        "ops",
        "run",
        "texture.generate",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &input_c,
    ]);
    assert_eq!(c1, 0, "gen1 failed: {r1}");
    assert_eq!(c2, 0, "gen2 failed: {r2}");
    assert_eq!(c3, 0, "gen3 failed: {r3}");

    let h1 = r1["result"]["sha256"].as_str().unwrap();
    let h2 = r2["result"]["sha256"].as_str().unwrap();
    let h3 = r3["result"]["sha256"].as_str().unwrap();
    assert_eq!(h1, h2, "same seed must produce identical sha256");
    assert_ne!(h1, h3, "seed + 1 must produce different sha256");
}

#[test]
fn checker_scale4_512x512_exact_white_pixel_count() {
    let dir = TempDir::new("checker512");
    let project = init_project(&dir);

    let input = json!({
        "id": "chk512",
        "type": "checker",
        "size": [512, 512],
        "scale": 4.0
    })
    .to_string();
    let (code, res) = run_json(&[
        "ops",
        "run",
        "texture.generate",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &input,
    ]);
    assert_eq!(code, 0, "generate failed: {res}");

    let sha = res["result"]["sha256"].as_str().unwrap();
    let asset_path = project.join("assets").join(sha);
    let data = fs::read(&asset_path).expect("read generated asset");
    let decoder = png::Decoder::new(std::io::Cursor::new(data));
    let mut reader = decoder.read_info().expect("read png info");
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).expect("decode png frame");
    assert_eq!(info.width, 512);
    assert_eq!(info.height, 512);

    let mut white_count = 0usize;
    for px in buf[..info.buffer_size()].chunks_exact(4) {
        if px[0] == 255 && px[1] == 255 && px[2] == 255 {
            white_count += 1;
        }
    }
    assert_eq!(white_count, 131_072, "expected exact 131072 white pixels");
}

#[test]
fn import_same_file_twice_deduplicates_assets_dir() {
    let dir = TempDir::new("dedup");
    let project = init_project(&dir);
    let png_path = dir.path().join("wood.png");
    write_rgba_png(&png_path, 4, 4, &[120u8; 4 * 4 * 4]);

    let assets_dir = project.join("assets");
    let before = fs::read_dir(&assets_dir).map(|d| d.count()).unwrap_or(0);

    let (c1, r1) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "wood_a",
        "--file",
        png_path.to_str().unwrap(),
        "--color-space",
        "srgb",
    ]);
    assert_eq!(c1, 0, "first import failed: {r1}");

    let (c2, r2) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "wood_b",
        "--file",
        png_path.to_str().unwrap(),
        "--color-space",
        "srgb",
    ]);
    assert_eq!(c2, 0, "second import failed: {r2}");

    let after = fs::read_dir(&assets_dir).map(|d| d.count()).unwrap_or(0);
    assert_eq!(
        after - before,
        1,
        "importing same file twice must add exactly 1 asset file"
    );
    assert_eq!(r1["result"]["sha256"], r2["result"]["sha256"]);
}

#[test]
fn png_header_100000x100000_rejected_with_size_limit() {
    let dir = TempDir::new("sizelimit");
    let project = init_project(&dir);
    let bomb = dir.path().join("bomb.png");
    write_fake_png_header(&bomb, 100_000, 100_000);

    let (code, res) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "bomb",
        "--file",
        bomb.to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "expected failure exit 1: {res}");
    assert_eq!(res["ok"], false);
    assert_eq!(
        res["error"]["code"], "texture.size_limit",
        "unexpected error: {res}"
    );
}

#[test]
fn corrupt_file_rejected_with_decode_failed() {
    let dir = TempDir::new("corrupt");
    let project = init_project(&dir);
    let bad = dir.path().join("bad.png");
    fs::write(&bad, b"not a valid png file at all").unwrap();

    let (code, res) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "bad",
        "--file",
        bad.to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert_eq!(
        res["error"]["code"], "texture.decode_failed",
        "unexpected error: {res}"
    );
}

#[test]
fn udim_1001_1002_sample_and_missing_tile() {
    let dir = TempDir::new("udim");
    let project = init_project(&dir);
    let t1001 = dir.path().join("tile_1001.png");
    let t1002 = dir.path().join("tile_1002.png");
    // 1001 = pure red, 1002 = pure green
    write_rgba_png(&t1001, 2, 2, &[255, 0, 0, 255].repeat(4));
    write_rgba_png(&t1002, 2, 2, &[0, 255, 0, 255].repeat(4));

    let pattern = dir.path().join("tile_{udim}.png");
    let (code, imp) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "udim_tex",
        "--file",
        pattern.to_str().unwrap(),
        "--color-space",
        "linear",
    ]);
    assert_eq!(code, 0, "udim import failed: {imp}");
    assert_eq!(imp["result"]["tile_count"], 2);

    let (code, sample) = run_json(&[
        "texture",
        "sample",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "udim_tex",
        "--uv",
        "1.5,0.5",
        "--mip",
        "0",
    ]);
    assert_eq!(code, 0, "udim sample failed: {sample}");
    assert_eq!(sample["result"]["udim_tile"], 1002);
    assert_eq!(sample["result"]["linear"][0], 0.0);
    assert_eq!(sample["result"]["linear"][1], 1.0);
    assert_eq!(sample["result"]["linear"][2], 0.0);
    assert_eq!(sample["result"]["linear"][3], 1.0);

    // Gap: 1001 and 1003 without 1002
    let gap_dir = dir.path().join("gap");
    fs::create_dir_all(&gap_dir).unwrap();
    write_rgba_png(
        &gap_dir.join("g_1001.png"),
        2,
        2,
        &[255, 0, 0, 255].repeat(4),
    );
    write_rgba_png(
        &gap_dir.join("g_1003.png"),
        2,
        2,
        &[0, 0, 255, 255].repeat(4),
    );
    let gap_pattern = gap_dir.join("g_{udim}.png");
    let (code, res) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "gap_tex",
        "--file",
        gap_pattern.to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert_eq!(
        res["error"]["code"], "texture.udim_missing",
        "unexpected error: {res}"
    );
}

#[test]
fn texture_info_and_not_found() {
    let dir = TempDir::new("info");
    let project = init_project(&dir);
    let png_path = dir.path().join("a.png");
    write_rgba_png(&png_path, 8, 4, &[200u8; 8 * 4 * 4]);

    let (code, _) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "a",
        "--file",
        png_path.to_str().unwrap(),
        "--color-space",
        "linear",
    ]);
    assert_eq!(code, 0);

    let (code, info) = run_json(&[
        "texture",
        "info",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "a",
    ]);
    assert_eq!(code, 0, "info failed: {info}");
    assert_eq!(info["result"]["id"], "a");
    assert_eq!(info["result"]["width"], 8);
    assert_eq!(info["result"]["height"], 4);
    assert_eq!(info["result"]["mip_count"], 4);
    assert_eq!(info["result"]["format"], "png");
    assert_eq!(info["result"]["color_space"], "linear");

    let (code, missing) = run_json(&[
        "texture",
        "info",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "does_not_exist",
    ]);
    assert_eq!(code, 1);
    assert_eq!(missing["error"]["code"], "texture.not_found");
}

#[test]
fn review136_sample_rejects_out_of_range_mip_and_negative_lod() {
    let dir = TempDir::new("sample_bounds");
    let project = init_project(&dir);
    let png_path = dir.path().join("a.png");
    write_rgba_png(&png_path, 4, 4, &[200u8; 4 * 4 * 4]);

    let (code, _) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "t",
        "--file",
        png_path.to_str().unwrap(),
        "--color-space",
        "linear",
    ]);
    assert_eq!(code, 0);

    let (code, bad_mip) = run_json(&[
        "texture",
        "sample",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "t",
        "--uv",
        "0.5,0.5",
        "--mip",
        "99",
    ]);
    assert_eq!(code, 1, "expected mip out of range error: {bad_mip}");
    assert_eq!(bad_mip["error"]["code"], "texture.invalid_value");
    assert_eq!(bad_mip["error"]["path"], "/mip");

    let (code, bad_lod) = run_json(&[
        "ops",
        "run",
        "texture.sample",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &json!({"id": "t", "uv": [0.5, 0.5], "lod": -1.0}).to_string(),
    ]);
    assert_eq!(code, 1, "expected negative lod error: {bad_lod}");
    assert_eq!(bad_lod["error"]["code"], "texture.invalid_value");
    assert_eq!(bad_lod["error"]["path"], "/lod");
}

#[test]
fn review136_material_evaluate_samples_texture_node_and_rejects_missing() {
    let dir = TempDir::new("mat_tex_node");
    let project = init_project(&dir);
    let png_path = dir.path().join("red.png");
    write_rgba_png(&png_path, 2, 2, &[255, 0, 0, 255].repeat(4));

    let (c, _) = run_json(&[
        "texture",
        "import",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "red_tex",
        "--file",
        png_path.to_str().unwrap(),
        "--color-space",
        "linear",
    ]);
    assert_eq!(c, 0);

    let (c, _) = run_json(&[
        "material",
        "create",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "m_tex",
        "--input",
        r#"{"model":"layered"}"#,
    ]);
    assert_eq!(c, 0);

    let graph = json!({
        "id": "m_tex",
        "nodes": {
            "t": {"type": "texture", "params": {"texture": "red_tex"}},
            "r": {"type": "separate", "inputs": {"value": "t"}, "params": {"channel": "x"}},
            "g": {"type": "separate", "inputs": {"value": "t"}, "params": {"channel": "y"}},
            "b": {"type": "separate", "inputs": {"value": "t"}, "params": {"channel": "z"}},
            "rgb": {"type": "combine", "inputs": {"x": "r", "y": "g", "z": "b"}}
        },
        "outputs": {"base_color": "rgb"}
    })
    .to_string();
    let (c, res) = run_json(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &graph,
    ]);
    assert_eq!(c, 0, "set_graph failed: {res}");

    let (c, ev) = run_json(&[
        "material",
        "evaluate",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "m_tex",
        "--uv",
        "0.5,0.5",
    ]);
    assert_eq!(c, 0, "material.evaluate failed: {ev}");
    let bc = ev["result"]["base_color"].as_array().unwrap();
    assert!(
        (bc[0].as_f64().unwrap() - 1.0).abs() < 1e-4,
        "expected red=1.0, got {bc:?}"
    );
    assert!(
        bc[1].as_f64().unwrap().abs() < 1e-4,
        "expected green=0.0, got {bc:?}"
    );

    // Missing texture reference must fail with texture.not_found.
    let bad_graph = json!({
        "id": "m_tex",
        "nodes": {
            "t": {"type": "texture", "params": {"texture": "missing_tex"}},
            "r": {"type": "separate", "inputs": {"value": "t"}, "params": {"channel": "x"}}
        },
        "outputs": {"roughness": "r"}
    })
    .to_string();
    let (c, _) = run_json(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &bad_graph,
    ]);
    assert_eq!(c, 0);
    let (c, err) = run_json(&[
        "material",
        "evaluate",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "m_tex",
        "--uv",
        "0.5,0.5",
    ]);
    assert_eq!(c, 1, "expected missing texture error: {err}");
    assert_eq!(err["error"]["code"], "texture.not_found");
}
