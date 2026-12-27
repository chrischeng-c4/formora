# World Partition, HLOD, and Streaming

Grid-based world partitioning, clean-room Garland-Heckbert Quadric Error Metrics (QEM) HLOD proxy generation, deterministic memory-budgeted streaming traversal with hysteresis, cell residency queries, and `EvaluatedScene` streaming evaluation.

Implementation lives in:

- `crates/formora-core/src/world_partition.rs`: scene document types (`WorldPartitionDoc`, `WorldCellRecord`, `HlodSummaryDoc`, `HlodManifest`, `HlodProxyEntry`, `StreamingState`), constants, decoded-byte formulas, and validation.
- `crates/formora-world/src/streaming/mod.rs`: partitioning, content SHA-256 fingerprinting, deterministic distance-ordered streaming simulator, flight path parsing, and report generation.
- `crates/formora-world/src/streaming/memory.rs`: safe-Rust RAII `HeapCounter` and `TrackedBytes` (`unsafe_code = "forbid"`).
- `crates/formora-world/src/streaming/hlod.rs`: clean-room Garland-Heckbert QEM edge-collapse simplifier, cell proxy merging, AABB-preserving anchor constraints, and canonical `FMHLOD01` binary asset encoding/decoding.
- `crates/formora-world/src/streaming/evaluator.rs`: `Stage::Streaming` evaluator registered with `formora_core::evaluated`.
- `crates/formora-world/src/streaming/operations.rs`: operation registration (`world.partition`, `world.hlod_build`, `world.traverse`, `world.cells`).

## Units, axes, and coordinate frame

- Units are **meters**; coordinate system is **right-handed Z-up**.
- World XY is partitioned into square grid cells `(cx, cy)` with side length `cell_m`.
- Cell `(cx, cy)` owns half-open `[cx * cell_m, (cx + 1) * cell_m) × [cy * cell_m, (cy + 1) * cell_m)`.
- Grid indices are computed as `cx = floor(wx / cell_m)`, `cy = floor(wy / cell_m)` using `libm::floor`.
- Distances to cells for loading, eviction, and `world.cells` ordering use Euclidean 2D distance from the camera/query `(x, y)` to cell center `((cx + 0.5) * cell_m, (cy + 0.5) * cell_m)`.

## Limits and defaults

| Parameter | Default | Allowed range | Error on violation |
|---|---|---|---|
| `cell_m` | `256.0` | `32.0..=4096.0` (finite) | `world.invalid_parameter` at `/cell_m` |
| Max populated cells | – | `<= 65_536` | `world.invalid_parameter` at `/cell_m` |
| HLOD `levels` | `2` | `1..=4` | `world.invalid_parameter` at `/levels` |
| HLOD `triangle_ratio` | `0.1` | `0.001..=1.0` (finite) | `world.invalid_parameter` at `/triangle_ratio` |
| `unload_radius_m` | `1.25 * load_radius_m` | `>= load_radius_m` (finite) | `world.invalid_parameter` at `/unload_radius_m` |
| `budget_mib` | – | `(0.0, 16_384.0]` (finite) | `world.invalid_parameter` at `/budget_mib` |
| `load_radius_m` (`world.cells`) | `radius_m` | `>= 0.0` (finite) | `world.invalid_parameter` at `/load_radius_m` |
| Flight path file size | – | `<= 64 MiB` | `world.invalid_parameter` at `/path` |
| Flight path waypoints | – | `1..=100_000` | `world.invalid_parameter` at `/path` |
| `max_load_bytes_per_tick` | `134_217_728` (128 MiB) | `>= 1` | `world.invalid_parameter` at `/max_load_bytes_per_tick` |
| `tick_rate` | `60` | `1..=240` | `world.invalid_parameter` at `/tick_rate` |

## Partitioning rules

