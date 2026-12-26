# Gas Simulation: Smoke and Fire

Formora simulates incompressible smoke and fire on a staggered MAC (Marker-and-Cell) Eulerian grid with clamped MacCormack advection, preconditioned conjugate gradient (PCG) pressure projection, Boussinesq buoyancy, vorticity confinement, and simple fuel combustion.
This page is the design of [#170](https://github.com/chrischeng-c4/formora/issues/170): the gas domain schema, solver limits, cache channels, CPU volume raymarching, and operations.

## Units and axes

Metres, seconds, kelvin (`K`), and dimensionless density, fuel, and flame scalars. Right-handed, Z up. Positions and vectors are `[x, y, z]`.
Internal solver state uses `f64` for pressure-projection accuracy and stability; baked `FSMC` voxel channels store dense scalar grids as little-endian `f32`.
All transcendental functions use `libm` and all reductions fold in fixed ascending slice order so results are independent of thread count.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `gas.domain_set` | edit | Create, update, or remove a gas domain with bounds, voxel size, per-face boundary flags, inflows, optional initial blobs, and solver parameters. |
| `sim.bake` | edit | Extended with optional `ids` (gas domain IDs to bake into `voxels`, `voxels_temperature`, and `voxels_flame` cache channels with `FGAS` checkpoints) and optional `threads` (`1..=64`, default `1`). |
| `fluid.inspect` | query | Inspect a baked gas domain frame: `total_density`, `min_density`, `max_density`, `max_speed`, `max_divergence`, `centroid`, and active `bounds`. |

```sh
formora ops run gas.domain_set --project wall.formora --input '{"id":"smoke","bounds":[[-2,-2,0],[2,2,4]],"voxel_size":0.0625,"inflows":[{"shape":{"type":"sphere","radius":0.3},"position":[0,0,0.5],"density":1,"temperature":600,"fuel":0}]}'
formora sim bake --project wall.formora --ids smoke --start 1 --end 120 --seed 3
formora fluid inspect --project wall.formora --domain smoke --frame 120
```

## Domain schema

Authored gas domains are stored in `Scene::gas_domains: BTreeMap<String, GasDomain>`. Empty maps are omitted when saving, so existing `project.json` files without gas domains stay byte-identical.

| Field | Default | Meaning |
|---|---|---|
| `bounds` | required | Axis-aligned domain box `[[min_x, min_y, min_z], [max_x, max_y, max_z]]` in metres. Requires `min < max` on every axis. |
| `voxel_size` | required | Cubic cell edge length in metres (`> 0`). |
| `boundaries` | all `closed` | Per-face boundary condition (`open` or `closed`) for `min_x`, `max_x`, `min_y`, `max_y`, `min_z`, `max_z`. |
| `inflows` | `[]` | Continuous sources injected each step (`shape`: `sphere` or `box`, `position`, `density`, `temperature` [K], `fuel`, `velocity`). |
| `initial` | `[]` | One-time initial conditions seeded before frame 1 (same shape schema as `inflows`). |
| `ambient_temperature` | `293.15` | Ambient temperature in kelvin. |
| `dissipation` | `0.0` | Exponential density decay rate per second (`>= 0`). |
| `temperature_cooling` | `0.0` | Exponential cooling rate toward `ambient_temperature` per second (`>= 0`). |
| `buoyancy_alpha` | `0.25` | Smoke weight downward coefficient (m/s² per unit density). |
| `buoyancy_beta` | `0.035` | Thermal lift upward coefficient (m/s² per kelvin above ambient, ≈ `g / T_ambient`). |
| `vorticity` | `0.5` | Vorticity confinement strength (`>= 0`). |
| `combustion_rate` | `1.5` | Fuel burn rate per second when `temperature >= ignition_temperature`. |
| `ignition_temperature` | `450.0` | Ignition threshold in kelvin. |
| `burn_temperature_gain` | `900.0` | Temperature increase in kelvin per unit fuel burned. |
| `burn_smoke_gain` | `1.0` | Smoke density added per unit fuel burned. |
| `burn_flame_gain` | `2.0` | Flame intensity added per unit fuel burned. |
| `flame_decay` | `2.0` | Exponential flame decay rate per second (`>= 0`). |
| `pressure_tolerance` | `0.0005` | Target maximum residual divergence `|div u|` in `1/s` (must be `< 0.001`). |
| `max_pressure_iterations` | `500` | Maximum Jacobi-PCG iterations per projection step. |

## Solver behavior

1. **Obstacle voxelization**: Non-sensor `static` and `kinematic` colliders from `0.5-01` (`physics_bodies` + `physics_colliders`) are voxelized onto the grid. Dynamic bodies do not act as obstacles. Voxels inside an obstacle enforce exact `density == 0.0`, `fuel == 0.0`, `flame == 0.0`, and `temperature == ambient_temperature`.
2. **Inflows and combustion**: Active inflows inject density, temperature, fuel, and optional velocity. Fuel above `ignition_temperature` burns into heat, flame, and smoke.
3. **Forces**: Boussinesq thermal buoyancy minus smoke weight is applied to staggered Z faces; vorticity confinement reinforces small-scale swirl.
4. **Advection**: Clamped MacCormack (BFECC) advection with RK2 midpoint backtracing and local 8-neighbor min/max limiting advects velocity, density, temperature, fuel, and flame. Scalar density, fuel, and flame are clamped to `>= 0.0`.
5. **Pressure projection**: Jacobi-preconditioned Conjugate Gradient (PCG) solves the incompressible Poisson equation on fluid cells after advection and forces, driving `max |div u| < 0.001 1/s` at the end of every frame. Open faces use Dirichlet `p = 0`; closed faces and solid obstacles use Neumann `dp/dn = 0`.
6. **Determinism**: Parallel Z-slab execution computes per-slice reductions and folds them in strict ascending slice order `0..nz`, so `1` and `8` threads produce bit-identical `FSMC` cache assets and SHA-256 hashes.
7. **Instability guard**: Non-finite values or velocity blowup abort immediately with `fluid.unstable` naming the failing frame without writing corrupt cache assets.

## Cache channels and rendering

- `sim.bake --ids <domain>` writes three `FSMC` `Voxels` channel assets per frame:
  - `voxels`: `density` (also directly exportable via `sim.export --format voxel`)
  - `voxels_temperature`: `temperature` (K)
  - `voxels_flame`: `flame`
- Solver state checkpoints use the binary `FGAS` format (version `1`, little-endian payload with SHA-256) so resumed bakes remain bit-identical.
- Per-frame solver diagnostics (`max_speed`, `max_divergence`) are stored in `SimCacheManifest::gas_stats`.
- `formora_core::sim_cache::apply_channels_to_evaluated` populates `EvaluatedScene::volumes` with voxel grids (`density`, `temperature`, `flame`), and `formora-render`'s CPU rasterizer (`cpu_raster.rs`) composites them with deterministic Beer-Lambert absorption and blackbody/flame emission raymarching.

## Limits

| Limit | Value |
|---|---|
| Maximum cells per axis | `256` |
| Maximum total cells | `128^3 = 2,097,152` |
| Maximum bake threads | `64` |
| Maximum divergence after projection | `< 0.001 1/s` |
| Maximum stable speed guard | `1,000,000 m/s` |

Grid dimensions are checked in floating point before any integer multiplication or heap allocation.

## Errors

| Code | When |
|---|---|
| `fluid.domain_too_large` | Computed grid exceeds `256` cells on any axis or `128^3` total cells; message and hint include a suggested valid `voxel_size`. |
| `fluid.invalid_bounds` | Domain `bounds` has `min >= max` on any axis or non-finite coordinates. |
| `fluid.unstable` | The solver diverged or produced non-finite values; names the failing frame and leaves the project and cache unmodified for that frame. |

## Not there

Viscosity, surface tension, adaptive domains, noise upsampling, two-way rigid-body coupling, foam/spray particles, GPU solver execution, OpenVDB export, and liquid simulation (`0.5-09`).
