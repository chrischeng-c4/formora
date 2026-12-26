//! Integration tests for Voronoi fracture, damage/clusters, particle event coupling,
//! determinism, error contracts, and Epic #6 E2E acceptance. See `docs/fracture.md`.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("formora-fracture-{label}-{pid}-{id}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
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
    Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .output()
        .expect("failed to execute formora binary")
}

fn parse_json(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not valid JSON ({e}):\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn init_project(dir: &Path) -> PathBuf {
    let project = dir.join("wall.formora");
    let p = project.to_str().unwrap();
    let out = run_cli(&["project", "init", "--project", p]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "project init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    project
}

fn ops_run(project: &Path, op: &str, input: &Value) -> (i32, Value) {
    let p = project.to_str().unwrap();
    let payload = serde_json::to_string(input).unwrap();
    let out = run_cli(&["ops", "run", op, "--project", p, "--input", &payload]);
    let code = out.status.code().unwrap_or(-1);
    (code, parse_json(&out))
}

fn setup_wall_and_ground(project: &Path) {
    let (c, b) = ops_run(
        project,
        "mesh.primitive_cube",
        &json!({ "mesh": "wall", "size": [4.0, 0.2, 3.0], "translation": [0.0, 0.0, 1.5] }),
    );
    assert_eq!(c, 0, "wall create failed: {b}");
    let (c, b) = ops_run(
        project,
        "mesh.primitive_cube",
        &json!({ "mesh": "ground", "size": [20.0, 20.0, 0.2], "translation": [0.0, 0.0, -0.1] }),
    );
    assert_eq!(c, 0, "ground create failed: {b}");
    let (c, b) = ops_run(
        project,
        "physics.body_set",
        &json!({ "entity": "ground", "kind": "static" }),
    );
    assert_eq!(c, 0, "ground body_set failed: {b}");
    let (c, b) = ops_run(
        project,
        "physics.collider_set",
        &json!({ "entity": "ground", "shape": { "type": "box", "half_extents": [10.0, 10.0, 0.1] } }),
    );
    assert_eq!(c, 0, "ground collider_set failed: {b}");
}

#[test]
fn ac1_ac2_ac3_wall_50_pieces_volume_euler_manifold_and_seed_determinism() {
    let tmp = TempDir::new("ac1-2-3");
    let project = init_project(tmp.path());
    setup_wall_and_ground(&project);

    // Record original wall mesh inspection to prove it is preserved untouched.
    let (c, orig_before) = ops_run(&project, "scene.inspect", &json!({ "mesh": "wall" }));
    assert_eq!(c, 0, "inspect before failed: {orig_before}");

    // Fracture into 50 pieces with seed 11 via CLI alias.
    let p = project.to_str().unwrap();
    let out = run_cli(&[
        "fracture",
        "create",
        "--project",
        p,
        "--entity",
        "wall",
        "--pieces",
        "50",
        "--seed",
        "11",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fracture create failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let res = parse_json(&out);
    assert_eq!(res["result"]["pieces"], 50);
    let total_vol = res["result"]["total_volume"].as_f64().unwrap();
    let rel_err = (total_vol - 2.4).abs() / 2.4;
    assert!(
        rel_err < 1e-6,
        "expected total volume 2.4 m^3 (rel err < 1e-6), got {total_vol} (rel err {rel_err})"
    );
    assert_eq!(res["result"]["euler_all_two"], true, "{res}");
    assert_eq!(res["result"]["all_closed_manifold"], true, "{res}");
    assert!(res["result"]["links"].as_u64().unwrap() > 0);
    let hash_a = res["result"]["data_hash"].as_str().unwrap().to_owned();

    // Original wall mesh must be untouched.
    let (c, orig_after) = ops_run(&project, "scene.inspect", &json!({ "mesh": "wall" }));
    assert_eq!(c, 0, "inspect after failed: {orig_after}");
    assert_eq!(
        orig_before["result"]["mesh_asset"],
        orig_after["result"]["mesh_asset"]
    );

    // Same seed produces identical data_hash.
    let (c, res_same) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "wall", "pieces": 50, "seed": 11 }),
    );
    assert_eq!(c, 0, "{res_same}");
    assert_eq!(res_same["result"]["data_hash"].as_str().unwrap(), hash_a);

    // Different seed produces different data_hash.
    let (c, res_diff) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "wall", "pieces": 50, "seed": 12 }),
    );
    assert_eq!(c, 0, "{res_diff}");
    assert_ne!(res_diff["result"]["data_hash"].as_str().unwrap(), hash_a);

    // Radial distribution requires center and also preserves exact volume & Euler == 2.
    let (c, res_radial) = ops_run(
        &project,
        "fracture.create",
        &json!({
            "entity": "wall",
            "pieces": 30,
            "distribution": "radial",
            "center": [0.0, 0.0, 1.5],
            "seed": 7
        }),
    );
    assert_eq!(c, 0, "radial fracture failed: {res_radial}");
    let rvol = res_radial["result"]["total_volume"].as_f64().unwrap();
    assert!((rvol - 2.4).abs() / 2.4 < 1e-6, "radial volume: {rvol}");
    assert_eq!(res_radial["result"]["euler_all_two"], true);
}

