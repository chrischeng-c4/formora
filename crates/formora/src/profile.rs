//! Profiling, named budgets, Chrome trace export, and report regression comparison.
//! See `docs/profiling.md`.
use formora_core::budget::{
    BudgetSpec, BudgetViolation, Contributor, DEFAULT_MAX_REGRESSION_PERCENT, DeterministicStats,
    MAX_PROFILE_FRAMES, MAX_PROFILE_TICKS, MAX_TRACE_EVENTS, MetricValue, SceneMetrics,
    TimingStats, check_budget, compute_scene_metrics, top_contributors,
};
use formora_core::error::{Code, Error, did_you_mean, quoted};
use formora_core::game::DEFAULT_TICK_RATE;
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
    Warning,
};
use formora_core::scene::{Scene, check_new_id};
use formora_game::cook::measure_cooked_bytes;
use formora_game::events::EventFsmScriptSystem;
use formora_game::operations::load_script_assets;
use formora_game::runtime::Runtime;
use formora_render::cpu_raster::{MAX_IMAGE_SIDE, MIN_IMAGE_SIDE};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

fn default_profile_ticks() -> u64 {
    60
}

fn default_profile_frames() -> u64 {
    10
}

fn default_tick_rate() -> u32 {
    DEFAULT_TICK_RATE
}

fn default_profile_width() -> u32 {
    256
}

fn default_profile_height() -> u32 {
    256
}

fn default_max_regression_percent() -> f64 {
    DEFAULT_MAX_REGRESSION_PERCENT
}

/// Registers `profile.run`, `budget.set`, `budget.check`, and `profile.compare`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for operation in [
        Operation::external(
            "profile.run",
            "Measure deterministic scene costs, tick/frame timings, and optional Chrome trace",
            profile_run,
        )
        .example(json!({"ticks": 0, "frames": 0})),
        Operation::edit(
            "budget.set",
            "Store or replace a named scene cost and timing budget in the project",
            budget_set,
        )
        .example(json!({"name": "desktop", "triangles": 2_000_000, "draw_calls": 1_500})),
        Operation::query(
            "budget.check",
            "Check a named budget against deterministic scene costs and optional timings",
            budget_check,
        )
        .example_after(
            [(
                "budget.set",
                json!({"name": "desktop", "triangles": 2_000_000}),
            )],
            json!({"name": "desktop"}),
        ),
        Operation::query(
            "profile.compare",
            "Compare two saved profile reports and fail with exit 2 on metric regressions",
            profile_compare,
        )
        .without_project()
        .example(json!({"left": "a.json", "right": "b.json", "max_regression_percent": 20.0})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- shared types ----

/// Host environment metadata included in profile reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostMetadata {
    pub os: String,
    pub arch: String,
    pub cpu_count: usize,
    pub adapter: Option<String>,
}

/// Full report produced by `profile.run` and consumed by `profile.compare`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileReport {
    pub schema_version: u32,
    pub metrics: DeterministicStats,
    pub contributors: BTreeMap<String, Vec<Contributor>>,
    pub tick_ms: TimingStats,
    pub frame_ms: TimingStats,
    pub host: HostMetadata,
    pub ticks: u64,
    pub frames: u64,
    pub trace_events: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct TraceEvent {
    name: &'static str,
    ph: &'static str,
    ts: f64,
    dur: f64,
    pid: u32,
    tid: u32,
}

fn host_cpu_count() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
}

