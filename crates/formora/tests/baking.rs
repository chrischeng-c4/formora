use formora_render::exr_io::decode_exr;
use serde_json::{Value, json};
use std::f64::consts::PI;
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
        let path = std::env::temp_dir().join(format!("formora-bake-{pid}-{id}-{label}"));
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

fn run_op(project: &Path, op: &str, input: Value) -> (i32, Value) {
    use std::io::Write;
    use std::process::Stdio;
    let s = input.to_string();
    let mut child = Command::new(bin())
        .args([
            "ops",
            "run",
            op,
            "--project",
            project.to_str().unwrap(),
            "--input",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn formora binary");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(s.as_bytes())
        .expect("write input json to stdin");
    let output = child.wait_with_output().expect("wait for formora binary");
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
    project
}

fn read_asset_bytes(project: &Path, sha256: &str) -> Vec<u8> {
    let p = project.join("assets").join(sha256);
    fs::read(&p).unwrap_or_else(|e| panic!("read asset {p:?}: {e}"))
}

fn decode_png_rgba8(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("png info");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("png buf size")];
    let info = reader.next_frame(&mut buf).expect("png frame");
    assert_eq!(info.color_type, png::ColorType::Rgba);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

#[allow(clippy::too_many_arguments)]
fn add_mesh_entity(
    project: &Path,
    entity_id: &str,
    mesh_id: &str,
    vertices: Vec<[f64; 3]>,
    faces: Vec<Vec<usize>>,
    uvs: Option<Vec<[f64; 2]>>,
    uv_layer: &str,
    translation: [f64; 3],
) {
    let mesh_input = json!({
        "mesh": mesh_id,
        "positions": vertices,
        "faces": faces,
    });
    let (code, res) = run_op(project, "mesh.create", mesh_input);
    assert_eq!(code, 0, "mesh.create {mesh_id} failed: {res}");

    if let Some(uv_coords) = uvs {
        // Set corner UV layer directly by projecting or creating custom layer via uv.project
        // Or if custom coords are needed, use a planar mesh helper below.
        let _ = uv_coords;
        let (code, res) = run_op(
            project,
            "uv.project",
            json!({
                "mesh": mesh_id,
                "method": "planar",
                "axis": "z",
                "layer": uv_layer,
            }),
        );
        assert_eq!(code, 0, "uv.project {mesh_id} failed: {res}");
    }

    let (code, res) = run_op(
        project,
        "scene.create",
        json!({
            "id": entity_id,
            "kind": "mesh",
            "mesh": mesh_id,
            "translation": translation,
        }),
    );
    assert_eq!(code, 0, "scene.create {entity_id} failed: {res}");
}

fn build_plane_mesh(
    project: &Path,
    mesh_id: &str,
    entity_id: &str,
    half_size: f64,
    uv_layer: Option<&str>,
) {
    let verts = vec![
        [-half_size, -half_size, 0.0],
        [half_size, -half_size, 0.0],
        [half_size, half_size, 0.0],
        [-half_size, half_size, 0.0],
    ];
    let faces = vec![vec![0, 1, 2, 3]];
    let (code, res) = run_op(
        project,
        "mesh.create",
        json!({
            "mesh": mesh_id,
            "positions": verts,
            "faces": faces,
        }),
    );
    assert_eq!(code, 0, "mesh.create {mesh_id} failed: {res}");
    if let Some(layer) = uv_layer {
        let (code, res) = run_op(
            project,
            "uv.project",
            json!({
                "mesh": mesh_id,
                "method": "planar",
                "axis": "z",
                "layer": layer,
            }),
        );
        assert_eq!(code, 0, "uv.project {mesh_id} failed: {res}");
    }
    let (code, res) = run_op(
        project,
        "scene.create",
        json!({
            "id": entity_id,
            "kind": "mesh",
            "mesh": mesh_id,
        }),
    );
    assert_eq!(code, 0, "scene.create {entity_id} failed: {res}");
}

fn build_hemisphere_mesh(project: &Path, mesh_id: &str, entity_id: &str, radius: f64) {
    let stacks = 24usize;
    let slices = 48usize;
    let mut verts: Vec<[f64; 3]> = Vec::new();
    let mut faces: Vec<Vec<usize>> = Vec::new();

    // Bottom ring (z=0) up to near pole, then pole vertex.
    for s in 0..stacks {
        let phi = (s as f64 / stacks as f64) * (PI * 0.5);
        let z = radius * phi.sin();
        let r = radius * phi.cos();
        for k in 0..slices {
            let theta = (k as f64 / slices as f64) * (2.0 * PI);
            verts.push([r * theta.cos(), r * theta.sin(), z]);
        }
    }
    let pole = verts.len();
    verts.push([0.0, 0.0, radius]);

    for s in 0..stacks {
        for k in 0..slices {
            let k_next = (k + 1) % slices;
            if s + 1 < stacks {
                let a = s * slices + k;
                let b = s * slices + k_next;
                let c = (s + 1) * slices + k_next;
                let d = (s + 1) * slices + k;
                faces.push(vec![a, b, c, d]);
            } else {
                let a = s * slices + k;
                let b = s * slices + k_next;
                faces.push(vec![a, b, pole]);
            }
        }
    }

    let (code, res) = run_op(
        project,
        "mesh.create",
        json!({
            "mesh": mesh_id,
            "positions": verts,
            "faces": faces,
        }),
    );
    assert_eq!(code, 0, "mesh.create hemisphere failed: {res}");
    let (code, res) = run_op(
        project,
        "scene.create",
        json!({
            "id": entity_id,
            "kind": "mesh",
            "mesh": mesh_id,
        }),
    );
    assert_eq!(code, 0, "scene.create hemisphere failed: {res}");
}

fn build_sphere_mesh(project: &Path, mesh_id: &str, entity_id: &str, radius: f64) {
    let stacks = 24usize;
    let slices = 48usize;
    let mut verts: Vec<[f64; 3]> = Vec::new();
    let mut faces: Vec<Vec<usize>> = Vec::new();

    let south = 0usize;
    verts.push([0.0, 0.0, -radius]);
    for s in 1..stacks {
        let phi = -PI * 0.5 + (s as f64 / stacks as f64) * PI;
        let z = radius * phi.sin();
        let r = radius * phi.cos();
        for k in 0..slices {
            let theta = (k as f64 / slices as f64) * (2.0 * PI);
            verts.push([r * theta.cos(), r * theta.sin(), z]);
        }
    }
    let north = verts.len();
    verts.push([0.0, 0.0, radius]);

    for k in 0..slices {
        let kn = (k + 1) % slices;
        faces.push(vec![south, 1 + kn, 1 + k]);
    }
    for s in 0..(stacks - 2) {
        let row0 = 1 + s * slices;
        let row1 = row0 + slices;
        for k in 0..slices {
            let kn = (k + 1) % slices;
            faces.push(vec![row0 + k, row0 + kn, row1 + kn, row1 + k]);
        }
    }
    let last_row = 1 + (stacks - 2) * slices;
    for k in 0..slices {
        let kn = (k + 1) % slices;
        faces.push(vec![last_row + k, last_row + kn, north]);
    }

    let (code, res) = run_op(
        project,
        "mesh.create",
        json!({
            "mesh": mesh_id,
            "positions": verts,
            "faces": faces,
        }),
    );
    assert_eq!(code, 0, "mesh.create sphere failed: {res}");
    let (code, res) = run_op(
        project,
        "uv.project",
        json!({
            "mesh": mesh_id,
            "method": "smart",
            "angle_degrees": 66.0,
            "margin": 0.01,
            "layer": "uv",
        }),
    );
    assert_eq!(code, 0, "uv.project sphere failed: {res}");
    let (code, res) = run_op(
        project,
        "scene.create",
        json!({
            "id": entity_id,
            "kind": "mesh",
            "mesh": mesh_id,
        }),
    );
    assert_eq!(code, 0, "scene.create sphere failed: {res}");
}

#[test]
fn ac1_identical_plane_normal_bake_is_flat_128_128_255() {
    let dir = TempDir::new("ac1");
    let project = init_project(&dir);
    build_plane_mesh(&project, "low_m", "low", 1.0, Some("uv"));
    build_plane_mesh(&project, "high_m", "high", 1.0, None);

    let (code, res) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "low",
            "source": "high",
            "type": "normal",
            "size": 64,
            "cage": 0.05,
            "max_distance": 0.2,
            "margin": 8,
            "output_texture": "low_n",
        }),
    );
    assert_eq!(code, 0, "bake.run normal failed: {res}");
    let sha = res["result"]["sha256"].as_str().expect("sha256");
    let bytes = read_asset_bytes(&project, sha);
    let (w, h, px) = decode_png_rgba8(&bytes);
    assert_eq!((w, h), (64, 64));
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let (r, g, b) = (px[i] as i32, px[i + 1] as i32, px[i + 2] as i32);
            assert!(
                (r - 128).abs() <= 1 && (g - 128).abs() <= 1 && (b - 255).abs() <= 1,
                "texel ({x},{y}) expected (128,128,255)+-1, got ({r},{g},{b})"
            );
        }
    }
}

