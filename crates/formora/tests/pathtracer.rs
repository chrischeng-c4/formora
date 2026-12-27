//! Integration tests for issue #152 (`0.3-06`: deterministic CPU path tracer & denoiser).
//!
//! Covers all 7 acceptance criteria from #152 plus validation, error codes, and CLI behavior.
use serde_json::{Value, json};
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
            "formora-pt-test-{}-{}-{id}",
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

    let w = (data_window.2 - data_window.0 + 1) as usize;
    let h = (data_window.3 - data_window.1 + 1) as usize;
    let mut offsets = Vec::with_capacity(h);
    for i in 0..h {
        let o = pos + i * 8;
        offsets.push(u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap()) as usize);
    }
    let mut pixels = vec![[0.0f32, 0.0, 0.0, 1.0]; w * h];
    for off in offsets {
        let y = i32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
        let row = (y - data_window.1) as usize;
        let mut cur = off + 8;
        for (cname, ptype) in &channels {
            let dst = match cname.as_str() {
                "R" => Some(0usize),
                "G" => Some(1usize),
                "B" => Some(2usize),
                "A" => Some(3usize),
                _ => None,
            };
            assert_eq!(*ptype, 2, "expected FLOAT channel");
            if let Some(ch) = dst {
                for x in 0..w {
                    let v =
                        f32::from_le_bytes(bytes[cur + x * 4..cur + x * 4 + 4].try_into().unwrap());
                    pixels[row * w + x][ch] = v;
                }
            }
            cur += w * 4;
        }
    }
    (w as u32, h as u32, pixels)
}

fn rmse_rgb(a: &[[f32; 4]], b: &[[f32; 4]]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mut sum = 0.0_f64;
    for (pa, pb) in a.iter().zip(b.iter()) {
        for c in 0..3 {
            let d = f64::from(pa[c]) - f64::from(pb[c]);
            sum += d * d;
        }
    }
    (sum / (a.len() * 3) as f64).sqrt()
}

fn mean_luminance(px: &[[f32; 4]]) -> f64 {
    let mut sum = 0.0_f64;
    for p in px {
        sum += 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]);
    }
    sum / px.len() as f64
}