- **Terrain samples**: every terrain heightfield sample is assigned to **exactly one** cell via half-open cell coordinates `(floor(wx / cell_m), floor(wy / cell_m))`. Both total sample count and non-boundary sample count are strictly conserved.
- **PCG instances**: PCG chunk assets are streamed one chunk at a time. Every instance is transformed to world coordinates and assigned to **exactly one** cell `(floor(wx / cell_m), floor(wy / cell_m))`. The sum of partitioned cell instance counts strictly equals the pre-partition total instance count across all generated PCG graphs.
- **Scene entities**: each entity is assigned to **exactly one** cell by its world AABB center. Entities whose world X or Y bounding-box span exceeds `cell_m` are classified as `always_resident` and counted toward `always_resident_bytes` on every tick.
- **Content fingerprint**: `world.partition` records `content_sha256` computed over canonical sorted representations of terrains, PCG graphs/chunks, entities, mesh asset hashes, materials, images, and collections. Any subsequent change invalidates the partition; `world.hlod_build` and `world.traverse` reject stale partitions with `world.partition_stale`.
- **Storage**: `project.json` stores compact `WorldPartitionDoc` metadata; the full sorted per-cell index lives in a content-addressed `assets/<sha256>` JSON asset (`cells_index_asset`).

## Decoded resident memory accounting

Streaming budgets count **decoded resident bytes** (not compressed disk size):

- **Terrain per cell**: `sample_count * 48 + quad_count * 24` bytes (`pos f32x3` + `normal f32x3` + `uv f32x2` + packed material weights `f32x4` = `48 B/sample`, plus `2 tris × 3 u32` = `24 B/quad`).
- **Mesh / primitive entity**: `vertex_count * 32 + triangle_count * 12` bytes (`pos f32x3` + `normal f32x3` + `uv f32x2` = `32 B/vertex`, `3 u32` = `12 B/triangle`), plus decoded RGBA8 texture bytes (`width * height * 4`) for bound images. Primitives count canonical tessellated sizes (`Cube`: `912 B`, `Plane`: `152 B`).
- **PCG instances per cell**: `instance_count * 128` bytes (transform matrix `64 B` + normal matrix `36 B` + bounds/LOD/prototype metadata `28 B`), plus decoded mesh + texture bytes once per unique prototype ID in that cell matching a `scene.mesh_assets` entry.
- **HLOD proxy per cell/level**: `vertex_count * 32 + triangle_count * 36 + 128` bytes.
- **Baseline**: `always_resident_bytes` is the sum of decoded bytes for all `always_resident` entities.

During `world.traverse`, every resident cell payload (and `always_resident` baseline) is backed by a safe-Rust RAII `TrackedBytes` allocation tracked by `HeapCounter` (`Arc<AtomicU64>` tracking `Vec::capacity()` on allocation and subtracting in `Drop`, with `unsafe_code = "forbid"`).

- Evicted or downgraded cells are **dropped before** allocating incoming cells so peak heap satisfies `peak_heap_bytes <= floor(budget_bytes * 1.25) + 128 MiB`.
- `report.json` excludes non-deterministic OS RSS by default so repeated runs produce **byte-identical** output. Pass `--include-os-rss true` to emit diagnostic OS RSS on stdout (never used as a pass/fail condition).

## HLOD simplification (`world.hlod_build`)

- Clean-room Garland-Heckbert Quadric Error Metrics (QEM) edge-collapse simplification using `libm` and deterministic `BTreeMap`/`BTreeSet` structures (no `HashMap`, no `unsafe`).
- Level `1` simplifies each populated cell's merged source geometry with target `floor(source_triangles * triangle_ratio)` (guaranteeing `<= floor(source_triangles * 0.10) + 100` per cell at default `0.1`).
- Levels `2..=4` merge `2^(level - 1) × 2^(level - 1)` child proxy cells and simplify again by `triangle_ratio`.
- Boundary edges receive high perpendicular quadric penalties, and extreme AABB vertices are anchored so every face of the HLOD AABB (`min_x`, `max_x`, `min_y`, `max_y`, `min_z`, `max_z`) stays within `<= 0.02 * cell_m` of the source cell AABB.
- Each proxy mesh is stored as a content-addressed little-endian `FMHLOD02` asset in `assets/<sha256>` (with backward-compatible reading of `FMHLOD01`):
  - Header (`64` bytes): magic `b"FMHLOD02"` (8 B), `vertex_count: u32`, `triangle_count: u32`, `aabb: [f64; 6]` (48 B).
  - Vertices: `vertex_count * [f32; 3]` stored relative to the `f64` AABB minimum corner `[aabb[0], aabb[2], aabb[4]]` (`FMHLOD01` stored absolute `f32`).
  - Indices: `triangle_count * [u32; 3]`.

