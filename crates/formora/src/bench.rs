//! Deterministic benchmark suite and hardware-checked regression comparison.
//! See `docs/benchmarks.md`.
use formora_core::call::Options;
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const BENCH_SCHEMA_VERSION: u32 = 1;
const STANDARD_SAMPLES: u32 = 5;
const QUICK_SAMPLES: u32 = 1;
const MAX_SAMPLES: u32 = 50;
const WARMUP_RUNS: u32 = 1;
const MAX_BENCH_REPORT_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_NOISE_BUDGET_PERCENT: f64 = 50.0;
const DEFAULT_NOISE_FLOOR_MS: f64 = 1.0;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn default_suite() -> String {
    "standard".to_owned()
}

/// Registers `bench.run` and `bench.compare`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for operation in [
        Operation::external(
            "bench.run",
            "Run deterministic benchmarks across core domains and output a JSON report",
            bench_run,
        )
        .without_project()
        .example(json!({"suite": "quick", "samples": 1})),
        Operation::query(
            "bench.compare",
            "Compare two benchmark reports from the same hardware (exit 2 on regression)",
            bench_compare,
        )
        .without_project()
        .example(json!({"left": "old.json", "right": "bench.json"})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- shared types ----

/// Host hardware fingerprint required to match during `bench.compare`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HardwareFingerprint {
    pub os: String,
    pub arch: String,
    pub cpu_brand_or_model: String,
    pub logical_cpus: usize,
}

/// Statistics and deterministic output digest for one benchmark workload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BenchmarkEntry {
    pub name: String,
    pub domain: String,
    pub samples_ms: Vec<f64>,
    pub median_ms: f64,
    pub iqr_ms: f64,
    pub mad_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub noise_budget_percent: f64,
    pub noise_floor_ms: f64,
    pub memory_bytes: u64,
    pub result_sha256: String,
}

/// Complete report emitted by `bench.run` and consumed by `bench.compare`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BenchReport {
    pub schema_version: u32,
    pub version: String,
    pub suite: String,
    pub samples: u32,
    pub warmup: u32,
    pub hardware: HardwareFingerprint,
    pub total_elapsed_ms: f64,
    pub benchmarks: Vec<BenchmarkEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// Comparison result for one benchmark metric (`median_ms` or `memory_bytes`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BenchComparison {
    pub name: String,
    pub metric: String,
    pub left: f64,
    pub right: f64,
    pub delta: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_percent: Option<f64>,
    pub threshold_percent: f64,
    pub noise_floor_ms: f64,
    pub regressed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Result returned by `bench.compare`. When `passed` is false, `ok` is true and CLI exits 2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BenchCompareResult {
    pub passed: bool,
    pub hardware: HardwareFingerprint,
    pub left_version: String,
    pub right_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_regression_percent: Option<f64>,
    pub comparisons: Vec<BenchComparison>,
    pub regressions: Vec<BenchComparison>,
}

// ---- temp directory helper ----

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self> {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|err| {
            Error::new(
                Code::ProjectIo,
                "",
                format!("cannot create temporary directory {}: {err}", dir.display()),
            )
        })?;
        Ok(Self(dir))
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

// ---- hardware detection ----

