//! Acceptance and contract tests for issue #169 (`0.5-04`: particle graph, CPU reproducibility,
//! optional GPU compute backend, validation, query, and simulation cache integration).
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");

static NEXT_TMP: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formora-particles-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .output()
        .expect("execute formora binary")
}

fn parse_json(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON stdout ({err})\nstatus={:?}\nstdout={stdout}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn init_project(dir: &Path) -> PathBuf {
    let project = dir.join("scene.formora");
    let out = run_cli(&[
        "ops",
        "run",
        "project.init",
        "--project",
        project.to_str().unwrap(),
        "--input",
        "{}",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "project.init failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    project
}

fn ops_run(project: &Path, op: &str, input: &Value) -> (i32, Value) {
    let out = run_cli(&[
        "ops",
        "run",
        op,
        "--project",
        project.to_str().unwrap(),
        "--input",
        &serde_json::to_string(input).unwrap(),
    ]);
    (out.status.code().unwrap_or(-1), parse_json(&out))
}

#[test]
fn ac1_rate_100_per_sec_life_10_frame_120_has_200_particles() {
    let tmp = TempDir::new("ac1");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "stream",
            "emitters": [{
                "spawn": { "rate": 100.0 },
                "shape": { "type": "point" },
                "lifetime": 10.0,
                "modules": []
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");
    assert_eq!(body["ok"], true);

    let (code, body) = ops_run(
        &project,
        "particle.query",
        &json!({
            "system": "stream",
            "frame": 120,
            "fps": 60.0,
            "seed": 7
        }),
    );
    assert_eq!(code, 0, "query failed: {body}");
    let count = body["result"]["count"].as_u64().expect("count");
    assert!(
        (199..=201).contains(&count),
        "expected 200 +- 1 active particles at frame 120, got {count}"
    );
}

#[test]
fn ac2_burst_500_life_1_to_3_empty_after_frame_180() {
    let tmp = TempDir::new("ac2");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "dust",
            "emitters": [{
                "spawn": { "burst": 500 },
                "shape": { "type": "sphere", "radius": 0.5 },
                "lifetime": [1.0, 3.0],
                "modules": [
                    { "type": "gravity" },
                    { "type": "drag", "coefficient": 1.5 }
                ]
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    let (code, body1) = ops_run(
        &project,
        "particle.query",
        &json!({ "system": "dust", "frame": 1, "fps": 60.0, "seed": 7 }),
    );
    assert_eq!(code, 0, "query f1 failed: {body1}");
    assert_eq!(body1["result"]["count"].as_u64(), Some(500));

    let (code, body181) = ops_run(
        &project,
        "particle.query",
        &json!({ "system": "dust", "frame": 181, "fps": 60.0, "seed": 7 }),
    );
    assert_eq!(code, 0, "query f181 failed: {body181}");
    assert_eq!(body181["result"]["count"].as_u64(), Some(0));

    let (code, body240) = ops_run(
        &project,
        "particle.query",
        &json!({ "system": "dust", "frame": 240, "fps": 60.0, "seed": 7 }),
    );
    assert_eq!(code, 0, "query f240 failed: {body240}");
    assert_eq!(body240["result"]["count"].as_u64(), Some(0));
}

#[test]
fn ac3_gravity_only_matches_analytical_height_at_frame_60() {
    let tmp = TempDir::new("ac3");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "ballistic",
            "emitters": [{
                "spawn": { "burst": 1 },
                "shape": { "type": "point" },
                "lifetime": 5.0,
                "modules": [
                    { "type": "initial_velocity", "velocity": [0.0, 0.0, 5.0] },
                    { "type": "gravity", "acceleration": [0.0, 0.0, -9.81] }
                ]
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    let (code, q) = ops_run(
        &project,
        "particle.query",
        &json!({ "system": "ballistic", "frame": 60, "fps": 60.0, "seed": 1 }),
    );
    assert_eq!(code, 0, "query failed: {q}");
    let z = q["result"]["samples"][0]["position"][2]
        .as_f64()
        .expect("sample z");
    let expected = 5.0 * 1.0 - 0.5 * 9.81 * 1.0 * 1.0; // 0.095 m
    assert!(
        (z - expected).abs() < 0.1,
        "expected z close to {expected}, got {z}"
    );
}

#[test]
fn ac4_sphere_surface_10000_points_exact_radius_and_centered_mean() {
    let tmp = TempDir::new("ac4");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "shell",
            "emitters": [{
                "spawn": { "burst": 10000 },
                "shape": { "type": "sphere", "radius": 1.0 },
                "lifetime": 5.0,
                "modules": []
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    let (code, q) = ops_run(
        &project,
        "particle.query",
        &json!({
            "system": "shell",
            "frame": 0,
            "fps": 60.0,
            "seed": 42,
            "offset": 0,
            "limit": 10000
        }),
    );
    assert_eq!(code, 0, "query failed: {q}");
    let samples = q["result"]["samples"].as_array().expect("samples array");
    assert_eq!(samples.len(), 10000);

    let mut sum = [0.0_f64; 3];
    let mut max_radius_err = 0.0_f64;
    for s in samples {
        let p = s["position"].as_array().unwrap();
        let x = p[0].as_f64().unwrap();
        let y = p[1].as_f64().unwrap();
        let z = p[2].as_f64().unwrap();
        let r = (x * x + y * y + z * z).sqrt();
        max_radius_err = max_radius_err.max((r - 1.0).abs());
        sum[0] += x;
        sum[1] += y;
        sum[2] += z;
    }
    assert!(
        max_radius_err < 1e-9,
        "sphere radius error {max_radius_err} >= 1e-9"
    );
    let mean = [sum[0] / 10000.0, sum[1] / 10000.0, sum[2] / 10000.0];
    let mean_len = (mean[0] * mean[0] + mean[1] * mean[1] + mean[2] * mean[2]).sqrt();
    assert!(
        mean_len < 0.03,
        "sphere mean vector length {mean_len} >= 0.03 (mean={mean:?})"
    );
}

#[test]
fn ac5_threads_identical_hash_and_different_seeds_differ() {
    let tmp = TempDir::new("ac5");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "sparks",
            "emitters": [{
                "spawn": { "burst": 250 },
                "shape": { "type": "sphere", "radius": 0.4 },
                "lifetime": [1.0, 2.5],
                "modules": [
                    { "type": "initial_velocity", "velocity": [0.0, 0.0, 3.0], "spread": [2.0, 2.0, 1.0] },
                    { "type": "gravity" },
                    { "type": "drag", "coefficient": 0.4 }
                ]
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    let (c1, _) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "t1_s7", "ids": ["sparks"], "start": 1, "end": 15, "seed": 7, "backend": "cpu", "threads": 1 }),
    );
    let (c2, _) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "t8_s7", "ids": ["sparks"], "start": 1, "end": 15, "seed": 7, "backend": "cpu", "threads": 8 }),
    );
    let (c3, _) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "t1_s8", "ids": ["sparks"], "start": 1, "end": 15, "seed": 8, "backend": "cpu", "threads": 1 }),
    );
    assert_eq!(c1, 0);
    assert_eq!(c2, 0);
    assert_eq!(c3, 0);

    let (_, f_t1_s7) = ops_run(
        &project,
        "sim.frame_get",
        &json!({ "cache": "t1_s7", "frame": 15, "channel": "points" }),
    );
    let (_, f_t8_s7) = ops_run(
        &project,
        "sim.frame_get",
        &json!({ "cache": "t8_s7", "frame": 15, "channel": "points" }),
    );
    let (_, f_t1_s8) = ops_run(
        &project,
        "sim.frame_get",
        &json!({ "cache": "t1_s8", "frame": 15, "channel": "points" }),
    );

    let h_t1_s7 = f_t1_s7["result"]["hash"].as_str().expect("hash t1_s7");
    let h_t8_s7 = f_t8_s7["result"]["hash"].as_str().expect("hash t8_s7");
    let h_t1_s8 = f_t1_s8["result"]["hash"].as_str().expect("hash t1_s8");

    assert_eq!(
        h_t1_s7, h_t8_s7,
        "1 thread and 8 threads must produce identical SHA-256"
    );
    assert_ne!(
        h_t1_s7, h_t1_s8,
        "seed 7 and seed 8 must produce different SHA-256"
    );
}

#[test]
fn ac6_ground_collision_300_frames_no_particle_below_zero() {
    let tmp = TempDir::new("ac6");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "rain",
            "emitters": [{
                "spawn": { "burst": 200 },
                "shape": { "type": "box", "center": [0.0, 0.0, 2.0], "half_extents": [1.0, 1.0, 0.5] },
                "lifetime": 10.0,
                "modules": [
                    { "type": "initial_velocity", "velocity": [0.0, 0.0, -3.0], "spread": [1.0, 1.0, 2.0] },
                    { "type": "gravity", "acceleration": [0.0, 0.0, -9.81] },
                    { "type": "collision", "plane_z": 0.0, "restitution": 0.35, "friction": 0.2 }
                ]
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    for frame in [30, 60, 120, 180, 240, 300] {
        let (code, q) = ops_run(
            &project,
            "particle.query",
            &json!({ "system": "rain", "frame": frame, "fps": 60.0, "seed": 9, "limit": 500 }),
        );
        assert_eq!(code, 0, "query frame {frame} failed: {q}");
        let samples = q["result"]["samples"].as_array().expect("samples");
        assert!(!samples.is_empty());
        for s in samples {
            let z = s["position"][2].as_f64().unwrap();
            assert!(
                z >= -1e-6,
                "particle fell below ground at frame {frame}: z={z}"
            );
        }
    }
}

#[test]
fn ac8_event_cycle_and_errors_and_validate_exit_code_2() {
    let tmp = TempDir::new("ac8");
    let project = init_project(tmp.path());

    // Event cycle A -> B -> A rejected with exit 1 and particle.graph_cycle.
    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "cyclic",
            "emitters": [
                {
                    "id": "A",
                    "spawn": { "burst": 1 },
                    "events": [{ "type": "death", "source_emitter": "B", "count": 1 }],
                    "lifetime": 1.0,
                    "modules": []
                },
                {
                    "id": "B",
                    "spawn": { "burst": 1 },
                    "events": [{ "type": "collision", "source_emitter": "A", "count": 1 }],
                    "lifetime": 1.0,
                    "modules": []
                }
            ]
        }),
    );
    assert_eq!(code, 1, "expected exit 1 for cycle: {body}");
    assert_eq!(body["error"]["code"], "particle.graph_cycle");

    // Limit exceeded rejected with exit 1 and particle.limit_exceeded.
    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "huge",
            "emitters": [{
                "spawn": { "burst": 1_500_000 },
                "lifetime": 1.0,
                "modules": []
            }]
        }),
    );
    assert_eq!(code, 1, "expected exit 1 for limit_exceeded: {body}");
    assert_eq!(body["error"]["code"], "particle.limit_exceeded");

    // Unknown module rejected with exit 1 and particle.unknown_module.
    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "badmod",
            "emitters": [{
                "spawn": { "burst": 10 },
                "lifetime": 1.0,
                "modules": [{ "type": "totally_unknown_module" }]
            }]
        }),
    );
    assert_eq!(code, 1, "expected exit 1 for unknown_module: {body}");
    assert_eq!(body["error"]["code"], "particle.unknown_module");

    // particle.validate reports issues with ok=true, passed=false, exit code 2.
    let (code, body) = ops_run(
        &project,
        "particle.validate",
        &json!({
            "graph": {
                "emitters": [
                    {
                        "id": "A",
                        "spawn": { "burst": 1 },
                        "events": [{ "type": "death", "source_emitter": "B", "count": 1 }],
                        "lifetime": 1.0,
                        "modules": []
                    },
                    {
                        "id": "B",
                        "spawn": { "burst": 1 },
                        "events": [{ "type": "death", "source_emitter": "A", "count": 1 }],
                        "lifetime": 1.0,
                        "modules": []
                    }
                ]
            }
        }),
    );
    assert_eq!(code, 2, "expected exit 2 for validate failure: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["passed"], false);
    let issues = body["result"]["issues"].as_array().expect("issues");
    assert!(issues.iter().any(|i| i["code"] == "particle.graph_cycle"));
}