fn check_external_file_path(
    path_str: &str,
    field_path: &str,
    in_project: bool,
    overwrite: bool,
) -> Result<()> {
    let path = Path::new(path_str);
    if path.as_os_str().is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            field_path,
            "path must not be empty",
        ));
    }
    if in_project {
        return Err(Error::new(
            Code::InputInvalid,
            field_path,
            "output path must be outside the project folder",
        )
        .hint("choose a path outside --project"));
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

fn compute_full_metrics(
    registry: &Registry,
    scene: &Scene,
    load_asset: impl Fn(&formora_core::project::AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<SceneMetrics> {
    scene.read_meshes()?;
    let evaluated = registry.evaluate(scene)?;
    let (cooked_total, cooked_breakdown) = measure_cooked_bytes(scene, load_asset)?;
    let mut metrics = compute_scene_metrics(scene, &evaluated, Some(cooked_total));
    metrics.contributors.insert(
        "cooked_bytes".to_owned(),
        top_contributors(cooked_breakdown),
    );
    Ok(metrics)
}

fn run_tick_timings(
    scene: &Scene,
    load_asset: impl Fn(&formora_core::project::AssetId) -> Result<std::sync::Arc<[u8]>>,
    tick_rate: u32,
    ticks: u64,
    seed: u64,
    trace_events: Option<&mut Vec<TraceEvent>>,
    origin: Instant,
) -> Result<(u64, TimingStats)> {
    if ticks == 0 {
        return Ok((0, TimingStats::empty()));
    }
    let script_assets = load_script_assets(scene, load_asset)?;
    let mut runtime = Runtime::from_scene(scene, tick_rate, seed, ticks)?;
    let system = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    runtime.register_system(Box::new(system));

    let mut samples_ms = Vec::with_capacity(usize::try_from(ticks).unwrap_or(0));
    let mut trace = trace_events;
    for _ in 0..ticks {
        let start = Instant::now();
        runtime.step_tick(&[]);
        let elapsed = start.elapsed();
        let dur_ms = elapsed.as_secs_f64() * 1_000.0;
        samples_ms.push(dur_ms);
        if let Some(events) = trace.as_deref_mut() {
            let ts_us = start.saturating_duration_since(origin).as_secs_f64() * 1_000_000.0;
            let dur_us = elapsed.as_secs_f64() * 1_000_000.0;
            events.push(TraceEvent {
                name: "tick",
                ph: "X",
                ts: ts_us,
                dur: dur_us,
                pid: 1,
                tid: 1,
            });
        }
    }
    Ok((ticks, TimingStats::from_samples_ms(&samples_ms)))
}

fn run_frame_timings(
    registry: &Registry,
    scene: &Scene,
    frames: u64,
    width: u32,
    height: u32,
    trace_events: Option<&mut Vec<TraceEvent>>,
    origin: Instant,
) -> (u64, TimingStats, Option<String>, Option<Warning>) {
    if frames == 0 {
        let _ = (registry, scene, width, height, trace_events, origin);
        return (0, TimingStats::empty(), None, None);
    }
    #[cfg(feature = "preview")]
    {
        match formora_render::core::gpu::UnifiedRenderer::new() {
            Ok(gpu) => {
                let adapter_name = gpu.adapter_name().to_owned();
                let Ok(evaluated) = registry.evaluate(scene) else {
                    return (0, TimingStats::empty(), Some(adapter_name), None);
                };
                let Ok(render_scene) = formora_render::cpu_raster::prepare_scene(&evaluated) else {
                    // Empty scene has no visible geometry to rasterize; succeed with empty frame timings.
                    return (0, TimingStats::empty(), Some(adapter_name), None);
                };
                let view_spec = if let Some(cam_id) = &evaluated.active_camera {
                    formora_render::cpu_raster::ViewSpec::Camera(cam_id.clone())
                } else {
                    formora_render::cpu_raster::ViewSpec::Iso
                };
                let Ok(camera) = formora_render::cpu_raster::build_camera(
                    &evaluated,
                    render_scene.bounds,
                    &view_spec,
                    width,
                    height,
                    "",
                ) else {
                    return (0, TimingStats::empty(), Some(adapter_name), None);
                };
                let extracted =
                    formora_render::core::extract::ExtractedScene::from_render_scene(&render_scene);
                let mut samples_ms = Vec::with_capacity(usize::try_from(frames).unwrap_or(0));
                let mut trace = trace_events;
                let mut completed = 0_u64;
                for _ in 0..frames {
                    let start = Instant::now();
                    if gpu
                        .render_extracted(
                            &extracted,
                            &camera,
                            width,
                            height,
                            formora_render::cpu_raster::RenderPass::Color,
                        )
                        .is_err()
                    {
                        break;
                    }
                    let elapsed = start.elapsed();
                    samples_ms.push(elapsed.as_secs_f64() * 1_000.0);
                    completed = completed.saturating_add(1);
                    if let Some(events) = trace.as_deref_mut() {
                        let ts_us =
                            start.saturating_duration_since(origin).as_secs_f64() * 1_000_000.0;
                        let dur_us = elapsed.as_secs_f64() * 1_000_000.0;
                        events.push(TraceEvent {
                            name: "frame",
                            ph: "X",
                            ts: ts_us,
                            dur: dur_us,
                            pid: 1,
                            tid: 2,
                        });
                    }
                }
                (
                    completed,
                    TimingStats::from_samples_ms(&samples_ms),
                    Some(adapter_name),
                    None,
                )
            }
            Err(err) => {
                let _ = (registry, scene, width, height, trace_events, origin);
                (
                    0,
                    TimingStats::empty(),
                    None,
                    Some(Warning {
                        code: Code::RenderNoAdapter,
                        path: String::new(),
                        message: format!(
                            "no GPU adapter available ({}); frame timing fields are null",
                            err.message
                        ),
                    }),
                )
            }
        }
    }
    #[cfg(not(feature = "preview"))]
    {
        let _ = (registry, scene, width, height, trace_events, origin);
        (
            0,
            TimingStats::empty(),
            None,
            Some(Warning {
                code: Code::RenderNoAdapter,
                path: String::new(),
                message: "this build has no GPU renderer feature; frame timing fields are null"
                    .to_owned(),
            }),
        )
    }
}

fn check_profile_bounds(ticks: u64, frames: u64, width: u32, height: u32) -> Result<()> {
    if ticks > MAX_PROFILE_TICKS {
        return Err(Error::new(
            Code::LimitExceeded,
            "/ticks",
            format!("ticks {ticks} exceeds limit of {MAX_PROFILE_TICKS}"),
        )
        .hint(format!("pass ticks in 0..={MAX_PROFILE_TICKS}")));
    }
    if frames > MAX_PROFILE_FRAMES {
        return Err(Error::new(
            Code::LimitExceeded,
            "/frames",
            format!("frames {frames} exceeds limit of {MAX_PROFILE_FRAMES}"),
        )
        .hint(format!("pass frames in 0..={MAX_PROFILE_FRAMES}")));
    }
    let total_events = ticks.saturating_add(frames);
    if total_events > MAX_TRACE_EVENTS as u64 {
        return Err(Error::new(
            Code::LimitExceeded,
            "",
            format!("trace events {total_events} exceed limit of {MAX_TRACE_EVENTS}"),
        ));
    }
    if !(MIN_IMAGE_SIDE..=MAX_IMAGE_SIDE).contains(&width) {
        return Err(Error::new(
            Code::RenderSizeLimit,
            "/width",
            format!("width must be in {MIN_IMAGE_SIDE}..={MAX_IMAGE_SIDE}, got {width}"),
        ));
    }
    if !(MIN_IMAGE_SIDE..=MAX_IMAGE_SIDE).contains(&height) {
        return Err(Error::new(
            Code::RenderSizeLimit,
            "/height",
            format!("height must be in {MIN_IMAGE_SIDE}..={MAX_IMAGE_SIDE}, got {height}"),
        ));
    }
    Ok(())
}

// ---- profile.run ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProfileRunInput {
    /// Number of fixed simulation ticks to run (0..=100,000). Defaults to 60.
    #[serde(default = "default_profile_ticks")]
    ticks: u64,
    /// Number of offscreen GPU frames to render (0..=100,000). Defaults to 10.
    #[serde(default = "default_profile_frames")]
    frames: u64,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit deterministic PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Offscreen render width in pixels (16..=8192). Defaults to 256.
    #[serde(default = "default_profile_width")]
    width: u32,
    /// Offscreen render height in pixels (16..=8192). Defaults to 256.
    #[serde(default = "default_profile_height")]
    height: u32,
    /// Optional path to write Chrome Trace Event JSON (outside the project folder).
    trace: Option<String>,
    /// Optional path to write the profile report JSON (outside the project folder).
    output: Option<String>,
    /// Allow overwriting existing trace/output files. Defaults to false.
    #[serde(default)]
    overwrite: bool,
}

fn profile_run(cx: &mut ExternalContext, input: ProfileRunInput) -> Result<ProfileReport> {
    check_profile_bounds(input.ticks, input.frames, input.width, input.height)?;
    if let Some(trace_path) = &input.trace {
        check_external_file_path(
            trace_path,
            "/trace",
            cx.is_in_project(Path::new(trace_path)),
            input.overwrite,
        )?;
    }
    if let Some(output_path) = &input.output {
        check_external_file_path(
            output_path,
            "/output",
            cx.is_in_project(Path::new(output_path)),
            input.overwrite,
        )?;
    }

    let scene = cx.scene()?;
    let metrics = compute_full_metrics(cx.registry(), scene, |id| cx.asset(id))?;
    let origin = Instant::now();
    let mut trace_events = input.trace.as_ref().map(|_| Vec::new());

    let (completed_ticks, tick_ms) = run_tick_timings(
        scene,
        |id| cx.asset(id),
        input.tick_rate,
        input.ticks,
        input.seed,
        trace_events.as_mut(),
        origin,
    )?;
    let (completed_frames, frame_ms, adapter, warning) = run_frame_timings(
        cx.registry(),
        scene,
        input.frames,
        input.width,
        input.height,
        trace_events.as_mut(),
        origin,
    );
    if let Some(w) = warning {
        cx.warn(w);
    }

    let trace_count = trace_events.as_ref().map_or(0, Vec::len);
    if let (Some(trace_path), Some(events)) = (&input.trace, &trace_events) {
        if events.len() > MAX_TRACE_EVENTS {
            return Err(Error::new(
                Code::LimitExceeded,
                "/trace",
                format!(
                    "trace events {} exceed limit of {MAX_TRACE_EVENTS}",
                    events.len()
                ),
            ));
        }
        let doc = json!({ "traceEvents": events });
        write_json_file(Path::new(trace_path), "/trace", &doc)?;
    }

    let report = ProfileReport {
        schema_version: 1,
        metrics: metrics.stats,
        contributors: metrics.contributors,
        tick_ms,
        frame_ms,
        host: HostMetadata {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            cpu_count: host_cpu_count(),
            adapter,
        },
        ticks: completed_ticks,
        frames: completed_frames,
        trace_events: trace_count,
        trace: input.trace,
        output: input.output.clone(),
    };

    if let Some(output_path) = &input.output {
        write_json_file(Path::new(output_path), "/output", &report)?;
    }
    Ok(report)
}

// ---- budget.set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BudgetSetInput {
    /// Budget name (1..=128 ASCII letters, digits, `_`, or `-`).
    name: String,
    /// Maximum evaluated triangles across visible mesh elements (including instances).
    triangles: Option<u64>,
    /// Maximum evaluated vertices across visible mesh elements.
    vertices: Option<u64>,
    /// Maximum deterministic draw-call batches.
    draw_calls: Option<u64>,
    /// Maximum visible expanded instance copies.
    instances: Option<u64>,
    /// Maximum visible lights.
    lights: Option<u64>,
    /// Maximum GPU resident texture/image bytes (including mip chains).
    texture_bytes: Option<u64>,
    /// Maximum deterministic GPU vertex + index bytes.
    mesh_bytes: Option<u64>,
    /// Maximum authored entity count.
    entities: Option<u64>,
    /// Maximum total cooked payload bytes.
    cooked_bytes: Option<u64>,
    /// Maximum p95 simulation tick duration in milliseconds.
    tick_p95_ms: Option<f64>,
    /// Maximum p95 offscreen frame render duration in milliseconds.
    frame_p95_ms: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct BudgetSetResult {
    name: String,
    budget: BudgetSpec,
}

fn budget_set(cx: &mut EditContext, input: BudgetSetInput) -> Result<BudgetSetResult> {
    check_new_id("/name", &input.name)?;
    if let Some(ms) = input.tick_p95_ms {
        if !ms.is_finite() || ms < 0.0 {
            return Err(Error::new(
                Code::InputInvalid,
                "/tick_p95_ms",
                "tick_p95_ms must be finite and non-negative",
            ));
        }
    }
    if let Some(ms) = input.frame_p95_ms {
        if !ms.is_finite() || ms < 0.0 {
            return Err(Error::new(
                Code::InputInvalid,
                "/frame_p95_ms",
                "frame_p95_ms must be finite and non-negative",
            ));
        }
    }
    let spec = BudgetSpec {
        triangles: input.triangles,
        vertices: input.vertices,
        draw_calls: input.draw_calls,
        instances: input.instances,
        lights: input.lights,
        texture_bytes: input.texture_bytes,
        mesh_bytes: input.mesh_bytes,
        entities: input.entities,
        cooked_bytes: input.cooked_bytes,
        tick_p95_ms: input.tick_p95_ms,
        frame_p95_ms: input.frame_p95_ms,
    };
    if spec.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "",
            "budget.set requires at least one limit field",
        )
        .hint("specify e.g. --triangles 2000000 or --draw-calls 1500"));
    }
    cx.scene_mut()
        .budgets
        .insert(input.name.clone(), spec.clone());
    Ok(BudgetSetResult {
        name: input.name,
        budget: spec,
    })
}