fn detect_cpu_brand() -> String {
    #[cfg(target_os = "macos")]
    {
        for key in ["machdep.cpu.brand_string", "hw.model"] {
            if let Ok(output) = std::process::Command::new("sysctl")
                .args(["-n", key])
                .output()
            {
                if output.status.success() {
                    if let Ok(text) = String::from_utf8(output.stdout) {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            return trimmed.to_owned();
                        }
                    }
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(contents) = fs::read_to_string("/proc/cpuinfo") {
            for line in contents.lines() {
                if let Some((key, value)) = line.split_once(':') {
                    if key.trim() == "model name" {
                        let trimmed = value.trim();
                        if !trimmed.is_empty() {
                            return trimmed.to_owned();
                        }
                    }
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(value) = std::env::var("PROCESSOR_IDENTIFIER") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    std::env::consts::ARCH.to_owned()
}

fn detect_hardware() -> HardwareFingerprint {
    let logical_cpus = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    HardwareFingerprint {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        cpu_brand_or_model: detect_cpu_brand(),
        logical_cpus,
    }
}

// ---- statistics & hashing ----

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hash_canonical_json(value: &Value) -> String {
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    let bytes = serde_json::to_vec(&sorted).unwrap_or_default();
    sha256_hex(&bytes)
}

fn quantile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = p.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = idx - (lo as f64);
        sorted[lo] + (sorted[hi] - sorted[lo]) * frac
    }
}

fn compute_stats(samples_ms: &[f64]) -> (f64, f64, f64, f64, f64) {
    let mut sorted: Vec<f64> = samples_ms
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .collect();
    if sorted.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0);
    }
    sorted.sort_by(f64::total_cmp);
    let min_ms = sorted[0];
    let max_ms = sorted[sorted.len() - 1];
    let median_ms = quantile_sorted(&sorted, 0.5);
    let q1 = quantile_sorted(&sorted, 0.25);
    let q3 = quantile_sorted(&sorted, 0.75);
    let iqr_ms = (q3 - q1).max(0.0);

    let mut abs_devs: Vec<f64> = sorted.iter().map(|v| (v - median_ms).abs()).collect();
    abs_devs.sort_by(f64::total_cmp);
    let mad_ms = quantile_sorted(&abs_devs, 0.5);

    (median_ms, iqr_ms, mad_ms, min_ms, max_ms)
}

// ---- file I/O helpers ----

fn check_output_path(path_str: &str, field_path: &str, overwrite: bool) -> Result<()> {
    let path = Path::new(path_str);
    if path.as_os_str().is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            field_path,
            "output path must not be empty",
        ));
    }
    if path.is_dir() {
        return Err(Error::new(
            Code::InputInvalid,
            field_path,
            format!("output path {} is a directory", path.display()),
        )
        .hint("choose a regular file path for --output"));
    }
    if !overwrite && path.symlink_metadata().is_ok() {
        return Err(Error::new(
            Code::IoOutputExists,
            field_path,
            format!("output file {} already exists", path.display()),
        )
        .hint("pass overwrite: true or choose another path"));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if !parent.is_dir() {
            return Err(Error::new(
                Code::ProjectIo,
                field_path,
                format!("parent directory {} does not exist", parent.display()),
            )
            .hint("create the parent directory first"));
        }
    }
    Ok(())
}

fn write_json_file(path: &Path, field_path: &str, value: &impl Serialize) -> Result<()> {
    let mut doc = serde_json::to_value(value).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            field_path,
            format!("cannot serialize JSON: {err}"),
        )
    })?;
    doc.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&doc).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            field_path,
            format!("cannot encode JSON: {err}"),
        )
    })?;
    bytes.push(b'\n');
    fs::write(path, bytes).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            field_path,
            format!("cannot write {}: {err}", path.display()),
        )
    })
}

fn validate_bench_report(report: &BenchReport, field_path: &str) -> Result<()> {
    if report.schema_version != BENCH_SCHEMA_VERSION {
        return Err(Error::new(
            Code::InputInvalid,
            field_path,
            format!(
                "unsupported benchmark report schema_version {} (expected {BENCH_SCHEMA_VERSION})",
                report.schema_version
            ),
        ));
    }
    let mut seen = BTreeSet::new();
    for entry in &report.benchmarks {
        if !seen.insert(entry.name.as_str()) {
            return Err(Error::new(
                Code::InputInvalid,
                field_path,
                format!("duplicate benchmark entry {}", quoted(&entry.name)),
            ));
        }
        for (name, value) in [
            ("median_ms", entry.median_ms),
            ("noise_budget_percent", entry.noise_budget_percent),
            ("noise_floor_ms", entry.noise_floor_ms),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(Error::new(
                    Code::InputInvalid,
                    field_path,
                    format!(
                        "benchmark {} has invalid {name} ({value}); must be finite and non-negative",
                        quoted(&entry.name)
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn load_bench_report(path_str: &str, field_path: &str) -> Result<BenchReport> {
    let path = Path::new(path_str);
    let meta = fs::metadata(path).map_err(|err| {
        Error::new(
            Code::InputInvalid,
            field_path,
            format!("cannot read benchmark report {}: {err}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::InputInvalid,
            field_path,
            format!("benchmark report {} is not a regular file", path.display()),
        ));
    }
    if meta.len() > MAX_BENCH_REPORT_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            field_path,
            format!(
                "benchmark report {} ({} bytes) exceeds limit of {MAX_BENCH_REPORT_BYTES} bytes",
                path.display(),
                meta.len()
            ),
        ));
    }
    let file = File::open(path).map_err(|err| {
        Error::new(
            Code::InputInvalid,
            field_path,
            format!("cannot open benchmark report {}: {err}", path.display()),
        )
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_BENCH_REPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            Error::new(
                Code::InputInvalid,
                field_path,
                format!("cannot read benchmark report {}: {err}", path.display()),
            )
        })?;
    if bytes.len() as u64 > MAX_BENCH_REPORT_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            field_path,
            format!(
                "benchmark report {} exceeds limit of {MAX_BENCH_REPORT_BYTES} bytes",
                path.display()
            ),
        ));
    }
    let report: BenchReport = serde_json::from_slice(&bytes).map_err(|err| {
        Error::new(
            Code::InputInvalid,
            field_path,
            format!("invalid benchmark report JSON {}: {err}", path.display()),
        )
    })?;
    validate_bench_report(&report, field_path)?;
    Ok(report)
}

// ---- workload helper ----

fn call_op(registry: &Registry, proj: &Path, op: &str, input: Value) -> Result<Value> {
    let completed = project::call(registry, op, input, Some(proj), Options::default())?;
    Ok(completed.result)
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0_u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(meta) = p.metadata() {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            }
        }
    }
    total
}

