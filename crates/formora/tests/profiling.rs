//! End-to-end tests for issue #201: `profile.run`, `budget.set`, `budget.check`, `profile.compare`.
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-profiling-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    #[track_caller]
    fn json(&self, args: &[&str], expected_exit: i32) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "args: {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("stdout must be a single JSON document")
    }

    fn init(&self, name: &str) -> PathBuf {
        let dir = self.path(name);
        let ans = self.json(&["project", "init", "--project", name], 0);
        assert_eq!(ans["ok"], true);
        dir
    }

    fn batch(&self, project: &str, ops: Value) {
        let payload = json!({ "operations": ops }).to_string();
        let ans = self.json(
            &[
                "ops",
                "run",
                "batch.run",
                "--project",
                project,
                "--input",
                &payload,
            ],
            0,
        );
        assert_eq!(ans["ok"], true);
    }

    /// Creates a scene containing 100 visible cube instances (12 triangles each) of a hidden prototype.
    fn build_100_cube_instances(&self, name: &str) {
        self.init(name);
        let mut ops = vec![
            json!({
                "operation": "scene.create",
                "input": {"id": "proto_cube", "kind": "cube", "size": [1.0, 1.0, 1.0]}
            }),
            json!({
                "operation": "collection.create",
                "input": {"id": "cubes"}
            }),
            json!({
                "operation": "collection.link",
                "input": {"id": "cubes", "add": ["proto_cube"]}
            }),
            json!({
                "operation": "collection.set_visible",
                "input": {"id": "cubes", "visible": false}
            }),
        ];
        for i in 0..100 {
            let x = (i % 10) as f64 * 2.0;
            let y = (i / 10) as f64 * 2.0;
            ops.push(json!({
                "operation": "scene.create",
                "input": {
                    "id": format!("inst_{i:03}"),
                    "kind": "instance",
                    "collection": "cubes",
                    "translation": [x, y, 0.0]
                }
            }));
        }
        self.batch(name, Value::Array(ops));
    }

    fn write_rgba8_png(&self, name: &str, width: u32, height: u32) -> PathBuf {
        let path = self.path(name);
        let file = fs::File::create(&path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().unwrap();
        let pixels = vec![128_u8; (width as usize) * (height as usize) * 4];
        writer.write_image_data(&pixels).unwrap();
        path
    }
}

