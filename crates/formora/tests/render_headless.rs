//! Acceptance tests for issue #132: headless render (passes, contact sheet, CPU & GPU rasterizers).
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formora-render-headless-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn project(&self, name: &str) -> PathBuf {
        let dir = self.path(name);
        let out = run_cli(&["project", "init", "--project", dir.to_str().unwrap()]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        dir
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .output()
        .expect("run formora binary")
}

fn run_ok(args: &[&str]) -> Value {
    let out = run_cli(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "expected exit 0 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    doc
}

fn run_err(args: &[&str], expected_code: &str) -> Value {
    let out = run_cli(args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit 1 for {args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], false, "{doc}");
    assert_eq!(doc["error"]["code"], expected_code, "{doc}");
    doc
}

fn decode_rgba_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

fn decode_gray16_png(path: &Path) -> (u32, u32, Vec<u16>) {
    let file = fs::File::open(path).unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Grayscale);
    assert_eq!(info.bit_depth, png::BitDepth::Sixteen);
    buf.truncate(info.buffer_size());
    let pixels = buf
        .chunks_exact(2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .collect();
    (info.width, info.height, pixels)
}

fn build_unit_cube_project(dir: &TempDir) -> PathBuf {
    let proj = dir.project("cube.formora");
    run_ok(&[
        "scene",
        "create",
        "--project",
        proj.to_str().unwrap(),
        "--id",
        "cube",
        "--kind",
        "cube",
        "--size",
        "1,1,1",
    ]);
    proj
}

fn build_epic_room_project(dir: &TempDir) -> PathBuf {
    let proj = dir.project("room.formora");
    let batch = json!({
        "operations": [
            {"operation": "scene.create", "input": {"id": "floor", "kind": "cube", "size": [4, 3, 0.1], "translation": [0, 0, -0.05]}},
            {"operation": "scene.create", "input": {"id": "wall_north", "kind": "cube", "size": [4, 0.1, 2.7], "translation": [0, 1.45, 1.35]}},
            {"operation": "scene.create", "input": {"id": "wall_south", "kind": "cube", "size": [4, 0.1, 2.7], "translation": [0, -1.45, 1.35]}},
            {"operation": "scene.create", "input": {"id": "wall_east", "kind": "cube", "size": [0.1, 2.8, 2.7], "translation": [1.95, 0, 1.35]}},
            {"operation": "scene.create", "input": {"id": "wall_west", "kind": "cube", "size": [0.1, 2.8, 2.7], "translation": [-1.95, 0, 1.35]}}
        ]
    });
    let batch_path = dir.path("room.json");
    fs::write(&batch_path, batch.to_string()).unwrap();
    run_ok(&[
        "batch",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        batch_path.to_str().unwrap(),
    ]);
    proj
}

/// AC1: Front view of 1x1x1 cube with 10% margin framing; CPU object_id covered pixels within 2% of analytical value.
#[test]
fn ac1_front_cube_object_id_coverage_matches_analytical_value() {
    let dir = TempDir::new("ac1");
    let proj = build_unit_cube_project(&dir);
    let out = dir.path("id.png");
    let doc = run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "front",
        "--passes",
        "object_id",
        "--engine",
        "cpu",
        "--width",
        "256",
        "--height",
        "256",
        "--output",
        out.to_str().unwrap(),
    ]);
    assert_eq!(doc["result"]["engine"], "cpu");
    let table = doc["result"]["object_ids"].as_object().unwrap();
    assert_eq!(table.len(), 1, "{table:?}");
    let (hex, id) = table.iter().next().unwrap();
    assert_eq!(id, "cube");
    let r = u8::from_str_radix(&hex[1..3], 16).unwrap();
    let g = u8::from_str_radix(&hex[3..5], 16).unwrap();
    let b = u8::from_str_radix(&hex[5..7], 16).unwrap();

    let (w, h, rgba) = decode_rgba_png(&out);
    assert_eq!((w, h), (256, 256));
    let covered = rgba
        .chunks_exact(4)
        .filter(|p| p[0] == r && p[1] == g && p[2] == b)
        .count();
    let analytical = (256.0_f64 / 1.1).powi(2);
    let rel_err = (covered as f64 - analytical).abs() / analytical;
    assert!(
        rel_err <= 0.02,
        "covered={covered}, analytical={analytical:.2}, rel_err={rel_err:.4}"
    );
}

