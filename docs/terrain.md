# Terrain

Tiled heightfield terrains with additive height layers, normalized material weight layers, deterministic world-coordinate noise, 16-bit/8-bit grayscale PNG import, and closed-boundary thermal and hydraulic erosion.

Implementation lives in:

- `crates/formora-core/src/terrain.rs`: scene document types (`TerrainData`, `HeightLayer`, `MaterialLayer`), constants, and validation.
- `crates/formora-world/src/lib.rs`: crate root.
- `crates/formora-world/src/grid.rs`: tiling math, bounds checks, bilinear height/normal/slope/weight sampling, layer composition, PNG decoding, and tile asset I/O.
- `crates/formora-world/src/noise.rs`: deterministic 2D fBm gradient noise using integer hashing and `libm`.
- `crates/formora-world/src/erosion.rs`: closed-boundary thermal and hydraulic droplet erosion.
- `crates/formora-world/src/operations.rs`: operation registration (`terrain.create`, `terrain.sculpt`, `terrain.paint`, `terrain.erode`, `terrain.sample`).

## Units, axes, and coordinate frame

- Units are **meters**; coordinate system is **right-handed Z-up**.
- A terrain is centered at `center: [f64; 2]` (default `[0.0, 0.0]`).
- World X spans `[center[0] - size_m / 2.0, center[0] + size_m / 2.0]`.
- World Y spans `[center[1] - size_m / 2.0, center[1] + size_m / 2.0]`.
- World height Z is positive upward.
- Slope angles are in **degrees** (`0.0` flat to `< 90.0` near-vertical), computed from the bilinear surface partial derivatives:
  `slope_degrees = atan(hypot(dz_dx, dz_dy)) * 180 / pi` using `libm`.
- Surface normals are unit vectors with `normal[2] > 0.0`, computed as `normalize([-dz_dx, -dz_dy, 1.0])`.

## Tiling and limits

- Default sample spacing: `spacing_m = 2.0` m.
- Default tile size: `tile_samples = 129` samples per side.
- Permitted `tile_samples`: `65`, `129`, or `257` only. Any other value fails with `terrain.invalid_parameter` at `/tile_samples`.
- Adjacent tiles share boundary samples: `tile_quads = tile_samples - 1`, `tiles_per_side = ceil(ceil(size_m / spacing_m) / tile_quads)`, `total_samples = tiles_per_side * tile_quads + 1`, and actual side length is `tiles_per_side * tile_quads * spacing_m`.
- Maximum total samples per side: `total_samples <= 16_385`. Checked **before** any allocation; exceeding it fails with `terrain.too_large` and leaves the project revision unchanged.
- Maximum thermal erosion iterations per call: `10_000`. Exceeding it fails with `terrain.limit_exceeded` at `/iterations`.
- Maximum hydraulic erosion droplets per call: `5_000_000`. Exceeding it fails with `terrain.limit_exceeded` at `/droplets`.

## Storage and layers

- Per-tile sample buffers are stored as immutable content-addressed assets in `assets/<sha256>`.
- Each tile asset holds `tile_samples * tile_samples` little-endian `f32` values in row-major order (`y * tile_samples + x`), where local `(0, 0)` is the tile's minimum `(x, y)` corner.
- Tile keys in `project.json` have the form `"tx,ty"` (`0 <= tx < tiles_per_side`, `0 <= ty < tiles_per_side`).
- Adjacent tiles share exact boundary samples (`diff == 0.0`, bit-identical `f32`).
- `height_layers` is an ordered list of additive height layers starting with `"base"`. Editing one layer (for example `"edits"` or `"erosion"`) never modifies another layer. Omitted tile entries in a delta layer are implicitly zero.
- `composite_tiles` stores the summed `f32` height across all `height_layers` in order (accumulated in `f64`, then rounded once to `f32`).
- `material_layers` is a map of material weight layers (always including `"base"` initialized to `1.0`). Omitted tile entries are implicitly zero. At every sample, weights are non-negative and sum to `1.0 ± 1e-5`.
- Because `project.json` records every tile's SHA-256 `AssetId`, `history.undo` after `terrain.sculpt` (or any terrain edit) restores every height and material asset hash to its exact pre-edit SHA-256 value.

