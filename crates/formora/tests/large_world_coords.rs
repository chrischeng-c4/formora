//! End-to-end integration tests for issue #188 (`0.7-06`: Large World Coordinates).
//! Covers all 6 acceptance criteria plus `world.precision_check` (`world.local_extent`,
//! `world.out_of_bounds`), legacy project loading, and camera-relative CPU rendering.
use serde_json::{Value, json};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("formora-lwc-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn project(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str]) -> (i32, Value, Output) {
    let out = Command::new(BIN).args(args).output().unwrap();
    let code = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON stdout for {args:?}: {e}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, val, out)
}

fn run_op(project: &Path, op: &str, input: &Value, expected_exit: i32) -> Value {
    let proj = project.to_str().unwrap();
    let raw = input.to_string();
    let (code, val, _) = run_cli(&["ops", "run", op, "--project", proj, "--input", &raw]);
    assert_eq!(code, expected_exit, "{op}({input}) returned {val}");
    val
}

fn init_project(project: &Path) {
    let (code, val, _) = run_cli(&["project", "init", "--project", project.to_str().unwrap()]);
    assert_eq!(code, 0, "project init failed: {val}");
}

fn read_revision(project: &Path) -> u64 {
    let doc: Value =
        serde_json::from_slice(&fs::read(project.join("project.json")).unwrap()).unwrap();
    doc["revision"].as_u64().unwrap()
}

