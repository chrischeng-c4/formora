//! Integration tests for issue #151 (`0.3-05`: real-time GI, reflections, volumetric fog).
//!
//! Covers all 4 acceptance criteria from #151 plus `render.probe_limit`, `render.invalid_setting`,
//! partial `render.settings` updates, and determinism through actual `formora` CLI calls.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

fn formora_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_formora"))
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formora-gi-test-{}-{}-{id}",
            std::process::id(),
            tag
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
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

fn run_cli(args: &[&str], stdin_bytes: &[u8]) -> (i32, Value) {
    let mut child = Command::new(formora_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn formora");
    if !stdin_bytes.is_empty() {
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(stdin_bytes)
            .expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait formora");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON stdout (exit {code}): {e}\nstdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, parsed)
}

fn batch_project(dir: &TempDir, name: &str, ops: Value) -> PathBuf {
    let proj = dir.path().join(name);
    let proj_s = proj.to_string_lossy().to_string();
    let (code, init) = run_cli(&["project", "init", "--project", &proj_s], b"");
    assert_eq!(code, 0, "project init failed: {init}");
    let body = json!({ "operations": ops }).to_string();
    let (code, batch) = run_cli(
        &[
            "ops",
            "run",
            "batch.run",
            "--project",
            &proj_s,
            "--input",
            "-",
        ],
        body.as_bytes(),
    );
    assert_eq!(code, 0, "batch.run failed: {batch}");
    proj
}

/// Minimal uncompressed scanline OpenEXR FLOAT reader for integration tests.
fn read_exr_rgba(path: &Path) -> (u32, u32, Vec<[f32; 4]>) {
    let bytes = std::fs::read(path).expect("read exr");
    assert!(
        bytes.len() >= 9 && bytes[0..4] == [0x76, 0x2f, 0x31, 0x01],
        "bad exr magic"
    );
    let mut pos = 8usize;
    let mut channels: Vec<(String, i32)> = Vec::new();
    let mut data_window = (0i32, 0i32, 0i32, 0i32);

    let read_cstr = |buf: &[u8], p: &mut usize| -> String {
        let start = *p;
        let end = buf[start..].iter().position(|&b| b == 0).unwrap() + start;
        *p = end + 1;
        String::from_utf8(buf[start..end].to_vec()).unwrap()
    };

    while pos < bytes.len() {
        let name = read_cstr(&bytes, &mut pos);
        if name.is_empty() {
            break;
        }
        let ty = read_cstr(&bytes, &mut pos);
        let size = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        pos += 4;
        let val = &bytes[pos..pos + size];
        pos += size;
        if name == "channels" && ty == "chlist" {
            let mut cp = 0usize;
            while cp < val.len() {
                let cname = read_cstr(val, &mut cp);
                if cname.is_empty() {
                    break;
                }
                let ptype = i32::from_le_bytes([val[cp], val[cp + 1], val[cp + 2], val[cp + 3]]);
                cp += 16;
                channels.push((cname, ptype));
            }
        } else if name == "dataWindow" && ty == "box2i" {
            data_window = (
                i32::from_le_bytes([val[0], val[1], val[2], val[3]]),
                i32::from_le_bytes([val[4], val[5], val[6], val[7]]),
                i32::from_le_bytes([val[8], val[9], val[10], val[11]]),
                i32::from_le_bytes([val[12], val[13], val[14], val[15]]),
            );
        }
    }

    let width = (data_window.2 - data_window.0 + 1) as usize;
    let height = (data_window.3 - data_window.1 + 1) as usize;
    let offsets_start = pos;
    let mut pixels = vec![[0.0f32, 0.0, 0.0, 1.0]; width * height];

    for y in 0..height {
        let off_pos = offsets_start + y * 8;
        let scan_off = u64::from_le_bytes(bytes[off_pos..off_pos + 8].try_into().unwrap()) as usize;
        let mut sp = scan_off + 8; // skip y_coord + data_size
        for (cname, ptype) in &channels {
            assert_eq!(*ptype, 2, "expected FLOAT channel {cname}");
            let slot = match cname.as_str() {
                "R" => Some(0),
                "G" => Some(1),
                "B" => Some(2),
                "A" => Some(3),
                _ => None,
            };
            if let Some(c) = slot {
                for x in 0..width {
                    let f = f32::from_le_bytes(bytes[sp..sp + 4].try_into().unwrap());
                    pixels[y * width + x][c] = f;
                    sp += 4;
                }
            } else {
                sp += width * 4;
            }
        }
    }
    (width as u32, height as u32, pixels)
}

fn read_png_rgba8(path: &Path) -> (u32, u32, Vec<[u8; 4]>) {
    let file = std::fs::File::open(path).expect("open png");
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().expect("read png info");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("png buffer size")];
    let info = reader.next_frame(&mut buf).expect("decode png");
    assert_eq!(info.color_type, png::ColorType::Rgba, "expected RGBA png");
    let pixels = buf[..info.buffer_size()]
        .chunks_exact(4)
        .map(|c| [c[0], c[1], c[2], c[3]])
        .collect();
    (info.width, info.height, pixels)
}

fn render_settings(proj: &Path, input: Value) -> (i32, Value) {
    let proj_s = proj.to_string_lossy().to_string();
    let input_s = input.to_string();
    run_cli(
        &[
            "render",
            "settings",
            "--project",
            &proj_s,
            "--input",
            &input_s,
        ],
        b"",
    )
}

fn render_image_json(proj: &Path, input: Value) -> (i32, Value) {
    let proj_s = proj.to_string_lossy().to_string();
    let input_s = input.to_string();
    run_cli(
        &[
            "ops",
            "run",
            "render.image",
            "--project",
            &proj_s,
            "--input",
            &input_s,
        ],
        b"",
    )
}

fn compare_mean_rel(a: &Path, b: &Path) -> f64 {
    let input = json!({
        "a": a.to_string_lossy(),
        "b": b.to_string_lossy(),
        "metric": "mean_rel"
    })
    .to_string();
    let (code, res) = run_cli(&["ops", "run", "image.compare", "--input", &input], b"");
    assert_eq!(code, 0, "image.compare failed: {res}");
    res["result"]["mean_rel"].as_f64().expect("mean_rel float")
}

fn build_cornell_box_ops() -> Value {
    json!([
        {"operation": "material.create", "input": {"id": "white", "model": "layered"}},
        {"operation": "material.set_graph", "input": {
            "id": "white",
            "nodes": {
                "c": {"type": "constant", "params": {"value": [0.75, 0.75, 0.75]}},
                "ior": {"type": "constant", "params": {"value": 1.0}},
                "r": {"type": "constant", "params": {"value": 1.0}}
            },
            "outputs": {"base_color": "c", "ior": "ior", "roughness": "r"}
        }},
        {"operation": "material.create", "input": {"id": "red", "model": "layered"}},
        {"operation": "material.set_graph", "input": {
            "id": "red",
            "nodes": {
                "c": {"type": "constant", "params": {"value": [0.65, 0.06, 0.06]}},
                "ior": {"type": "constant", "params": {"value": 1.0}},
                "r": {"type": "constant", "params": {"value": 1.0}}
            },
            "outputs": {"base_color": "c", "ior": "ior", "roughness": "r"}
        }},
        {"operation": "material.create", "input": {"id": "green", "model": "layered"}},
        {"operation": "material.set_graph", "input": {
            "id": "green",
            "nodes": {
                "c": {"type": "constant", "params": {"value": [0.12, 0.55, 0.15]}},
                "ior": {"type": "constant", "params": {"value": 1.0}},
                "r": {"type": "constant", "params": {"value": 1.0}}
            },
            "outputs": {"base_color": "c", "ior": "ior", "roughness": "r"}
        }},
        {"operation": "scene.create", "input": {"id": "floor", "kind": "plane", "size": [2.0, 2.0], "material": "white"}},
        {"operation": "scene.create", "input": {"id": "ceiling", "kind": "plane", "size": [2.0, 2.0], "translation": [0.0, 0.0, 2.0], "rotation_euler_degrees": [180.0, 0.0, 0.0], "material": "white"}},
        {"operation": "scene.create", "input": {"id": "back", "kind": "plane", "size": [2.0, 2.0], "translation": [0.0, 1.0, 1.0], "rotation_euler_degrees": [90.0, 0.0, 0.0], "material": "white"}},
        {"operation": "scene.create", "input": {"id": "left", "kind": "plane", "size": [2.0, 2.0], "translation": [-1.0, 0.0, 1.0], "rotation_euler_degrees": [0.0, 90.0, 0.0], "material": "red"}},
        {"operation": "scene.create", "input": {"id": "right", "kind": "plane", "size": [2.0, 2.0], "translation": [1.0, 0.0, 1.0], "rotation_euler_degrees": [0.0, -90.0, 0.0], "material": "green"}},
        {"operation": "scene.create", "input": {"id": "tall", "kind": "cube", "size": [0.55, 0.55, 1.1], "translation": [-0.32, 0.25, 0.55], "rotation_euler_degrees": [0.0, 0.0, 18.0], "material": "white"}},
        {"operation": "scene.create", "input": {"id": "short", "kind": "cube", "size": [0.5, 0.5, 0.55], "translation": [0.38, -0.15, 0.275], "rotation_euler_degrees": [0.0, 0.0, -16.0], "material": "white"}},
        {"operation": "light.add", "input": {
            "id": "ceil_light",
            "type": "area",
            "shape": "rect",
            "width": 0.6,
            "height": 0.6,
            "power": 30.0,
            "position": [0.0, 0.0, 1.98],
            "direction": [0.0, 0.0, -1.0]
        }},
        {"operation": "scene.create", "input": {
            "id": "cam",
            "kind": "camera",
            "translation": [0.0, -2.9, 1.0],
            "rotation_euler_degrees": [90.0, 0.0, 0.0],
            "vertical_fov_degrees": 50.0,
            "near": 0.1,
            "far": 20.0
        }}
    ])
}

#[test]
fn acceptance_1_cornell_box_gi_matches_4096_spp_and_beats_no_gi() {
    let dir = TempDir::new("cornell-gi");
    let proj = batch_project(&dir, "cornell.formora", build_cornell_box_ops());

    let ref_path = dir.path().join("ref_4096.exr");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": ref_path.to_string_lossy(),
            "view": "camera:cam",
            "width": 32,
            "height": 32,
            "engine": "path",
            "spp": 4096,
            "max_bounces": 6,
            "seed": 1,
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "path tracer 4096 spp render failed: {res}");

    // Render without GI first.
    let nogi_path = dir.path().join("rt_nogi.exr");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": nogi_path.to_string_lossy(),
            "view": "camera:cam",
            "width": 32,
            "height": 32,
            "engine": "cpu",
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "rt no-gi render failed: {res}");

    // Enable irradiance probe grid GI and render.
    let (code, res) = render_settings(
        &proj,
        json!({
            "gi": {
                "enabled": true,
                "rays_per_probe": 256,
                "grid_dims": [5, 5, 5],
                "bounce_weight": 1.0,
                "bounce_iterations": 4,
                "seed": 7
            }
        }),
    );
    assert_eq!(code, 0, "render.settings enable GI failed: {res}");

    let gi_path = dir.path().join("rt_gi.exr");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": gi_path.to_string_lossy(),
            "view": "camera:cam",
            "width": 32,
            "height": 32,
            "engine": "cpu",
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "rt gi render failed: {res}");

    let err_gi = compare_mean_rel(&gi_path, &ref_path);
    let err_nogi = compare_mean_rel(&nogi_path, &ref_path);
    assert!(
        err_gi <= 0.15,
        "GI mean_rel too high: {err_gi} (limit 0.15); no-GI={err_nogi}"
    );
    assert!(
        err_nogi >= 2.0 * err_gi,
        "disabling GI must at least double error: err_gi={err_gi}, err_nogi={err_nogi}"
    );
}