// ---- budget.check ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BudgetCheckInput {
    /// Name of the stored budget to check.
    name: String,
    /// When true, also measure and enforce `tick_p95_ms` and `frame_p95_ms`. Defaults to false.
    #[serde(default)]
    include_timing: bool,
    /// Simulation ticks to run when `include_timing` is true (0..=100,000). Defaults to 60.
    ticks: Option<u64>,
    /// Offscreen frames to render when `include_timing` is true (0..=100,000). Defaults to 20.
    frames: Option<u64>,
}

/// Result returned by `budget.check`. When `passed` is false, `ok` is true and CLI exits with code 2.
#[derive(Serialize, JsonSchema)]
struct BudgetCheckResult {
    passed: bool,
    name: String,
    include_timing: bool,
    metrics: DeterministicStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tick_ms: Option<TimingStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frame_ms: Option<TimingStats>,
    budget_exceeded: Vec<BudgetViolation>,
}

fn budget_check(cx: &mut QueryContext, input: BudgetCheckInput) -> Result<BudgetCheckResult> {
    let scene = cx.scene()?;
    let Some(spec) = scene.budgets.get(&input.name).cloned() else {
        let hint = did_you_mean(&input.name, scene.budgets.keys().map(String::as_str));
        let mut err = Error::new(
            Code::BudgetNotFound,
            "/name",
            format!("budget {} does not exist", quoted(&input.name)),
        );
        if !hint.is_empty() {
            err = err.hint(hint);
        } else {
            err = err.hint("create a budget with budget.set first");
        }
        return Err(err);
    };

    let metrics = compute_full_metrics(cx.registry(), scene, |id| cx.asset(id))?;
    let (tick_opt, frame_opt) = if input.include_timing {
        let ticks = input.ticks.unwrap_or(60);
        let frames = input.frames.unwrap_or(20);
        check_profile_bounds(ticks, frames, 256, 256)?;
        let origin = Instant::now();
        let (_, tick_ms) = run_tick_timings(
            scene,
            |id| cx.asset(id),
            DEFAULT_TICK_RATE,
            ticks,
            0,
            None,
            origin,
        )?;
        let (_, frame_ms, _, warning) =
            run_frame_timings(cx.registry(), scene, frames, 256, 256, None, origin);
        if let Some(w) = warning {
            cx.warn(w);
        }
        (Some(tick_ms), Some(frame_ms))
    } else {
        (None, None)
    };

    let timing_pair = tick_opt.as_ref().zip(frame_opt.as_ref());
    let budget_exceeded = check_budget(&input.name, &spec, &metrics, true, timing_pair);
    Ok(BudgetCheckResult {
        passed: budget_exceeded.is_empty(),
        name: input.name,
        include_timing: input.include_timing,
        metrics: metrics.stats,
        tick_ms: tick_opt,
        frame_ms: frame_opt,
        budget_exceeded,
    })
}