#[test]
fn ac1_hundred_cube_instances_count_triangles_and_instances() {
    let ws = Workspace::new();
    ws.build_100_cube_instances("game.formora");

    let ans = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "0",
            "--frames",
            "0",
        ],
        0,
    );
    assert_eq!(ans["ok"], true);
    let metrics = &ans["result"]["metrics"];
    assert_eq!(metrics["triangles"], 1200);
    assert_eq!(metrics["instances"], 100);
    assert_eq!(metrics["vertices"], 800);
    assert_eq!(metrics["draw_calls"], 1);
    assert_eq!(metrics["entities"], 101);
    assert_eq!(metrics["lights"], 0);
    assert!(metrics["mesh_bytes"].as_u64().unwrap() > 0);
    assert!(metrics["cooked_bytes"].as_u64().unwrap() > 0);

    let host = &ans["result"]["host"];
    assert!(host["os"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(host["cpu_count"].as_u64().is_some_and(|n| n >= 1));
}

#[test]
fn ac2_budget_check_exit_codes_and_top_contributors() {
    let ws = Workspace::new();
    ws.build_100_cube_instances("game.formora");

    // Limit 1199 -> exit 2, ok: true, passed: false, actual 1200, top-10 contributors.
    ws.json(
        &[
            "budget",
            "set",
            "--project",
            "game.formora",
            "--name",
            "tight",
            "--triangles",
            "1199",
        ],
        0,
    );
    let fail = ws.json(
        &[
            "budget",
            "check",
            "--project",
            "game.formora",
            "--name",
            "tight",
        ],
        2,
    );
    assert_eq!(fail["ok"], true);
    assert_eq!(fail["result"]["passed"], false);
    let exceeded = fail["result"]["budget_exceeded"].as_array().unwrap();
    assert_eq!(exceeded.len(), 1);
    assert_eq!(exceeded[0]["metric"], "triangles");
    assert_eq!(exceeded[0]["limit"], 1199);
    assert_eq!(exceeded[0]["actual"], 1200);
    let top = exceeded[0]["top_contributors"].as_array().unwrap();
    assert_eq!(top.len(), 10);
    assert_eq!(top[0]["value"], 12);

    // Limit 1200 -> exit 0, ok: true, passed: true.
    ws.json(
        &[
            "budget",
            "set",
            "--project",
            "game.formora",
            "--name",
            "exact",
            "--triangles",
            "1200",
        ],
        0,
    );
    let pass = ws.json(
        &[
            "budget",
            "check",
            "--project",
            "game.formora",
            "--name",
            "exact",
        ],
        0,
    );
    assert_eq!(pass["ok"], true);
    assert_eq!(pass["result"]["passed"], true);
    assert_eq!(pass["result"]["budget_exceeded"], json!([]));
}

#[test]
fn ac3_texture_1024_rgba8_full_mip_chain_exact_bytes() {
    let ws = Workspace::new();
    ws.init("tex.formora");
    ws.write_rgba8_png("albedo.png", 1024, 1024);

    ws.json(
        &[
            "texture",
            "import",
            "--project",
            "tex.formora",
            "--id",
            "albedo",
            "--file",
            "albedo.png",
            "--color-space",
            "srgb",
        ],
        0,
    );

    let ans = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "tex.formora",
            "--ticks",
            "0",
            "--frames",
            "0",
        ],
        0,
    );
    assert_eq!(ans["ok"], true);
    // 4194304 + 1048576 + 262144 + 65536 + 16384 + 4096 + 1024 + 256 + 64 + 16 + 4 = 5,592,404
    assert_eq!(ans["result"]["metrics"]["texture_bytes"], 5_592_404);
}

#[test]
fn ac4_profile_run_deterministic_metrics_repeat_identically() {
    let ws = Workspace::new();
    ws.build_100_cube_instances("game.formora");

    let r1 = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "15",
            "--frames",
            "0",
        ],
        0,
    );
    let r2 = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "15",
            "--frames",
            "0",
        ],
        0,
    );
    assert_eq!(r1["result"]["metrics"], r2["result"]["metrics"]);
    assert_eq!(r1["result"]["contributors"], r2["result"]["contributors"]);
    // Warm-up discards first 10 ticks -> 5 measured samples.
    assert_eq!(r1["result"]["tick_ms"]["warmup_discarded"], 10);
    assert_eq!(r1["result"]["tick_ms"]["samples"], 5);
    assert!(r1["result"]["tick_ms"]["median_ms"].is_number());
    assert!(r1["result"]["tick_ms"]["p95_ms"].is_number());
    assert!(r1["result"]["tick_ms"]["max_ms"].is_number());
}

#[test]
fn ac5_trace_chrome_json_and_tick_event_count() {
    let ws = Workspace::new();
    ws.build_100_cube_instances("game.formora");

    let ans = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "25",
            "--frames",
            "0",
            "--trace",
            "trace.json",
        ],
        0,
    );
    assert_eq!(ans["ok"], true);
    let raw = fs::read_to_string(ws.path("trace.json")).unwrap();
    let doc: Value = serde_json::from_str(&raw).expect("trace must parse as valid JSON");
    let events = doc["traceEvents"].as_array().unwrap();
    assert!(!events.is_empty());
    let mut tick_events = 0_usize;
    for ev in events {
        assert!(ev["name"].is_string(), "event missing name: {ev}");
        assert!(ev["ph"].is_string(), "event missing ph: {ev}");
        assert!(ev["ts"].is_number(), "event missing ts: {ev}");
        if ev["name"] == "tick" {
            tick_events += 1;
        }
    }
    assert_eq!(tick_events, 25);
}

