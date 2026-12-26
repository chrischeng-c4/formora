# PCG Graphs and Vegetation Scattering

Deterministic procedural content generation (PCG) node graphs that scatter large instance sets over tiled terrains or scene meshes, store instances in content-addressed spatial chunk assets, and incrementally regenerate only chunks affected by terrain edits.

Implementation lives in:

- `crates/formora-core/src/pcg.rs`: scene document types (`PcgGraphDoc`, `PcgNodeDoc`, `PcgEdgeDoc`, `PcgGeneratedDoc`, `PcgChunkRef`, `ExclusionShapeDoc`), constants, binary chunk format constants, and validation.
- `crates/formora-world/src/pcg/mod.rs`: DAG validation, topological sort, cycle and port-type checking, node parameter parsing, chunk evaluation, incremental dirty-tile tracking, and deterministic multi-threaded execution.
- `crates/formora-world/src/pcg/sampling.rs`: deterministic coordinate hashing, `jitter_grid` sampling, R-round deterministic local priority MIS `poisson` dart-throwing, noise density, transforms, normal alignment, and weighted prototype spawning.
- `crates/formora-world/src/pcg/storage.rs`: canonical little-endian binary chunk asset encoding, decoding, and SHA-256 content-addressed I/O.
- `crates/formora-world/src/pcg/surface.rs`: unified surface sampling abstraction over `TerrainData` heightfields and `formora-mesh` triangle meshes.
- `crates/formora-world/src/pcg/operations.rs`: operation registration (`pcg.graph_set`, `pcg.generate`, `pcg.query`, `pcg.clear`).

## Units, axes, and coordinate frame

- Units are **meters**; coordinate system is **right-handed Z-up**.
- Density is in **instances per square meter** (`instances / m^2`).
- Minimum distance (`min_distance_m`) and region bounds (`[min_x, min_y, max_x, max_y]`) are in **meters**.
- Angle parameters use explicit `_degrees` fields (`min_degrees`, `max_degrees`, `yaw_min_degrees`, `yaw_max_degrees`, `tilt_max_degrees`, `yaw_degrees`).
- Chunks partition world XY into fixed `64 m × 64 m` tiles (`DEFAULT_CHUNK_SIZE_M = 64.0`). Chunk `(cx, cy)` has `f64` origin `[cx * 64.0, cy * 64.0, 0.0]` and owns half-open `[cx * 64.0, (cx + 1) * 64.0) × [cy * 64.0, (cy + 1) * 64.0)`.
- Region bounds `--region x0,y0,x1,y1` are **inclusive** (`x0 <= x <= x1 && y0 <= y <= y1`) for both `pcg.generate` and `pcg.query`, with `x0 < x1` and `y0 < y1`.

## Limits

- Default per-generation instance limit: `DEFAULT_INSTANCE_LIMIT = 2_000_000` (configurable via `instance_limit`). Checked **before** committing any chunk assets or modifying the scene; exceeding it fails with `pcg.instance_limit` and leaves the project unchanged.
- Maximum chunk grid per generation: `MAX_PCG_CHUNKS = 65_536`. Checked **before** allocating chunk indices; tiny `chunk_size_m` exceeding this bound fails with `pcg.invalid_parameter` at `/chunk_size_m`.
- Maximum thread count: `MAX_THREADS = 32` (`threads` in `1..=32`, default `1`).
- Maximum Poisson grid cells allocated per chunk evaluation: bounded before allocation so malformed tiny `min_distance_m` fails cleanly with `pcg.invalid_parameter` or `pcg.instance_limit`.
- Maximum query page limit: `10_000` (default `100`).

## Binary chunk asset format

Instances are **never** expanded into `project.json`. `project.json` stores only the graph definition, generation metadata (including source/exclusion hashes and per-terrain-tile SHA-256 hashes used for incremental regeneration), prototype names, and per-chunk asset references/counts.

Each chunk asset (`assets/<sha256>`) uses canonical little-endian encoding:

- Header (`48` bytes):
  - `0..8`: magic `b"FMPCGC01"`
  - `8..16`: `origin_x: f64`
  - `16..24`: `origin_y: f64`
  - `24..32`: `origin_z: f64` (`0.0`)
  - `32..36`: `instance_count: u32`
  - `36..40`: `prototype_count: u32`
  - `40..48`: reserved (`0u64`)
- Records (`44` bytes each, sorted canonically by position, prototype index, rotation, and scale using `f32::total_cmp`):
  - `position: [f32; 3]` relative to the chunk's `f64` origin
  - `rotation: [f32; 4]` unit quaternion `[x, y, z, w]`
  - `scale: [f32; 3]`
  - `prototype_index: u32`

## Determinism and incremental regeneration

