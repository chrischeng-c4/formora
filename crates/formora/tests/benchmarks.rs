//! Integration tests for `bench.run` and `bench.compare` (#206).
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

static NEXT: AtomicU64 = AtomicU64::new(0);
static BENCH_LOCK: Mutex<()> = Mutex::new(());
static QUICK_BASELINE: OnceLock<String> = OnceLock::new();

fn with_bench_lock<T>(f: impl FnOnce() -> T) -> T {
    let _guard = BENCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

fn quick_baseline_json() -> &'static str {
    QUICK_BASELINE.get_or_init(|| {
        with_bench_lock(|| {
            let ws = Workspace::new();
            let path = ws.path("cached-quick.json");
            let out = ws.run(&[
                "bench",
                "run",
                "--suite",
                "quick",
                "--samples",
                "1",
                "--output",
                path.to_str().unwrap(),
            ]);
            assert_eq!(
                out.status.code(),
                Some(0),
                "cached quick baseline failed: stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            fs::read_to_string(&path).unwrap()
        })
    })
}

fn write_quick_baseline(path: &Path) {
    fs::write(path, quick_baseline_json()).unwrap();
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-bench-test-{}-{}",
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
            .output()
            .unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn parse_json(output: &Output) -> Value {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout was not valid JSON ({e}):\nstdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn read_json(path: &Path) -> Value {
    let bytes = fs::read(path).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn write_json(path: &Path, value: &Value) {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap();
    bytes.push(b'\n');
    fs::write(path, bytes).unwrap();
}

#[test]
fn bench_run_standard_twice_matches_within_declared_noise_and_under_five_minutes() {
    let _lock = BENCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ws = Workspace::new();
    let run1_path = ws.path("bench-1.json");
    let run2_path = ws.path("bench-2.json");

    let out1 = ws.run(&[
        "bench",
        "run",
        "--suite",
        "standard",
        "--output",
        run1_path.to_str().unwrap(),
    ]);
    assert_eq!(
        out1.status.code(),
        Some(0),
        "first bench.run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    let body1 = parse_json(&out1);
    assert_eq!(body1["ok"], true);
    assert_eq!(body1["operation"], "bench.run");

    let out2 = ws.run(&[
        "bench",
        "run",
        "--suite",
        "standard",
        "--output",
        run2_path.to_str().unwrap(),
    ]);
    assert_eq!(
        out2.status.code(),
        Some(0),
        "second bench.run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );

    let r1 = read_json(&run1_path);
    let r2 = read_json(&run2_path);

    // AC 4: complete standard suite finishes well within 5 minutes (300,000 ms).
    let elapsed1 = r1["total_elapsed_ms"].as_f64().unwrap();
    let elapsed2 = r2["total_elapsed_ms"].as_f64().unwrap();
    assert!(
        elapsed1 < 300_000.0 && elapsed2 < 300_000.0,
        "standard suite exceeded 5 minute ceiling: {elapsed1} ms, {elapsed2} ms"
    );

    assert_eq!(r1["schema_version"], 1);
    assert_eq!(r1["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(r1["suite"], "standard");
    assert_eq!(r1["samples"], 5);
    assert_eq!(r1["warmup"], 1);
    assert_eq!(r1["hardware"], r2["hardware"]);
    assert!(r1["hardware"]["os"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(
        r1["hardware"]["arch"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        r1["hardware"]["cpu_brand_or_model"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(r1["hardware"]["logical_cpus"].as_u64().unwrap() >= 1);

    let b1 = r1["benchmarks"].as_array().unwrap();
    let b2 = r2["benchmarks"].as_array().unwrap();
    let expected_domains: BTreeSet<&str> = [
        "mesh_edit",
        "mesh_boolean",
        "render",
        "simulation",
        "world_streaming",
        "project_save",
    ]
    .into_iter()
    .collect();
    let seen_domains: BTreeSet<&str> = b1
        .iter()
        .map(|entry| entry["domain"].as_str().unwrap())
        .collect();
    assert_eq!(seen_domains, expected_domains);
    assert_eq!(b1.len(), 6);
    assert_eq!(b2.len(), 6);

    for (e1, e2) in b1.iter().zip(b2.iter()) {
        assert_eq!(e1["name"], e2["name"]);
        assert_eq!(
            e1["result_sha256"], e2["result_sha256"],
            "non-deterministic result hash for {}",
            e1["name"]
        );
        assert_eq!(
            e1["result_sha256"].as_str().unwrap().len(),
            64,
            "result_sha256 must be 64 hex chars"
        );
        assert!(e1["memory_bytes"].as_u64().unwrap() > 0);
        assert_eq!(e1["memory_bytes"], e2["memory_bytes"]);
        assert_eq!(e1["samples_ms"].as_array().unwrap().len(), 5);
        assert!(e1["median_ms"].as_f64().unwrap() > 0.0);
        assert!(e1["iqr_ms"].as_f64().unwrap() >= 0.0);
        assert!(e1["mad_ms"].as_f64().unwrap() >= 0.0);
        assert!(e1["min_ms"].as_f64().unwrap() <= e1["median_ms"].as_f64().unwrap());
        assert!(e1["median_ms"].as_f64().unwrap() <= e1["max_ms"].as_f64().unwrap());
        assert!(e1["noise_budget_percent"].as_f64().unwrap() > 0.0);
        assert!(e1["noise_floor_ms"].as_f64().unwrap() >= 0.0);
    }

    // AC 1: comparing two back-to-back runs passes within declared noise range.
    let cmp = ws.run(&[
        "bench",
        "compare",
        "--left",
        run1_path.to_str().unwrap(),
        "--right",
        run2_path.to_str().unwrap(),
    ]);
    assert_eq!(
        cmp.status.code(),
        Some(0),
        "back-to-back bench.compare failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cmp.stdout),
        String::from_utf8_lossy(&cmp.stderr)
    );
    let cmp_body = parse_json(&cmp);
    assert_eq!(cmp_body["ok"], true);
    assert_eq!(cmp_body["result"]["passed"], true);
    assert_eq!(
        cmp_body["result"]["regressions"].as_array().unwrap().len(),
        0
    );
}

#[test]
fn bench_compare_flags_2x_latency_regression_with_exit_2() {
    let ws = Workspace::new();
    let left_path = ws.path("left.json");
    let right_path = ws.path("right.json");

    write_quick_baseline(&left_path);

    let mut right = read_json(&left_path);
    let target = right["benchmarks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["name"] == "mesh_boolean")
        .unwrap();
    let base_median = target["median_ms"].as_f64().unwrap();
    target["median_ms"] = serde_json::json!(base_median * 2.0);
    write_json(&right_path, &right);

    let cmp = ws.run(&[
        "bench",
        "compare",
        "--left",
        left_path.to_str().unwrap(),
        "--right",
        right_path.to_str().unwrap(),
    ]);
    assert_eq!(
        cmp.status.code(),
        Some(2),
        "expected exit 2 for 2x latency regression, got stdout={}",
        String::from_utf8_lossy(&cmp.stdout)
    );
    let body = parse_json(&cmp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["passed"], false);
    let regs = body["result"]["regressions"].as_array().unwrap();
    assert!(
        regs.iter()
            .any(|r| r["name"] == "mesh_boolean" && r["metric"] == "median_ms"),
        "expected mesh_boolean median_ms regression, got {regs:?}"
    );
}

#[test]
fn bench_compare_flags_2x_memory_regression_with_exit_2() {
    let ws = Workspace::new();
    let left_path = ws.path("left.json");
    let right_path = ws.path("right.json");

    write_quick_baseline(&left_path);

    let mut right = read_json(&left_path);
    let target = right["benchmarks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["name"] == "world_streaming")
        .unwrap();
    let base_mem = target["memory_bytes"].as_u64().unwrap();
    target["memory_bytes"] = serde_json::json!(base_mem * 2);
    write_json(&right_path, &right);

    let cmp = ws.run(&[
        "bench",
        "compare",
        "--left",
        left_path.to_str().unwrap(),
        "--right",
        right_path.to_str().unwrap(),
    ]);
    assert_eq!(cmp.status.code(), Some(2));
    let body = parse_json(&cmp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["passed"], false);
    let regs = body["result"]["regressions"].as_array().unwrap();
    assert!(
        regs.iter()
            .any(|r| r["name"] == "world_streaming" && r["metric"] == "memory_bytes"),
        "expected world_streaming memory_bytes regression, got {regs:?}"
    );
}

#[test]
fn bench_compare_rejects_hardware_mismatch() {
    let ws = Workspace::new();
    let left_path = ws.path("left.json");
    let right_path = ws.path("right.json");

    write_quick_baseline(&left_path);

    let mut right = read_json(&left_path);
    right["hardware"]["cpu_brand_or_model"] = serde_json::json!("Different Reference CPU");
    write_json(&right_path, &right);

    let cmp = ws.run(&[
        "bench",
        "compare",
        "--left",
        left_path.to_str().unwrap(),
        "--right",
        right_path.to_str().unwrap(),
    ]);
    assert_eq!(cmp.status.code(), Some(1));
    let body = parse_json(&cmp);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"], "bench.hardware_mismatch");
}

#[test]
fn bench_compare_flags_missing_benchmark_in_right() {
    let ws = Workspace::new();
    let left_path = ws.path("left.json");
    let right_path = ws.path("right.json");

    write_quick_baseline(&left_path);

    let mut right = read_json(&left_path);
    right["benchmarks"]
        .as_array_mut()
        .unwrap()
        .retain(|entry| entry["name"] != "project_save");
    write_json(&right_path, &right);

    let cmp = ws.run(&[
        "bench",
        "compare",
        "--left",
        left_path.to_str().unwrap(),
        "--right",
        right_path.to_str().unwrap(),
    ]);
    assert_eq!(cmp.status.code(), Some(2));
    let body = parse_json(&cmp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["passed"], false);
    let regs = body["result"]["regressions"].as_array().unwrap();
    assert!(
        regs.iter().any(|r| r["name"] == "project_save"),
        "expected missing project_save to be flagged, got {regs:?}"
    );
}

#[test]
fn bench_run_rejects_unknown_suite_and_invalid_samples() {
    let ws = Workspace::new();

    let bad_suite = ws.run(&["bench", "run", "--suite", "ultra"]);
    assert_eq!(bad_suite.status.code(), Some(1));
    let body = parse_json(&bad_suite);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"], "bench.unknown_suite");

    for bad_samples in ["0", "51"] {
        let out = ws.run(&["bench", "run", "--suite", "quick", "--samples", bad_samples]);
        assert_eq!(out.status.code(), Some(1));
        let body = parse_json(&out);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"]["code"], "input.invalid");
    }
}

#[test]
fn bench_run_respects_overwrite_flag() {
    let ws = Workspace::new();
    let out_path = ws.path("existing.json");
    fs::write(&out_path, b"{}\n").unwrap();

    let denied = ws.run(&[
        "bench",
        "run",
        "--suite",
        "quick",
        "--samples",
        "1",
        "--output",
        out_path.to_str().unwrap(),
    ]);
    assert_eq!(denied.status.code(), Some(1));
    let denied_body = parse_json(&denied);
    assert_eq!(denied_body["error"]["code"], "io.output_exists");

    let allowed = with_bench_lock(|| {
        ws.run(&[
            "bench",
            "run",
            "--suite",
            "quick",
            "--samples",
            "1",
            "--output",
            out_path.to_str().unwrap(),
            "--overwrite",
            "true",
        ])
    });
    assert_eq!(allowed.status.code(), Some(0));
}

#[test]
fn bench_compare_rejects_oversized_and_non_file_reports() {
    let ws = Workspace::new();
    let dir_path = ws.path("report_dir");
    fs::create_dir_all(&dir_path).unwrap();
    let valid_path = ws.path("valid.json");
    write_quick_baseline(&valid_path);

    let dir_out = ws.run(&[
        "bench",
        "compare",
        "--left",
        dir_path.to_str().unwrap(),
        "--right",
        valid_path.to_str().unwrap(),
    ]);
    assert_eq!(dir_out.status.code(), Some(1));
    assert_eq!(parse_json(&dir_out)["error"]["code"], "input.invalid");

    let huge_path = ws.path("huge.json");
    let file = fs::File::create(&huge_path).unwrap();
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    drop(file);

    let huge_out = ws.run(&[
        "bench",
        "compare",
        "--left",
        huge_path.to_str().unwrap(),
        "--right",
        valid_path.to_str().unwrap(),
    ]);
    assert_eq!(huge_out.status.code(), Some(1));
    assert_eq!(parse_json(&huge_out)["error"]["code"], "limit.exceeded");
}

#[test]
fn regression_430_bench_compare_rejects_untrusted_report_fields() {
    let ws = Workspace::new();
    let valid_path = ws.path("valid.json");
    write_quick_baseline(&valid_path);
    let base = read_json(&valid_path);

    // 1. Unsupported schema_version.
    let mut bad_schema = base.clone();
    bad_schema["schema_version"] = serde_json::json!(2);
    let bad_schema_path = ws.path("bad-schema.json");
    write_json(&bad_schema_path, &bad_schema);
    let out = ws.run(&[
        "bench",
        "compare",
        "--left",
        bad_schema_path.to_str().unwrap(),
        "--right",
        valid_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    let body = parse_json(&out);
    assert_eq!(body["error"]["code"], "input.invalid");
    assert_eq!(body["error"]["path"], "/left");

    // 2. Duplicate benchmark name in right.
    let mut dup_right = base.clone();
    let first = dup_right["benchmarks"][0].clone();
    dup_right["benchmarks"].as_array_mut().unwrap().push(first);
    let dup_path = ws.path("dup.json");
    write_json(&dup_path, &dup_right);
    let out = ws.run(&[
        "bench",
        "compare",
        "--left",
        valid_path.to_str().unwrap(),
        "--right",
        dup_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    let body = parse_json(&out);
    assert_eq!(body["error"]["code"], "input.invalid");
    assert_eq!(body["error"]["path"], "/right");

    // 3. Negative median_ms, noise_budget_percent, and noise_floor_ms.
    for field in ["median_ms", "noise_budget_percent", "noise_floor_ms"] {
        let mut neg = base.clone();
        neg["benchmarks"][0][field] = serde_json::json!(-1.0);
        let neg_path = ws.path(&format!("neg-{field}.json"));
        write_json(&neg_path, &neg);
        let out = ws.run(&[
            "bench",
            "compare",
            "--left",
            neg_path.to_str().unwrap(),
            "--right",
            valid_path.to_str().unwrap(),
        ]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected input.invalid for negative {field}, got stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let body = parse_json(&out);
        assert_eq!(body["error"]["code"], "input.invalid");
        assert_eq!(body["error"]["path"], "/left");
    }
}

#[test]
fn regression_430_bench_run_rejects_directory_output_even_with_overwrite() {
    let ws = Workspace::new();
    let dir_path = ws.path("output_dir");
    fs::create_dir_all(&dir_path).unwrap();

    let out = ws.run(&[
        "bench",
        "run",
        "--suite",
        "quick",
        "--samples",
        "1",
        "--output",
        dir_path.to_str().unwrap(),
        "--overwrite",
        "true",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let body = parse_json(&out);
    assert_eq!(body["error"]["code"], "input.invalid");
    assert_eq!(body["error"]["path"], "/output");
}