/// AC2: Face toward camera in normal pass decodes within 1 degree of expected world normal.
#[test]
fn ac2_normal_pass_center_pixel_matches_expected_world_normal() {
    let dir = TempDir::new("ac2");
    let proj = build_unit_cube_project(&dir);
    for (view, expected) in [
        ("front", [0.0_f64, -1.0, 0.0]),
        ("right", [1.0, 0.0, 0.0]),
        ("top", [0.0, 0.0, 1.0]),
    ] {
        let out = dir.path(&format!("normal_{view}.png"));
        run_ok(&[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--view",
            view,
            "--passes",
            "normal",
            "--engine",
            "cpu",
            "--width",
            "128",
            "--height",
            "128",
            "--output",
            out.to_str().unwrap(),
        ]);
        let (w, h, rgba) = decode_rgba_png(&out);
        let idx = ((h / 2) * w + (w / 2)) as usize * 4;
        let nx = (rgba[idx] as f64 / 255.0) * 2.0 - 1.0;
        let ny = (rgba[idx + 1] as f64 / 255.0) * 2.0 - 1.0;
        let nz = (rgba[idx + 2] as f64 / 255.0) * 2.0 - 1.0;
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        assert!(len > 0.5, "center pixel hit background for view {view}");
        let dot = ((nx * expected[0] + ny * expected[1] + nz * expected[2]) / len).clamp(-1.0, 1.0);
        let angle_deg = dot.acos().to_degrees();
        assert!(
            angle_deg < 1.0,
            "view={view} decoded=({nx:.4},{ny:.4},{nz:.4}) angle_deg={angle_deg:.4}"
        );
    }
}

/// AC3: Plane at known distance from camera; depth pass 16-bit grayscale decodes within 2 * (far - near) / 65535.
#[test]
fn ac3_depth_pass_decodes_known_plane_distance() {
    let dir = TempDir::new("ac3");
    let proj = dir.project("plane.formora");
    // Plane in XY at z = 0; camera at z = 5 looking along -Z (identity rotation looks along -Z in Formora).
    let batch = json!({
        "operations": [
            {"operation": "scene.create", "input": {"id": "wall", "kind": "plane", "size": [4, 4]}},
            {"operation": "scene.create", "input": {"id": "cam", "kind": "camera", "translation": [0, 0, 5], "near": 0.5, "far": 20.5}}
        ]
    });
    let batch_path = dir.path("plane.json");
    fs::write(&batch_path, batch.to_string()).unwrap();
    run_ok(&[
        "batch",
        "--project",
        proj.to_str().unwrap(),
        "--input",
        batch_path.to_str().unwrap(),
    ]);
    let out = dir.path("depth.png");
    let doc = run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "camera:cam",
        "--passes",
        "depth",
        "--engine",
        "cpu",
        "--width",
        "128",
        "--height",
        "128",
        "--output",
        out.to_str().unwrap(),
    ]);
    let near = doc["result"]["near"].as_f64().unwrap();
    let far = doc["result"]["far"].as_f64().unwrap();
    assert!((near - 0.5).abs() < 1e-9);
    assert!((far - 20.5).abs() < 1e-9);

    let (w, h, pixels) = decode_gray16_png(&out);
    let center = pixels[((h / 2) * w + (w / 2)) as usize];
    let decoded = near + (center as f64 / 65535.0) * (far - near);
    let expected = 5.0_f64;
    let max_err = 2.0 * (far - near) / 65535.0;
    assert!(
        (decoded - expected).abs() < max_err,
        "decoded={decoded}, expected={expected}, max_err={max_err}"
    );
}

