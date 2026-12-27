# Large World Coordinates

Double-precision authored coordinates (`f64` meters), world coordinate bounds enforcement,
cell-relative `f32` storage, streaming origin rebasing, camera-relative `f64 -> f32` rendering,
and precision auditing for content placed far from the world origin.

Implementation lives in:

- `crates/formora-core/src/world_partition.rs`: `MAX_WORLD_COORD_M`, `MAX_LOCAL_EXTENT_M`, `DEFAULT_MAX_PRECISION_ERROR_M`, `NEAR_CAMERA_PRECISION_RADIUS_M`, `origin_cell`, `f32_ulp`, `world_to_cell_3d`, `cell_origin_3d`, `to_cell_local_f32`, `camera_relative_f32`, and bounds checks.
- `crates/formora-world/src/streaming/`: `world.locate`, `world.precision_check`, automatic origin rebasing in `world.traverse` (and `--rebase-origin` on `world.partition`), and origin-relative `FMHLOD02` proxy mesh encoding (with `FMHLOD01` read compatibility).
- `crates/formora-render/src/{core/extract.rs, core/gpu.rs, cpu_raster.rs}`: camera-relative `f64 -> f32` extraction and `RenderCamera::relative()` for both CPU and GPU renderers.

## Units, axes, and precision model

- Units are **meters**; coordinate system is **right-handed Z-up**.
- Authored entity transforms, mesh vertices, terrain centers/extents, PCG chunk origins, and `measure.*` calculations remain **`f64` meters**.
- Valid large-world bounds are **±1e8 m** per axis (`MAX_WORLD_COORD_M = 1.0e8`).
- Grid cells use `cell_m` (from `scene.world_partition.cell_m`, defaulting to `256.0 m` if not yet partitioned):
  - `cell = [floor(x / cell_m), floor(y / cell_m), floor(z / cell_m)]` (`libm::floor`).
  - `cell_origin_m = [cx * cell_m, cy * cell_m, cz * cell_m]` (stored as `f64`).
  - `local_offset_m = [x - cell_origin_m[0], y - cell_origin_m[1], z - cell_origin_m[2]]` (stored as `f64`, strictly in `[0, cell_m)`).
  - `local_offset_f32 = local_offset_m as f32` (cell-relative storage).
- Before GPU upload or rasterization, positions are shifted into camera-relative coordinates in `f64` before casting to `f32`:
  - `gpu_pos_f32 = ((cell_origin_f64 - camera_pos_f64) + local_offset_f32 as f64) as f32` (or `(world_pos_f64 - camera_pos_f64) as f32`).
  - Camera view matrices are built with `eye = DVec3::ZERO` (`RenderCamera::relative()`) to eliminate large-translation cancellation.

## Limits and defaults

| Parameter / constant | Default | Allowed / threshold | Behavior on violation |
|---|---|---|---|
| `MAX_WORLD_COORD_M` | `1.0e8` m | `[-1e8, +1e8]` per axis (finite) | `world.out_of_bounds` (exit `1`, revision unchanged) in `world.*` operations; reported as issue in `world.precision_check` (exit `2`) |
| `MAX_LOCAL_EXTENT_M` | `8192.0` m | `|v| <= 8192.0` and span `<= 8192.0` | `world.precision_check` exits `2` (`ok: true`, `result.passed: false`) with issue code `world.local_extent` |
| `max_error_m` (`world.precision_check`) | `0.001` m (1 mm) | finite, `> 0.0` | `world.invalid_parameter` at `/max_error_m`; violations exit `2` with `result.passed: false` |
| `NEAR_CAMERA_PRECISION_RADIUS_M` | `1000.0` m (1 km) | Per-tick error check radius in `world.traverse` | `max_near_camera_error_m` reported per tick and overall |

## Origin rebasing and backward compatibility

- `WorldPartitionDoc` carries an optional `origin_cell: [i32; 2]` field (`#[serde(default)]`, omitted when `[0, 0]`).
- `StreamingState` carries `origin_cell: [i32; 2]`.
- Existing projects without `world_partition` or without `origin_cell` load unchanged without migration.
- `Scene::validate`, `scene.create`, and `scene.set_transform` are **not** narrowed below `f64::MAX`, keeping legacy scene files and tests intact; out-of-bounds entities are caught by `world.precision_check` and `world.*` coordinate operations.
- `world.traverse` updates `origin_cell` whenever the camera crosses a cell boundary and records `origin_rebase_count`, `final_origin_cell`, and `max_near_camera_error_m`.
- `world.partition --rebase-origin x,y,z` sets `origin_cell` explicitly (preserving an existing HLOD manifest when `cell_m` and `content_sha256` are unchanged).
- `world.locate` and `world.cells` return identical world-coordinate results before and after origin rebasing.

## Operations

- `world.locate` (query, project required):
  - Flags: `--project <dir>`, `--position x,y,z`.
  - Returns `position`, `cell_m`, `cell` (`[cx, cy, cz]`), `cell_2d` (`[cx, cy]`), `cell_origin_m`, `local_offset_m`, `local_offset_f32`, `reconstructed_world_m`, `f32_ulp_at_world_m`, `f32_ulp_in_cell_m`, and `max_f32_error_m`.
  - Rejects non-finite or `|coord| > 1e8 m` with `world.out_of_bounds` (exit `1`, revision unchanged).
- `world.precision_check` (query, project required):
  - Flags: `--project <dir>`, `--max-error-m <f64>` (default `0.001`).
  - Audits entities, mesh assets, terrains, and PCG chunks for `world.out_of_bounds`, `world.local_extent` (`|v| > 8192 m` or span `> 8192 m`), and cell-relative `f32` quantization error (`0.5 * f32_ulp(max_local) > max_error_m`).
  - Exits `0` with `result.passed: true` when clean; exits `2` with `ok: true`, `result.passed: false`, and ordered `issues` when any problem is found.

## Error and finding codes

| Code | When |
|---|---|
| `world.out_of_bounds` | A coordinate in `world.locate`, `world.cells`, `world.partition`, or `world.traverse` is non-finite or outside `±1e8 m` per axis (exit `1`), or a scene entity/terrain/PCG chunk exceeds `±1e8 m` in `world.precision_check` (exit `2`). |
| `world.local_extent` | Finding code in `world.precision_check` (exit `2`) when a mesh asset's local coordinate magnitude or span exceeds `8192 m`, or a cell-relative `f32` quantization error exceeds `max_error_m`. |

## Non-goals

- Planetary curvature or geographic coordinate reference systems (CRS).
- Partitioned physics simulation origins.
- Double-precision arithmetic on the GPU.
