# Profiling and budgets

Formora measures deterministic scene cost and runtime timing headlessly, stores named budgets on the project, checks them with top-10 contributor attribution, and detects regressions between saved profile reports.

Core budget types, validation, and deterministic cost accounting live in `crates/formora-core/src/budget.rs`. The `profile.run`, `profile.compare`, `budget.set`, and `budget.check` operations are orchestrated in `crates/formora/src/profile.rs`, reusing `formora_game::cook::measure_cooked_bytes` in memory without creating temporary files.

## Units and limits

- Sizes and bytes: exact unsigned integer counts (`u64`).
- Timing statistics (`median_ms`, `p95_ms`, `max_ms`): milliseconds (`f64`).
- Regression thresholds: percentage (`f64`, default `20.0`).
- `ticks`: `0..=100,000` (default `60`). Exceeding this returns `limit.exceeded`.
- `frames`: `0..=100,000` (default `10`). Exceeding this returns `limit.exceeded`.
- Chrome trace events: at most `1,000,000` events per trace file. Exceeding this returns `limit.exceeded`.
- Profile report reads in `profile.compare`: regular files only (`input.invalid` otherwise), bounded at `16 MiB` (`limit.exceeded` when larger).
- Texture mip chain accounting clamps `mip_count` to `1..=mip_count_for(width, height)` (at most 32 levels).
- Warm-up: the first `10` iterations are discarded when computing `median_ms`, `p95_ms`, and `max_ms` if more than `10` iterations run. When `iterations <= 10`, all available samples are used (`warmup_discarded: 0`). When `iterations == 0`, timing fields are `null`.
- All `trace` and `output` paths must lie outside `--project` (otherwise `input.invalid`).
- Top-10 contributors per metric are sorted deterministically by `(value DESC, id ASC)`.

## Deterministic metrics

Computed from the `EvaluatedScene`, `Scene`, and in-memory cooked payload — completely independent of wall-clock time or GPU availability:

| Metric | Definition |
|---|---|
| `triangles` | Total evaluated triangles across visible mesh elements, including expanded instance copies (`cube` = 12, `plane` = 2, `mesh_asset` = triangles + tessellated polygon triangles). |
| `vertices` | Total evaluated vertices across visible mesh elements (`cube` = 8, `plane` = 4, `mesh_asset` = vertex count). |
| `draw_calls` | Deterministic batch count of visible mesh elements grouped by `(geometry_key, material_key)`. |
| `instances` | Count of visible expanded instance copy elements (`element_id` containing `/`). |
| `lights` | Count of visible `Light` elements. |
| `texture_bytes` | Sum of GPU resident byte cost of `scene.textures` (including mip chains down to `1x1` and all UDIM tiles: `4` B/px for RGBA8 PNG/JPEG, `16` B/px for RGBA32F HDR/EXR) plus `scene.images` (`width * height * 4`). A single `1024x1024` RGBA8 texture with full mip chain (11 levels) is exactly `5,592,404` bytes. |
| `mesh_bytes` | Deterministic vertex + index byte estimate across visible unique mesh assets and primitive elements (`vertices * 80 + triangles * 3 * 4`). |
| `entities` | Number of authored entities (`scene.entities.len()`). |
| `cooked_bytes` | Total byte length of cooked `project.json` plus all reachable `assets/<sha256>` blobs computed in memory via `formora_game::cook`. |

## Operations

All operations are registered once and exposed through both `formora ops run` and hyphenated CLI subcommands.

### `profile.run`

Runs deterministic cost accounting, executes fixed-tick simulation for `--ticks`, and optionally renders offscreen GPU frames for `--frames`.

```sh
formora profile run --project game.formora --ticks 300 --frames 60 --trace trace.json --output report.json
```

- When no GPU adapter is available (or the binary is built without `preview`), deterministic metrics still succeed, `frame_ms` timing fields (`median_ms`, `p95_ms`, `max_ms`) are `null`, and warning `render.no_adapter` is emitted.
- Reports host metadata: `os`, `arch`, `cpu_count`, and `adapter` (`null` when unavailable).
- `--trace` writes Chrome Trace Event JSON (`{"traceEvents": [...]}`). Every event has `name`, `ph`, and `ts` (microseconds), plus `dur`, `pid`, and `tid`. The count of events with `name == "tick"` equals `--ticks`.

### `budget.set`

Stores or replaces a named budget in `scene.budgets` (persisted in `project.json`; omitted when empty).

```sh
formora budget set --project game.formora --name desktop --triangles 2000000 --draw-calls 1500 --texture-bytes 536870912
```

Supported optional limit flags: `--triangles`, `--vertices`, `--draw-calls`, `--instances`, `--lights`, `--texture-bytes`, `--mesh-bytes`, `--entities`, `--cooked-bytes`, `--tick-p95-ms`, `--frame-p95-ms`. At least one limit must be provided. Timing limits must be finite and non-negative.

### `budget.check`

Evaluates a named budget against the project's deterministic metrics (and timing statistics only when `--include-timing true`).

```sh
formora budget check --project game.formora --name desktop
```

- Returns `budget.not_found` (exit `1`) when `--name` does not exist in `scene.budgets`.
- When all checked limits pass: exit `0`, `ok: true`, `result.passed: true`, empty `budget_exceeded`.
- When any limit is exceeded: exit `2`, `ok: true`, `result.passed: false`, `budget_exceeded` entries containing `budget`, `metric`, `limit`, `actual`, and `top_contributors` (up to 10).
- `validate.run` uses the same deterministic metric calculation when `scene.budgets` is non-empty (and for `max_triangles`, `max_vertices`, `max_entities`), emitting `budget_exceeded` problems with severity `error`. `scene.diagnose` also checks `scene.budgets` when defined on the scene.

### `profile.compare`

Compares two saved profile reports (no project required) and flags metric regressions exceeding `--max-regression-percent` (default `20.0`).

```sh
formora profile compare --left a.json --right b.json --max-regression-percent 20
```

- Compares all deterministic metrics; compares `tick_ms` and `frame_ms` stats (`median_ms`, `p95_ms`, `max_ms`) only when `--include-timing true` and both reports have non-null values.
- When no metric exceeds the threshold: exit `0`, `ok: true`, `result.passed: true`, empty `regressions`.
- When any metric increases beyond the threshold: exit `2`, `ok: true`, `result.passed: false`, populated `regressions` list.

## Error codes

| Code | Meaning |
|---|---|
| `budget.not_found` | No budget with the requested name exists in the project. |
| `budget.exceeded` | One or more scene cost or timing budgets were exceeded (emitted in check results and diagnostics). |
| `limit.exceeded` | `ticks`, `frames`, or total Chrome trace events exceeded the permitted maximum. |
| `render.no_adapter` | Warning emitted when no GPU adapter is available during profiling; deterministic metrics still succeed with `null` frame timings. |