/// AC4: Same input rendered twice with --engine cpu yields bit-identical PNG bytes.
#[test]
fn ac4_cpu_render_is_bit_identical_across_runs() {
    let dir = TempDir::new("ac4");
    let proj = build_epic_room_project(&dir);
    let out1 = dir.path("run1.png");
    let out2 = dir.path("run2.png");
    for out in [&out1, &out2] {
        run_ok(&[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--view",
            "iso",
            "--passes",
            "color",
            "--engine",
            "cpu",
            "--width",
            "128",
            "--height",
            "128",
            "--output",
            out.to_str().unwrap(),
        ]);
    }
    assert_eq!(fs::read(&out1).unwrap(), fs::read(&out2).unwrap());
}

/// AC5: Contact sheet 4 views, cell-size 512 -> 1024x1024; each cell pixels match render.image.
#[test]
fn ac5_contact_sheet_cells_match_single_view_images() {
    let dir = TempDir::new("ac5");
    let proj = build_epic_room_project(&dir);
    let sheet_path = dir.path("sheet.png");
    let views = ["front", "right", "top", "iso"];
    let doc = run_ok(&[
        "render",
        "contact-sheet",
        "--project",
        proj.to_str().unwrap(),
        "--views",
        "front,right,top,iso",
        "--engine",
        "cpu",
        "--output",
        sheet_path.to_str().unwrap(),
    ]);
    assert_eq!(doc["result"]["width"], 1024);
    assert_eq!(doc["result"]["height"], 1024);
    assert_eq!(doc["result"]["cell_size"], 512);
    assert_eq!(doc["result"]["engine"], "cpu");

    let (sw, sh, sheet) = decode_rgba_png(&sheet_path);
    assert_eq!((sw, sh), (1024, 1024));

    for (idx, view) in views.iter().enumerate() {
        let single_path = dir.path(&format!("{view}.png"));
        run_ok(&[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--view",
            view,
            "--passes",
            "color",
            "--engine",
            "cpu",
            "--width",
            "512",
            "--height",
            "512",
            "--output",
            single_path.to_str().unwrap(),
        ]);
        let (cw, ch, cell) = decode_rgba_png(&single_path);
        assert_eq!((cw, ch), (512, 512));
        let col = (idx as u32) % 2;
        let row = (idx as u32) / 2;
        for y in 0..512u32 {
            let sheet_row_start = (((row * 512 + y) * 1024 + col * 512) * 4) as usize;
            let cell_row_start = ((y * 512) * 4) as usize;
            assert_eq!(
                &sheet[sheet_row_start..sheet_row_start + 512 * 4],
                &cell[cell_row_start..cell_row_start + 512 * 4],
                "mismatch on view {view} row {y}"
            );
        }
    }
}

/// AC6 + AC7: GPU vs CPU object_id <= 1% when adapter exists; without adapter, gpu -> render.no_adapter and auto -> cpu.
#[test]
fn ac6_ac7_gpu_and_auto_engine_behavior() {
    let dir = TempDir::new("ac6_ac7");
    let proj = build_epic_room_project(&dir);
    let gpu_path = dir.path("gpu_id.png");
    let gpu_out = run_cli(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "iso",
        "--passes",
        "object_id",
        "--engine",
        "gpu",
        "--width",
        "256",
        "--height",
        "256",
        "--output",
        gpu_path.to_str().unwrap(),
    ]);
    let gpu_doc: Value = serde_json::from_slice(&gpu_out.stdout).unwrap();
    if gpu_out.status.code() != Some(0) {
        assert_eq!(gpu_out.status.code(), Some(1), "{gpu_doc}");
        assert_eq!(gpu_doc["error"]["code"], "render.no_adapter", "{gpu_doc}");
        assert!(
            !gpu_path.exists(),
            "no file should be created on render.no_adapter"
        );

        // Auto must succeed on CPU when no adapter is available.
        let auto_path = dir.path("auto_id.png");
        let auto_doc = run_ok(&[
            "render",
            "image",
            "--project",
            proj.to_str().unwrap(),
            "--view",
            "iso",
            "--passes",
            "object_id",
            "--engine",
            "auto",
            "--width",
            "256",
            "--height",
            "256",
            "--output",
            auto_path.to_str().unwrap(),
        ]);
        assert_eq!(auto_doc["result"]["engine"], "cpu");
        assert!(auto_path.exists());
        if formora::adapter::require_gpu_enabled() {
            panic!(
                "render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping GPU vs CPU comparison"
            );
        }
        eprintln!("skipped GPU vs CPU comparison: no adapter");
        return;
    }

    assert_eq!(gpu_doc["result"]["engine"], "gpu");
    let cpu_path = dir.path("cpu_id.png");
    run_ok(&[
        "render",
        "image",
        "--project",
        proj.to_str().unwrap(),
        "--view",
        "iso",
        "--passes",
        "object_id",
        "--engine",
        "cpu",
        "--width",
        "256",
        "--height",
        "256",
        "--output",
        cpu_path.to_str().unwrap(),
    ]);
    let (gw, gh, gpu_rgba) = decode_rgba_png(&gpu_path);
    let (cw, ch, cpu_rgba) = decode_rgba_png(&cpu_path);
    assert_eq!((gw, gh), (cw, ch));
    let total = (gw * gh) as usize;
    let diff = gpu_rgba
        .chunks_exact(4)
        .zip(cpu_rgba.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    let ratio = diff as f64 / total as f64;
    assert!(
        ratio <= 0.01,
        "GPU vs CPU object_id diff={diff}/{total} ({:.3}%)",
        ratio * 100.0
    );
}