#[test]
fn ac2_hemisphere_normal_bake_matches_analytical_within_2_deg() {
    let dir = TempDir::new("ac2");
    let project = init_project(&dir);
    // Plane covering [-1, 1] x [-1, 1] so center is (0, 0) -> UV (0.5, 0.5)
    // and horizontal offset +0.25 m is x = 0.25 -> u = (0.25 + 1.0) / 2.0 = 0.625.
    build_plane_mesh(&project, "low_m", "low", 1.0, Some("uv"));
    build_hemisphere_mesh(&project, "hemi_m", "hemi", 0.5);

    let (code, res) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "low",
            "source": "hemi",
            "type": "normal",
            "size": 128,
            "cage": 0.6,
            "max_distance": 1.2,
            "margin": 8,
            "output_texture": "hemi_n",
        }),
    );
    assert_eq!(code, 0, "bake.run hemisphere normal failed: {res}");
    let sha = res["result"]["sha256"].as_str().expect("sha256");
    let bytes = read_asset_bytes(&project, sha);
    let (w, h, px) = decode_png_rgba8(&bytes);
    assert_eq!((w, h), (128, 128));

    let decode_n = |x: u32, y: u32| -> [f64; 3] {
        let i = ((y * w + x) * 4) as usize;
        let nx = (px[i] as f64 / 255.0) * 2.0 - 1.0;
        let ny = (px[i + 1] as f64 / 255.0) * 2.0 - 1.0;
        let nz = (px[i + 2] as f64 / 255.0) * 2.0 - 1.0;
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        [nx / len, ny / len, nz / len]
    };

    // Center texel: u = 0.5, v = 0.5 -> +Z
    let n_center = decode_n(64, 64);
    let dot_c = n_center[2].clamp(-1.0, 1.0);
    let angle_c = dot_c.acos() * 180.0 / PI;
    assert!(
        angle_c <= 2.0,
        "center normal {n_center:?} differs from +Z by {angle_c:.3} deg"
    );

    // Offset +0.25 m along X: x = 0.25 -> u = 0.625, px = 0.625 * 128 = 80
    let n_off = decode_n(80, 64);
    let expected = [0.5_f64, 0.0_f64, (0.75_f64).sqrt()];
    let dot_o =
        (n_off[0] * expected[0] + n_off[1] * expected[1] + n_off[2] * expected[2]).clamp(-1.0, 1.0);
    let angle_o = dot_o.acos() * 180.0 / PI;
    assert!(
        angle_o <= 2.0,
        "offset normal {n_off:?} differs from {expected:?} by {angle_o:.3} deg"
    );
}