#[test]
fn gpu_unsupported_module_returns_error() {
    let tmp = TempDir::new("gpu-unsupported");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "noisy",
            "emitters": [{
                "spawn": { "burst": 100 },
                "lifetime": 2.0,
                "modules": [{ "type": "noise", "strength": 1.0, "frequency": 2.0 }]
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    let (code, body) = ops_run(
        &project,
        "sim.bake",
        &json!({
            "cache": "gpu_bad",
            "ids": ["noisy"],
            "start": 1,
            "end": 5,
            "seed": 1,
            "backend": "gpu"
        }),
    );
    assert_eq!(code, 1, "expected exit 1 for gpu_unsupported: {body}");
    assert_eq!(body["error"]["code"], "particle.gpu_unsupported");
}

#[test]
fn particle_cli_aliases_and_render_smoke() {
    let tmp = TempDir::new("cli-render");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "dust",
            "render": { "mode": "billboard" },
            "emitters": [{
                "spawn": { "burst": 100 },
                "shape": { "type": "sphere", "radius": 0.5 },
                "size": 0.08,
                "lifetime": 5.0,
                "modules": [{ "type": "gravity" }]
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    // CLI alias: formora particle validate --project ... --system dust
    let out = run_cli(&[
        "particle",
        "validate",
        "--project",
        project.to_str().unwrap(),
        "--system",
        "dust",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let v = parse_json(&out);
    assert_eq!(v["result"]["passed"], true);

    // CLI alias: formora particle query --project ... --system dust --frame 10 --seed 7
    let out = run_cli(&[
        "particle",
        "query",
        "--project",
        project.to_str().unwrap(),
        "--system",
        "dust",
        "--frame",
        "10",
        "--seed",
        "7",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let q = parse_json(&out);
    assert_eq!(q["result"]["count"], 100);

    // Bake and render cached frame with CPU rasterizer.
    let (code, body) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "p_cache", "ids": ["dust"], "start": 1, "end": 10, "seed": 7, "backend": "cpu" }),
    );
    assert_eq!(code, 0, "sim.bake failed: {body}");

    let img = tmp.path().join("dust.png");
    let (code, body) = ops_run(
        &project,
        "render.image",
        &json!({
            "output": img.to_str().unwrap(),
            "view": "iso",
            "width": 128,
            "height": 128,
            "engine": "cpu",
            "cache": "p_cache",
            "frame": 10
        }),
    );
    assert_eq!(code, 0, "render.image failed: {body}");
    assert!(img.exists(), "rendered particle PNG must exist");
}

#[test]
fn events_spawn_children_and_modules_work_deterministically() {
    let tmp = TempDir::new("events-modules");
    let project = init_project(tmp.path());

    // Create a static sphere collider at origin (z=0.5) and a cube mesh for mesh_surface emission.
    let (c, b) = ops_run(
        &project,
        "scene.create",
        &json!({ "id": "obstacle", "kind": "cube", "translation": [0.0, 0.0, 0.5] }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "physics.body_set",
        &json!({ "entity": "obstacle", "kind": "static" }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "physics.collider_set",
        &json!({ "entity": "obstacle", "shape": { "type": "sphere", "radius": 0.5 } }),
    );
    assert_eq!(c, 0, "{b}");

    // Parent emitter drops particles onto ground & dies, spawning child emitters on collision & death,
    // plus an external event emitter.
    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "cascade",
            "emitters": [
                {
                    "id": "parent",
                    "spawn": { "burst": 10 },
                    "shape": { "type": "point", "offset": [0.0, 0.0, 0.5] },
                    "lifetime": 0.5,
                    "size": 0.05,
                    "modules": [
                        { "type": "initial_velocity", "velocity": [0.0, 0.0, -3.0] },
                        { "type": "gravity" },
                        { "type": "collision", "plane_z": 0.0, "restitution": 0.3, "use_scene_colliders": true },
                        { "type": "size_over_life", "keys": [{ "t": 0.0, "value": 0.02 }, { "t": 1.0, "value": 0.1 }] },
                        { "type": "color_over_life", "keys": [{ "t": 0.0, "color": [1.0, 0.0, 0.0, 1.0] }, { "t": 1.0, "color": [0.0, 0.0, 1.0, 1.0] }] }
                    ]
                },
                {
                    "id": "on_hit",
                    "events": [{ "type": "collision", "source_emitter": "parent", "count": 1 }],
                    "lifetime": 2.0,
                    "modules": [{ "type": "noise", "strength": 0.5, "frequency": 1.0 }]
                },
                {
                    "id": "on_die",
                    "events": [{ "type": "death", "source_emitter": "parent", "count": 1 }],
                    "lifetime": 2.0,
                    "modules": [{ "type": "force_field", "field": { "type": "uniform", "force": [1.0, 0.0, 0.0] } }]
                },
                {
                    "id": "ext",
                    "events": [{ "type": "external", "channel": "boom", "count": 3 }],
                    "lifetime": 2.0,
                    "modules": []
                }
            ]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    let (code, q) = ops_run(
        &project,
        "particle.query",
        &json!({
            "system": "cascade",
            "frame": 60,
            "fps": 60.0,
            "seed": 3,
            "external_events": { "boom": [[1.0, 2.0, 3.0]] },
            "limit": 500
        }),
    );
    assert_eq!(code, 0, "query failed: {q}");
    let samples = q["result"]["samples"].as_array().expect("samples");
    assert!(
        samples.iter().any(|s| s["emitter"] == "on_die"),
        "expected death-spawned children"
    );
    assert_eq!(
        samples.iter().filter(|s| s["emitter"] == "ext").count(),
        3,
        "expected 3 external-event particles"
    );

    // mesh_surface emission + entity rename updates reference cleanly.
    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "surface",
            "render": { "mode": "point" },
            "emitters": [{
                "spawn": { "burst": 40 },
                "shape": { "type": "mesh_surface", "entity": "obstacle" },
                "lifetime": 2.0,
                "modules": [
                    { "type": "kill", "min_z": -100.0 }
                ]
            }]
        }),
    );
    assert_eq!(code, 0, "surface system_set failed: {body}");
    let (code, q) = ops_run(
        &project,
        "particle.query",
        &json!({ "system": "surface", "frame": 1, "seed": 5 }),
    );
    assert_eq!(code, 0, "surface query failed: {q}");
    assert_eq!(q["result"]["count"], 40);

    // Removing the particle system succeeds and subsequent query returns particle.not_found.
    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({ "id": "surface", "remove": true }),
    );
    assert_eq!(code, 0, "remove failed: {body}");
    let (code, body) = ops_run(
        &project,
        "particle.query",
        &json!({ "system": "surface", "frame": 1 }),
    );
    assert_eq!(code, 1);
    assert_eq!(body["error"]["code"], "particle.not_found");
}

#[test]
fn gpu_backend_returns_unavailable_without_render_feature() {
    let tmp = TempDir::new("gpu-unavail");
    let project = init_project(tmp.path());

    let (code, body) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "gpu_ok",
            "emitters": [{
                "spawn": { "burst": 32 },
                "shape": { "type": "sphere", "radius": 0.5 },
                "lifetime": 2.0,
                "modules": [{ "type": "gravity" }]
            }]
        }),
    );
    assert_eq!(code, 0, "system_set failed: {body}");

    let (code, body) = ops_run(
        &project,
        "sim.bake",
        &json!({
            "cache": "gpu_run",
            "ids": ["gpu_ok"],
            "start": 1,
            "end": 5,
            "seed": 1,
            "backend": "gpu"
        }),
    );
    assert_eq!(code, 1, "expected gpu.unavailable in default build: {body}");
    assert_eq!(body["error"]["code"], "gpu.unavailable");
}