#[test]
fn ac6_profile_compare_flags_30_percent_regression_at_20_percent_threshold() {
    let ws = Workspace::new();
    ws.build_100_cube_instances("game.formora");

    ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "0",
            "--frames",
            "0",
            "--output",
            "a.json",
        ],
        0,
    );

    let mut report_b: Value =
        serde_json::from_str(&fs::read_to_string(ws.path("a.json")).unwrap()).unwrap();
    // Increase triangles by +30%: 1200 -> 1560.
    report_b["metrics"]["triangles"] = json!(1560);
    fs::write(
        ws.path("b.json"),
        serde_json::to_vec_pretty(&report_b).unwrap(),
    )
    .unwrap();

    let cmp_fail = ws.json(
        &[
            "profile",
            "compare",
            "--left",
            "a.json",
            "--right",
            "b.json",
            "--max-regression-percent",
            "20",
        ],
        2,
    );
    assert_eq!(cmp_fail["ok"], true);
    assert_eq!(cmp_fail["result"]["passed"], false);
    let regressions = cmp_fail["result"]["regressions"].as_array().unwrap();
    assert_eq!(regressions.len(), 1);
    assert_eq!(regressions[0]["metric"], "triangles");
    assert_eq!(regressions[0]["left"], 1200);
    assert_eq!(regressions[0]["right"], 1560);

    // At 30% threshold, +30% passes.
    let cmp_pass = ws.json(
        &[
            "profile",
            "compare",
            "--left",
            "a.json",
            "--right",
            "b.json",
            "--max-regression-percent",
            "30",
        ],
        0,
    );
    assert_eq!(cmp_pass["ok"], true);
    assert_eq!(cmp_pass["result"]["passed"], true);
}

#[test]
fn epic_09_step_9_desktop_budget_flow() {
    let ws = Workspace::new();
    ws.init("merged.formora");
    ws.json(
        &[
            "scene",
            "create",
            "--project",
            "merged.formora",
            "--id",
            "floor",
            "--kind",
            "plane",
            "--size",
            "10,10",
        ],
        0,
    );
    ws.json(
        &[
            "budget",
            "set",
            "--project",
            "merged.formora",
            "--name",
            "desktop",
            "--triangles",
            "2000000",
        ],
        0,
    );
    let check = ws.json(
        &[
            "budget",
            "check",
            "--project",
            "merged.formora",
            "--name",
            "desktop",
        ],
        0,
    );
    assert_eq!(check["ok"], true);
    assert_eq!(check["result"]["passed"], true);
}

#[test]
fn missing_budget_and_limits_and_validate_run_integration() {
    let ws = Workspace::new();
    ws.build_100_cube_instances("game.formora");

    let missing = ws.json(
        &[
            "budget",
            "check",
            "--project",
            "game.formora",
            "--name",
            "nonexistent",
        ],
        1,
    );
    assert_eq!(missing["error"]["code"], "budget.not_found");

    let too_many_ticks = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "100001",
            "--frames",
            "0",
        ],
        1,
    );
    assert_eq!(too_many_ticks["error"]["code"], "limit.exceeded");

    let too_many_frames = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "0",
            "--frames",
            "100001",
        ],
        1,
    );
    assert_eq!(too_many_frames["error"]["code"], "limit.exceeded");

    // Timing budgets are ignored unless --include-timing true.
    ws.json(
        &[
            "budget",
            "set",
            "--project",
            "game.formora",
            "--name",
            "timing_only",
            "--tick-p95-ms",
            "0.0",
        ],
        0,
    );
    let without_timing = ws.json(
        &[
            "budget",
            "check",
            "--project",
            "game.formora",
            "--name",
            "timing_only",
        ],
        0,
    );
    assert_eq!(without_timing["result"]["passed"], true);

    // validate.run uses the same budget calculation when scene.budgets is defined.
    ws.json(
        &[
            "budget",
            "set",
            "--project",
            "game.formora",
            "--name",
            "tight",
            "--triangles",
            "1199",
        ],
        0,
    );
    let val = ws.json(&["validate", "--project", "game.formora"], 2);
    assert_eq!(val["ok"], true);
    assert_eq!(val["result"]["passed"], false);
    let problems = val["result"]["problems"].as_array().unwrap();
    assert!(problems.iter().any(|p| p["code"] == "budget_exceeded"));
}