#[test]
fn ac3_ao_unoccluded_plane_and_tall_wall_foot() {
    // 1. Unoccluded plane: AO = 1.00 +- 0.01
    let dir = TempDir::new("ac3-open");
    let project = init_project(&dir);
    build_plane_mesh(&project, "floor_m", "floor", 2.0, Some("uv"));

    let (code, res) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "floor",
            "type": "ao",
            "size": 32,
            "max_distance": 500.0,
            "samples": 256,
            "seed": 7,
            "output_texture": "floor_ao",
        }),
    );
    assert_eq!(code, 0, "bake.run ao open failed: {res}");
    let sha = res["result"]["sha256"].as_str().expect("sha256");
    let (w, h, px) = decode_png_rgba8(&read_asset_bytes(&project, sha));
    let mut sum = 0.0;
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            sum += px[i] as f64 / 255.0;
        }
    }
    let mean_open = sum / (w * h) as f64;
    assert!(
        (mean_open - 1.0).abs() <= 0.01,
        "unoccluded plane AO expected 1.00+-0.01, got {mean_open:.4}"
    );

    // 2. Foot of >= 100 m tall & wide vertical wall at y = 0: AO = 0.50 +- 0.03
    let dir2 = TempDir::new("ac3-wall");
    let project2 = init_project(&dir2);
    build_plane_mesh(&project2, "floor_m", "floor", 1.0, Some("uv"));
    // Huge vertical wall along x in [-200, 200], y = 0, z in [0, 200]
    add_mesh_entity(
        &project2,
        "wall",
        "wall_m",
        vec![
            [-200.0, 0.0, 0.0],
            [200.0, 0.0, 0.0],
            [200.0, 0.0, 200.0],
            [-200.0, 0.0, 200.0],
        ],
        vec![vec![0, 1, 2, 3]],
        None,
        "uv",
        [0.0, 0.0, 0.0],
    );

    let (code, res) = run_op(
        &project2,
        "bake.run",
        json!({
            "target": "floor",
            "type": "ao",
            "size": 64,
            "max_distance": 1000.0,
            "samples": 512,
            "seed": 42,
            "output_texture": "wall_ao",
        }),
    );
    assert_eq!(code, 0, "bake.run ao wall failed: {res}");
    let sha = res["result"]["sha256"].as_str().expect("sha256");
    let (w, h, px) = decode_png_rgba8(&read_asset_bytes(&project2, sha));
    // Sample texels right at the foot of the wall on the -Y side (y just below 0 -> v just below 0.5)
    let mut foot_sum = 0.0;
    let mut foot_count = 0usize;
    let row = (h / 2) + 1; // top-down image: row 32 is v=0.5 (y=0), row 33 is y slightly < 0
    for x in (w / 4)..(3 * w / 4) {
        let i = ((row * w + x) * 4) as usize;
        foot_sum += px[i] as f64 / 255.0;
        foot_count += 1;
    }
    let foot_ao = foot_sum / foot_count as f64;
    assert!(
        (foot_ao - 0.5).abs() <= 0.03,
        "wall foot AO expected 0.50+-0.03, got {foot_ao:.4}"
    );
}