fn build_cornell_box_ops(with_box: bool) -> Value {
    // Cornell box interior: x in [-1, 1], y in [-1, 1], z in [0, 2] (Z up).
    // Open front at y = -1 where camera sits looking along +Y.
    let mut ops = vec![
        json!({"operation": "material.create", "input": {"id": "white", "model": "layered"}}),
        json!({"operation": "material.set_graph", "input": {
            "id": "white",
            "nodes": {
                "c": {"type": "constant", "params": {"value": [0.75, 0.75, 0.75]}},
                "ior": {"type": "constant", "params": {"value": 1.0}},
                "r": {"type": "constant", "params": {"value": 1.0}}
            },
            "outputs": {"base_color": "c", "ior": "ior", "roughness": "r"}
        }}),
        json!({"operation": "material.create", "input": {"id": "red", "model": "layered"}}),
        json!({"operation": "material.set_graph", "input": {
            "id": "red",
            "nodes": {
                "c": {"type": "constant", "params": {"value": [0.65, 0.06, 0.06]}},
                "ior": {"type": "constant", "params": {"value": 1.0}},
                "r": {"type": "constant", "params": {"value": 1.0}}
            },
            "outputs": {"base_color": "c", "ior": "ior", "roughness": "r"}
        }}),
        json!({"operation": "material.create", "input": {"id": "green", "model": "layered"}}),
        json!({"operation": "material.set_graph", "input": {
            "id": "green",
            "nodes": {
                "c": {"type": "constant", "params": {"value": [0.12, 0.55, 0.15]}},
                "ior": {"type": "constant", "params": {"value": 1.0}},
                "r": {"type": "constant", "params": {"value": 1.0}}
            },
            "outputs": {"base_color": "c", "ior": "ior", "roughness": "r"}
        }}),
        // Floor plane (center 0, 0, 0, normal +Z)
        json!({"operation": "scene.create", "input": {"id": "floor", "kind": "plane", "size": [2.0, 2.0], "material": "white"}}),
        // Ceiling plane (center 0, 0, 2, normal -Z)
        json!({"operation": "scene.create", "input": {"id": "ceiling", "kind": "plane", "size": [2.0, 2.0], "translation": [0.0, 0.0, 2.0], "rotation_euler_degrees": [180.0, 0.0, 0.0], "material": "white"}}),
        // Back wall (y = 1, normal -Y)
        json!({"operation": "scene.create", "input": {"id": "back", "kind": "plane", "size": [2.0, 2.0], "translation": [0.0, 1.0, 1.0], "rotation_euler_degrees": [90.0, 0.0, 0.0], "material": "white"}}),
        // Left wall (x = -1, normal +X, red)
        json!({"operation": "scene.create", "input": {"id": "left", "kind": "plane", "size": [2.0, 2.0], "translation": [-1.0, 0.0, 1.0], "rotation_euler_degrees": [0.0, 90.0, 0.0], "material": "red"}}),
        // Right wall (x = +1, normal -X, green)
        json!({"operation": "scene.create", "input": {"id": "right", "kind": "plane", "size": [2.0, 2.0], "translation": [1.0, 0.0, 1.0], "rotation_euler_degrees": [0.0, -90.0, 0.0], "material": "green"}}),
        // Downward-facing area light just beneath ceiling: cannot hit ceiling directly!
        json!({"operation": "light.add", "input": {
            "id": "ceil_light",
            "type": "area",
            "shape": "rect",
            "width": 0.6,
            "height": 0.6,
            "power": 30.0,
            "position": [0.0, 0.0, 1.98],
            "direction": [0.0, 0.0, -1.0]
        }}),
        // Camera looking along +Y into the box.
        json!({"operation": "scene.create", "input": {
            "id": "cam",
            "kind": "camera",
            "translation": [0.0, -2.9, 1.0],
            "rotation_euler_degrees": [90.0, 0.0, 0.0],
            "vertical_fov_degrees": 50.0,
            "near": 0.1,
            "far": 20.0
        }}),
    ];
    if with_box {
        ops.push(json!({"operation": "scene.create", "input": {"id": "tall", "kind": "cube", "size": [0.55, 0.55, 1.1], "translation": [-0.32, 0.25, 0.55], "rotation_euler_degrees": [0.0, 0.0, 18.0], "material": "white"}}));
        ops.push(json!({"operation": "scene.create", "input": {"id": "short", "kind": "cube", "size": [0.5, 0.5, 0.55], "translation": [0.38, -0.15, 0.275], "rotation_euler_degrees": [0.0, 0.0, -16.0], "material": "white"}}));
    }
    Value::Array(ops)
}

#[test]
fn acceptance_1_white_furnace_sphere_in_uniform_environment() {
    let dir = TempDir::new("furnace");
    let proj = batch_project(
        &dir,
        "furnace.formora",
        json!([
            {"operation": "mesh.primitive_uv_sphere", "input": {"mesh": "sphere_mesh", "radius": 1.0, "segments": 32, "rings": 16}},
            {"operation": "scene.delete", "input": {"id": "sphere_mesh"}},
            {"operation": "material.create", "input": {"id": "furnace_mat", "model": "layered"}},
            {"operation": "material.set_graph", "input": {
                "id": "furnace_mat",
                "nodes": {
                    "c": {"type": "constant", "params": {"value": [1.0, 1.0, 1.0]}},
                    "r": {"type": "constant", "params": {"value": 0.5}},
                    "m": {"type": "constant", "params": {"value": 0.0}}
                },
                "outputs": {"base_color": "c", "roughness": "r", "metallic": "m"}
            }},
            {"operation": "scene.create", "input": {"id": "ball", "kind": "mesh", "mesh": "sphere_mesh", "material": "furnace_mat"}},
            {"operation": "environment.set", "input": {"color": [1.0, 1.0, 1.0], "strength": 1.0}}
        ]),
    );
    let out = dir.path().join("furnace.exr");
    let (code, res) = run_cli(
        &[
            "ops",
            "run",
            "render.image",
            "--project",
            proj.to_str().unwrap(),
            "--input",
            &json!({
                "output": out,
                "width": 32,
                "height": 32,
                "view": "front",
                "engine": "path",
                "spp": 64,
                "seed": 42,
                "max_bounces": 4,
                "threads": 4
            })
            .to_string(),
        ],
        b"",
    );
    assert_eq!(code, 0, "furnace render failed: {res}");
    let (_, _, px) = read_exr_rgba(&out);
    let mean = mean_luminance(&px);
    assert!(
        (0.98..=1.02).contains(&mean),
        "white furnace mean radiance {mean} not in 1.00 +- 0.02"
    );
}

