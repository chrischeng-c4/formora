//! Registered world streaming operations: `world.partition`, `world.hlod_build`,
//! `world.traverse`, `world.cells`, `world.locate`, and `world.precision_check`,
//! plus the `Stage::Streaming` evaluator.
use super::{
    CellsQueryOutput, LocateOutput, PrecisionCheckOutput, TraverseParams, build_hlod,
    canonical_json_bytes, locate_position, parse_flight_path, partition_world_with_origin,
    precision_check, query_cells, simulate_traverse,
};
use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::world_partition::{
    DEFAULT_CELL_SIZE_M, DEFAULT_HLOD_LEVELS, DEFAULT_HLOD_TRIANGLE_RATIO,
    DEFAULT_MAX_PRECISION_ERROR_M, MAX_FLIGHT_FILE_BYTES,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Registers all `world.*` operations and the `Stage::Streaming` evaluator.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.add_evaluator(super::evaluator::evaluator())?;

    let base_land = || {
        (
            "terrain.create",
            json!({
                "id": "land",
                "size_m": 256.0,
                "spacing_m": 4.0,
                "tile_samples": 65,
                "noise": "fbm",
                "amplitude_m": 20.0,
                "seed": 7
            }),
        )
    };
    let base_part = || ("world.partition", json!({"cell_m": 256.0}));
    let base_hlod = || {
        (
            "world.hlod_build",
            json!({"levels": 2, "triangle_ratio": 0.1}),
        )
    };

    for op in [
        Operation::edit(
            "world.partition",
            "Partition terrains, PCG instances, and entities onto a 2D XY cell grid",
            partition_op,
        )
        .example_after([base_land()], json!({"cell_m": 256.0})),
        Operation::edit(
            "world.hlod_build",
            "Build multi-level QEM-simplified HLOD proxy meshes for partitioned cells",
            hlod_build_op,
        )
        .example_after(
            [base_land(), base_part()],
            json!({"levels": 2, "triangle_ratio": 0.1}),
        ),
        Operation::external(
            "world.traverse",
            "Simulate deterministic memory-budgeted streaming along a camera path",
            traverse_op,
        )
        .example_after(
            [base_land(), base_part(), base_hlod()],
            json!({
                "path": "world/flight.json",
                "budget_mib": 64.0,
                "load_radius_m": 256.0
            }),
        ),
        Operation::query(
            "world.cells",
            "Query partitioned cells, decoded byte footprints, and streaming states",
            cells_op,
        )
        .example_after(
            [base_land(), base_part()],
            json!({"at": [0.0, 0.0, 0.0], "radius_m": 512.0}),
        ),
        Operation::query(
            "world.locate",
            "Locate a world position's cell coordinates, f64 cell origin, cell-relative f32 offset, and ULP precision",
            locate_op,
        )
        .example(json!({"position": [10_000_000.0, 0.0, 0.0]})),
        Operation::query(
            "world.precision_check",
            "Check entities, meshes, terrains, and PCG chunks against world bounds, local extent, and f32 error thresholds",
            precision_check_op,
        )
        .example(json!({"max_error_m": 0.001})),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

// ---- world.partition ----

fn default_cell_m() -> f64 {
    DEFAULT_CELL_SIZE_M
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PartitionInput {
    /// Grid cell edge length in meters (`32.0..=4096.0`). Defaults to 256.0.
    #[serde(default = "default_cell_m")]
    cell_m: f64,
    /// Optional world position `[x, y, z]` whose cell becomes the streaming `origin_cell`.
    #[serde(default)]
    rebase_origin: Option<[f64; 3]>,
}

#[derive(Serialize, JsonSchema)]
struct PartitionOutput {
    cell_m: f64,
    origin_cell: [i32; 2],
    cell_count: u64,
    total_terrain_samples: u64,
    total_non_boundary_terrain_samples: u64,
    total_instances: u64,
    total_entities: u64,
    always_resident_count: usize,
    always_resident_bytes: u64,
    total_raw_bytes: u64,
    content_sha256: String,
    cells_index_asset: String,
}

fn partition_op(cx: &mut EditContext, input: PartitionInput) -> Result<PartitionOutput> {
    let outcome =
        partition_world_with_origin(cx.scene(), input.cell_m, input.rebase_origin, &|id| {
            cx.asset(id)
        })?;
    cx.add_asset(outcome.cells_index_bytes)?;
    let always_resident_count = outcome.doc.always_resident_entities.len();
    let out = PartitionOutput {
        cell_m: outcome.doc.cell_m,
        origin_cell: outcome.doc.origin_cell,
        cell_count: outcome.doc.cell_count,
        total_terrain_samples: outcome.doc.total_terrain_samples,
        total_non_boundary_terrain_samples: outcome.doc.total_non_boundary_terrain_samples,
        total_instances: outcome.doc.total_instances,
        total_entities: outcome.doc.total_entities,
        always_resident_count,
        always_resident_bytes: outcome.doc.always_resident_bytes,
        total_raw_bytes: outcome.doc.total_raw_bytes,
        content_sha256: outcome.doc.content_sha256.clone(),
        cells_index_asset: outcome.doc.cells_index_asset.clone(),
    };
    cx.scene_mut().world_partition = Some(outcome.doc);
    Ok(out)
}

// ---- world.hlod_build ----

fn default_levels() -> u32 {
    DEFAULT_HLOD_LEVELS
}

fn default_triangle_ratio() -> f64 {
    DEFAULT_HLOD_TRIANGLE_RATIO
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct HlodBuildInput {
    /// Number of HLOD hierarchy levels (`1..=4`). Defaults to 2.
    #[serde(default = "default_levels")]
    levels: u32,
    /// Target triangle simplification ratio per level (`0.001..=1.0`). Defaults to 0.1.
    #[serde(default = "default_triangle_ratio")]
    triangle_ratio: f64,
}

#[derive(Serialize, JsonSchema)]
struct HlodBuildOutput {
    levels: u32,
    triangle_ratio: f64,
    level_1_cell_count: u64,
    level_1_source_triangles: u64,
    level_1_triangles: u64,
    level_1_triangle_budget: u64,
    max_aabb_deviation_m: f64,
    hlod_asset_count: u64,
    total_hlod_bytes: u64,
    manifest_asset: String,
}

fn hlod_build_op(cx: &mut EditContext, input: HlodBuildInput) -> Result<HlodBuildOutput> {
    let outcome = build_hlod(cx.scene(), input.levels, input.triangle_ratio, &|id| {
        cx.asset(id)
    })?;
    for bytes in outcome.proxy_assets {
        cx.add_asset(bytes)?;
    }
    cx.add_asset(outcome.manifest_bytes)?;
    let s = &outcome.summary;
    let level_1_triangle_budget =
        (libm::floor((s.level_1_source_triangles as f64) * s.triangle_ratio) as u64)
            .saturating_add(100_u64.saturating_mul(s.level_1_cell_count));
    let out = HlodBuildOutput {
        levels: s.levels,
        triangle_ratio: s.triangle_ratio,
        level_1_cell_count: s.level_1_cell_count,
        level_1_source_triangles: s.level_1_source_triangles,
        level_1_triangles: s.level_1_triangles,
        level_1_triangle_budget,
        max_aabb_deviation_m: s.max_aabb_deviation_m,
        hlod_asset_count: s.hlod_asset_count,
        total_hlod_bytes: s.total_hlod_bytes,
        manifest_asset: s.manifest_asset.clone(),
    };
    if let Some(wp) = cx.scene_mut().world_partition.as_mut() {
        wp.hlod = Some(outcome.summary);
    }
    Ok(out)
}

// ---- world.traverse ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TraverseInput {
    /// Path to a flight path JSON file containing camera waypoints.
    #[schemars(length(min = 1))]
    path: PathBuf,
    /// Resident decoded memory budget in MiB (`> 0`).
    budget_mib: f64,
    /// Streaming full-detail load radius in meters (`> 0`).
    load_radius_m: f64,
    /// Hysteresis unload radius in meters (defaults to `1.25 * load_radius_m`).
    unload_radius_m: Option<f64>,
    /// Maximum bytes loaded per tick (defaults to 128 MiB).
    max_load_bytes_per_tick: Option<u64>,
    /// Fixed simulation tick rate in Hz (`1..=240`, defaults to 60).
    tick_rate: Option<u32>,
    /// Optional output path for the deterministic JSON traversal report.
    #[schemars(length(min = 1))]
    report: Option<PathBuf>,
    /// Include non-deterministic OS RSS diagnostic sample on stdout (never in report.json).
    #[serde(default)]
    include_os_rss: bool,
}

#[derive(Serialize, JsonSchema)]
struct TraverseOutput {
    cell_m: f64,
    budget_bytes: u64,
    load_radius_m: f64,
    unload_radius_m: f64,
    tick_count: u64,
    total_distance_m: f64,
    origin_rebase_count: u64,
    final_origin_cell: [i32; 2],
    max_near_camera_error_m: f64,
    total_raw_bytes: u64,
    always_resident_bytes: u64,
    minimum_required_bytes: u64,
    total_load_count: u64,
    loads_after_initial: u64,
    total_unload_count: u64,
    total_downgrade_count: u64,
    total_missing_cells: u64,
    peak_resident_bytes: u64,
    peak_heap_bytes: u64,
    peak_heap_limit_bytes: u64,
    report_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    os_rss_bytes: Option<u64>,
}

fn traverse_op(cx: &mut ExternalContext, input: TraverseInput) -> Result<TraverseOutput> {
    if let Some(ref report_path) = input.report {
        if cx.is_in_project(report_path) {
            return Err(Error::new(
                Code::WorldInvalidParameter,
                "/report",
                "report path must be outside the project folder",
            ));
        }
    }
    let resolved_path = if input.path.is_absolute() || input.path.exists() {
        input.path.clone()
    } else {
        // Resolve relative example fixture paths against `tests/fixtures`.
        let fixture = Path::new("tests/fixtures").join(&input.path);
        if fixture.exists() {
            fixture
        } else {
            input.path.clone()
        }
    };
    let mut file = File::open(&resolved_path).map_err(|e| {
        Error::new(
            Code::WorldInvalidParameter,
            "/path",
            format!("cannot read flight path {:?}: {e}", input.path),
        )
    })?;
    let mut flight_bytes = Vec::new();
    file.by_ref()
        .take(MAX_FLIGHT_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut flight_bytes)
        .map_err(|e| {
            Error::new(
                Code::WorldInvalidParameter,
                "/path",
                format!("cannot read flight path {:?}: {e}", input.path),
            )
        })?;
    if (flight_bytes.len() as u64) > MAX_FLIGHT_FILE_BYTES {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/path",
            format!(
                "flight path {:?} exceeds maximum size of {MAX_FLIGHT_FILE_BYTES} bytes",
                input.path
            ),
        ));
    }
    let flight = parse_flight_path(&flight_bytes)?;
    let (report, os_rss_bytes) = simulate_traverse(
        cx.scene()?,
        TraverseParams {
            flight: &flight,
            budget_mib: input.budget_mib,
            load_radius_m: input.load_radius_m,
            unload_radius_m: input.unload_radius_m,
            max_load_bytes_per_tick: input.max_load_bytes_per_tick,
            tick_rate: input.tick_rate,
            include_os_rss: input.include_os_rss,
        },
        &|id| cx.asset(id),
    )?;
    let report_path = if let Some(ref out_path) = input.report {
        let bytes = canonical_json_bytes(&report)?;
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| {
                Error::new(
                    Code::WorldInvalidParameter,
                    "/report",
                    format!("cannot create report directory {:?}: {e}", parent),
                )
            })?;
        }
        fs::write(out_path, bytes).map_err(|e| {
            Error::new(
                Code::WorldInvalidParameter,
                "/report",
                format!("cannot write report {:?}: {e}", out_path),
            )
        })?;
        Some(out_path.to_string_lossy().into_owned())
    } else {
        None
    };

    Ok(TraverseOutput {
        cell_m: report.cell_m,
        budget_bytes: report.budget_bytes,
        load_radius_m: report.load_radius_m,
        unload_radius_m: report.unload_radius_m,
        tick_count: report.tick_count,
        total_distance_m: report.total_distance_m,
        origin_rebase_count: report.origin_rebase_count,
        final_origin_cell: report.final_origin_cell,
        max_near_camera_error_m: report.max_near_camera_error_m,
        total_raw_bytes: report.total_raw_bytes,
        always_resident_bytes: report.always_resident_bytes,
        minimum_required_bytes: report.minimum_required_bytes,
        total_load_count: report.total_load_count,
        loads_after_initial: report.loads_after_initial,
        total_unload_count: report.total_unload_count,
        total_downgrade_count: report.total_downgrade_count,
        total_missing_cells: report.total_missing_cells,
        peak_resident_bytes: report.peak_resident_bytes,
        peak_heap_bytes: report.peak_heap_bytes,
        peak_heap_limit_bytes: report.peak_heap_limit_bytes,
        report_path,
        os_rss_bytes,
    })
}