#[test]
fn ac4_impulse_below_strength_causes_zero_breaks_and_negligible_displacement() {
    let tmp = TempDir::new("ac4");
    let project = init_project(tmp.path());
    setup_wall_and_ground(&project);

    let (c, b) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "wall", "pieces": 50, "seed": 11 }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "fracture.damage_set",
        &json!({ "entity": "wall", "strength": 500.0, "anchors": "bottom", "emit_events": "wall_break" }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "fracture.apply",
        &json!({ "entity": "wall", "frame": 10, "point": [0.0, 0.0, 1.5], "radius": 0.6, "impulse": 400.0 }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "main", "start": 1, "end": 120, "seed": 11 }),
    );
    assert_eq!(c, 0, "{b}");

    let p = project.to_str().unwrap();
    let out = run_cli(&[
        "fracture",
        "inspect",
        "--project",
        p,
        "--entity",
        "wall",
        "--frame",
        "120",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let info = parse_json(&out);
    assert_eq!(info["result"]["broken_links"], 0, "{info}");
    let max_disp = info["result"]["max_displacement"].as_f64().unwrap();
    assert!(
        max_disp < 0.001,
        "expected max displacement < 0.001 m, got {max_disp}"
    );
}

#[test]
fn ac5_ac6_impulse_2000_breaks_wall_falls_anchors_fixed_and_triggers_particles() {
    let tmp = TempDir::new("ac5-6");
    let project = init_project(tmp.path());
    setup_wall_and_ground(&project);

    let (c, b) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "wall", "pieces": 50, "seed": 11 }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "fracture.damage_set",
        &json!({ "entity": "wall", "strength": 500.0, "anchors": "bottom", "emit_events": "wall_break" }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "fracture.apply",
        &json!({ "entity": "wall", "frame": 10, "point": [0.0, 0.0, 1.5], "radius": 0.6, "impulse": 2000.0 }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id": "dust",
            "emitters": [{
                "spawn": { "on_event": "wall_break", "count": 20 },
                "shape": { "type": "sphere", "radius": 0.1 },
                "modules": [
                    { "type": "drag", "coefficient": 2.0 },
                    { "type": "noise", "strength": 0.5 }
                ],
                "lifetime": [1.0, 3.0]
            }]
        }),
    );
    assert_eq!(c, 0, "particle system_set failed: {b}");

    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "main", "start": 1, "end": 120, "seed": 11 }),
    );
    assert_eq!(c, 0, "sim bake failed: {b}");

    // Frame 9 (before break): 0 broken links, 0 particles.
    let (c, i9) = ops_run(
        &project,
        "fracture.inspect",
        &json!({ "entity": "wall", "cache": "main", "frame": 9 }),
    );
    assert_eq!(c, 0, "{i9}");
    assert_eq!(i9["result"]["broken_links"], 0, "{i9}");

    let (c, p9) = ops_run(
        &project,
        "sim.frame_get",
        &json!({ "cache": "main", "frame": 9, "channel": "points" }),
    );
    assert_eq!(c, 0, "{p9}");
    let count9 = p9["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == "dust")
        .map(|it| it["point_count"].as_u64().unwrap())
        .unwrap_or(0);
    assert_eq!(
        count9, 0,
        "expected 0 particles before break frame 10: {p9}"
    );

    // Frame 10 (break frame): particles > 0!
    let (c, p10) = ops_run(
        &project,
        "sim.frame_get",
        &json!({ "cache": "main", "frame": 10, "channel": "points" }),
    );
    assert_eq!(c, 0, "{p10}");
    let count10 = p10["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == "dust")
        .map(|it| it["point_count"].as_u64().unwrap())
        .unwrap_or(0);
    assert!(
        count10 > 0,
        "expected > 0 particles at break frame 10: {p10}"
    );

    // Frame 120: broken_links > 0, >= 10 pieces fallen > 0.5 m, anchored pieces fixed.
    let (c, i120) = ops_run(
        &project,
        "fracture.inspect",
        &json!({ "entity": "wall", "cache": "main", "frame": 120 }),
    );
    assert_eq!(c, 0, "{i120}");
    assert!(
        i120["result"]["broken_links"].as_u64().unwrap() > 0,
        "expected broken_links > 0: {i120}"
    );
    let fallen = i120["result"]["pieces_fallen_over_half_metre"]
        .as_u64()
        .unwrap();
    assert!(
        fallen >= 10,
        "expected >= 10 pieces fallen > 0.5 m, got {fallen}: {i120}"
    );
    let anchored_disp = i120["result"]["anchored_max_displacement"]
        .as_f64()
        .unwrap();
    assert!(
        anchored_disp < 1e-6,
        "expected anchored pieces stationary, got {anchored_disp}"
    );
}

#[test]
fn ac7_open_mesh_and_limits_and_error_codes() {
    let tmp = TempDir::new("ac7");
    let project = init_project(tmp.path());

    // Open plane mesh -> fracture.non_manifold.
    let (c, b) = ops_run(
        &project,
        "mesh.primitive_plane",
        &json!({ "mesh": "sheet", "size": [2.0, 2.0] }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, err) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "sheet", "pieces": 5, "seed": 1 }),
    );
    assert_eq!(c, 1, "{err}");
    assert_eq!(err["error"]["code"], "fracture.non_manifold", "{err}");

    // Closed cube with pieces > 5000 -> fracture.too_many_pieces.
    let (c, b) = ops_run(
        &project,
        "mesh.primitive_cube",
        &json!({ "mesh": "box1", "size": [1.0, 1.0, 1.0] }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, err) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "box1", "pieces": 5001, "seed": 1 }),
    );
    assert_eq!(c, 1, "{err}");
    assert_eq!(err["error"]["code"], "fracture.too_many_pieces", "{err}");

    // pieces < 2 -> input.invalid.
    let (c, err) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "box1", "pieces": 1, "seed": 1 }),
    );
    assert_eq!(c, 1, "{err}");
    assert_eq!(err["error"]["code"], "input.invalid", "{err}");

    // radial without center -> input.invalid.
    let (c, err) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "box1", "pieces": 4, "distribution": "radial", "seed": 1 }),
    );
    assert_eq!(c, 1, "{err}");
    assert_eq!(err["error"]["code"], "input.invalid", "{err}");

    // inspect / damage_set / apply on unfractured entity -> fracture.not_found.
    let (c, err) = ops_run(&project, "fracture.inspect", &json!({ "entity": "box1" }));
    assert_eq!(c, 1, "{err}");
    assert_eq!(err["error"]["code"], "fracture.not_found", "{err}");
}