#[test]
fn ac4_sphere_r2_mean_curvature_is_half_within_5_pct() {
    let dir = TempDir::new("ac4");
    let project = init_project(&dir);
    build_sphere_mesh(&project, "sph_m", "sph", 2.0);

    let (code, res) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "sph",
            "type": "curvature",
            "size": 64,
            "margin": 4,
            "output_texture": "sph_curv",
        }),
    );
    assert_eq!(code, 0, "bake.run curvature failed: {res}");
    let sha = res["result"]["sha256"].as_str().expect("sha256");
    let bytes = read_asset_bytes(&project, sha);
    let img = decode_exr(&bytes, Path::new("sph_curv.exr"), "output", 64 * 64 * 4)
        .expect("decode curvature exr");
    let mut sum = 0.0;
    let mut count = 0usize;
    for px in img.data.chunks_exact(4) {
        if px[3] > 0.5 {
            sum += px[0] as f64;
            count += 1;
        }
    }
    assert!(count > 100, "expected covered curvature texels");
    let mean_h = sum / count as f64;
    let rel_err = (mean_h - 0.5).abs() / 0.5;
    assert!(
        rel_err <= 0.05,
        "r=2m sphere mean curvature expected 0.5 1/m (+-5%), got {mean_h:.4} (rel_err={rel_err:.4})"
    );
}