## Determinism

- Procedural fBm noise is evaluated directly from world coordinates `(wx, wy)` using integer hashing and `libm`. Adjacent tiles sharing a boundary evaluate identical coordinates and produce bit-identical heights with zero seam.
- Erosion uses deterministic integer PRNG (`SplitMix64`) seeded by `seed`, synchronous or sequential updates with `f64` accumulation, and no hash maps or multi-threaded reduction order.
- Identical inputs and `seed` always produce identical asset SHA-256 hashes across runs and platforms.

## Sources for `terrain.create`

- Noise (`--noise fbm`): world-coordinate multi-octave gradient noise parameterized by `amplitude_m` (default `100.0`), `frequency` (cycles/m, default `0.002`), `octaves` (`1..=16`, default `6`), and `seed` (default `0`).
- Heightmap PNG (`--heightmap <path>`): 16-bit or 8-bit grayscale PNG mapped onto the grid via bilinear resampling (`row 0` is `+Y` / north, `row H - 1` is `-Y` / south; exact 1:1 when PNG dimensions equal `total_samples × total_samples`). Values are mapped as `height_offset_m + (sample / max_value) * height_scale_m`, where `amplitude_m` is accepted as an alias for `height_scale_m` (default `100.0`) and `height_offset_m` defaults to `0.0`. Non-grayscale or invalid PNG files fail with `terrain.invalid_parameter`.
- Exactly one of `noise` or `heightmap` must be given.

## Erosion conservation and boundaries

- Boundaries are **closed**: no mass leaves the grid.
- **Thermal erosion**: alternating forward/reverse Gauss-Seidel sweeps across all 8 neighbors (distance `spacing_m` for axial, `spacing_m * sqrt(2)` for diagonal) whenever `(h_i - h_j) / dist > tan(talus_degrees)`. Transfers are symmetric (`-delta` from higher cell, `+delta` to lower cell) in `f64`, conserving total height sum (`relative_mass_error <= 1e-6`).
- **Hydraulic erosion**: deterministic droplet simulation with inertia, gravity, evaporation, and sediment capacity. Out-of-bounds steps clamp inside the grid and deposit remaining sediment. After each droplet terminates, all remaining carried sediment is deposited bilinearly inside the grid (`unsettled_sediment` reported in result). All internal accumulation uses `f64` and guards against non-finite values so `(height_sum_after + unsettled_sediment - height_sum_before) / |height_sum_before| <= 1e-6` with zero `NaN` or `Inf`.

## Operations

- `terrain.create` (edit): create a tiled terrain from fBm noise or grayscale PNG heightmap.
- `terrain.sculpt` (edit): raise, lower, smooth, or flatten a circular brush on one additive height layer.
- `terrain.paint` (edit): paint normalized material weights by slope/height rule and/or circular brush.
- `terrain.erode` (edit): run deterministic thermal or hydraulic erosion and write deltas to a dedicated height layer.
- `terrain.sample` (query): bilinearly sample height, unit normal, slope in degrees, and normalized material weights at world `(x, y)` points.

## Error codes

| Code | When |
|---|---|
| `terrain.exists` | A terrain with the requested ID already exists. |
| `terrain.not_found` | No terrain with the requested ID exists. |
| `terrain.invalid_parameter` | Invalid `tile_samples`, non-finite/out-of-range size/spacing/radius/angle/weight, missing or conflicting source, invalid layer ID, bad PNG heightmap, or invalid sculpt/paint parameter. |
| `terrain.too_large` | Requested grid exceeds `16_385` total samples per side (checked before allocation). |
| `terrain.limit_exceeded` | Thermal `iterations > 10_000` or hydraulic `droplets > 5_000_000`. |
| `terrain.out_of_bounds` | A point in `terrain.sample` lies outside the terrain bounds (`path = "/points/<i>"`). |