struct WorkloadOutput {
    memory_bytes: u64,
    result_sha256: String,
}

fn run_mesh_edit(registry: &Registry, work_dir: &Path) -> Result<WorkloadOutput> {
    let proj = work_dir.join("mesh_edit.formora");
    call_op(registry, &proj, "project.init", json!({}))?;
    call_op(
        registry,
        &proj,
        "mesh.primitive_cube",
        json!({"mesh": "work", "size": [2.0, 2.0, 2.0]}),
    )?;
    call_op(
        registry,
        &proj,
        "mesh.subdivide",
        json!({"mesh": "work", "select": "all", "cuts": 3}),
    )?;
    call_op(
        registry,
        &proj,
        "mesh.bevel",
        json!({"mesh": "work", "select": {"all": []}, "width": 0.04, "segments": 1}),
    )?;
    call_op(
        registry,
        &proj,
        "mesh.extrude",
        json!({
            "mesh": "work",
            "select": {"domain": "face", "where": {"normal": {"direction": [0, 0, 1], "angle_degrees": 10}}},
            "distance": 0.25,
            "mode": "region"
        }),
    )?;
    let inspected = call_op(registry, &proj, "scene.inspect", json!({"mesh": "work"}))?;
    let mut mem = dir_size_bytes(&proj.join("assets"));
    if mem == 0 {
        mem = serde_json::to_vec(&inspected)
            .map(|b| b.len() as u64)
            .unwrap_or(0);
    }
    Ok(WorkloadOutput {
        memory_bytes: mem,
        result_sha256: hash_canonical_json(&inspected),
    })
}

fn run_mesh_boolean(registry: &Registry, work_dir: &Path) -> Result<WorkloadOutput> {
    let proj = work_dir.join("mesh_boolean.formora");
    call_op(registry, &proj, "project.init", json!({}))?;
    call_op(
        registry,
        &proj,
        "mesh.primitive_cube",
        json!({"mesh": "a", "size": [2.0, 2.0, 2.0], "translation": [0.0, 0.0, 0.0]}),
    )?;
    call_op(
        registry,
        &proj,
        "mesh.primitive_cube",
        json!({"mesh": "b", "size": [2.0, 2.0, 2.0], "translation": [0.7, 0.3, 0.2]}),
    )?;
    call_op(
        registry,
        &proj,
        "mesh.primitive_cube",
        json!({"mesh": "c", "size": [1.5, 1.5, 1.5], "translation": [-0.4, 0.2, 0.5]}),
    )?;
    call_op(
        registry,
        &proj,
        "mesh.boolean",
        json!({"mesh": "a", "tool": "b", "mode": "union"}),
    )?;
    call_op(
        registry,
        &proj,
        "mesh.boolean",
        json!({"mesh": "a", "tool": "c", "mode": "difference"}),
    )?;
    let inspected = call_op(registry, &proj, "scene.inspect", json!({"mesh": "a"}))?;
    let mut mem = dir_size_bytes(&proj.join("assets"));
    if mem == 0 {
        mem = serde_json::to_vec(&inspected)
            .map(|b| b.len() as u64)
            .unwrap_or(0);
    }
    Ok(WorkloadOutput {
        memory_bytes: mem,
        result_sha256: hash_canonical_json(&inspected),
    })
}