#[test]
fn acceptance_2_uniform_zero_scatter_fog_matches_beer_lambert() {
    let dir = TempDir::new("fog-beer");
    let proj = batch_project(
        &dir,
        "fog.formora",
        json!([
            {"operation": "material.create", "input": {"id": "emit", "model": "layered"}},
            {"operation": "material.set_graph", "input": {
                "id": "emit",
                "nodes": {
                    "c": {"type": "constant", "params": {"value": [0.0, 0.0, 0.0]}},
                    "e": {"type": "constant", "params": {"value": [2.0, 2.0, 2.0]}},
                    "ior": {"type": "constant", "params": {"value": 1.0}}
                },
                "outputs": {"base_color": "c", "emission": "e", "ior": "ior"}
            }},
            // Plane at y = 10.0 facing -Y toward camera at origin.
            {"operation": "scene.create", "input": {
                "id": "panel",
                "kind": "plane",
                "size": [4.0, 4.0],
                "translation": [0.0, 10.0, 0.0],
                "rotation_euler_degrees": [90.0, 0.0, 0.0],
                "material": "emit"
            }},
            {"operation": "scene.create", "input": {
                "id": "cam",
                "kind": "camera",
                "translation": [0.0, 0.0, 0.0],
                "rotation_euler_degrees": [90.0, 0.0, 0.0],
                "vertical_fov_degrees": 45.0,
                "near": 0.1,
                "far": 100.0
            }}
        ]),
    );

    let no_fog_path = dir.path().join("no_fog.exr");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": no_fog_path.to_string_lossy(),
            "view": "camera:cam",
            "width": 32,
            "height": 32,
            "engine": "cpu",
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "no-fog render failed: {res}");

    let (code, res) = render_settings(
        &proj,
        json!({
            "fog": {
                "enabled": true,
                "density": 0.1,
                "height_falloff": 0.0,
                "albedo": [0.0, 0.0, 0.0],
                "anisotropy": 0.0,
                "max_distance": 50.0
            }
        }),
    );
    assert_eq!(code, 0, "render.settings fog failed: {res}");

    let fog_path = dir.path().join("with_fog.exr");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": fog_path.to_string_lossy(),
            "view": "camera:cam",
            "width": 32,
            "height": 32,
            "engine": "cpu",
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "fog render failed: {res}");

    let (w, h, no_fog) = read_exr_rgba(&no_fog_path);
    let (_, _, with_fog) = read_exr_rgba(&fog_path);
    let center = ((h / 2) * w + (w / 2)) as usize;
    let lum_no = no_fog[center][0];
    let lum_fog = with_fog[center][0];
    assert!(
        lum_no > 0.5,
        "expected emissive center brightness, got {lum_no}"
    );
    let ratio = lum_fog / lum_no;
    let expected = (-1.0_f64).exp() as f32;
    assert!(
        (ratio - expected).abs() <= 0.01,
        "fog transmittance ratio {ratio} != exp(-1) ({expected}) +- 0.01 (no_fog={lum_no}, with_fog={lum_fog})"
    );
}