#[test]
fn acceptance_2_point_and_directional_lights_match_analytical_radiance() {
    let dir = TempDir::new("lights");
    // Point light: P = 100 W, d = 2 m directly above plane (z = 0), albedo = 0.8 -> 5 / pi^2.
    let expected_point = 5.0 / (std::f64::consts::PI * std::f64::consts::PI);
    let proj_pt = batch_project(
        &dir,
        "point.formora",
        json!([
            {"operation": "material.create", "input": {"id": "m", "model": "layered"}},
            {"operation": "material.set_graph", "input": {
                "id": "m",
                "nodes": {
                    "c": {"type": "constant", "params": {"value": [0.8, 0.8, 0.8]}},
                    "ior": {"type": "constant", "params": {"value": 1.0}},
                    "r": {"type": "constant", "params": {"value": 1.0}}
                },
                "outputs": {"base_color": "c", "ior": "ior", "roughness": "r"}
            }},
            {"operation": "scene.create", "input": {"id": "floor", "kind": "plane", "size": [10.0, 10.0], "material": "m"}},
            {"operation": "light.add", "input": {"id": "p", "type": "point", "power": 100.0, "position": [0.0, 0.0, 2.0]}},
            {"operation": "scene.create", "input": {
                "id": "cam",
                "kind": "camera",
                "translation": [0.0, 0.0, 4.0],
                "vertical_fov_degrees": 10.0,
                "near": 0.1,
                "far": 20.0
            }}
        ]),
    );
    let out_pt = dir.path().join("point.exr");
    let (code, res) = run_cli(
        &[
            "ops",
            "run",
            "render.image",
            "--project",
            proj_pt.to_str().unwrap(),
            "--input",
            &json!({
                "output": out_pt,
                "width": 16,
                "height": 16,
                "view": "camera:cam",
                "engine": "path",
                "spp": 1024,
                "seed": 1,
                "max_bounces": 0
            })
            .to_string(),
        ],
        b"",
    );
    assert_eq!(code, 0, "point light render failed: {res}");
    let (_, _, px) = read_exr_rgba(&out_pt);
    let center = px[8 * 16 + 8];
    let rel_pt = ((f64::from(center[0]) - expected_point).abs()) / expected_point;
    assert!(
        rel_pt <= 0.01,
        "point light center radiance {} vs expected {expected_point} (rel err {rel_pt})",
        center[0]
    );

    // Directional light: irradiance = pi, albedo = 0.5 -> 0.5 at 0°, 0.25 at 60°.
    for (angle_deg, expected) in [(0.0_f64, 0.5_f64), (60.0_f64, 0.25_f64)] {
        let rad = angle_deg.to_radians();
        let proj_d = batch_project(
            &dir,
            &format!("dir_{angle_deg}.formora"),
            json!([
                {"operation": "material.create", "input": {"id": "m", "model": "layered"}},
                {"operation": "material.set_graph", "input": {
                    "id": "m",
                    "nodes": {
                        "c": {"type": "constant", "params": {"value": [0.5, 0.5, 0.5]}},
                        "ior": {"type": "constant", "params": {"value": 1.0}},
                        "r": {"type": "constant", "params": {"value": 1.0}}
                    },
                    "outputs": {"base_color": "c", "ior": "ior", "roughness": "r"}
                }},
                {"operation": "scene.create", "input": {"id": "floor", "kind": "plane", "size": [10.0, 10.0], "material": "m"}},
                {"operation": "light.add", "input": {
                    "id": "sun",
                    "type": "directional",
                    "irradiance": std::f64::consts::PI,
                    "direction": [rad.sin(), 0.0, -rad.cos()]
                }},
                {"operation": "scene.create", "input": {
                    "id": "cam",
                    "kind": "camera",
                    "translation": [0.0, 0.0, 4.0],
                    "vertical_fov_degrees": 20.0,
                    "near": 0.1,
                    "far": 20.0
                }}
            ]),
        );
        let out_d = dir.path().join(format!("dir_{angle_deg}.exr"));
        let (code, res) = run_cli(
            &[
                "ops",
                "run",
                "render.image",
                "--project",
                proj_d.to_str().unwrap(),
                "--input",
                &json!({
                    "output": out_d,
                    "width": 16,
                    "height": 16,
                    "view": "camera:cam",
                    "engine": "path",
                    "spp": 1024,
                    "seed": 7,
                    "max_bounces": 0
                })
                .to_string(),
            ],
            b"",
        );
        assert_eq!(code, 0, "directional render failed: {res}");
        let (_, _, px) = read_exr_rgba(&out_d);
        let mean = mean_luminance(&px);
        let rel = (mean - expected).abs() / expected;
        assert!(
            rel <= 0.01,
            "directional angle {angle_deg}°: mean {mean} vs expected {expected} (rel err {rel})"
        );
    }
}