fn run_render(registry: &Registry, work_dir: &Path) -> Result<WorkloadOutput> {
    let proj = work_dir.join("render.formora");
    let png_path = work_dir.join("render.png");
    call_op(registry, &proj, "project.init", json!({}))?;

    let mut ops = Vec::new();
    ops.push(json!({
        "operation": "scene.create",
        "input": {"id": "floor", "kind": "plane", "size": [12.0, 12.0], "translation": [0.0, 0.0, 0.0]}
    }));
    ops.push(json!({
        "operation": "scene.create",
        "input": {"id": "sun", "kind": "light", "translation": [5.0, -5.0, 8.0], "intensity": 2.5}
    }));
    for row in 0..4 {
        for col in 0..4 {
            let x = (col as f64 - 1.5) * 1.8;
            let y = (row as f64 - 1.5) * 1.8;
            let h = 0.6 + ((row * 4 + col) % 5) as f64 * 0.35;
            ops.push(json!({
                "operation": "scene.create",
                "input": {
                    "id": format!("obj_{row}_{col}"),
                    "kind": "cube",
                    "size": [1.0, 1.0, h],
                    "translation": [x, y, h * 0.5]
                }
            }));
        }
    }
    call_op(registry, &proj, "batch.run", json!({"operations": ops}))?;

    let width = 256_u64;
    let height = 256_u64;
    call_op(
        registry,
        &proj,
        "render.image",
        json!({
            "output": png_path.to_string_lossy(),
            "overwrite": true,
            "view": "iso",
            "width": width,
            "height": height,
            "engine": "cpu"
        }),
    )?;
    let png_bytes = fs::read(&png_path).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "",
            format!("cannot read rendered benchmark image: {err}"),
        )
    })?;
    let framebuffer_bytes = width.saturating_mul(height).saturating_mul(4);
    Ok(WorkloadOutput {
        memory_bytes: framebuffer_bytes.saturating_add(png_bytes.len() as u64),
        result_sha256: sha256_hex(&png_bytes),
    })
}

fn run_simulation(registry: &Registry, work_dir: &Path) -> Result<WorkloadOutput> {
    let proj = work_dir.join("simulation.formora");
    call_op(registry, &proj, "project.init", json!({}))?;

    let mut ops = Vec::new();
    ops.push(json!({
        "operation": "scene.create",
        "input": {"id": "ground", "kind": "cube", "size": [20.0, 20.0, 1.0], "translation": [0.0, 0.0, -0.5]}
    }));
    ops.push(json!({
        "operation": "physics.body_set",
        "input": {"entity": "ground", "kind": "static"}
    }));
    ops.push(json!({
        "operation": "physics.collider_set",
        "input": {"entity": "ground", "shape": {"type": "box", "half_extents": [10.0, 10.0, 0.5]}}
    }));
    for i in 0..8_u32 {
        let id = format!("body_{i:02}");
        let x = ((i % 4) as f64 - 1.5) * 1.4;
        let y = ((i / 4) as f64 - 0.5) * 1.4;
        let z = 2.0 + (i as f64) * 0.6;
        ops.push(json!({
            "operation": "scene.create",
            "input": {"id": id, "kind": "cube", "size": [0.8, 0.8, 0.8], "translation": [x, y, z]}
        }));
        ops.push(json!({
            "operation": "physics.body_set",
            "input": {"entity": id, "kind": "dynamic"}
        }));
        ops.push(json!({
            "operation": "physics.collider_set",
            "input": {"entity": id, "shape": {"type": "box", "half_extents": [0.4, 0.4, 0.4]}}
        }));
    }
    call_op(registry, &proj, "batch.run", json!({"operations": ops}))?;

    call_op(
        registry,
        &proj,
        "sim.bake",
        json!({"cache": "bench_sim", "start": 1, "end": 30, "seed": 42}),
    )?;
    let _mid = call_op(
        registry,
        &proj,
        "sim.frame_get",
        json!({"cache": "bench_sim", "frame": 15}),
    )?;
    let end = call_op(
        registry,
        &proj,
        "sim.frame_get",
        json!({"cache": "bench_sim", "frame": 30}),
    )?;
    let status = call_op(registry, &proj, "sim.status", json!({"cache": "bench_sim"}))?;
    let total_bytes = status["caches"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|entry| entry["total_bytes"].as_u64())
        .unwrap_or(0)
        .max(dir_size_bytes(&proj.join("assets")));
    Ok(WorkloadOutput {
        memory_bytes: total_bytes,
        result_sha256: hash_canonical_json(&end),
    })
}