#[test]
fn acceptance_3_planar_mirror_ssr_centroid_within_2px() {
    let dir = TempDir::new("mirror-ssr");
    let cube_center = glam::DVec3::new(0.0, 2.0, 1.2);
    let cam_pos = glam::DVec3::new(0.0, -4.0, 2.2);
    let target = glam::DVec3::new(0.0, 1.0, 0.5);
    let fov_deg = 50.0_f64;
    let width = 128u32;
    let height = 128u32;

    // Build exact camera rotation matrix matching formora's Z-up camera convention:
    // local -Z = forward, local +Y = up, local +X = right.
    let forward = (target - cam_pos).normalize();
    let right = forward.cross(glam::DVec3::Z).normalize();
    let up = right.cross(forward).normalize();
    let cam_rot = glam::DMat3::from_cols(right, up, -forward);
    let cam_quat = glam::DQuat::from_mat3(&cam_rot);

    // Analytical reflection across plane z = 0.
    let reflected_center = glam::DVec3::new(cube_center.x, cube_center.y, -cube_center.z);
    let view = glam::DMat4::from_rotation_translation(cam_quat, cam_pos).inverse();
    let proj_mat = glam::dcamera::rh::proj::directx::perspective(
        fov_deg.to_radians(),
        (width as f64) / (height as f64),
        0.1,
        50.0,
    );
    let clip = (proj_mat * view) * reflected_center.extend(1.0);
    assert!(
        clip.w > 0.0,
        "reflected cube center should be in front of camera"
    );
    let ndc = clip.truncate() / clip.w;
    let expected_x = (ndc.x * 0.5 + 0.5) * (width as f64);
    let expected_y = (0.5 - ndc.y * 0.5) * (height as f64);

    let proj = batch_project(
        &dir,
        "mirror.formora",
        json!([
            {"operation": "material.create", "input": {"id": "mirror", "model": "layered"}},
            {"operation": "material.set_graph", "input": {
                "id": "mirror",
                "nodes": {
                    "c": {"type": "constant", "params": {"value": [1.0, 1.0, 1.0]}},
                    "m": {"type": "constant", "params": {"value": 1.0}},
                    "r": {"type": "constant", "params": {"value": 0.0}}
                },
                "outputs": {"base_color": "c", "metallic": "m", "roughness": "r"}
            }},
            {"operation": "material.create", "input": {"id": "red_cube", "model": "layered"}},
            {"operation": "material.set_graph", "input": {
                "id": "red_cube",
                "nodes": {
                    "c": {"type": "constant", "params": {"value": [1.0, 0.0, 0.0]}},
                    "e": {"type": "constant", "params": {"value": [2.0, 0.0, 0.0]}},
                    "ior": {"type": "constant", "params": {"value": 1.0}},
                    "r": {"type": "constant", "params": {"value": 0.9}}
                },
                "outputs": {"base_color": "c", "emission": "e", "ior": "ior", "roughness": "r"}
            }},
            {"operation": "scene.create", "input": {
                "id": "mirror_floor",
                "kind": "plane",
                "size": [10.0, 10.0],
                "translation": [0.0, 0.0, 0.0],
                "material": "mirror"
            }},
            {"operation": "scene.create", "input": {
                "id": "red_box",
                "kind": "cube",
                "size": [0.8, 0.8, 0.8],
                "translation": [cube_center.x, cube_center.y, cube_center.z],
                "material": "red_cube"
            }},
            {"operation": "scene.create", "input": {
                "id": "cam",
                "kind": "camera",
                "translation": [cam_pos.x, cam_pos.y, cam_pos.z],
                "rotation": [cam_quat.x, cam_quat.y, cam_quat.z, cam_quat.w],
                "vertical_fov_degrees": fov_deg,
                "near": 0.1,
                "far": 50.0
            }}
        ]),
    );

    let (code, res) = render_settings(
        &proj,
        json!({
            "reflections": {
                "enabled": true,
                "max_steps": 128,
                "max_distance": 30.0,
                "thickness": 0.25,
                "max_roughness": 0.8
            }
        }),
    );
    assert_eq!(code, 0, "render.settings reflections failed: {res}");

    // Render object_id pass to isolate mirror pixels strictly.
    let id_path = dir.path().join("ids.png");
    let (code, id_res) = render_image_json(
        &proj,
        json!({
            "output": id_path.to_string_lossy(),
            "view": "camera:cam",
            "passes": ["object_id"],
            "width": width,
            "height": height,
            "engine": "cpu",
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "object_id render failed: {id_res}");
    let id_map: BTreeMap<String, String> =
        serde_json::from_value(id_res["result"]["object_ids"].clone()).expect("object_ids map");
    let mirror_hex = id_map
        .iter()
        .find(|(_, name)| name.as_str() == "mirror_floor")
        .map(|(hex, _)| hex.clone())
        .expect("mirror_floor in object_ids");
    let mirror_rgb = [
        u8::from_str_radix(&mirror_hex[1..3], 16).unwrap(),
        u8::from_str_radix(&mirror_hex[3..5], 16).unwrap(),
        u8::from_str_radix(&mirror_hex[5..7], 16).unwrap(),
    ];

    let color_path = dir.path().join("mirror.exr");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": color_path.to_string_lossy(),
            "view": "camera:cam",
            "width": width,
            "height": height,
            "engine": "cpu",
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "mirror render failed: {res}");

    let (_, _, id_pixels) = read_png_rgba8(&id_path);
    let (_, _, color_pixels) = read_exr_rgba(&color_path);

    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut count = 0usize;
    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) as usize;
            let ip = id_pixels[idx];
            if [ip[0], ip[1], ip[2]] == mirror_rgb {
                let cp = color_pixels[idx];
                if cp[0] > 0.5 && cp[1] < 0.2 && cp[2] < 0.2 {
                    sum_x += (x as f64) + 0.5;
                    sum_y += (y as f64) + 0.5;
                    count += 1;
                }
            }
        }
    }
    assert!(
        count >= 10,
        "expected reflected red cube pixels in mirror, found {count} (expected center=({expected_x:.2}, {expected_y:.2}))"
    );
    let cx = sum_x / (count as f64);
    let cy = sum_y / (count as f64);
    let err = ((cx - expected_x).powi(2) + (cy - expected_y).powi(2)).sqrt();
    assert!(
        err <= 2.0,
        "reflected centroid ({cx:.2}, {cy:.2}) differs from analytical ({expected_x:.2}, {expected_y:.2}) by {err:.2} px (limit 2.0 px, pixels={count})"
    );
}

