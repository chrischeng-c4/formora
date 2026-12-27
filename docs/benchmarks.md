# Benchmarks and regression checks

Formora includes a deterministic, headless benchmark suite covering its six core runtime and authoring domains, together with a hardware-checked comparison command that fails CI on latency or memory regressions.

Implementation lives in `crates/formora/src/bench.rs` and is registered once in `crates/formora/src/operations.rs`.

## Units and limits

- Timing statistics (`samples_ms`, `median_ms`, `iqr_ms`, `mad_ms`, `min_ms`, `max_ms`, `total_elapsed_ms`): milliseconds (`f64`).
- Memory accounting (`memory_bytes`): exact deterministic byte counts (`u64`), including peak tracked resident bytes for `world_streaming` and payload/buffer sizes for the other domains.
- Noise tolerances and regression thresholds: percentage (`f64`, default `50.0%` per benchmark to absorb normal CPU frequency-scaling and shared-runner jitter while still decisively catching `2x` / `+100%` regressions) plus an optional fixed per-benchmark millisecond floor (`noise_floor_ms`, default `1.0` ms) when `--max-regression-percent` is omitted.
- Suites: `standard` (default `5` measured samples after `1` warm-up run) and `quick` (default `1` measured sample after `1` warm-up run).
- `samples`: `1..=50` when specified explicitly (`input.invalid` otherwise).
- Full `standard` suite runtime ceiling: at most `5` minutes (`300,000` ms) on the reference machine (designed to finish in roughly `5–15` seconds).
- Report reads in `bench.compare`: regular files only (`input.invalid` otherwise), bounded at `16 MiB` (`limit.exceeded` when larger).
- All random behavior uses explicit fixed seeds. Output ordering is deterministic.

## Workloads

| Benchmark | Domain | Workload |
|---|---|---|
| `mesh_edit` | `mesh_edit` | Deterministic multi-hundred-face mesh creation, planar subdivision, edge bevel, and region extrusion. |
| `mesh_boolean` | `mesh_boolean` | Exact deterministic CSG boolean union and difference on closed orientable meshes via `formora-mesh`. |
| `render` | `render` | Offscreen CPU rasterization of a multi-object lit scene (`formora-render`). |
| `simulation` | `simulation` | Fixed-tick rigid-body physics simulation plus simulation cache bake and frame read (`formora-physics` / `sim.*`). |
| `world_streaming` | `world_streaming` | Tiled terrain creation, PCG scatter, world partition, QEM HLOD build, and memory-budgeted streaming traversal (`formora-world` / `world.*`), recording peak tracked resident bytes. |
| `project_save` | `project_save` | Project creation, full save, incremental edit, and reload on a multi-hundred-entity scene (`formora-core`). |

Each benchmark records a SHA-256 hex digest (`result_sha256`) of its deterministic output so back-to-back runs confirm identical results alongside timing and memory statistics.

## Hardware fingerprint

Every report embeds a `hardware` object with:

- `os` (`std::env::consts::OS`)
- `arch` (`std::env::consts::ARCH`)
- `cpu_brand_or_model` (OS-reported CPU brand/model string, falling back to `arch` if unavailable)
- `logical_cpus` (`std::thread::available_parallelism()`)

`bench.compare` refuses to compare reports whose `hardware` fingerprints differ (`bench.hardware_mismatch`, exit `1`).

## Operations

All operations are registered once and exposed through both `formora ops run` and hyphenated CLI subcommands. Neither requires `--project`.

### `bench.run`

Runs the fixed benchmark suite and outputs a JSON report (and optionally writes it to `--output`).

```sh
formora bench run --suite standard --output bench.json
```

Inputs:
- `suite`: `"standard"` (default) or `"quick"`. Any other value returns `bench.unknown_suite` (exit `1`).
- `output`: optional output JSON file path.
- `overwrite`: boolean (default `false`). When `false`, refuses to replace an existing file (`io.output_exists`, exit `1`).
- `samples`: optional sample count override (`1..=50`). Defaults to `5` for `standard` and `1` for `quick`.

Report fields include `schema_version`, `version`, `suite`, `samples`, `warmup`, `hardware`, `total_elapsed_ms`, and `benchmarks[]`. Each entry in `benchmarks` includes `name`, `domain`, `samples_ms`, `median_ms`, `iqr_ms`, `mad_ms`, `min_ms`, `max_ms`, `noise_budget_percent`, `noise_floor_ms`, `memory_bytes`, and `result_sha256`.

### `bench.compare`

Compares two saved benchmark reports from the same hardware and checks for latency (`median_ms`) or memory (`memory_bytes`) regressions.

```sh
formora bench compare --left old.json --right bench.json
```

Inputs:
- `left`: baseline benchmark report JSON path.
- `right`: candidate benchmark report JSON path.
- `max_regression_percent`: optional finite non-negative percentage override. When omitted, each benchmark uses its declared `noise_budget_percent` together with `noise_floor_ms` for latency so fast OS scheduling jitter does not cause false failures. When provided explicitly, both latency and memory are checked strictly against `max_regression_percent` with `noise_floor_ms = 0`.

Exit codes:
- `0`: all compared benchmarks are within budget (`ok: true`, `result.passed: true`).
- `2`: one or more benchmarks regressed or went missing from `right` (`ok: true`, `result.passed: false`, populated `regressions[]` naming the affected benchmark and metric).
- `1`: invalid input, oversized/missing report, or mismatched hardware (`bench.hardware_mismatch`).

## Error codes

| Code | Meaning |
|---|---|
| `bench.hardware_mismatch` | Benchmark reports were collected on different hardware fingerprints and cannot be compared. |
| `bench.unknown_suite` | The requested benchmark suite name is not recognized (`standard` or `quick`). |
| `input.invalid` | Invalid `samples`, invalid `max_regression_percent`, non-regular report path, or malformed report JSON. |
| `io.output_exists` | Output report file already exists and `overwrite` is `false`. |
| `limit.exceeded` | Benchmark report file exceeds the `16 MiB` limit in `bench.compare`. |