fn run_world_streaming(registry: &Registry, work_dir: &Path) -> Result<WorkloadOutput> {
    let proj = work_dir.join("world_streaming.formora");
    let flight_path = work_dir.join("flight.json");
    fs::write(
        &flight_path,
        b"[[-180.0, -180.0, 40.0], [0.0, 0.0, 40.0], [180.0, 180.0, 40.0]]\n",
    )
    .map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "",
            format!("cannot write benchmark flight path: {err}"),
        )
    })?;

    call_op(registry, &proj, "project.init", json!({}))?;
    call_op(
        registry,
        &proj,
        "terrain.create",
        json!({
            "id": "land",
            "size_m": 512.0,
            "spacing_m": 4.0,
            "tile_samples": 65,
            "noise": "fbm",
            "amplitude_m": 25.0,
            "seed": 7
        }),
    )?;
    call_op(
        registry,
        &proj,
        "pcg.graph_set",
        json!({
            "graph": "scatter",
            "nodes": [
                {"id": "pts", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.002}},
                {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "tree", "weight": 1.0}]}}
            ],
            "edges": [{"from": "pts", "to": "sp"}]
        }),
    )?;
    call_op(
        registry,
        &proj,
        "pcg.generate",
        json!({"graph": "scatter", "terrain": "land", "seed": 42}),
    )?;
    call_op(registry, &proj, "world.partition", json!({"cell_m": 256.0}))?;
    call_op(
        registry,
        &proj,
        "world.hlod_build",
        json!({"levels": 2, "triangle_ratio": 0.1}),
    )?;
    let traversed = call_op(
        registry,
        &proj,
        "world.traverse",
        json!({
            "path": flight_path.to_string_lossy(),
            "budget_mib": 64.0,
            "load_radius_m": 256.0
        }),
    )?;
    let peak_resident = traversed["peak_resident_bytes"].as_u64().unwrap_or(0);
    let peak_heap = traversed["peak_heap_bytes"].as_u64().unwrap_or(0);
    let mem = peak_resident.max(peak_heap).max(1);
    Ok(WorkloadOutput {
        memory_bytes: mem,
        result_sha256: hash_canonical_json(&traversed),
    })
}

fn run_project_save(registry: &Registry, work_dir: &Path) -> Result<WorkloadOutput> {
    let proj = work_dir.join("project_save.formora");
    call_op(registry, &proj, "project.init", json!({}))?;

    let mut ops = Vec::with_capacity(250);
    for i in 0..250_u32 {
        let x = (i % 25) as f64 * 1.5;
        let y = (i / 25) as f64 * 1.5;
        ops.push(json!({
            "operation": "scene.create",
            "input": {
                "id": format!("ent_{i:03}"),
                "kind": "cube",
                "size": [0.5, 0.5, 0.5],
                "translation": [x, y, 0.25]
            }
        }));
    }
    call_op(registry, &proj, "batch.run", json!({"operations": ops}))?;

    // Incremental edits and reloads.
    for i in 0..10_u32 {
        call_op(
            registry,
            &proj,
            "scene.set_transform",
            json!({
                "id": format!("ent_{i:03}"),
                "translation": [i as f64 * 1.5, 0.0, 1.0 + i as f64 * 0.1]
            }),
        )?;
    }

    let doc_bytes = fs::read(proj.join("project.json")).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "",
            format!("cannot read benchmark project.json: {err}"),
        )
    })?;
    let total_bytes = (doc_bytes.len() as u64).saturating_add(dir_size_bytes(&proj.join("assets")));
    Ok(WorkloadOutput {
        memory_bytes: total_bytes,
        result_sha256: sha256_hex(&doc_bytes),
    })
}