#[test]
fn ac5_lightmap_perpendicular_sun_pi_irradiance() {
    let dir = TempDir::new("ac5");
    let project = init_project(&dir);
    build_plane_mesh(&project, "floor_m", "floor", 2.0, Some("lightmap"));

    let (code, res) = run_op(
        &project,
        "light.add",
        json!({
            "id": "sun",
            "type": "directional",
            "color": [1.0, 1.0, 1.0],
            "irradiance": PI,
            "direction": [0.0, 0.0, -1.0],
        }),
    );
    assert_eq!(code, 0, "light.add failed: {res}");

    let (code, res) = run_op(
        &project,
        "bake.lightmap",
        json!({
            "ids": ["floor"],
            "size": 32,
            "spp": 64,
            "seed": 1,
        }),
    );
    assert_eq!(code, 0, "bake.lightmap failed: {res}");
    let tex_sha = res["result"]["textures"][0]["sha256"]
        .as_str()
        .expect("lightmap texture sha256");
    let bytes = read_asset_bytes(&project, tex_sha);
    let img = decode_exr(&bytes, Path::new("floor_lm.exr"), "output", 32 * 32 * 4)
        .expect("decode lightmap exr");
    let mut sum = 0.0;
    let mut count = 0usize;
    for px in img.data.chunks_exact(4) {
        sum += (px[0] + px[1] + px[2]) as f64 / 3.0;
        count += 1;
    }
    let mean_irr = sum / count as f64;
    let rel_err = (mean_irr - PI).abs() / PI;
    assert!(
        rel_err <= 0.02,
        "lightmap irradiance expected {PI:.4} (+-2%), got {mean_irr:.4} (rel_err={rel_err:.4})"
    );
}

#[test]
fn ac6_determinism_and_missing_uv_error() {
    let dir = TempDir::new("ac6");
    let project = init_project(&dir);
    build_plane_mesh(&project, "floor_m", "floor", 1.0, Some("uv"));
    build_plane_mesh(&project, "nouv_m", "nouv", 1.0, None);

    // Same seed twice -> identical SHA-256
    let (c1, r1) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "floor",
            "type": "ao",
            "size": 32,
            "samples": 64,
            "seed": 123,
            "output_texture": "ao_a",
        }),
    );
    assert_eq!(c1, 0, "first ao bake failed: {r1}");
    let (c2, r2) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "floor",
            "type": "ao",
            "size": 32,
            "samples": 64,
            "seed": 123,
            "output_texture": "ao_b",
        }),
    );
    assert_eq!(c2, 0, "second ao bake failed: {r2}");
    assert_eq!(r1["result"]["sha256"], r2["result"]["sha256"]);

    // Missing UV on target -> bake.missing_uv (exit 1)
    let (c_err, r_err) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "nouv",
            "type": "normal",
            "size": 32,
            "output_texture": "bad_n",
        }),
    );
    assert_eq!(c_err, 1, "expected exit 1 for missing UV: {r_err}");
    assert_eq!(r_err["error"]["code"], "bake.missing_uv");

    // Missing lightmap UV -> bake.missing_uv (exit 1)
    let (c_lm, r_lm) = run_op(
        &project,
        "bake.lightmap",
        json!({
            "ids": ["floor"],
            "size": 32,
            "spp": 16,
            "seed": 1,
        }),
    );
    assert_eq!(c_lm, 1, "expected exit 1 for missing lightmap UV: {r_lm}");
    assert_eq!(r_lm["error"]["code"], "bake.missing_uv");
}