#[test]
fn acceptance_3_threads_1_and_8_are_bit_identical() {
    let dir = TempDir::new("determinism");
    let proj = batch_project(&dir, "cornell.formora", build_cornell_box_ops(true));
    let out1 = dir.path().join("t1.exr");
    let out8 = dir.path().join("t8.exr");
    for (out, threads) in [(&out1, 1), (&out8, 8)] {
        let (code, res) = run_cli(
            &[
                "ops",
                "run",
                "render.image",
                "--project",
                proj.to_str().unwrap(),
                "--input",
                &json!({
                    "output": out,
                    "width": 32,
                    "height": 32,
                    "view": "camera:cam",
                    "engine": "path",
                    "spp": 16,
                    "seed": 12345,
                    "max_bounces": 4,
                    "threads": threads
                })
                .to_string(),
            ],
            b"",
        );
        assert_eq!(code, 0, "render with {threads} threads failed: {res}");
    }
    let b1 = std::fs::read(&out1).unwrap();
    let b8 = std::fs::read(&out8).unwrap();
    assert_eq!(
        b1, b8,
        "EXR bytes differ between --threads 1 and --threads 8"
    );
}

#[test]
fn acceptance_4_and_5_cornell_box_convergence_and_denoise() {
    let dir = TempDir::new("cornell");
    let proj = batch_project(&dir, "cornell.formora", build_cornell_box_ops(true));
    let render = |name: &str, size: u32, spp: u32, seed: u64| -> PathBuf {
        let out = dir.path().join(name);
        let (code, res) = run_cli(
            &[
                "ops",
                "run",
                "render.image",
                "--project",
                proj.to_str().unwrap(),
                "--input",
                &json!({
                    "output": out,
                    "width": size,
                    "height": size,
                    "view": "camera:cam",
                    "engine": "path",
                    "spp": spp,
                    "seed": seed,
                    "max_bounces": 4,
                    "threads": 8
                })
                .to_string(),
            ],
            b"",
        );
        assert_eq!(code, 0, "render {name} failed: {res}");
        out
    };

    // Criterion 4: RMSE(1024) / RMSE(64) in 0.20..=0.32 against 16384 spp reference.
    let ref_path = render("ref_16384.exr", 16, 16384, 99);
    let r64_path = render("spp_64.exr", 16, 64, 1);
    let r1024_path = render("spp_1024.exr", 16, 1024, 1);
    let (_, _, ref_px) = read_exr_rgba(&ref_path);
    let (_, _, p64) = read_exr_rgba(&r64_path);
    let (_, _, p1024) = read_exr_rgba(&r1024_path);
    let rmse64 = rmse_rgb(&p64, &ref_px);
    let rmse1024 = rmse_rgb(&p1024, &ref_px);
    let ratio = rmse1024 / rmse64;
    assert!(
        (0.20..=0.32).contains(&ratio),
        "RMSE ratio {ratio} (rmse1024={rmse1024}, rmse64={rmse64}) outside 0.20..=0.32"
    );

    // Criterion 5: image.denoise on 64x64 16 spp halves RMSE and preserves mean luminance within 2%.
    let d_ref_path = render("denoise_ref_1024.exr", 64, 1024, 99);
    let d_noisy_path = render("denoise_16.exr", 64, 16, 3);
    let denoised_path = dir.path().join("denoise_16_clean.exr");
    let (code, res) = run_cli(
        &[
            "ops",
            "run",
            "image.denoise",
            "--input",
            &json!({
                "file": d_noisy_path,
                "output": denoised_path
            })
            .to_string(),
        ],
        b"",
    );
    assert_eq!(code, 0, "image.denoise failed: {res}");
    assert_eq!(res["result"]["used_albedo_guide"], true);
    assert_eq!(res["result"]["used_normal_guide"], true);
    let (_, _, d_ref_px) = read_exr_rgba(&d_ref_path);
    let (_, _, d_noisy_px) = read_exr_rgba(&d_noisy_path);
    let (_, _, clean_px) = read_exr_rgba(&denoised_path);
    let noisy_rmse = rmse_rgb(&d_noisy_px, &d_ref_px);
    let clean_rmse = rmse_rgb(&clean_px, &d_ref_px);
    assert!(
        clean_rmse <= 0.5 * noisy_rmse,
        "denoised RMSE {clean_rmse} is not <= 0.5 * noisy RMSE ({noisy_rmse})"
    );
    let lum_before = mean_luminance(&d_noisy_px);
    let lum_after = mean_luminance(&clean_px);
    let lum_rel = (lum_after - lum_before).abs() / lum_before;
    assert!(
        lum_rel <= 0.02,
        "denoiser changed mean luminance by {:.2}% (> 2%): {lum_before} -> {lum_after}",
        lum_rel * 100.0
    );
}