struct WorkloadSpec {
    name: &'static str,
    domain: &'static str,
    noise_budget_percent: f64,
    noise_floor_ms: f64,
    run: fn(&Registry, &Path) -> Result<WorkloadOutput>,
}

const WORKLOADS: [WorkloadSpec; 6] = [
    WorkloadSpec {
        name: "mesh_edit",
        domain: "mesh_edit",
        noise_budget_percent: DEFAULT_NOISE_BUDGET_PERCENT,
        noise_floor_ms: DEFAULT_NOISE_FLOOR_MS,
        run: run_mesh_edit,
    },
    WorkloadSpec {
        name: "mesh_boolean",
        domain: "mesh_boolean",
        noise_budget_percent: DEFAULT_NOISE_BUDGET_PERCENT,
        noise_floor_ms: DEFAULT_NOISE_FLOOR_MS,
        run: run_mesh_boolean,
    },
    WorkloadSpec {
        name: "render",
        domain: "render",
        noise_budget_percent: DEFAULT_NOISE_BUDGET_PERCENT,
        noise_floor_ms: DEFAULT_NOISE_FLOOR_MS,
        run: run_render,
    },
    WorkloadSpec {
        name: "simulation",
        domain: "simulation",
        noise_budget_percent: DEFAULT_NOISE_BUDGET_PERCENT,
        noise_floor_ms: DEFAULT_NOISE_FLOOR_MS,
        run: run_simulation,
    },
    WorkloadSpec {
        name: "world_streaming",
        domain: "world_streaming",
        noise_budget_percent: DEFAULT_NOISE_BUDGET_PERCENT,
        noise_floor_ms: DEFAULT_NOISE_FLOOR_MS,
        run: run_world_streaming,
    },
    WorkloadSpec {
        name: "project_save",
        domain: "project_save",
        noise_budget_percent: DEFAULT_NOISE_BUDGET_PERCENT,
        noise_floor_ms: DEFAULT_NOISE_FLOOR_MS,
        run: run_project_save,
    },
];

// ---- bench.run ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BenchRunInput {
    /// Benchmark suite to execute: "standard" (default, 5 samples) or "quick" (1 sample).
    #[serde(default = "default_suite")]
    suite: String,
    /// Optional path to write the canonical JSON benchmark report.
    output: Option<String>,
    /// Allow replacing an existing output file. Defaults to false.
    #[serde(default)]
    overwrite: bool,
    /// Optional measured sample count override (1..=50).
    samples: Option<u32>,
}

fn bench_run(cx: &mut ExternalContext, input: BenchRunInput) -> Result<BenchReport> {
    let default_samples = match input.suite.as_str() {
        "standard" => STANDARD_SAMPLES,
        "quick" => QUICK_SAMPLES,
        other => {
            return Err(Error::new(
                Code::BenchUnknownSuite,
                "/suite",
                format!("unknown benchmark suite {}", quoted(other)),
            )
            .hint("use \"standard\" or \"quick\""));
        }
    };
    let samples = input.samples.unwrap_or(default_samples);
    if !(1..=MAX_SAMPLES).contains(&samples) {
        return Err(Error::new(
            Code::InputInvalid,
            "/samples",
            format!("samples must be in 1..={MAX_SAMPLES}, got {samples}"),
        ));
    }
    if let Some(output_path) = &input.output {
        check_output_path(output_path, "/output", input.overwrite)?;
    }

    let hardware = detect_hardware();
    let registry = cx.registry();
    let total_start = Instant::now();
    let mut entries = Vec::with_capacity(WORKLOADS.len());

    for spec in &WORKLOADS {
        // Warm-up iteration (discarded from timing samples).
        for w in 0..WARMUP_RUNS {
            let tmp = TempDir::new(&format!("formora-bench-w-{}-{w}", spec.name))?;
            let _ = (spec.run)(registry, tmp.path())?;
        }

        let mut samples_ms = Vec::with_capacity(samples as usize);
        let mut last_out: Option<WorkloadOutput> = None;
        for s in 0..samples {
            let tmp = TempDir::new(&format!("formora-bench-s-{}-{s}", spec.name))?;
            let start = Instant::now();
            let out = (spec.run)(registry, tmp.path())?;
            let elapsed_ms = start.elapsed().as_secs_f64() * 1_000.0;
            samples_ms.push(elapsed_ms);
            last_out = Some(out);
        }

        let final_out = last_out
            .ok_or_else(|| Error::new(Code::InputInvalid, "/samples", "no benchmark sample ran"))?;
        let (median_ms, iqr_ms, mad_ms, min_ms, max_ms) = compute_stats(&samples_ms);
        entries.push(BenchmarkEntry {
            name: spec.name.to_owned(),
            domain: spec.domain.to_owned(),
            samples_ms,
            median_ms,
            iqr_ms,
            mad_ms,
            min_ms,
            max_ms,
            noise_budget_percent: spec.noise_budget_percent,
            noise_floor_ms: spec.noise_floor_ms,
            memory_bytes: final_out.memory_bytes,
            result_sha256: final_out.result_sha256,
        });
    }

    let total_elapsed_ms = total_start.elapsed().as_secs_f64() * 1_000.0;
    let report = BenchReport {
        schema_version: BENCH_SCHEMA_VERSION,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        suite: input.suite,
        samples,
        warmup: WARMUP_RUNS,
        hardware,
        total_elapsed_ms,
        benchmarks: entries,
        output: input.output.clone(),
    };

    if let Some(output_path) = &input.output {
        write_json_file(Path::new(output_path), "/output", &report)?;
    }
    Ok(report)
}

