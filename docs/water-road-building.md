# Water, Roads, and Buildings

Gerstner wave ocean/lake water bodies, monotonically descending Catmull-Rom rivers, terrain-leveling Catmull-Rom roads with PCG exclusion corridors, and watertight procedural buildings.

Implementation lives in:

- `crates/formora-core/src/water_road.rs`: scene document types (`WaterBodyDoc`, `WaterKind`, `WaveDoc`, `RoadDoc`), constants, ID helpers, and validation.
- `crates/formora-world/src/water.rs`: deep-water Gerstner wave dispersion, steepness validation, 2D Newton surface inversion, river spline elevation validation, and surface mesh generation.
- `crates/formora-world/src/road.rs`: centripetal Catmull-Rom spline evaluation, ribbon mesh generation, non-destructive additive terrain leveling layer (`road-<id>`), exclusion corridor registration (`road-<id>`), and lossless removal.
- `crates/formora-world/src/building.rs`: 2D simple footprint validation, CCW normalization, flat/gable closed manifold `Mesh` generation with optional recessed door/window bays, signed volume calculation, and topology checks.
- `crates/formora-world/src/operations.rs`: operation registration (`water.create`, `water.sample`, `road.create`, `road.remove`, `building.create`).

## Units, axes, and coordinate frame

- Units are **meters**, time is in **seconds**, wave direction angles use explicit `_degrees` fields (`0` = `+X`, `90` = `+Y`).
- Coordinate system is **right-handed Z-up**.
- Gravity for deep-water dispersion is `g = 9.80665 m/s^2`.
- All transcendental math uses `libm` and all collections use `BTreeMap` / `BTreeSet` for deterministic cross-platform output.

## Water (`water.create`, `water.sample`)

### Kinds and limits

- `kind`: `"ocean"`, `"lake"`, or `"river"`.
- `level_m`: base elevation in meters for `"ocean"` / `"lake"` (default `0.0`).
- `bounds`: optional `[min_x, min_y, max_x, max_y]` in meters for `"ocean"` / `"lake"` surface mesh generation. When omitted and `scene.terrains` is non-empty, uses the union bounds of all terrains; otherwise defaults to `[-2048, -2048, 2048, 2048]` for `"ocean"` or `[-50, -50, 50, 50]` for `"lake"`.
- `points`: control points `[[x, y, z], ...]` along downstream flow direction (required for `"river"`, at least 2 points).
- `width_m`: river ribbon width in meters (default `10.0`, must be finite and `> 0`).
- `waves`: array of up to `32` Gerstner wave components (`MAX_WAVES = 32`):
  - `length_m`: wavelength in meters (`> 0`).
  - `amplitude_m`: amplitude in meters (`>= 0`).
  - `direction_degrees`: propagation direction in degrees (default `0.0`).
  - `steepness`: optional explicit Gerstner steepness `Q >= 0`.
  - `phase_radians`: optional phase offset in radians (default `0.0`).

### Dispersion and steepness

For each wave `i`:

- Wave number: `k_i = 2 * pi / length_m_i`.
- Deep-water dispersion: `omega_i = sqrt(g * k_i)` with `g = 9.80665`.
- Period: `T_i = 2 * pi / omega_i`. For `length_m = 100.0`, `T = 8.0044 s`.
- Self-intersection rejection (`water.wave_too_steep`):
  - Reject if any wave has `amplitude_m_i * k_i > 1.0`.
  - When `steepness` is omitted, a safe default `Q_i` is assigned and uniformly scaled down if needed so `sum_i Q_i * k_i * A_i <= 1.0` (targeting `0.5` per wave).
  - Reject if the total steepness sum `sum_i Q_i * k_i * A_i > 1.0`.
- When `waves` is empty or all amplitudes are `0.0`, `water.sample` returns exact `height = level_m` and `normal = [0.0, 0.0, 1.0]`.

### Surface sampling (`water.sample`)

- For `"ocean"` and `"lake"`, solves the Gerstner horizontal displacement map `[x(x0, y0, t), y(x0, y0, t)] = [x, y]` via 2D Newton iteration using the exact Jacobian and evaluates exact height `z` and analytic upward normal `normalize(T × B)`.
- For `"river"`, evaluates the closest point on the river spline centerline (height = river elevation at that station, upward surface normal from flow slope).

### River downhill constraint

- Rivers interpolate XY using centripetal Catmull-Rom (`alpha = 0.5`) and Z using monotone cubic Hermite (Fritsch-Carlson) when control points are non-increasing so valid downhill/flat-plateau rivers never spuriously overshoot upward.
- If any control point rises (`z_{i+1} > z_i + 1e-9`) or any sampled spline elevation rises downstream (`z(s_{k+1}) > z(s_k) + 1e-9`), `water.create` fails with `water.uphill` (exit 1) and leaves the project unchanged.

## Roads (`road.create`, `road.remove`)

### Parameters and limits