#[test]
fn acceptance_7_max_bounces_zero_ceiling_is_black() {
    let dir = TempDir::new("bounces0");
    let proj = batch_project(&dir, "cornell.formora", build_cornell_box_ops(false));
    let out = dir.path().join("bounces0.exr");
    let (code, res) = run_cli(
        &[
            "ops",
            "run",
            "render.image",
            "--project",
            proj.to_str().unwrap(),
            "--input",
            &json!({
                "output": out,
                "width": 32,
                "height": 32,
                "view": "camera:cam",
                "engine": "path",
                "spp": 16,
                "seed": 0,
                "max_bounces": 0,
                "threads": 2
            })
            .to_string(),
        ],
        b"",
    );
    assert_eq!(code, 0, "max_bounces=0 render failed: {res}");
    let (_, _, px) = read_exr_rgba(&out);
    // Top center row (y = 2, x = 16) looks directly at the ceiling above the downward-facing area light.
    let ceiling_px = px[2 * 32 + 16];
    assert_eq!(
        [ceiling_px[0], ceiling_px[1], ceiling_px[2]],
        [0.0, 0.0, 0.0],
        "expected ceiling pixel at max_bounces=0 to be 0.0, got {ceiling_px:?}"
    );
    // Meanwhile the floor (y = 29, x = 16) receives direct light and is strictly > 0.
    let floor_px = px[29 * 32 + 16];
    assert!(
        floor_px[0] > 0.05 && floor_px[1] > 0.05 && floor_px[2] > 0.05,
        "expected directly lit floor pixel > 0.05, got {floor_px:?}"
    );
}

#[test]
fn invalid_settings_and_time_limit_write_no_output() {
    let dir = TempDir::new("errors");
    let proj = batch_project(
        &dir,
        "box.formora",
        json!([{"operation": "scene.create", "input": {"id": "b", "kind": "cube"}}]),
    );
    let bad_cases = [
        json!({"output": dir.path().join("x.exr"), "engine": "path", "spp": 0}),
        json!({"output": dir.path().join("x.exr"), "engine": "path", "spp": 65537}),
        json!({"output": dir.path().join("x.exr"), "engine": "path", "max_bounces": 65}),
        json!({"output": dir.path().join("x.exr"), "engine": "path", "clamp_indirect": -1.0}),
        json!({"output": dir.path().join("x.exr"), "engine": "path", "time_limit": 0.0}),
    ];
    for case in bad_cases {
        let (code, res) = run_cli(
            &[
                "ops",
                "run",
                "render.image",
                "--project",
                proj.to_str().unwrap(),
                "--input",
                &case.to_string(),
            ],
            b"",
        );
        assert_eq!(code, 1, "expected exit 1 for {case}: {res}");
        assert_eq!(res["error"]["code"], "render.invalid_setting", "res={res}");
        assert!(!dir.path().join("x.exr").exists());
    }

    let timeout_out = dir.path().join("partial.exr");
    let (code, res) = run_cli(
        &[
            "ops",
            "run",
            "render.image",
            "--project",
            proj.to_str().unwrap(),
            "--input",
            &json!({
                "output": timeout_out,
                "width": 64,
                "height": 64,
                "engine": "path",
                "spp": 65536,
                "time_limit": 0.000001
            })
            .to_string(),
        ],
        b"",
    );
    assert_eq!(code, 1, "expected timeout exit 1: {res}");
    assert_eq!(res["error"]["code"], "render.time_limit", "res={res}");
    assert!(!timeout_out.exists(), "partial output must not be written");
}