// ---- bench.compare ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BenchCompareInput {
    /// Baseline benchmark report JSON file path.
    left: String,
    /// Candidate benchmark report JSON file path.
    right: String,
    /// Optional maximum permitted percentage increase before flagging a regression.
    /// Defaults to each benchmark's declared `noise_budget_percent` (with `noise_floor_ms`).
    max_regression_percent: Option<f64>,
}

fn compare_latency(
    left: &BenchmarkEntry,
    right: &BenchmarkEntry,
    override_pct: Option<f64>,
) -> BenchComparison {
    let threshold = override_pct.unwrap_or(left.noise_budget_percent);
    let floor_ms = if override_pct.is_some() {
        0.0
    } else {
        left.noise_floor_ms
    };
    let delta = right.median_ms - left.median_ms;
    let (delta_percent, pct_exceeded) = if left.median_ms > 0.0 {
        let pct = (delta / left.median_ms) * 100.0;
        let finite_pct = if pct.is_finite() { Some(pct) } else { None };
        (finite_pct, pct > threshold)
    } else if right.median_ms > 0.0 {
        (None, true)
    } else {
        (Some(0.0), false)
    };
    let regressed = pct_exceeded && delta > floor_ms;
    let reason = if regressed {
        Some("latency_regression".to_owned())
    } else {
        None
    };
    BenchComparison {
        name: left.name.clone(),
        metric: "median_ms".to_owned(),
        left: left.median_ms,
        right: right.median_ms,
        delta,
        delta_percent,
        threshold_percent: threshold,
        noise_floor_ms: floor_ms,
        regressed,
        reason,
    }
}

fn compare_memory(
    left: &BenchmarkEntry,
    right: &BenchmarkEntry,
    override_pct: Option<f64>,
) -> BenchComparison {
    let threshold = override_pct.unwrap_or(left.noise_budget_percent);
    let l = left.memory_bytes as f64;
    let r = right.memory_bytes as f64;
    let delta = r - l;
    let (delta_percent, regressed) = if l > 0.0 {
        let pct = (delta / l) * 100.0;
        let finite_pct = if pct.is_finite() { Some(pct) } else { None };
        (finite_pct, pct > threshold)
    } else if r > 0.0 {
        (None, true)
    } else {
        (Some(0.0), false)
    };
    let reason = if regressed {
        Some("memory_regression".to_owned())
    } else {
        None
    };
    BenchComparison {
        name: left.name.clone(),
        metric: "memory_bytes".to_owned(),
        left: l,
        right: r,
        delta,
        delta_percent,
        threshold_percent: threshold,
        noise_floor_ms: 0.0,
        regressed,
        reason,
    }
}