// ---- world.cells ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CellsInput {
    /// World query position `[x, y, z]` in meters.
    at: [f64; 3],
    /// Query radius in meters (`>= 0`).
    radius_m: f64,
    /// Optional memory budget in MiB for simulating cell residency states.
    budget_mib: Option<f64>,
    /// Optional load radius in meters (defaults to `radius_m`).
    load_radius_m: Option<f64>,
}

fn cells_op(cx: &mut QueryContext, input: CellsInput) -> Result<CellsQueryOutput> {
    query_cells(
        cx.scene()?,
        input.at,
        input.radius_m,
        input.budget_mib,
        input.load_radius_m,
        &|id| cx.asset(id),
    )
}

// ---- world.locate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LocateInput {
    /// World position `[x, y, z]` in `f64` meters (within `±1e8 m` per axis).
    position: [f64; 3],
}

fn locate_op(cx: &mut QueryContext, input: LocateInput) -> Result<LocateOutput> {
    locate_position(cx.scene()?, input.position)
}

// ---- world.precision_check ----

fn default_max_error_m() -> f64 {
    DEFAULT_MAX_PRECISION_ERROR_M
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrecisionCheckInput {
    /// Maximum allowed cell-relative `f32` quantization error in meters (`> 0`). Defaults to 0.001.
    #[serde(default = "default_max_error_m")]
    max_error_m: f64,
}

fn precision_check_op(
    cx: &mut QueryContext,
    input: PrecisionCheckInput,
) -> Result<PrecisionCheckOutput> {
    precision_check(cx.scene()?, input.max_error_m, &|id| cx.asset(id))
}