// ---- profile.compare ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProfileCompareInput {
    /// Baseline profile report JSON file path.
    left: String,
    /// Candidate profile report JSON file path.
    right: String,
    /// Maximum permitted percentage increase before flagging a regression. Defaults to 20.0.
    #[serde(default = "default_max_regression_percent")]
    max_regression_percent: f64,
    /// When true, also compare `tick_ms` and `frame_ms` timings when non-null on both sides.
    #[serde(default)]
    include_timing: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
struct ProfileMetricDelta {
    metric: String,
    left: MetricValue,
    right: MetricValue,
    delta: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    regression_percent: Option<f64>,
    regressed: bool,
}

/// Result returned by `profile.compare`. When `passed` is false, `ok` is true and CLI exits with code 2.
#[derive(Serialize, JsonSchema)]
struct ProfileCompareResult {
    passed: bool,
    max_regression_percent: f64,
    include_timing: bool,
    regressions: Vec<ProfileMetricDelta>,
    comparisons: Vec<ProfileMetricDelta>,
}

/// Maximum profile report JSON file size accepted by `profile.compare` (16 MiB).
const MAX_PROFILE_REPORT_BYTES: u64 = 16 * 1024 * 1024;

fn load_report(path_str: &str, field_path: &str) -> Result<ProfileReport> {
    use std::io::Read;
    let path = Path::new(path_str);
    let meta = fs::metadata(path).map_err(|err| {
        Error::new(
            Code::InputInvalid,
            field_path,
            format!("cannot read profile report {}: {err}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::InputInvalid,
            field_path,
            format!("profile report {} is not a regular file", path.display()),
        ));
    }
    if meta.len() > MAX_PROFILE_REPORT_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            field_path,
            format!(
                "profile report {} ({} bytes) exceeds limit of {MAX_PROFILE_REPORT_BYTES} bytes",
                path.display(),
                meta.len()
            ),
        ));
    }
    let file = fs::File::open(path).map_err(|err| {
        Error::new(
            Code::InputInvalid,
            field_path,
            format!("cannot open profile report {}: {err}", path.display()),
        )
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_PROFILE_REPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            Error::new(
                Code::InputInvalid,
                field_path,
                format!("cannot read profile report {}: {err}", path.display()),
            )
        })?;
    if bytes.len() as u64 > MAX_PROFILE_REPORT_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            field_path,
            format!(
                "profile report {} exceeds limit of {MAX_PROFILE_REPORT_BYTES} bytes",
                path.display()
            ),
        ));
    }
    serde_json::from_slice(&bytes).map_err(|err| {
        Error::new(
            Code::InputInvalid,
            field_path,
            format!("invalid profile report JSON {}: {err}", path.display()),
        )
    })
}