- `id`: road identifier (`1..=123` chars from `A-Z`, `a-z`, `0-9`, `_`, `-`) so the derived layer and exclusion ID `"road-<id>"` fits within the 128-character `valid_id` limit.
- `terrain`: target terrain ID in `scene.terrains`.
- `points`: at least 2 control points, each `[x, y]` (samples pre-road terrain elevation excluding this road's layer) or `[x, y, z]`.
- `width_m`: full road deck width in meters (default `8.0`, must be finite and `> 0`).
- `falloff_m`: side-slope blend width in meters beyond the road deck (default `4.0`, must be finite and `>= 0`).

### Spline, mesh, and geometry

- Centerline uses centripetal Catmull-Rom (`alpha = 0.5`) with reflected phantom endpoints (`P_{-1} = 2*P_0 - P_1`, `P_n = 2*P_{n-1} - P_{n-2}`). A 2-point straight road `[[0, 0], [200, 0]]` with `width_m = 8` produces centerline length `200.0 m` and XY projected area `1600.0 m^2`.
- Generates a quad ribbon mesh asset and entity named `id`.

### Non-destructive terrain leveling and PCG exclusion

- Writes all elevation deltas into a dedicated additive height layer named `"road-<id>"` on the target terrain (computed against the sum of all other height layers).
- Samples within the road deck (`d <= width_m / 2`) plus a small seam guard margin (`min(spacing_m * 1.5, falloff_m * 0.75)` when `falloff_m > 0`) receive full blend weight `1.0`, guaranteeing bilinear terrain queries under the deck match the road surface within `<= 0.05 m`.
- Samples across the outer slope blend smoothly with cosine falloff to `0.0` at `width_m / 2 + falloff_m`.
- Registers an `ExclusionShapeDoc::Corridor` named `"road-<id>"` in `scene.exclusion_shapes` with `half_width_m = width_m / 2 + falloff_m` along the sampled centerline so `pcg.generate` places `0` instances inside the road exclusion zone.
- `road.remove --id <id>` deletes the road record, entity, mesh asset, exclusion shape, and `"road-<id>"` height layer, then recomputes affected `composite_tiles` in `f64` (rounded once to `f32`), restoring every terrain tile asset SHA-256 hash bit-for-bit to its pre-road value. `history.undo` after `road.create` likewise restores all pre-road hashes.

## Buildings (`building.create`)

### Parameters and limits

- `id`: building entity/mesh asset ID (`1..=128` chars from `A-Z`, `a-z`, `0-9`, `_`, `-`).
- `footprint`: 2D polygon `[[x, y], ...]` in meters. Must have `3..=1024` finite vertices (`MAX_FOOTPRINT_VERTICES = 1024`), no consecutive duplicates (including wrap-around), no duplicate non-consecutive vertices, nonzero signed area (`|area| > 1e-9`), and no non-adjacent edge intersections or collinear overlaps. Normalized internally to counter-clockwise (CCW) winding.
- `floors`: integer in `1..=200`.
- `floor_height_m`: height per floor in meters (`> 0`, finite). Total height `floors * floor_height_m`, `base_z + total_h`, and `top_z + ridge_height_m` must all remain finite.
- `base_z`: optional base elevation in meters. When omitted and `terrain` is given, samples the minimum terrain elevation under footprint vertices; otherwise defaults to `0.0`.
- `terrain`: optional terrain ID for automatic `base_z` placement.
- `roof`: `"flat"` (default) or `"gable"`.
- `ridge_height_m`: gable ridge rise above top floor in meters (default derived from footprint width for `"gable"`, must be `> 0` if supplied for `"gable"`).
- `wall_thickness_m`: recess depth in meters for optional door/window openings (default `0.25`).
- `openings`: optional modular opening specification (`door`, `windows_per_wall` in `0..=64` (`MAX_WINDOWS_PER_WALL = 64`), `door_width_m`, `door_height_m`, `window_width_m`, `window_height_m`, `window_sill_m`). Omitted or zero openings produces a clean closed shell with no recesses.
- `seed`: explicit `u64` seed for deterministic variation (default `0`).

### Topology and metrics

- Produces a watertight, closed, consistently outward-oriented manifold polygon `Mesh` (`formora_core::mesh::topology::Mesh`) stored as `mesh_assets[id]` and referenced by `entities[id]`.
- Optional door/window bays subdivide wall faces without T-junctions and recess opening quads inward by `wall_thickness_m`, preserving closed genus-0 manifold topology (`V - E + F == 2`, `0` non-manifold edges).
- Returns `volume_m3`, `euler_characteristic`, `non_manifold_edges`, `vertex_count`, `edge_count`, `face_count`, and `base_z`.
- A no-opening `10 × 8 m`, `3` floors × `3 m` flat-roof building has `volume_m3 = 720.0`, `euler_characteristic = 2`, and `non_manifold_edges = 0`.
- For `"gable"` roofs on 4-vertex footprints, a ridge runs along the longer axis between the midpoints of the two shorter opposite edges (exact volume `base_area * total_h + 0.5 * base_area * ridge_height_m`). For other simple footprints, a peak at the polygon centroid forms a watertight hip/tent roof.

## Error codes

| Code | When |
|---|---|
| `building.invalid_footprint` | Footprint has `< 3` vertices, non-finite coordinates, duplicate vertices, zero area, or self-intersecting/overlapping edges. |
| `building.invalid_parameter` | Invalid building ID, `floors` outside `1..=200`, invalid `floor_height_m`, `base_z`, `ridge_height_m`, `wall_thickness_m`, or opening dimensions. |
| `road.invalid_parameter` | Invalid road ID (or `len > 123`), fewer than 2 control points, out-of-bounds 2D points, duplicate consecutive XY points, or invalid `width_m` / `falloff_m`. |
| `road.not_found` | No road with the requested ID exists. |
| `water.invalid_parameter` | Invalid water ID, `level_m`, `bounds`, `width_m`, river points, wave count `> 32`, or wave parameter. |
| `water.not_found` | No water body with the requested ID exists. |
| `water.uphill` | A river spline rises in elevation downstream (`z_next > z_prev + 1e-9`). |
| `water.wave_too_steep` | Gerstner wave amplitude or steepness sum exceeds self-intersection limit (`amplitude * k > 1.0` or `sum Q_i * k_i * A_i > 1.0`). |