#[test]
fn rigid_body_contact_impulse_breaks_fractured_wall() {
    let tmp = TempDir::new("rb-contact");
    let project = init_project(tmp.path());
    setup_wall_and_ground(&project);

    let (c, b) = ops_run(
        &project,
        "fracture.create",
        &json!({ "entity": "wall", "pieces": 25, "seed": 99 }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "fracture.damage_set",
        &json!({ "entity": "wall", "strength": 200.0, "anchors": "bottom", "emit_events": "hit" }),
    );
    assert_eq!(c, 0, "{b}");

    // Heavy projectile ball flying directly into the center of the wall.
    let (c, b) = ops_run(
        &project,
        "scene.create",
        &json!({ "id": "ball", "kind": "cube", "translation": [0.0, -1.5, 1.5], "scale": [0.4, 0.4, 0.4] }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "physics.body_set",
        &json!({
            "entity": "ball",
            "kind": "dynamic",
            "mass": 200.0,
            "linear_velocity": [0.0, 20.0, 0.0]
        }),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "physics.collider_set",
        &json!({ "entity": "ball", "shape": { "type": "sphere", "radius": 0.25 } }),
    );
    assert_eq!(c, 0, "{b}");

    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({ "cache": "main", "start": 1, "end": 40, "seed": 99 }),
    );
    assert_eq!(c, 0, "{b}");

    let (c, info) = ops_run(
        &project,
        "fracture.inspect",
        &json!({ "entity": "wall", "cache": "main", "frame": 40 }),
    );
    assert_eq!(c, 0, "{info}");
    assert!(
        info["result"]["broken_links"].as_u64().unwrap() > 0,
        "expected rigid-body collision to break links: {info}"
    );
}

#[test]
fn epic6_80_piece_wall_dust_determinism_resume_and_render() {
    let tmp = TempDir::new("epic6");
    let project = init_project(tmp.path());
    setup_wall_and_ground(&project);

    // Step 5: 80 pieces, seed 42, volume 2.4 m^3 (rel err < 1e-6).
    let p = project.to_str().unwrap();
    let out = run_cli(&[
        "fracture",
        "create",
        "--project",
        p,
        "--entity",
        "wall",
        "--pieces",
        "80",
        "--seed",
        "42",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let f = parse_json(&out);
    assert_eq!(f["result"]["pieces"], 80);
    let vol = f["result"]["total_volume"].as_f64().unwrap();
    assert!((vol - 2.4).abs() / 2.4 < 1e-6, "volume {vol}");

    // Step 6: damage_set verbatim.
    let (c, b) = ops_run(
        &project,
        "fracture.damage_set",
        &json!({"entity":"wall","strength":500,"anchors":"bottom","emit_events":"wall_break"}),
    );
    assert_eq!(c, 0, "{b}");

    // Step 7: apply verbatim.
    let (c, b) = ops_run(
        &project,
        "fracture.apply",
        &json!({"entity":"wall","frame":10,"point":[0,0,1.5],"radius":0.8,"impulse":3000}),
    );
    assert_eq!(c, 0, "{b}");

    // Step 8: particle.system_set verbatim with spawn.on_event shorthand.
    let (c, b) = ops_run(
        &project,
        "particle.system_set",
        &json!({
            "id":"dust",
            "emitters":[{
                "spawn":{"on_event":"wall_break","count":50},
                "shape":{"type":"sphere","radius":0.1},
                "modules":[{"type":"drag","coefficient":2},{"type":"noise","strength":0.5}],
                "lifetime":[1,3]
            }]
        }),
    );
    assert_eq!(c, 0, "particle.system_set failed: {b}");

    // Step 9: bake main (1..=120, seed 42).
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({"cache":"main","start":1,"end":120,"seed":42}),
    );
    assert_eq!(c, 0, "bake main failed: {b}");

    // Step 10: frame 9 -> 0 broken, 0 particles; frame 120 -> >0 broken, >=10 fallen, >0 particles.
    let (c, i9) = ops_run(
        &project,
        "fracture.inspect",
        &json!({"entity":"wall","cache":"main","frame":9}),
    );
    assert_eq!(c, 0, "{i9}");
    assert_eq!(i9["result"]["broken_links"], 0);

    let (c, p9) = ops_run(
        &project,
        "sim.frame_get",
        &json!({"cache":"main","frame":9,"channel":"points"}),
    );
    assert_eq!(c, 0, "{p9}");
    let dust9 = p9["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == "dust")
        .map(|it| it["point_count"].as_u64().unwrap())
        .unwrap_or(0);
    assert_eq!(dust9, 0);

    let (c, i120) = ops_run(
        &project,
        "fracture.inspect",
        &json!({"entity":"wall","cache":"main","frame":120}),
    );
    assert_eq!(c, 0, "{i120}");
    assert!(
        i120["result"]["broken_links"].as_u64().unwrap() > 0,
        "{i120}"
    );
    assert!(
        i120["result"]["pieces_fallen_over_half_metre"]
            .as_u64()
            .unwrap()
            >= 10,
        "{i120}"
    );
    assert!(
        i120["result"]["anchored_max_displacement"]
            .as_f64()
            .unwrap()
            < 1e-6,
        "{i120}"
    );

    let (c, p120) = ops_run(
        &project,
        "sim.frame_get",
        &json!({"cache":"main","frame":120,"channel":"points"}),
    );
    assert_eq!(c, 0, "{p120}");
    let dust120 = p120["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == "dust")
        .map(|it| it["point_count"].as_u64().unwrap())
        .unwrap_or(0);
    assert!(
        dust120 > 0,
        "expected dust particles > 0 at frame 120: {p120}"
    );

    // Step 11: rerun with seed 42 and compare tolerance 0 -> exit 0.
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({"cache":"rerun","start":1,"end":120,"seed":42}),
    );
    assert_eq!(c, 0, "{b}");
    let cmp_ok = run_cli(&[
        "sim",
        "compare",
        "--project",
        p,
        "--a",
        "main",
        "--b",
        "rerun",
        "--tolerance",
        "0",
    ]);
    assert_eq!(
        cmp_ok.status.code(),
        Some(0),
        "expected exit 0 for identical rerun: {}",
        String::from_utf8_lossy(&cmp_ok.stdout)
    );

    // Resume determinism: bake 1..=20 then 21..=120 matches single-pass main.
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({"cache":"resumed","start":1,"end":20,"seed":42}),
    );
    assert_eq!(c, 0, "{b}");
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({"cache":"resumed","start":21,"end":120,"seed":42}),
    );
    assert_eq!(c, 0, "{b}");
    let cmp_res = run_cli(&[
        "sim",
        "compare",
        "--project",
        p,
        "--a",
        "main",
        "--b",
        "resumed",
        "--tolerance",
        "0",
    ]);
    assert_eq!(
        cmp_res.status.code(),
        Some(0),
        "expected exit 0 for resumed cache: {}",
        String::from_utf8_lossy(&cmp_res.stdout)
    );

    // Step 12: seed 43 -> compare exits 2.
    let (c, b) = ops_run(
        &project,
        "sim.bake",
        &json!({"cache":"other","start":1,"end":120,"seed":43}),
    );
    assert_eq!(c, 0, "{b}");
    let cmp_diff = run_cli(&[
        "sim",
        "compare",
        "--project",
        p,
        "--a",
        "main",
        "--b",
        "other",
        "--tolerance",
        "0",
    ]);
    assert_eq!(
        cmp_diff.status.code(),
        Some(2),
        "expected exit 2 for different seed: {}",
        String::from_utf8_lossy(&cmp_diff.stdout)
    );

    // Step 13: render frame 1 and frame 60, decode PNGs, verify > 1% pixels differ.
    let f1 = tmp.path().join("f1.png");
    let f60 = tmp.path().join("f60.png");
    let r1 = run_cli(&[
        "render",
        "image",
        "--project",
        p,
        "--view",
        "iso",
        "--cache",
        "main",
        "--frame",
        "1",
        "--width",
        "160",
        "--height",
        "120",
        "--output",
        f1.to_str().unwrap(),
    ]);
    assert_eq!(
        r1.status.code(),
        Some(0),
        "render f1 failed: {}",
        String::from_utf8_lossy(&r1.stdout)
    );
    let r60 = run_cli(&[
        "render",
        "image",
        "--project",
        p,
        "--view",
        "iso",
        "--cache",
        "main",
        "--frame",
        "60",
        "--width",
        "160",
        "--height",
        "120",
        "--output",
        f60.to_str().unwrap(),
    ]);
    assert_eq!(
        r60.status.code(),
        Some(0),
        "render f60 failed: {}",
        String::from_utf8_lossy(&r60.stdout)
    );

    let decode_rgba = |path: &Path| -> (u32, u32, Vec<u8>) {
        let data = std::fs::read(path).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(data));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    };
    let (w1, h1, b1) = decode_rgba(&f1);
    let (w60, h60, b60) = decode_rgba(&f60);
    assert_eq!((w1, h1), (w60, h60));
    let pixels = (w1 * h1) as usize;
    let bpp = b1.len() / pixels;
    let diff = (0..pixels)
        .filter(|&i| b1[i * bpp..(i + 1) * bpp] != b60[i * bpp..(i + 1) * bpp])
        .count();
    let pct = (diff as f64) * 100.0 / (pixels as f64);
    assert!(
        pct > 1.0,
        "expected > 1% pixel difference between frame 1 and frame 60, got {pct:.2}% ({diff}/{pixels})"
    );
}