fn compare_metric(
    metric: &str,
    left_val: MetricValue,
    right_val: MetricValue,
    max_regression_percent: f64,
) -> ProfileMetricDelta {
    let left = match left_val {
        MetricValue::Count(n) => n as f64,
        MetricValue::Ms(v) => v,
    };
    let right = match right_val {
        MetricValue::Count(n) => n as f64,
        MetricValue::Ms(v) => v,
    };
    let delta = right - left;
    let (regression_percent, regressed) = if left > 0.0 {
        let pct = (delta / left) * 100.0;
        (Some(pct), pct > max_regression_percent)
    } else if right > 0.0 {
        (None, true)
    } else {
        (Some(0.0), false)
    };
    ProfileMetricDelta {
        metric: metric.to_owned(),
        left: left_val,
        right: right_val,
        delta,
        regression_percent,
        regressed,
    }
}

fn profile_compare(
    _: &mut QueryContext,
    input: ProfileCompareInput,
) -> Result<ProfileCompareResult> {
    if !input.max_regression_percent.is_finite() || input.max_regression_percent < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/max_regression_percent",
            "max_regression_percent must be finite and non-negative",
        ));
    }
    let left = load_report(&input.left, "/left")?;
    let right = load_report(&input.right, "/right")?;

    let mut comparisons = Vec::new();
    for ((name, lval), (_, rval)) in left
        .metrics
        .as_pairs()
        .iter()
        .zip(right.metrics.as_pairs().iter())
    {
        comparisons.push(compare_metric(
            name,
            MetricValue::Count(*lval),
            MetricValue::Count(*rval),
            input.max_regression_percent,
        ));
    }
    if input.include_timing {
        for (name, lopt, ropt) in [
            (
                "tick_ms.median_ms",
                left.tick_ms.median_ms,
                right.tick_ms.median_ms,
            ),
            ("tick_ms.p95_ms", left.tick_ms.p95_ms, right.tick_ms.p95_ms),
            ("tick_ms.max_ms", left.tick_ms.max_ms, right.tick_ms.max_ms),
            (
                "frame_ms.median_ms",
                left.frame_ms.median_ms,
                right.frame_ms.median_ms,
            ),
            (
                "frame_ms.p95_ms",
                left.frame_ms.p95_ms,
                right.frame_ms.p95_ms,
            ),
            (
                "frame_ms.max_ms",
                left.frame_ms.max_ms,
                right.frame_ms.max_ms,
            ),
        ] {
            if let (Some(lv), Some(rv)) = (lopt, ropt) {
                comparisons.push(compare_metric(
                    name,
                    MetricValue::Ms(lv),
                    MetricValue::Ms(rv),
                    input.max_regression_percent,
                ));
            }
        }
    }

    let regressions: Vec<ProfileMetricDelta> = comparisons
        .iter()
        .filter(|c| c.regressed)
        .cloned()
        .collect();
    let passed = regressions.is_empty();
    Ok(ProfileCompareResult {
        passed,
        max_regression_percent: input.max_regression_percent,
        include_timing: input.include_timing,
        regressions,
        comparisons,
    })
}