#[test]
fn acceptance_4_toggling_gi_ssr_fog_off_is_byte_identical() {
    let dir = TempDir::new("toggle-identical");
    let proj = batch_project(&dir, "room.formora", build_cornell_box_ops());

    let base_png = dir.path().join("base.png");
    let base_exr = dir.path().join("base.exr");
    let (code, _) = render_image_json(
        &proj,
        json!({"output": base_png.to_string_lossy(), "view": "camera:cam", "width": 32, "height": 32, "engine": "cpu", "overwrite": true}),
    );
    assert_eq!(code, 0);
    let (code, _) = render_image_json(
        &proj,
        json!({"output": base_exr.to_string_lossy(), "view": "camera:cam", "width": 32, "height": 32, "engine": "cpu", "overwrite": true}),
    );
    assert_eq!(code, 0);
    let base_png_bytes = std::fs::read(&base_png).unwrap();
    let base_exr_bytes = std::fs::read(&base_exr).unwrap();

    // Enable all three effects and verify output changes.
    let (code, res) = render_settings(
        &proj,
        json!({
            "gi": {"enabled": true, "rays_per_probe": 64, "grid_dims": [3, 3, 3]},
            "reflections": {"enabled": true, "max_steps": 32},
            "fog": {"enabled": true, "density": 0.1, "albedo": [0.2, 0.2, 0.2]}
        }),
    );
    assert_eq!(code, 0, "enable all failed: {res}");
    let on_png = dir.path().join("on.png");
    let (code, _) = render_image_json(
        &proj,
        json!({"output": on_png.to_string_lossy(), "view": "camera:cam", "width": 32, "height": 32, "engine": "cpu", "overwrite": true}),
    );
    assert_eq!(code, 0);
    assert_ne!(
        std::fs::read(&on_png).unwrap(),
        base_png_bytes,
        "enabling GI/SSR/fog should change the image"
    );

    // Disable each one individually.
    let (code, res) = render_settings(&proj, json!({"gi": {"enabled": false}}));
    assert_eq!(code, 0, "disable gi failed: {res}");
    let (code, res) = render_settings(&proj, json!({"reflections": {"enabled": false}}));
    assert_eq!(code, 0, "disable reflections failed: {res}");
    let (code, res) = render_settings(&proj, json!({"fog": {"enabled": false}}));
    assert_eq!(code, 0, "disable fog failed: {res}");

    let off_png = dir.path().join("off.png");
    let off_exr = dir.path().join("off.exr");
    let (code, _) = render_image_json(
        &proj,
        json!({"output": off_png.to_string_lossy(), "view": "camera:cam", "width": 32, "height": 32, "engine": "cpu", "overwrite": true}),
    );
    assert_eq!(code, 0);
    let (code, _) = render_image_json(
        &proj,
        json!({"output": off_exr.to_string_lossy(), "view": "camera:cam", "width": 32, "height": 32, "engine": "cpu", "overwrite": true}),
    );
    assert_eq!(code, 0);

    assert_eq!(
        std::fs::read(&off_png).unwrap(),
        base_png_bytes,
        "PNG after toggling GI/SSR/fog ON then OFF must be byte-identical"
    );
    assert_eq!(
        std::fs::read(&off_exr).unwrap(),
        base_exr_bytes,
        "EXR after toggling GI/SSR/fog ON then OFF must be byte-identical"
    );
}