- All randomness is derived strictly from pure integer hashes of `(seed, node_id, cell_x, cell_y, candidate_index, salt)` using `SplitMix64` and `libm`. No global RNG sequence, hash map iteration order, or thread reduction order is ever used.
- `surface_points` with `mode: "poisson"` uses **R-round Deterministic Local Priority MIS (Dart-Throwing)** (`R = 4`, `K = 4` candidates per cell, cell size `c = min_distance_m / sqrt(2)`):
  - Every surviving pair (including across chunk boundaries) satisfies `distance >= min_distance_m` in `f64` (`>= min_distance_m - 1e-4` after `f32` storage).
  - Evaluating a chunk or region expands the sampling domain by `halo_m = R * min_distance_m + 2.0 * c` and clips winners back to the requested region, so region evaluation produces the **exact same** instance set as the matching subset of global evaluation.
  - Evaluating with `1` thread or `8` threads produces **bit-identical** chunk assets and SHA-256 hashes.
- When `pcg.generate` runs again with the same graph, source, seed, chunk size, and exclusion shapes (and no explicit `--region`), it compares current terrain tile hashes (`composite_tiles` and `material_layers`) against the hashes recorded in `generated.terrain_tile_hashes`. Only chunks within the terrain central-difference stencil (`2.0 * spacing_m`) of dirty tiles are recomputed; distant chunks retain their exact previous asset SHA-256 hashes.

## DAG nodes and port types

Every graph is a directed acyclic graph (DAG) with two port types: `PointStream` and `SpawnSet`.

| Node `type` | Inputs | Output | Parameters |
|---|---|---|---|
| `surface_points` | none | `PointStream` | `mode` (`"jitter_grid"` \| `"poisson"`), `density` (per `m^2`), `min_distance_m` (m), optional `seed_offset` |
| `filter_slope` | 1 `PointStream` | `PointStream` | `min_degrees` (default `0.0`), `max_degrees` (default `90.0`) |
| `filter_height` | 1 `PointStream` | `PointStream` | optional `min_m`, optional `max_m` |
| `filter_layer` | 1 `PointStream` | `PointStream` | `layer`, `min_weight` (default `0.0`), `max_weight` (default `1.0`) |
| `exclude_shape` | 1 `PointStream` | `PointStream` | optional `shape_id` (or `"*"` for all `scene.exclusion_shapes`), optional inline `shape` (`box`, `circle`, `polygon`, `corridor`/`polyline`) |
| `noise_density` | 1 `PointStream` | `PointStream` | `frequency` (default `0.01`), `octaves` (`1..=16`, default `3`), `min_value` (default `0.0`), `max_value` (default `1.0`), optional `threshold` |
| `random_transform` | 1 `PointStream` | `PointStream` | `scale_min` (default `1.0`), `scale_max` (default `1.0`), `uniform_scale` (default `true`), `yaw_min_degrees` (default `0.0`), `yaw_max_degrees` (default `360.0`), `tilt_max_degrees` (default `0.0`) |
| `align_to_normal` | 1 `PointStream` | `PointStream` | `strength` (`0.0..=1.0`, default `1.0`) |
| `merge` | 1+ `PointStream` | `PointStream` | none |
| `spawn` | 1 `PointStream` | `SpawnSet` | `prototypes`: non-empty list of `{ "id": string, "weight": number > 0 }` |

## Exclusion shapes

`Scene::exclusion_shapes` stores named 2D exclusion regions (`box`, `circle`, `polygon`, `corridor`/`polyline` with `half_width_m`) shared with road generation. By default (`respect_exclusions: true`), `pcg.generate` automatically excludes all shapes in `scene.exclusion_shapes` in addition to any explicit `exclude_shape` nodes in the graph.

## Operations

- `pcg.graph_set` (edit): create or replace a PCG graph after validating acyclicity, node types, port types, and parameters.
- `pcg.generate` (edit): evaluate a PCG graph on a terrain (`--terrain`) or mesh/entity (`--mesh`), writing chunk assets and generation metadata.
- `pcg.query` (query): query total/chunk counts, prototype totals, and paged instances filtered by optional `--region` and `--prototype`.
- `pcg.clear` (edit): remove generated chunk references and metadata for a graph while keeping its definition.

## Error codes

| Code | When |
|---|---|
| `pcg.cycle` | The graph contains a cycle (`revision` unchanged). |
| `pcg.instance_limit` | Generated instances would exceed `instance_limit` (aborts before writing any assets or scene changes). |
| `pcg.invalid_parameter` | Invalid node parameter, graph ID, region, thread count, surface source selection, or query pagination option. |
| `pcg.not_found` | Requested PCG graph, terrain, mesh, or named exclusion shape does not exist. |
| `pcg.type_mismatch` | An edge connects incompatible port types, references a missing node, or omits/duplicates a required input (names the offending `node`). |
| `pcg.unknown_node` | A graph node has an unsupported `type`/`kind`. |