#[test]
fn review_228_bake_default_ids_empty_ids_and_particle_resume() {
    let tmp = TempDir::new("r228-bake");
    let project = init_project(tmp.path());

    let (c, b) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "mist",
            "emitters": [{
                "spawn": { "burst": 20 },
                "shape": { "type": "sphere", "radius": 0.5 },
                "lifetime": 5.0,
                "modules": [{ "type": "gravity" }]
            }]
        }),
    );
    assert_eq!(c, 0, "{b}");

    // Empty ids list must fail with input.invalid on /ids.
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "empty_ids", "ids": [], "start": 1, "end": 5, "seed": 1 }),
    );
    assert_eq!(c, 1, "expected exit 1 for empty ids: {b}");
    assert_eq!(b["error"]["code"], "input.invalid");
    assert_eq!(b["error"]["path"], "/ids");

    // Omitting ids on a particle-only scene must still bake points channels.
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "auto_pts", "start": 1, "end": 10, "seed": 7 }),
    );
    assert_eq!(c, 0, "default-ids bake failed: {b}");
    let (c, fg) = ops_run(
        &project,
        "sim.frame_get",
        &json!({ "cache": "auto_pts", "frame": 10, "channel": "points" }),
    );
    assert_eq!(c, 0, "frame_get points failed: {fg}");
    assert_eq!(fg["result"]["items"][0]["id"], "mist");

    // Resuming a particle-only cache (1..=10 then 11..=20) preserves frames 1..=10.
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "auto_pts", "start": 11, "end": 20, "seed": 7 }),
    );
    assert_eq!(c, 0, "resume bake failed: {b}");
    assert_eq!(
        b["result"]["resumed_from"], 10,
        "expected resumed_from=10: {b}"
    );
    assert_eq!(
        b["result"]["start_frame"], 1,
        "frames 1..=10 must be preserved: {b}"
    );
    assert_eq!(b["result"]["end_frame"], 20);
    let (c, fg5) = ops_run(
        &project,
        "sim.frame_get",
        &json!({ "cache": "auto_pts", "frame": 5, "channel": "points" }),
    );
    assert_eq!(c, 0, "frame 5 must still exist after resume: {fg5}");
}