#[test]
fn gi_validation_and_probe_limit_errors() {
    let dir = TempDir::new("gi-errors");
    let proj = dir.path().join("err.formora");
    let proj_s = proj.to_string_lossy().to_string();
    let (code, init) = run_cli(&["project", "init", "--project", &proj_s], b"");
    assert_eq!(code, 0, "project init failed: {init}");

    // Probe limit exceeded (33 * 32 * 32 = 33792 > 32768).
    let (code, res) = render_settings(
        &proj,
        json!({"gi": {"enabled": true, "grid_dims": [33, 32, 32]}}),
    );
    assert_eq!(code, 1, "expected exit 1: {res}");
    assert_eq!(res["error"]["code"], "render.probe_limit", "{res}");

    // Overflow guard (100000 * 100000 * 1).
    let (code, res) = render_settings(
        &proj,
        json!({"gi": {"enabled": true, "grid_dims": [100000, 100000, 1]}}),
    );
    assert_eq!(code, 1, "expected exit 1: {res}");
    assert_eq!(res["error"]["code"], "render.probe_limit", "{res}");

    // Invalid values return render.invalid_setting.
    for bad in [
        json!({"fog": {"enabled": true, "density": -0.1}}),
        json!({"fog": {"enabled": true, "anisotropy": 0.95}}),
        json!({"fog": {"enabled": true, "anisotropy": -0.95}}),
        json!({"fog": {"enabled": true, "albedo": [1.5, 0.0, 0.0]}}),
        json!({"fog": {"enabled": true, "max_distance": 0.0}}),
        json!({"fog": {"enabled": true, "froxel_dims": [0, 8, 8]}}),
        json!({"gi": {"enabled": true, "rays_per_probe": 0}}),
        json!({"gi": {"enabled": true, "grid_dims": [0, 2, 2]}}),
        json!({"gi": {"enabled": true, "bounce_weight": 1.2}}),
        json!({"reflections": {"enabled": true, "max_steps": 0}}),
        json!({"reflections": {"enabled": true, "max_distance": -1.0}}),
        json!({"reflections": {"enabled": true, "thickness": 0.0}}),
        json!({"reflections": {"enabled": true, "max_roughness": 1.5}}),
    ] {
        let (code, res) = render_settings(&proj, bad.clone());
        assert_eq!(code, 1, "expected exit 1 for {bad}: {res}");
        assert_eq!(
            res["error"]["code"], "render.invalid_setting",
            "for {bad}: {res}"
        );
    }

    // Exact probe limit (32 * 32 * 32 = 32768) succeeds.
    let (code, res) = render_settings(
        &proj,
        json!({"gi": {"enabled": true, "grid_dims": [32, 32, 32]}}),
    );
    assert_eq!(code, 0, "exact 32768 probes should succeed: {res}");
}