#[test]
fn overlapping_uv_reports_offending_face_ids() {
    let dir = TempDir::new("overlap");
    let project = init_project(&dir);
    let (code, res) = run_op(
        &project,
        "mesh.create",
        json!({
            "mesh": "ov",
            "positions": [
                [0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0],
                [0, 0, 1], [1, 0, 1], [1, 1, 1], [0, 1, 1]
            ],
            "faces": [[0, 1, 2, 3], [4, 5, 6, 7]]
        }),
    );
    assert_eq!(code, 0, "mesh.create failed: {res}");
    let (code, res) = run_op(
        &project,
        "uv.project",
        json!({"mesh": "ov", "method": "planar", "axis": "z", "layer": "uv"}),
    );
    assert_eq!(code, 0, "uv.project failed: {res}");
    let (code, res) = run_op(
        &project,
        "scene.create",
        json!({"id": "ov", "kind": "mesh", "mesh": "ov"}),
    );
    assert_eq!(code, 0, "scene.create failed: {res}");

    let (code, res) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "ov",
            "type": "normal",
            "size": 32,
            "output_texture": "ov_n",
        }),
    );
    assert_eq!(code, 1, "expected exit 1: {res}");
    assert_eq!(res["error"]["code"], "bake.overlapping_uv");
    let msg = res["error"]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("f0") && msg.contains("f1"),
        "expected offending face IDs f0 and f1 in error message, got: {msg}"
    );
}

#[test]
fn missed_source_rays_reported_in_warnings() {
    let dir = TempDir::new("missed");
    let project = init_project(&dir);
    build_plane_mesh(&project, "low_m", "low", 1.0, Some("uv"));
    // Place tiny source far away so rays miss every texel.
    add_mesh_entity(
        &project,
        "high",
        "high_m",
        vec![
            [10.0, 10.0, 0.0],
            [11.0, 10.0, 0.0],
            [11.0, 11.0, 0.0],
            [10.0, 11.0, 0.0],
        ],
        vec![vec![0, 1, 2, 3]],
        None,
        "uv",
        [0.0, 0.0, 0.0],
    );

    let (code, res) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "low",
            "source": "high",
            "type": "normal",
            "size": 16,
            "cage": 0.1,
            "max_distance": 0.2,
            "output_texture": "miss_n",
        }),
    );
    assert_eq!(code, 0, "bake.run failed: {res}");
    let missed = res["result"]["missed_texels"].as_u64().unwrap_or(0);
    assert!(missed > 0, "expected missed_texels > 0, got {res}");
    let warnings = res["warnings"].as_array().expect("warnings array");
    assert!(!warnings.is_empty(), "expected non-empty warnings: {res}");
}

#[test]
fn position_bake_writes_linear_exr_world_coords() {
    let dir = TempDir::new("position");
    let project = init_project(&dir);
    build_plane_mesh(&project, "plane_m", "plane", 1.0, Some("uv"));
    let (code, res) = run_op(
        &project,
        "scene.set_transform",
        json!({"id": "plane", "translation": [2.0, -3.0, 4.0]}),
    );
    assert_eq!(code, 0, "scene.set_transform failed: {res}");

    let (code, res) = run_op(
        &project,
        "bake.run",
        json!({
            "target": "plane",
            "type": "position",
            "size": 16,
            "output_texture": "plane_pos",
        }),
    );
    assert_eq!(code, 0, "bake.run position failed: {res}");
    assert_eq!(res["result"]["format"], "exr");
    let sha = res["result"]["sha256"].as_str().expect("sha256");
    let img = decode_exr(
        &read_asset_bytes(&project, sha),
        Path::new("plane_pos.exr"),
        "output",
        16 * 16 * 4,
    )
    .expect("decode position exr");
    let mut sum = [0.0_f64; 3];
    let mut count = 0usize;
    for px in img.data.chunks_exact(4) {
        sum[0] += px[0] as f64;
        sum[1] += px[1] as f64;
        sum[2] += px[2] as f64;
        count += 1;
    }
    let mean = [
        sum[0] / count as f64,
        sum[1] / count as f64,
        sum[2] / count as f64,
    ];
    assert!(
        (mean[0] - 2.0).abs() < 0.05
            && (mean[1] - (-3.0)).abs() < 0.05
            && (mean[2] - 4.0).abs() < 0.05,
        "expected mean world position ~(2, -3, 4), got {mean:?}"
    );
}