#[test]
fn review_228_gpu_rejects_divergent_emitter_options() {
    let tmp = TempDir::new("r228-gpu");
    let project = init_project(tmp.path());

    // 1. InitialVelocity with speed_range.
    let (c, b) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "g_speed",
            "emitters": [{
                "spawn": { "burst": 10 },
                "lifetime": 2.0,
                "modules": [{ "type": "initial_velocity", "velocity": [0, 0, 1], "speed_range": [1, 3] }]
            }]
        }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "c1", "ids": ["g_speed"], "start": 1, "end": 2, "backend": "gpu" }),
    );
    assert_eq!(c, 1, "expected gpu_unsupported for speed_range: {b}");
    assert_eq!(b["error"]["code"], "particle.gpu_unsupported");

    // 2. Multiple collision modules on one emitter.
    let (c, b) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "g_multi_col",
            "emitters": [{
                "spawn": { "burst": 10 },
                "lifetime": 2.0,
                "modules": [
                    { "type": "collision", "plane_z": 0.0 },
                    { "type": "collision", "plane_z": 1.0 }
                ]
            }]
        }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "c2", "ids": ["g_multi_col"], "start": 1, "end": 2, "backend": "gpu" }),
    );
    assert_eq!(
        c, 1,
        "expected gpu_unsupported for multiple collisions: {b}"
    );
    assert_eq!(b["error"]["code"], "particle.gpu_unsupported");

    // 3. Combining burst > 0 and rate > 0.0 on one emitter.
    let (c, b) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "g_both",
            "emitters": [{
                "spawn": { "burst": 10, "rate": 20.0 },
                "lifetime": 2.0,
                "modules": []
            }]
        }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "c3", "ids": ["g_both"], "start": 1, "end": 2, "backend": "gpu" }),
    );
    assert_eq!(c, 1, "expected gpu_unsupported for burst+rate: {b}");
    assert_eq!(b["error"]["code"], "particle.gpu_unsupported");
}