fn decode_png_pixels(path: &Path) -> (u32, u32, Vec<u8>) {
    let bytes = fs::read(path).unwrap();
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

fn diff_pixel_fraction(a: &[u8], b: &[u8], bytes_per_pixel: usize) -> f64 {
    assert_eq!(a.len(), b.len(), "image buffers must match size");
    let total = a.len() / bytes_per_pixel;
    let diff = a
        .chunks_exact(bytes_per_pixel)
        .zip(b.chunks_exact(bytes_per_pixel))
        .filter(|(pa, pb)| pa != pb)
        .count();
    diff as f64 / total as f64
}

/// AC 1: `(1e7 + 0.001, 0, 0)` written via `scene.create`/`scene.set_transform` and queried
/// back via `scene.query` and `world.locate` preserves error `<= 1e-8 m`.
#[test]
fn ac1_far_position_roundtrips_with_sub_nanometer_precision() {
    let tmp = TempDir::new("ac1");
    let proj = tmp.project("w.formora");
    init_project(&proj);

    let target_x = 10_000_000.001_f64;
    run_op(
        &proj,
        "scene.create",
        &json!({
            "id": "marker",
            "kind": "cube",
            "size": [1.0, 1.0, 1.0],
            "translation": [target_x, 0.0, 0.0]
        }),
        0,
    );
    // Also update via scene.set_transform to confirm both write paths preserve f64.
    run_op(
        &proj,
        "scene.set_transform",
        &json!({
            "id": "marker",
            "translation": [target_x, 2.25, -0.5]
        }),
        0,
    );

    let queried = run_op(
        &proj,
        "scene.query",
        &json!({
            "where": {"kind": "mesh"},
            "fields": ["id", "transform"]
        }),
        0,
    );
    let tr = &queried["result"]["items"][0]["transform"]["translation"];
    let qx = tr[0].as_f64().unwrap();
    let qy = tr[1].as_f64().unwrap();
    let qz = tr[2].as_f64().unwrap();
    assert!(
        (qx - target_x).abs() <= 1e-8,
        "query x={qx} expected {target_x}"
    );
    assert!((qy - 2.25).abs() <= 1e-8);
    assert!((qz - (-0.5)).abs() <= 1e-8);

    // Works even before world.partition (defaults cell_m to 256.0 m) — backward compatibility!
    let (code, loc_cli, _) = run_cli(&[
        "world",
        "locate",
        "--project",
        proj.to_str().unwrap(),
        "--position",
        "10000000.001,2.25,-0.5",
    ]);
    assert_eq!(code, 0, "world locate failed: {loc_cli}");
    let r = &loc_cli["result"];
    assert_eq!(r["cell_m"], json!(256.0));
    let origin = r["cell_origin_m"].as_array().unwrap();
    let local = r["local_offset_m"].as_array().unwrap();
    let rx = origin[0].as_f64().unwrap() + local[0].as_f64().unwrap();
    let ry = origin[1].as_f64().unwrap() + local[1].as_f64().unwrap();
    let rz = origin[2].as_f64().unwrap() + local[2].as_f64().unwrap();
    assert!((rx - target_x).abs() <= 1e-8, "locate rx={rx}");
    assert!((ry - 2.25).abs() <= 1e-8, "locate ry={ry}");
    assert!((rz - (-0.5)).abs() <= 1e-8, "locate rz={rz}");
    assert!(local[0].as_f64().unwrap() >= 0.0 && local[0].as_f64().unwrap() < 256.0);
    assert!(local[1].as_f64().unwrap() >= 0.0 && local[1].as_f64().unwrap() < 256.0);
    assert!(local[2].as_f64().unwrap() >= 0.0 && local[2].as_f64().unwrap() < 256.0);

    // Cell-relative f32 precision is orders of magnitude finer than world-space f32 at 1e7 m.
    let ulp_world = r["f32_ulp_at_world_m"][0].as_f64().unwrap();
    let ulp_cell = r["f32_ulp_in_cell_m"][0].as_f64().unwrap();
    assert!(
        ulp_world >= 0.5,
        "expected large world ULP, got {ulp_world}"
    );
    assert!(ulp_cell < 1e-4, "expected fine cell ULP, got {ulp_cell}");

    // Negative coordinate wraps cleanly into half-open cell [-1, 0, 0].
    let neg = run_op(
        &proj,
        "world.locate",
        &json!({"position": [-0.001, 0.0, 0.0]}),
        0,
    );
    assert_eq!(neg["result"]["cell"], json!([-1, 0, 0]));
    assert_eq!(neg["result"]["cell_origin_m"], json!([-256.0, 0.0, 0.0]));
    let neg_local_x = neg["result"]["local_offset_m"][0].as_f64().unwrap();
    assert!((neg_local_x - 255.999).abs() <= 1e-8);
}

/// AC 2: A `1 m` cube at `(0, 0, 0)` vs `(1e7, 0, 0)` (with camera translated identically)
/// produces `depth` and `object_id` images differing by `<= 0.1%` pixels.
#[test]
fn ac2_cube_at_origin_and_1e7_render_identical_depth_and_object_id() {
    let tmp = TempDir::new("ac2");
    let proj_origin = tmp.project("origin.formora");
    let proj_far = tmp.project("far.formora");
    init_project(&proj_origin);
    init_project(&proj_far);

    // Rotate camera +90° around X so local -Z points along world +Y toward the cube.
    let q_look_y = [
        std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        0.0,
        std::f64::consts::FRAC_1_SQRT_2,
    ];
    for (proj, offset) in [(&proj_origin, 0.0_f64), (&proj_far, 10_000_000.0_f64)] {
        run_op(
            proj,
            "scene.create",
            &json!({
                "id": "cube",
                "kind": "cube",
                "size": [1.0, 1.0, 1.0],
                "translation": [offset, 0.0, 0.0]
            }),
            0,
        );
        run_op(
            proj,
            "scene.create",
            &json!({
                "id": "cam",
                "kind": "camera",
                "translation": [offset, -5.0, 0.0],
                "rotation": q_look_y,
                "near": 0.1,
                "far": 20.0,
                "vertical_fov_degrees": 45.0
            }),
            0,
        );
    }

    for (pass, bpp) in [("depth", 2usize), ("object_id", 4usize)] {
        let img_origin = tmp.path().join(format!("origin_{pass}.png"));
        let img_far = tmp.path().join(format!("far_{pass}.png"));
        for (proj, out_path) in [(&proj_origin, &img_origin), (&proj_far, &img_far)] {
            run_op(
                proj,
                "render.image",
                &json!({
                    "output": out_path.to_str().unwrap(),
                    "view": "camera:cam",
                    "width": 128,
                    "height": 128,
                    "passes": [pass],
                    "engine": "cpu",
                    "overwrite": true
                }),
                0,
            );
        }
        let (w1, h1, p1) = decode_png_pixels(&img_origin);
        let (w2, h2, p2) = decode_png_pixels(&img_far);
        assert_eq!((w1, h1), (w2, h2));
        let frac = diff_pixel_fraction(&p1, &p2, bpp);
        assert!(
            frac <= 0.001,
            "pass={pass} camera:cam differing pixel fraction {frac:.6} exceeds 0.1%"
        );

        // Also check auto-framed ortho view (`iso`).
        let iso_origin = tmp.path().join(format!("origin_iso_{pass}.png"));
        let iso_far = tmp.path().join(format!("far_iso_{pass}.png"));
        for (proj, out_path) in [(&proj_origin, &iso_origin), (&proj_far, &iso_far)] {
            run_op(
                proj,
                "render.image",
                &json!({
                    "output": out_path.to_str().unwrap(),
                    "view": "iso",
                    "width": 128,
                    "height": 128,
                    "passes": [pass],
                    "engine": "cpu",
                    "overwrite": true
                }),
                0,
            );
        }
        let (_, _, ip1) = decode_png_pixels(&iso_origin);
        let (_, _, ip2) = decode_png_pixels(&iso_far);
        let iso_frac = diff_pixel_fraction(&ip1, &ip2, bpp);
        assert!(
            iso_frac <= 0.001,
            "pass={pass} iso differing pixel fraction {iso_frac:.6} exceeds 0.1%"
        );
    }
}

/// AC 3: Two points at `x = 1e7 m` separated by `0.01 m` measure as `0.01 ± 1e-8 m`.
#[test]
fn ac3_measure_distance_at_1e7_preserves_f64_precision() {
    let tmp = TempDir::new("ac3");
    let proj = tmp.project("w.formora");
    init_project(&proj);

    run_op(
        &proj,
        "scene.create",
        &json!({"id": "p0", "kind": "empty", "translation": [10_000_000.0, 0.0, 0.0]}),
        0,
    );
    run_op(
        &proj,
        "scene.create",
        &json!({"id": "p1", "kind": "empty", "translation": [10_000_000.01, 0.0, 0.0]}),
        0,
    );

    let by_entities = run_op(
        &proj,
        "measure.distance",
        &json!({"from": "p0", "to": "p1"}),
        0,
    );
    let d1 = by_entities["result"]["distance"].as_f64().unwrap();
    assert!((d1 - 0.01).abs() <= 1e-8, "entity distance={d1}");

    let by_points = run_op(
        &proj,
        "measure.distance",
        &json!({"points": [[10_000_000.0, 0.0, 0.0], [10_000_000.01, 0.0, 0.0]]}),
        0,
    );
    let d2 = by_points["result"]["distance"].as_f64().unwrap();
    assert!((d2 - 0.01).abs() <= 1e-8, "points distance={d2}");
}

/// AC 4: Camera flying from `0` to `100 km` keeps near-camera (`<= 1 km`) `f32` error `<= 1 mm`
/// at every tick, while rebasing `origin_cell` across cell boundaries.
#[test]
fn ac4_camera_flight_0_to_100km_maintains_1mm_near_camera_precision() {
    let tmp = TempDir::new("ac4");
    let proj = tmp.project("w.formora");
    init_project(&proj);

    for (i, x) in [0.0, 25_000.0, 50_000.0, 75_000.0, 99_500.0, 100_000.0]
        .iter()
        .enumerate()
    {
        run_op(
            &proj,
            "scene.create",
            &json!({
                "id": format!("beacon_{i}"),
                "kind": "cube",
                "size": [1.0, 1.0, 1.0],
                "translation": [*x, 0.0, 0.0]
            }),
            0,
        );
    }
    run_op(&proj, "world.partition", &json!({"cell_m": 256.0}), 0);

    let waypoints: Vec<[f64; 3]> = (0..=100)
        .map(|km| [km as f64 * 1000.0, 0.0, 10.0])
        .collect();
    let flight = tmp.path().join("flight_100km.json");
    fs::write(&flight, serde_json::to_vec(&waypoints).unwrap()).unwrap();
    let report_path = tmp.path().join("report.json");
    let report_path_2 = tmp.path().join("report2.json");

    let res = run_op(
        &proj,
        "world.traverse",
        &json!({
            "path": flight.to_str().unwrap(),
            "budget_mib": 64.0,
            "load_radius_m": 1024.0,
            "report": report_path.to_str().unwrap()
        }),
        0,
    );
    assert!(
        res["result"]["origin_rebase_count"].as_u64().unwrap() >= 90,
        "expected frequent origin rebases over 100 km: {res}"
    );
    assert_eq!(res["result"]["final_origin_cell"], json!([390, 0]));
    let overall_err = res["result"]["max_near_camera_error_m"].as_f64().unwrap();
    assert!(
        overall_err <= 0.001,
        "overall near-camera error {overall_err} exceeds 1 mm"
    );

    let report_bytes_1 = fs::read(&report_path).unwrap();
    let report: Value = serde_json::from_slice(&report_bytes_1).unwrap();
    let ticks = report["ticks"].as_array().unwrap();
    assert_eq!(ticks.len(), 101);
    for tick in ticks {
        let err = tick["max_near_camera_error_m"].as_f64().unwrap();
        assert!(
            err <= 0.001,
            "tick {} near-camera error {err} exceeds 1 mm",
            tick["tick"]
        );
    }

    // Determinism: identical second run produces byte-identical report.json.
    run_op(
        &proj,
        "world.traverse",
        &json!({
            "path": flight.to_str().unwrap(),
            "budget_mib": 64.0,
            "load_radius_m": 1024.0,
            "report": report_path_2.to_str().unwrap()
        }),
        0,
    );
    assert_eq!(report_bytes_1, fs::read(&report_path_2).unwrap());
}

/// AC 5: Rebasing `origin_cell` does not change `world.locate` or `world.cells` results.
#[test]
fn ac5_origin_rebasing_preserves_world_locate_and_cells() {
    let tmp = TempDir::new("ac5");
    let proj = tmp.project("w.formora");
    init_project(&proj);

    for (id, x) in [("a", 10.0), ("b", 10_000.0), ("c", 10_200.0)] {
        run_op(
            &proj,
            "scene.create",
            &json!({"id": id, "kind": "cube", "size": [2.0, 2.0, 2.0], "translation": [x, 5.0, 1.0]}),
            0,
        );
    }
    let p_before = run_op(&proj, "world.partition", &json!({"cell_m": 256.0}), 0);
    assert_eq!(p_before["result"]["origin_cell"], json!([0, 0]));

    let locate_before = run_op(
        &proj,
        "world.locate",
        &json!({"position": [10_000.123, 5.456, 1.0]}),
        0,
    );
    let cells_before = run_op(
        &proj,
        "world.cells",
        &json!({"at": [10_000.0, 0.0, 0.0], "radius_m": 1024.0}),
        0,
    );

    let p_after = run_op(
        &proj,
        "world.partition",
        &json!({"cell_m": 256.0, "rebase_origin": [10_000.0, 0.0, 0.0]}),
        0,
    );
    assert_eq!(p_after["result"]["origin_cell"], json!([39, 0]));

    let locate_after = run_op(
        &proj,
        "world.locate",
        &json!({"position": [10_000.123, 5.456, 1.0]}),
        0,
    );
    let cells_after = run_op(
        &proj,
        "world.cells",
        &json!({"at": [10_000.0, 0.0, 0.0], "radius_m": 1024.0}),
        0,
    );

    assert_eq!(locate_before["result"], locate_after["result"]);
    assert_eq!(cells_before["result"], cells_after["result"]);
}

/// AC 6: `position x=2e8` returns `world.out_of_bounds`, exit 1, revision unchanged.
#[test]
fn ac6_out_of_bounds_position_rejected_without_revision_change() {
    let tmp = TempDir::new("ac6");
    let proj = tmp.project("w.formora");
    init_project(&proj);
    run_op(&proj, "world.partition", &json!({"cell_m": 256.0}), 0);
    let rev_before = read_revision(&proj);

    let (code, val, _) = run_cli(&[
        "world",
        "locate",
        "--project",
        proj.to_str().unwrap(),
        "--position",
        "200000000,0,0",
    ]);
    assert_eq!(code, 1, "{val}");
    assert_eq!(val["ok"], false);
    assert_eq!(val["error"]["code"], "world.out_of_bounds");
    assert_eq!(read_revision(&proj), rev_before);

    // Negative axis bound check on world.cells.
    let err_cells = run_op(
        &proj,
        "world.cells",
        &json!({"at": [-200_000_000.0, 0.0, 0.0], "radius_m": 256.0}),
        1,
    );
    assert_eq!(err_cells["error"]["code"], "world.out_of_bounds");
    assert_eq!(read_revision(&proj), rev_before);

    // Out-of-bounds rebase_origin on world.partition.
    let err_part = run_op(
        &proj,
        "world.partition",
        &json!({"cell_m": 256.0, "rebase_origin": [200_000_000.0, 0.0, 0.0]}),
        1,
    );
    assert_eq!(err_part["error"]["code"], "world.out_of_bounds");
    assert_eq!(read_revision(&proj), rev_before);

    // Out-of-bounds waypoint in world.traverse.
    let flight = tmp.path().join("bad_flight.json");
    fs::write(&flight, r#"[[0.0, 0.0, 10.0], [200000000.0, 0.0, 10.0]]"#).unwrap();
    let err_trav = run_op(
        &proj,
        "world.traverse",
        &json!({
            "path": flight.to_str().unwrap(),
            "budget_mib": 64.0,
            "load_radius_m": 256.0
        }),
        1,
    );
    assert_eq!(err_trav["error"]["code"], "world.out_of_bounds");
    assert_eq!(read_revision(&proj), rev_before);
}

/// `world.precision_check`:
/// - clean cube at `x = 1e7 m` passes (exit 0)
/// - mesh with local coordinates `> 8192 m` exits 2 with `world.local_extent`
/// - legacy entity beyond `±1e8 m` loads cleanly and exits 2 with `world.out_of_bounds`
#[test]
fn precision_check_reports_local_extent_and_out_of_bounds_exit_2() {
    let tmp = TempDir::new("pcheck");
    let proj = tmp.project("w.formora");
    init_project(&proj);

    // 1 m cube at x = 1e7 m passes precision check (exit 0).
    run_op(
        &proj,
        "scene.create",
        &json!({
            "id": "far_cube",
            "kind": "cube",
            "size": [1.0, 1.0, 1.0],
            "translation": [10_000_000.0, 0.0, 0.0]
        }),
        0,
    );
    let (code_ok, res_ok, _) = run_cli(&[
        "world",
        "precision-check",
        "--project",
        proj.to_str().unwrap(),
        "--max-error-m",
        "0.001",
    ]);
    assert_eq!(code_ok, 0, "{res_ok}");
    assert_eq!(res_ok["ok"], true);
    assert_eq!(res_ok["result"]["passed"], true);
    assert_eq!(res_ok["result"]["issues"], json!([]));

    // Mesh with local coordinate > 8192 m triggers exit 2 with `world.local_extent`.
    run_op(
        &proj,
        "mesh.set_asset",
        &json!({
            "mesh": "huge_local",
            "asset": {
                "vertices": {
                    "a": [0.0, 0.0, 0.0],
                    "b": [10000.0, 0.0, 0.0],
                    "c": [0.0, 1.0, 0.0]
                },
                "triangles": {
                    "t0": {
                        "vertices": ["a", "b", "c"],
                        "uv_layers": {},
                        "corner_normals": null,
                        "material_slot": null
                    }
                },
                "material_slots": []
            }
        }),
        0,
    );
    let (code_ext, res_ext, _) = run_cli(&[
        "world",
        "precision-check",
        "--project",
        proj.to_str().unwrap(),
        "--max-error-m",
        "0.001",
    ]);
    assert_eq!(code_ext, 2, "{res_ext}");
    assert_eq!(res_ext["ok"], true);
    assert_eq!(res_ext["result"]["passed"], false);
    let issues = res_ext["result"]["issues"].as_array().unwrap();
    assert!(
        issues
            .iter()
            .any(|i| i["code"] == "world.local_extent" && i["id"] == "huge_local"),
        "expected world.local_extent issue: {issues:?}"
    );

    // Legacy project with out-of-bounds entity loads unchanged and exits 2 with `world.out_of_bounds`.
    run_op(
        &proj,
        "scene.create",
        &json!({
            "id": "legacy_far",
            "kind": "empty",
            "translation": [200_000_000.0, 0.0, 0.0]
        }),
        0,
    );
    let (code_oob, res_oob, _) = run_cli(&[
        "world",
        "precision-check",
        "--project",
        proj.to_str().unwrap(),
        "--max-error-m",
        "0.001",
    ]);
    assert_eq!(code_oob, 2, "{res_oob}");
    assert_eq!(res_oob["ok"], true);
    assert_eq!(res_oob["result"]["passed"], false);
    let issues_oob = res_oob["result"]["issues"].as_array().unwrap();
    assert!(
        issues_oob
            .iter()
            .any(|i| i["code"] == "world.out_of_bounds" && i["id"] == "legacy_far"),
        "expected world.out_of_bounds issue: {issues_oob:?}"
    );
}