#[test]
fn render_image_uses_baked_lightmap_and_rename_delete_keep_scene_valid() {
    let dir = TempDir::new("lm-render");
    let project = init_project(&dir);
    build_plane_mesh(&project, "floor_m", "floor", 2.0, Some("uv:lightmap"));
    let (code, res) = run_op(
        &project,
        "scene.create",
        json!({
            "id": "cam",
            "kind": "camera",
            "translation": [0.0, 0.0, 3.0],
            "rotation_euler_degrees": [0.0, 0.0, 0.0],
            "vertical_fov_degrees": 60.0
        }),
    );
    assert_eq!(code, 0, "camera create failed: {res}");

    // Render without lightmap or lights -> dark floor
    let out_dark = dir.path().join("dark.png");
    let (code, res) = run_op(
        &project,
        "render.image",
        json!({
            "view": "camera:cam",
            "engine": "cpu",
            "width": 32,
            "height": 32,
            "output": out_dark.to_str().unwrap(),
            "overwrite": true,
        }),
    );
    assert_eq!(code, 0, "dark render failed: {res}");
    let (_, _, dark_px) = decode_png_rgba8(&fs::read(&out_dark).expect("read dark"));
    let dark_center = dark_px[((16 * 32 + 16) * 4) as usize] as f64;

    // Add bright perpendicular sun and bake lightmap
    let (code, res) = run_op(
        &project,
        "light.add",
        json!({
            "id": "sun",
            "type": "directional",
            "color": [1.0, 1.0, 1.0],
            "irradiance": PI,
            "direction": [0.0, 0.0, -1.0],
        }),
    );
    assert_eq!(code, 0, "light.add failed: {res}");
    let (code, res) = run_op(
        &project,
        "bake.lightmap",
        json!({
            "ids": ["floor"],
            "size": 32,
            "spp": 16,
            "seed": 1,
            "uv_layer": "uv:lightmap",
        }),
    );
    assert_eq!(code, 0, "bake.lightmap failed: {res}");

    // Remove the dynamic sun so ONLY the baked lightmap can illuminate the floor!
    let mut doc: Value =
        serde_json::from_str(&fs::read_to_string(project.join("project.json")).expect("read proj"))
            .expect("parse proj");
    doc.as_object_mut().unwrap().remove("lights");
    fs::write(
        project.join("project.json"),
        serde_json::to_string_pretty(&doc).unwrap(),
    )
    .expect("write proj");

    let out_lm = dir.path().join("lit.png");
    let (code, res) = run_op(
        &project,
        "render.image",
        json!({
            "view": "camera:cam",
            "engine": "cpu",
            "width": 32,
            "height": 32,
            "output": out_lm.to_str().unwrap(),
            "overwrite": true,
        }),
    );
    assert_eq!(code, 0, "lightmap render failed: {res}");
    let (_, _, lm_px) = decode_png_rgba8(&fs::read(&out_lm).expect("read lit"));
    let lm_center = lm_px[((16 * 32 + 16) * 4) as usize] as f64;
    assert!(
        lm_center > dark_center + 15.0,
        "expected baked lightmap to brighten center pixel (dark={dark_center}, lit={lm_center})"
    );

    // Rename entity -> lightmap binding follows rename
    let (code, res) = run_op(
        &project,
        "scene.rename",
        json!({"id": "floor", "new_id": "ground"}),
    );
    assert_eq!(code, 0, "scene.rename failed: {res}");
    let doc_after_rename: Value =
        serde_json::from_str(&fs::read_to_string(project.join("project.json")).expect("read proj"))
            .expect("parse proj");
    assert!(
        doc_after_rename["lightmaps"].get("ground").is_some()
            && doc_after_rename["lightmaps"].get("floor").is_none(),
        "expected lightmap binding moved from floor to ground: {}",
        doc_after_rename["lightmaps"]
    );

    // Delete entity -> lightmap binding removed cleanly
    let (code, res) = run_op(&project, "scene.delete", json!({"id": "ground"}));
    assert_eq!(code, 0, "scene.delete failed: {res}");
    let doc_after_del: Value =
        serde_json::from_str(&fs::read_to_string(project.join("project.json")).expect("read proj"))
            .expect("parse proj");
    assert!(
        doc_after_del.get("lightmaps").is_none()
            || doc_after_del["lightmaps"]
                .as_object()
                .is_none_or(|m| m.is_empty()),
        "expected lightmap binding removed on delete: {:?}",
        doc_after_del.get("lightmaps")
    );
}