See also [docs/large-world-coordinates.md](large-world-coordinates.md) for `±1e8 m` world bounds, cell-relative `f32` precision, origin rebasing (`origin_cell`), camera-relative rendering, `world.locate`, and `world.precision_check`.

## Streaming traversal (`world.traverse`)

- Flight path JSON accepts either an array of waypoints (`[x,y,z]`, `{"position":[x,y,z]}`, or `{"x":..,"y":..,"z":..}`) or an object `{"waypoints":[...], "tick_rate":..., "max_load_bytes_per_tick":...}`.
- If `always_resident_bytes` plus the minimum `hlod` footprint required for cells within `load_radius_m` at any tick exceeds `budget_bytes`, `world.traverse` fails immediately with `world.budget_too_small` (exit `1`) and reports `details.minimum_required_bytes`.
- **Hysteresis**: cells within `load_radius_m` target `full` (downgrading farthest cells to `hlod` when needed to stay within `budget_bytes`). Cells between `load_radius_m` and `unload_radius_m` remain resident if already loaded (no unload thrashing on small oscillations).
- **Load priority**: strictly deterministic — ascending 2D distance from camera to cell center, ties broken by `(cx, cy)`.
- **Coverage invariant**: at every tick, every cell within `load_radius_m` is in `full` or `hlod` state (`missing_cells == 0`).
- **Budget invariant**: at every tick, `resident_bytes <= budget_bytes`.

## `EvaluatedScene` integration

`formora_world::streaming::evaluator` registers an evaluator in `Stage::Streaming` named `"world_streaming"`. When `scene.streaming_state` is `None`, all scene elements pass through unchanged. When `scene.streaming_state` is `Some(state)`, `EvaluatedScene::elements` retains only `always_resident` entities, cameras/lights, and entities belonging to `resident_full_cells`, and adds synthetic proxy elements for `resident_hlod_cells`.

## Operations

- `world.partition` (edit): partition terrains, PCG instances, and entities onto the 2D XY cell grid, optionally set `origin_cell` via `--rebase-origin`, and record `content_sha256`.
- `world.hlod_build` (edit): build multi-level QEM HLOD proxy meshes and manifest asset.
- `world.traverse` (external): simulate deterministic fixed-tick streaming along a camera path with automatic origin rebasing and near-camera precision metrics, and optionally write `report.json`.
- `world.cells` (query): query partitioned cells around a world position with decoded byte sizes and streaming states.
- `world.locate` (query): return cell coordinates, `f64` cell origin, cell-relative `f32` offset, and `f32` ULP precision metrics.
- `world.precision_check` (query): audit entities, meshes, terrains, and PCG chunks against world bounds, local extent (`8192 m`), and `max_error_m`.

## Error codes

| Code | When |
|---|---|
| `world.budget_too_small` | Streaming budget cannot fit `always_resident` baseline and required `hlod` proxies (`details.minimum_required_bytes`). |
| `world.invalid_parameter` | Out-of-range or non-finite `cell_m`, `levels`, `triangle_ratio`, radii, `tick_rate`, `max_load_bytes_per_tick`, `budget_mib`, `max_error_m`, or malformed flight path JSON. |
| `world.local_extent` | `world.precision_check` finding code (exit `2`) when a mesh exceeds `8192 m` local extent or cell-relative `f32` error exceeds `max_error_m`. |
| `world.not_partitioned` | `world.hlod_build`, `world.traverse`, or `world.cells` called before `world.partition`. |
| `world.out_of_bounds` | World coordinate is non-finite or exceeds `±1e8 m` per axis. |
| `world.partition_stale` | Terrain, PCG, entity, mesh, material, or image content changed after `world.partition`. |
