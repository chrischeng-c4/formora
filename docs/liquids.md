# Liquid Simulation

Formora simulates incompressible free-surface liquids using an APIC (Affine Particle-In-Cell) particle solver paired with the staggered MAC (Marker-and-Cell) grid and Jacobi-preconditioned Conjugate Gradient (PCG) pressure projection shared with [Gas Simulation](gas-smoke-fire.md).
Each baked frame outputs a **closed, watertight manifold triangle surface mesh** reconstructed with boundary-padded Marching Tetrahedra, particle cloud samples, and deterministic binary checkpoints for exact resume.
This page is the design of [#174](https://github.com/chrischeng-c4/formora/issues/174).

## Units and axes

Metres, seconds, and kilograms per cubic metre (`kg/m³`). Right-handed, Z up. Positions and vectors are `[x, y, z]`.
Internal particle and MAC-grid solver state uses `f64` for hydrostatic accuracy and pressure-projection stability.
All transcendental functions use `libm`, and all parallel Z-slab reductions fold in strict ascending slice order so results are bit-identical across thread counts.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `liquid.domain_set` | edit | Create, update, or remove a liquid domain with bounds, voxel size, per-face boundary flags, initial liquid shapes (`box` or `sphere`), and solver parameters. |
| `sim.bake` | edit | Extended to bake liquid domain IDs (`--ids <domain>`) with deterministic worker parallelism (`--threads 1..=64`) into `variable_mesh` and `points` `FSMC` channels with `FLIQ` checkpoints. |
| `fluid.inspect` | query | Extended to inspect baked liquid domain frames: enclosed mesh `volume` (`m³`), `max_speed` (`m/s`), residual `max_divergence` (`1/s`), `bounds`, `closed` manifold flag, `particle_count`, `vertex_count`, and `triangle_count`. |

```sh
formora ops run liquid.domain_set --project wall.formora --input '{"id":"tank","bounds":[[0,0,0],[2,1,1]],"voxel_size":0.03125,"initial":[{"box":[[0,0,0],[0.5,1,0.8]]}]}'
formora sim bake --project wall.formora --ids tank --start 1 --end 120 --seed 3
formora fluid inspect --project wall.formora --domain tank --frame 120
```

## Domain schema

Authored liquid domains are stored in `Scene::liquid_domains: BTreeMap<String, LiquidDomain>`. Empty maps are omitted when saving, so existing `project.json` files without liquid domains stay byte-identical.

| Field | Default | Meaning |
|---|---|---|
| `bounds` | required | Axis-aligned domain box `[[min_x, min_y, min_z], [max_x, max_y, max_z]]` in metres. Requires `min < max` on every axis. |
| `voxel_size` | required | Cubic MAC cell edge length in metres (`> 0`). |
| `boundaries` | all `closed` | Per-face boundary condition (`open` or `closed`) for `min_x`, `max_x`, `min_y`, `max_y`, `min_z`, `max_z`. |
| `initial` | `[]` | Initial liquid volumes: `{"box": [[x0,y0,z0],[x1,y1,z1]]}` or `{"sphere": {"center": [x,y,z], "radius": r}}`. |
| `particles_per_axis` | `2` | Particle samples per grid cell axis during seeding (`1..=3`, default `2` -> `8` particles/cell). |
| `flip_ratio` | `0.0` | Optional FLIP velocity blend in `[0.0, 1.0]`; `0.0` uses pure APIC transfer for ring-free hydrostatic settling. |
| `pressure_tolerance` | `0.0005` | Target maximum residual divergence `|div u|` across fluid cells in `1/s` (must be `< 0.001`). |
| `max_pressure_iterations` | `1000` | Maximum Jacobi-PCG iterations per projection step (`1..=20000`). |

## Solver behavior

1. **Obstacle voxelization**: Non-sensor `static` and `kinematic` colliders from `0.5-01` (`physics_bodies` + `physics_colliders`) are voxelized onto the MAC grid using `gas::extract_obstacles`. Dynamic bodies do not act as obstacles.
2. **Particle-to-Grid (P2G)**: Particles transfer velocity and affine momentum matrix `C` (Jiang et al. 2015, APIC) onto staggered MAC faces using deterministic separable quadratic/trilinear kernels. Particle mass occupancy marks fluid cells (`FLUID` vs `AIR` vs `SOLID`).
3. **Gravity and boundary conditions**: External gravity (from `sim.bake --gravity`, default `[0, 0, -9.81] m/s²`) is applied uniformly to all non-solid, non-closed faces adjacent to at least one fluid cell — including fluid-air free-surface faces — so resting tanks satisfy exact discrete hydrostatic balance.
4. **Free-surface pressure projection**: Reuses the MAC-grid Jacobi-PCG solver with Dirichlet `p = 0` on air cells and open faces, and Neumann `dp/dn = 0` on closed domain faces and solid obstacles. Post-projection residual divergence satisfies `max |div u| < 0.001 1/s` across all fluid cells on every frame.
5. **Grid-to-Particle (G2P) and advection**: Particle velocities and affine matrices `C` are updated from the projected divergence-free MAC grid. Particles are advected with clamped RK2 substepping, resolved against solid obstacles and domain boundaries (`closed` clamps particles inside the domain; `open` removes particles leaving the face), and lightly regularized with deterministic grid-based position correction to preserve uniform spacing and volume without particle clumping.
6. **Closed surface mesh reconstruction**: A boundary-padded scalar density field is reconstructed on `(nx + 2) × (ny + 2) × (nz + 2)` cell-center nodes (outer padding strictly negative) and polygonized with crack-free 6-tetrahedra Kuhn Marching Tetrahedra (`O(1)` flat edge lookup, ascending iteration order). Fluid touching closed walls closes cleanly right at the wall plane with zero boundary edges, zero non-manifold edges, and consistent outward winding.
7. **Determinism**: Parallel Z-slab execution computes per-slice values and folds reductions in strict ascending order `0..nz`, so `1` and `8` threads produce bit-identical `FSMC` cache assets and SHA-256 hashes.
8. **Instability guard**: Non-finite values, velocity blowup (`> 1,000,000 m/s`), or solver failure abort immediately with `fluid.unstable` naming the failing frame without writing corrupt cache data.

## Cache channels and rendering

- `sim.bake --ids <domain>` writes two `FSMC` channel assets per frame:
  - `variable_mesh`: closed watertight triangle surface mesh per liquid domain
  - `points`: particle positions and velocities per liquid domain
- Checkpoints use the binary `FLIQ` format (wrapped in `FLQB` bundle, version `1`, little-endian payload with SHA-256) so resumed bakes remain bit-identical.
- Per-frame solver diagnostics (`volume`, `max_speed`, `max_divergence`, `closed`, `particle_count`, `vertex_count`, `triangle_count`, `bounds`) are stored in `SimCacheManifest::liquid_stats`.
- `formora_core::sim_cache::apply_channels_to_evaluated` exposes `variable_mesh` channels directly through `EvaluatedScene::elements` and `EvaluatedScene::meshes` (synthesizing a renderable element when the domain ID is not already a scene entity), enabling `render.image --cache <id> --frame <n>` and `sim.export --format obj|ply`.

## Limits

| Limit | Value |
|---|---|
| Maximum cells per axis | `256` |
| Maximum total cells | `128^3 = 2,097,152` |
| Maximum bake threads | `64` |
| Maximum divergence after projection | `< 0.001 1/s` |
| Maximum stable speed guard | `1,000,000 m/s` |

Grid dimensions are checked in floating point via `gas::compute_grid_dims` before any integer multiplication or heap allocation.

## Errors

| Code | When |
|---|---|
| `fluid.domain_too_large` | Computed grid exceeds `256` cells on any axis or `128^3` total cells; message and hint suggest a valid `voxel_size`. |
| `fluid.invalid_bounds` | Domain `bounds` has `min >= max` on any axis or non-finite coordinates. |
| `fluid.unstable` | The solver diverged or produced non-finite values; names the failing frame and leaves the project and cache unmodified for that frame. |

## Not there

Gas/smoke/fire (`0.5-05`), viscosity, surface tension, two-way rigid-body coupling, foam/spray particles, GPU solver execution, and adaptive domains.
