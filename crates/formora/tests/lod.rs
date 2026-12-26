//! Acceptance tests for issue #155: cluster LOD construction and CPU view-dependent cut selection.
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("formora-lod-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn project(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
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

fn create_icosphere(project: &str, mesh: &str, radius: f64, level: u32) {
    let input = json!({
        "mesh": mesh,
        "radius": radius,
        "level": level,
    })
    .to_string();
    run_ok(&[
        "ops",
        "run",
        "mesh.primitive_ico_sphere",
        "--project",
        project,
        "--input",
        &input,
    ]);
}

fn set_camera(project: &str, id: &str, distance: f64, fov_deg: f64) {
    let input = json!({
        "id": id,
        "kind": "camera",
        "translation": [0.0, -distance, 0.0],
        "rotation_euler_degrees": [90.0, 0.0, 0.0],
        "vertical_fov_degrees": fov_deg,
        "near": 0.05,
        "far": 10_000.0,
    })
    .to_string();
    run_ok(&[
        "ops",
        "run",
        "scene.create",
        "--project",
        project,
        "--input",
        &input,
    ]);
}

#[test]
fn lod_level7_icosphere_build_cuts_monotonic_quality_distance_and_determinism() {
    let dir = TempDir::new("ico7");
    let proj_a = dir.project("a.formora");
    let p_a = proj_a.to_str().unwrap();

    // Subdivided 7 times (primitive_ico_sphere level 8: 20 * 4^7 = 327,680 triangles).
    create_icosphere(p_a, "statue", 1.0, 8);

    // Record base mesh asset hash so we verify lod.build leaves the base mesh untouched.
    let before_doc: Value =
        serde_json::from_slice(&fs::read(proj_a.join("project.json")).unwrap()).unwrap();
    let base_mesh_hash = before_doc["mesh_assets"]["statue"]["asset"]
        .as_str()
        .unwrap()
        .to_owned();

    // AC1 & AC3: build with cluster_triangles=128, threads=1.
    let build1 = run_ok(&[
        "lod",
        "build",
        "--project",
        p_a,
        "--mesh",
        "statue",
        "--cluster-triangles",
        "128",
        "--threads",
        "1",
    ]);
    let r1 = &build1["result"];
    let asset_t1 = r1["asset"].as_str().unwrap().to_owned();
    assert_eq!(asset_t1.len(), 64);
    assert_eq!(r1["base_triangles"], 327_680);
    assert!(r1["max_cluster_triangles"].as_u64().unwrap() <= 128);
    assert_eq!(r1["monotonic_violations"], 0);
    let levels = r1["level_summaries"].as_array().unwrap();
    assert!(levels.len() >= 2, "expected multi-level DAG: {levels:?}");
    assert_eq!(levels[0]["level"], 0);
    assert_eq!(levels[0]["triangles"], 327_680);

    // Base mesh is unchanged.
    let after_doc: Value =
        serde_json::from_slice(&fs::read(proj_a.join("project.json")).unwrap()).unwrap();
    assert_eq!(
        after_doc["mesh_assets"]["statue"]["asset"]
            .as_str()
            .unwrap(),
        base_mesh_hash
    );

    // AC6: rebuilding with --threads 8 yields identical SHA-256.
    let build8 = run_ok(&[
        "lod",
        "build",
        "--project",
        p_a,
        "--mesh",
        "statue",
        "--cluster-triangles",
        "128",
        "--threads",
        "8",
    ]);
    assert_eq!(build8["result"]["asset"].as_str().unwrap(), asset_t1);

    // lod.info reports matching metadata.
    let info = run_ok(&["lod", "info", "--project", p_a, "--mesh", "statue"]);
    assert_eq!(info["result"]["asset"].as_str().unwrap(), asset_t1);
    assert_eq!(info["result"]["base_triangles"], 327_680);
    assert_eq!(info["result"]["monotonic_violations"], 0);

    // AC2: 20 fixed camera distances are all closed manifold meshes (boundary_edges == 0, euler == 2).
    // AC5: doubling distance never increases selected triangles; at 64 px span, tris <= 5%.
    let fov_deg = 45.0_f64;
    let viewport = 1024_u32;
    let tan_half_fov = (fov_deg * 0.5).to_radians().tan();
    let mut prev_tris: Option<u64> = None;
    for i in 0..20 {
        let distance = 2.0 * 1.4_f64.powi(i);
        let cam_id = format!("cam_{i}");
        set_camera(p_a, &cam_id, distance, fov_deg);
        let cut = run_ok(&[
            "lod",
            "cut",
            "--project",
            p_a,
            "--mesh",
            "statue",
            "--view",
            &format!("camera:{cam_id}"),
            "--pixel-error",
            "1.0",
            "--width",
            "1024",
            "--height",
            "1024",
        ]);
        let r = &cut["result"];
        assert_eq!(
            r["boundary_edges"], 0,
            "cut at distance {distance} has boundary edges: {r}"
        );
        assert_eq!(
            r["non_manifold_edges"], 0,
            "cut at distance {distance} has non-manifold edges: {r}"
        );
        assert_eq!(
            r["euler_characteristic"], 2,
            "cut at distance {distance} has wrong euler characteristic: {r}"
        );
        let tris = r["total_triangles"].as_u64().unwrap();
        assert!(tris > 0);
        if let Some(prev) = prev_tris {
            assert!(
                tris <= prev,
                "distance {distance} selected {tris} > previous {prev}"
            );
        }
        prev_tris = Some(tris);
    }

    // Explicit doubling check (distances: 2.5, 5, 10, 20, 40, 80).
    let mut dbl_prev: Option<u64> = None;
    for (idx, dist) in [2.5, 5.0, 10.0, 20.0, 40.0, 80.0].into_iter().enumerate() {
        let cam_id = format!("dbl_{idx}");
        set_camera(p_a, &cam_id, dist, fov_deg);
        let cut = run_ok(&[
            "lod",
            "cut",
            "--project",
            p_a,
            "--mesh",
            "statue",
            "--view",
            &format!("camera:{cam_id}"),
            "--pixel-error",
            "1.0",
        ]);
        let tris = cut["result"]["total_triangles"].as_u64().unwrap();
        if let Some(prev) = dbl_prev {
            assert!(
                tris <= prev,
                "doubling distance to {dist} increased triangles: {prev} -> {tris}"
            );
        }
        dbl_prev = Some(tris);
    }

    // Distance where diameter (2.0 m) spans 64 px on a 1024 px vertical viewport.
    let dist_64px = (2.0 * viewport as f64) / (2.0 * 64.0 * tan_half_fov);
    set_camera(p_a, "cam_64px", dist_64px, fov_deg);
    let cut_64 = run_ok(&[
        "lod",
        "cut",
        "--project",
        p_a,
        "--mesh",
        "statue",
        "--view",
        "camera:cam_64px",
        "--pixel-error",
        "1.0",
        "--width",
        "1024",
        "--height",
        "1024",
    ]);
    let tris_64 = cut_64["result"]["total_triangles"].as_u64().unwrap();
    let max_5pct = 327_680_u64 * 5 / 100;
    assert!(
        tris_64 <= max_5pct,
        "at 64 px span selected {tris_64} triangles, expected <= {max_5pct} (5%): {}",
        cut_64["result"]
    );

    // AC4: pixel_error = 1.0 rendered at 1024x1024 vs full-res level 0.
    set_camera(p_a, "cam_close", 3.5, fov_deg);
    let cut_cmp = run_ok(&[
        "lod",
        "cut",
        "--project",
        p_a,
        "--mesh",
        "statue",
        "--view",
        "camera:cam_close",
        "--pixel-error",
        "1.0",
        "--width",
        "1024",
        "--height",
        "1024",
        "--compare-full-res",
    ]);
    let cmp = &cut_cmp["result"]["comparison"];
    let mismatch = cmp["silhouette_mismatch_pixels"].as_u64().unwrap();
    let perimeter = cmp["silhouette_perimeter_pixels"].as_u64().unwrap();
    let mean_deg = cmp["mean_normal_angle_degrees"].as_f64().unwrap();
    assert!(perimeter > 0, "expected non-empty silhouette: {cmp}");
    assert!(
        mismatch <= perimeter,
        "silhouette mismatch {mismatch} > perimeter {perimeter}: {cmp}"
    );
    assert!(
        mean_deg <= 3.0,
        "mean normal angle {mean_deg} deg > 3.0 deg: {cmp}"
    );
}

#[test]
fn lod_stale_and_error_cases() {
    let dir = TempDir::new("errors");
    let proj = dir.project("e.formora");
    let p = proj.to_str().unwrap();

    // Missing mesh -> mesh.not_found.
    run_err(
        &["lod", "build", "--project", p, "--mesh", "ghost"],
        "mesh.not_found",
    );

    // Build on a level-3 icosphere (1,280 tris).
    create_icosphere(p, "ball", 1.0, 3);
    // Missing LOD -> lod.not_found.
    run_err(
        &["lod", "info", "--project", p, "--mesh", "ball"],
        "lod.not_found",
    );

    // Out-of-range cluster_triangles -> input.invalid.
    run_err(
        &[
            "lod",
            "build",
            "--project",
            p,
            "--mesh",
            "ball",
            "--cluster-triangles",
            "16",
        ],
        "input.invalid",
    );
    run_err(
        &[
            "lod",
            "build",
            "--project",
            p,
            "--mesh",
            "ball",
            "--cluster-triangles",
            "512",
        ],
        "input.invalid",
    );

    // Valid build succeeds.
    run_ok(&[
        "lod",
        "build",
        "--project",
        p,
        "--mesh",
        "ball",
        "--cluster-triangles",
        "64",
    ]);
    run_ok(&["lod", "info", "--project", p, "--mesh", "ball"]);
    run_ok(&[
        "lod",
        "cut",
        "--project",
        p,
        "--mesh",
        "ball",
        "--view",
        "front",
    ]);

    // Modifying the base mesh makes lod.info and lod.cut return lod.stale.
    run_ok(&[
        "ops",
        "run",
        "mesh.create",
        "--project",
        p,
        "--input",
        &json!({
            "mesh": "ball",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            "faces": [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]]
        })
        .to_string(),
    ]);
    run_err(
        &["lod", "info", "--project", p, "--mesh", "ball"],
        "lod.stale",
    );
    run_err(
        &[
            "lod",
            "cut",
            "--project",
            p,
            "--mesh",
            "ball",
            "--view",
            "front",
        ],
        "lod.stale",
    );

    // Empty mesh -> lod.unsupported_mesh.
    let empty_proj = dir.project("empty.formora");
    let ep = empty_proj.to_str().unwrap();
    run_ok(&[
        "ops",
        "run",
        "mesh.create",
        "--project",
        ep,
        "--input",
        &json!({
            "mesh": "empty_mesh",
            "positions": [],
            "faces": []
        })
        .to_string(),
    ]);
    run_err(
        &["lod", "build", "--project", ep, "--mesh", "empty_mesh"],
        "lod.unsupported_mesh",
    );

    // Non-manifold mesh (3 triangles sharing edge 0-1) -> lod.unsupported_mesh.
    run_ok(&[
        "ops",
        "run",
        "mesh.create",
        "--project",
        ep,
        "--input",
        &json!({
            "mesh": "non_manifold",
            "positions": [
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, -1.0, 0.0],
                [0.0, 0.0, 1.0]
            ],
            "faces": [[0, 1, 2], [0, 1, 3], [0, 1, 4]]
        })
        .to_string(),
    ]);
    run_err(
        &["lod", "build", "--project", ep, "--mesh", "non_manifold"],
        "lod.unsupported_mesh",
    );
}