#[test]
fn regression_default_auto_engine_applies_gi_ssr_fog_on_png() {
    let dir = TempDir::new("auto-engine-png");
    let proj = batch_project(
        &dir,
        "fog_auto.formora",
        json!([
            {"operation": "material.create", "input": {"id": "white", "model": "layered"}},
            {"operation": "material.set_graph", "input": {
                "id": "white",
                "nodes": {
                    "c": {"type": "constant", "params": {"value": [0.8, 0.8, 0.8]}},
                    "ior": {"type": "constant", "params": {"value": 1.0}}
                },
                "outputs": {"base_color": "c", "ior": "ior"}
            }},
            {"operation": "scene.create", "input": {
                "id": "panel",
                "kind": "plane",
                "size": [4.0, 4.0],
                "translation": [0.0, 10.0, 0.0],
                "rotation_euler_degrees": [90.0, 0.0, 0.0],
                "material": "white"
            }},
            {"operation": "light.add", "input": {
                "id": "sun",
                "type": "directional",
                "irradiance": std::f64::consts::PI,
                "direction": [0.0, 1.0, 0.0]
            }},
            {"operation": "scene.create", "input": {
                "id": "cam",
                "kind": "camera",
                "translation": [0.0, 0.0, 0.0],
                "rotation_euler_degrees": [90.0, 0.0, 0.0],
                "vertical_fov_degrees": 45.0,
                "near": 0.1,
                "far": 100.0
            }}
        ]),
    );

    // Omit `engine` so default `auto` runs on both CPU-only and GPU (`--features preview`) builds.
    let base_png = dir.path().join("base.png");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": base_png.to_string_lossy(),
            "view": "camera:cam",
            "width": 32,
            "height": 32,
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "base auto render failed: {res}");
    let base_bytes = std::fs::read(&base_png).unwrap();

    let (code, res) = render_settings(
        &proj,
        json!({
            "fog": {
                "enabled": true,
                "density": 0.15,
                "height_falloff": 0.0,
                "albedo": [0.0, 0.0, 0.0],
                "anisotropy": 0.0,
                "max_distance": 50.0
            }
        }),
    );
    assert_eq!(code, 0, "enable fog failed: {res}");

    let fog_png = dir.path().join("fog.png");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": fog_png.to_string_lossy(),
            "view": "camera:cam",
            "width": 32,
            "height": 32,
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "fog auto render failed: {res}");
    assert_eq!(
        res["result"]["engine"], "cpu",
        "auto engine with active fog must route to cpu GI/fog pipeline: {res}"
    );
    let fog_bytes = std::fs::read(&fog_png).unwrap();
    assert_ne!(
        fog_bytes, base_bytes,
        "default auto engine PNG must reflect enabled volumetric fog"
    );
    let (_, _, base_px) = read_png_rgba8(&base_png);
    let (_, _, fog_px) = read_png_rgba8(&fog_png);
    let center = 16 * 32 + 16;
    assert!(
        fog_px[center][0] < base_px[center][0],
        "fog must darken center emissive pixel (base={}, fog={})",
        base_px[center][0],
        fog_px[center][0]
    );

    // Turning fog off restores byte-identical default auto PNG output.
    let (code, res) = render_settings(&proj, json!({"fog": {"enabled": false}}));
    assert_eq!(code, 0, "disable fog failed: {res}");
    let off_png = dir.path().join("off.png");
    let (code, res) = render_image_json(
        &proj,
        json!({
            "output": off_png.to_string_lossy(),
            "view": "camera:cam",
            "width": 32,
            "height": 32,
            "overwrite": true
        }),
    );
    assert_eq!(code, 0, "off auto render failed: {res}");
    assert_eq!(
        std::fs::read(&off_png).unwrap(),
        base_bytes,
        "disabling fog on default auto engine must produce byte-identical PNG"
    );
}