fn bench_compare(_: &mut QueryContext, input: BenchCompareInput) -> Result<BenchCompareResult> {
    if let Some(pct) = input.max_regression_percent {
        if !pct.is_finite() || pct < 0.0 {
            return Err(Error::new(
                Code::InputInvalid,
                "/max_regression_percent",
                "max_regression_percent must be finite and non-negative",
            ));
        }
    }

    let left = load_bench_report(&input.left, "/left")?;
    let right = load_bench_report(&input.right, "/right")?;

    if left.hardware != right.hardware {
        return Err(Error::new(
            Code::BenchHardwareMismatch,
            "",
            format!(
                "hardware mismatch: left is {}/{}/{} ({} CPUs), right is {}/{}/{} ({} CPUs)",
                left.hardware.os,
                left.hardware.arch,
                left.hardware.cpu_brand_or_model,
                left.hardware.logical_cpus,
                right.hardware.os,
                right.hardware.arch,
                right.hardware.cpu_brand_or_model,
                right.hardware.logical_cpus,
            ),
        )
        .hint("compare benchmark reports collected on the same machine"));
    }

    let right_map: BTreeMap<&str, &BenchmarkEntry> = right
        .benchmarks
        .iter()
        .map(|entry| (entry.name.as_str(), entry))
        .collect();

    let mut comparisons = Vec::new();
    for left_entry in &left.benchmarks {
        if let Some(right_entry) = right_map.get(left_entry.name.as_str()) {
            comparisons.push(compare_latency(
                left_entry,
                right_entry,
                input.max_regression_percent,
            ));
            comparisons.push(compare_memory(
                left_entry,
                right_entry,
                input.max_regression_percent,
            ));
        } else {
            comparisons.push(BenchComparison {
                name: left_entry.name.clone(),
                metric: "presence".to_owned(),
                left: 1.0,
                right: 0.0,
                delta: -1.0,
                delta_percent: Some(-100.0),
                threshold_percent: 0.0,
                noise_floor_ms: 0.0,
                regressed: true,
                reason: Some("missing_benchmark".to_owned()),
            });
        }
    }

    let regressions: Vec<BenchComparison> = comparisons
        .iter()
        .filter(|c| c.regressed)
        .cloned()
        .collect();
    let passed = regressions.is_empty();

    Ok(BenchCompareResult {
        passed,
        hardware: left.hardware,
        left_version: left.version,
        right_version: right.version,
        max_regression_percent: input.max_regression_percent,
        comparisons,
        regressions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_stats_returns_expected_dispersion() {
        let (median, iqr, mad, min, max) = compute_stats(&[10.0, 20.0, 30.0, 40.0, 50.0]);
        assert_eq!(min, 10.0);
        assert_eq!(max, 50.0);
        assert_eq!(median, 30.0);
        assert_eq!(iqr, 20.0);
        assert_eq!(mad, 10.0);
    }

    #[test]
    fn compare_latency_respects_floor_when_no_override() {
        let left = BenchmarkEntry {
            name: "fast".to_owned(),
            domain: "mesh_edit".to_owned(),
            samples_ms: vec![0.5],
            median_ms: 0.5,
            iqr_ms: 0.0,
            mad_ms: 0.0,
            min_ms: 0.5,
            max_ms: 0.5,
            noise_budget_percent: 35.0,
            noise_floor_ms: 1.0,
            memory_bytes: 100,
            result_sha256: "0".repeat(64),
        };
        let mut right = left.clone();
        right.median_ms = 1.0; // +100% but only +0.5 ms (< 1.0 ms floor)
        assert!(!compare_latency(&left, &right, None).regressed);
        // With explicit override, floor is 0 so +100% fails.
        assert!(compare_latency(&left, &right, Some(25.0)).regressed);
    }

    #[test]
    fn compare_latency_guards_non_finite_delta_percent() {
        let left = BenchmarkEntry {
            name: "tiny".to_owned(),
            domain: "mesh_edit".to_owned(),
            samples_ms: vec![f64::MIN_POSITIVE],
            median_ms: f64::MIN_POSITIVE,
            iqr_ms: 0.0,
            mad_ms: 0.0,
            min_ms: f64::MIN_POSITIVE,
            max_ms: f64::MIN_POSITIVE,
            noise_budget_percent: 35.0,
            noise_floor_ms: 0.0,
            memory_bytes: 1,
            result_sha256: "0".repeat(64),
        };
        let mut right = left.clone();
        right.median_ms = f64::MAX;
        let cmp = compare_latency(&left, &right, None);
        assert_eq!(cmp.delta_percent, None);
        assert!(cmp.regressed);
    }
}