#[test]
fn cooked_bytes_matches_cook_build_and_paths_inside_project_are_rejected() {
    let ws = Workspace::new();
    ws.build_100_cube_instances("game.formora");

    let target = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "macos-x86_64"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "windows-x86_64"
    } else {
        "linux-x86_64"
    };
    let cooked = ws.json(
        &[
            "cook",
            "build",
            "--project",
            "game.formora",
            "--target",
            target,
            "--output",
            "cooked_out",
        ],
        0,
    );
    let prof = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "0",
            "--frames",
            "0",
        ],
        0,
    );
    assert_eq!(
        prof["result"]["metrics"]["cooked_bytes"],
        cooked["result"]["bytes"]
    );

    let bad_trace = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "1",
            "--frames",
            "0",
            "--trace",
            "game.formora/trace.json",
        ],
        1,
    );
    assert_eq!(bad_trace["error"]["code"], "input.invalid");

    let bad_output = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "0",
            "--frames",
            "0",
            "--output",
            "game.formora/report.json",
        ],
        1,
    );
    assert_eq!(bad_output["error"]["code"], "input.invalid");
}

#[test]
fn regression_405_profile_compare_bounds_file_size_and_rejects_non_regular_file() {
    let ws = Workspace::new();
    ws.init("game.formora");
    ws.json(
        &[
            "profile",
            "run",
            "--project",
            "game.formora",
            "--ticks",
            "0",
            "--frames",
            "0",
            "--output",
            "a.json",
        ],
        0,
    );

    // Oversized report (> 16 MiB) must fail with limit.exceeded before reading into memory.
    let big_path = ws.path("big.json");
    let big = fs::File::create(&big_path).unwrap();
    big.set_len(16 * 1024 * 1024 + 1).unwrap();
    drop(big);
    let too_big = ws.json(
        &[
            "profile",
            "compare",
            "--left",
            "big.json",
            "--right",
            "a.json",
        ],
        1,
    );
    assert_eq!(too_big["error"]["code"], "limit.exceeded");

    // Non-regular file (directory) must fail with input.invalid.
    fs::create_dir_all(ws.path("dir_not_file")).unwrap();
    let not_file = ws.json(
        &[
            "profile",
            "compare",
            "--left",
            "dir_not_file",
            "--right",
            "a.json",
        ],
        1,
    );
    assert_eq!(not_file["error"]["code"], "input.invalid");
}

#[test]
fn regression_405_profile_run_clamps_excessive_texture_mip_count() {
    let ws = Workspace::new();
    ws.init("tex.formora");
    ws.write_rgba8_png("albedo.png", 1024, 1024);
    ws.json(
        &[
            "texture",
            "import",
            "--project",
            "tex.formora",
            "--id",
            "albedo",
            "--file",
            "albedo.png",
            "--color-space",
            "srgb",
        ],
        0,
    );
    let doc_path = ws.path("tex.formora/project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&doc_path).unwrap()).unwrap();
    doc["textures"]["albedo"]["mip_count"] = json!(1_000);
    fs::write(&doc_path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();

    let ans = ws.json(
        &[
            "profile",
            "run",
            "--project",
            "tex.formora",
            "--ticks",
            "0",
            "--frames",
            "0",
        ],
        0,
    );
    assert_eq!(ans["result"]["metrics"]["texture_bytes"], 5_592_404);
}