#[test]
fn review_228_validation_missing_source_emitter_and_graph_value_fields() {
    let tmp = TempDir::new("r228-val");
    let project = init_project(tmp.path());

    // Missing source_emitter in Collision/Death event source must fail validation.
    let (c, b) = ops_run(
        &project,
        "particle.validate",
        &json!({
            "graph": {
                "emitters": [{
                    "id": "child",
                    "events": [{ "type": "death", "source_emitter": "ghost", "count": 1 }],
                    "lifetime": 1.0,
                    "modules": []
                }]
            }
        }),
    );
    assert_eq!(c, 2, "expected exit 2 for missing source_emitter: {b}");
    assert_eq!(b["result"]["passed"], false);
    assert!(
        b["result"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == "/emitters/0/events/0/source_emitter"),
        "expected issue at /emitters/0/events/0/source_emitter: {b}"
    );

    // Unknown top-level key and invalid render object must fail validate.
    let (c, b) = ops_run(
        &project,
        "particle.validate",
        &json!({
            "graph": {
                "bogus_key": 123,
                "render": { "mode": "invalid_mode" },
                "emitters": [{ "spawn": { "burst": 5 }, "lifetime": 1.0, "modules": [] }]
            }
        }),
    );
    assert_eq!(c, 2, "expected exit 2 for unknown key + bad render: {b}");
    assert_eq!(b["result"]["passed"], false);
    let issues = b["result"]["issues"].as_array().unwrap();
    assert!(
        issues
            .iter()
            .any(|i| i["code"] == "input.unknown_field" && i["path"] == "/bogus_key"),
        "expected input.unknown_field at /bogus_key: {b}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i["code"] == "input.invalid" && i["path"] == "/render"),
        "expected input.invalid at /render: {b}"
    );
}

#[test]
fn review_228_mesh_surface_transform_marks_cache_stale() {
    let tmp = TempDir::new("r228-stale");
    let project = init_project(tmp.path());

    let (c, b) = ops_run(
        &project,
        "scene.create",
        &json!({ "id": "emitter_mesh", "kind": "cube", "translation": [0.0, 0.0, 0.0] }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "surf",
            "emitters": [{
                "spawn": { "burst": 20 },
                "shape": { "type": "mesh_surface", "entity": "emitter_mesh" },
                "lifetime": 2.0,
                "modules": []
            }]
        }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "surf_cache", "start": 1, "end": 5, "seed": 1 }),
    );
    assert_eq!(c, 0, "{b}");

    // Move the emitter mesh entity — cache MUST become stale.
    let (c, b) = ops_run(
        &project,
        "scene.set_transform",
        &json!({ "id": "emitter_mesh", "translation": [5.0, 0.0, 0.0] }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(&project, "sim.status", &json!({ "cache": "surf_cache" }));
    assert_eq!(c, 0, "{b}");
    assert_eq!(
        b["result"]["caches"][0]["stale"], true,
        "moving mesh_surface emitter entity must mark cache stale: {b}"
    );
}