/// AC8: Empty scene -> render.empty_scene, width 9000 -> render.size_limit; both exit 1 and create no file.
#[test]
fn ac8_empty_scene_and_size_limit_fail_without_creating_files() {
    let dir = TempDir::new("ac8");
    let empty = dir.project("empty.formora");
    let empty_out = dir.path("empty.png");
    run_err(
        &[
            "render",
            "image",
            "--project",
            empty.to_str().unwrap(),
            "--engine",
            "cpu",
            "--output",
            empty_out.to_str().unwrap(),
        ],
        "render.empty_scene",
    );
    assert!(!empty_out.exists());

    let cube = build_unit_cube_project(&dir);
    let big_out = dir.path("big.png");
    run_err(
        &[
            "render",
            "image",
            "--project",
            cube.to_str().unwrap(),
            "--engine",
            "cpu",
            "--width",
            "9000",
            "--output",
            big_out.to_str().unwrap(),
        ],
        "render.size_limit",
    );
    assert!(!big_out.exists());
}

/// Epic #2 step 11 + extra checks: 5-entity room object_id lookup table, multi-pass error, wireframe pass, camera errors.
#[test]
fn epic_room_object_ids_and_pass_and_view_validation() {
    let dir = TempDir::new("extra");
    let room = build_epic_room_project(&dir);

    // Top view object_id has exactly 5 IDs.
    let id_out = dir.path("room_id.png");
    let doc = run_ok(&[
        "render",
        "image",
        "--project",
        room.to_str().unwrap(),
        "--view",
        "top",
        "--passes",
        "object_id",
        "--engine",
        "cpu",
        "--width",
        "256",
        "--height",
        "256",
        "--output",
        id_out.to_str().unwrap(),
    ]);
    let table = doc["result"]["object_ids"].as_object().unwrap();
    assert_eq!(table.len(), 5, "{table:?}");

    // Multiple passes -> render.pass_unsupported.
    let multi_out = dir.path("multi.png");
    run_err(
        &[
            "render",
            "image",
            "--project",
            room.to_str().unwrap(),
            "--passes",
            "color,depth",
            "--engine",
            "cpu",
            "--output",
            multi_out.to_str().unwrap(),
        ],
        "render.pass_unsupported",
    );
    assert!(!multi_out.exists());

    // Wireframe pass succeeds.
    let wire_out = dir.path("wire.png");
    run_ok(&[
        "render",
        "image",
        "--project",
        room.to_str().unwrap(),
        "--view",
        "iso",
        "--passes",
        "wireframe",
        "--engine",
        "cpu",
        "--width",
        "128",
        "--height",
        "128",
        "--output",
        wire_out.to_str().unwrap(),
    ]);
    let (w, h, rgba) = decode_rgba_png(&wire_out);
    assert_eq!((w, h), (128, 128));
    assert!(rgba.chunks_exact(4).any(|p| p[0] > 200));

    // Missing camera -> camera.not_found; non-camera -> input.invalid.
    let cam_out = dir.path("cam.png");
    run_err(
        &[
            "render",
            "image",
            "--project",
            room.to_str().unwrap(),
            "--view",
            "camera:missing",
            "--engine",
            "cpu",
            "--output",
            cam_out.to_str().unwrap(),
        ],
        "camera.not_found",
    );
    run_err(
        &[
            "render",
            "image",
            "--project",
            room.to_str().unwrap(),
            "--view",
            "camera:floor",
            "--engine",
            "cpu",
            "--output",
            cam_out.to_str().unwrap(),
        ],
        "input.invalid",
    );

    // Contact sheet validation & auxiliary passes:
    // 1. Default views (front, right, top, iso) with depth pass & small cell size.
    let depth_sheet = dir.path("depth_sheet.png");
    let depth_doc = run_ok(&[
        "render",
        "contact-sheet",
        "--project",
        room.to_str().unwrap(),
        "--passes",
        "depth",
        "--cell-size",
        "32",
        "--engine",
        "cpu",
        "--output",
        depth_sheet.to_str().unwrap(),
    ]);
    assert_eq!(depth_doc["result"]["width"], 64);
    assert_eq!(depth_doc["result"]["height"], 64);
    let (dw, dh, _) = decode_gray16_png(&depth_sheet);
    assert_eq!((dw, dh), (64, 64));

    // 2. Contact sheet with 3 views (non-square count -> 2x2 grid) and object_id pass.
    let id_sheet = dir.path("id_sheet.png");
    let id_sheet_doc = run_ok(&[
        "render",
        "contact-sheet",
        "--project",
        room.to_str().unwrap(),
        "--views",
        "front,top,iso",
        "--passes",
        "object_id",
        "--cell-size",
        "32",
        "--engine",
        "cpu",
        "--output",
        id_sheet.to_str().unwrap(),
    ]);
    assert_eq!(id_sheet_doc["result"]["columns"], 2);
    assert_eq!(id_sheet_doc["result"]["rows"], 2);
    assert_eq!(
        id_sheet_doc["result"]["object_ids"]
            .as_object()
            .unwrap()
            .len(),
        5
    );

    // 3. Contact sheet > 16 views -> limit.exceeded.
    let too_many_views = vec!["front"; 17].join(",");
    run_err(
        &[
            "render",
            "contact-sheet",
            "--project",
            room.to_str().unwrap(),
            "--views",
            &too_many_views,
            "--cell-size",
            "32",
            "--engine",
            "cpu",
            "--output",
            dir.path("too_many.png").to_str().unwrap(),
        ],
        "limit.exceeded",
    );

    // 4. Contact sheet total size > 8192 -> render.size_limit.
    run_err(
        &[
            "render",
            "contact-sheet",
            "--project",
            room.to_str().unwrap(),
            "--views",
            "front,right,top,iso",
            "--cell-size",
            "4097",
            "--engine",
            "cpu",
            "--output",
            dir.path("too_big.png").to_str().unwrap(),
        ],
        "render.size_limit",
    );

    // 5. Contact sheet empty views / empty passes via ops run -> input.invalid.
    let empty_views_input =
        json!({"output": dir.path("ev.png"), "views": [], "engine": "cpu"}).to_string();
    run_err(
        &[
            "ops",
            "run",
            "render.contact_sheet",
            "--project",
            room.to_str().unwrap(),
            "--input",
            &empty_views_input,
        ],
        "input.invalid",
    );
    let empty_passes_input =
        json!({"output": dir.path("ep.png"), "passes": [], "engine": "cpu"}).to_string();
    run_err(
        &[
            "ops",
            "run",
            "render.image",
            "--project",
            room.to_str().unwrap(),
            "--input",
            &empty_passes_input,
        ],
        "input.invalid",
    );

    // 6. Default view when no active camera is set -> front.
    let default_out = dir.path("default_view.png");
    let default_doc = run_ok(&[
        "render",
        "image",
        "--project",
        room.to_str().unwrap(),
        "--width",
        "32",
        "--height",
        "32",
        "--engine",
        "cpu",
        "--output",
        default_out.to_str().unwrap(),
    ]);
    assert_eq!(default_doc["result"]["view"], "front");
}
