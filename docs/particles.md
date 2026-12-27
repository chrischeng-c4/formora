# Particles

Formora models particle effects as JSON graphs stored in `project.json` under `particle_systems`.
The CPU solver is deterministic, counter-based, and thread-count-independent. An optional `wgpu` compute backend accelerates supported graphs and falls back cleanly with explicit errors when a module is unsupported or no GPU adapter is present.
This page is the design of [#169](https://github.com/chrischeng-c4/formora/issues/169).

## Units and axes

Metres, seconds, metres per second. Right-handed, Z up. Positions and vectors are `[x, y, z]`.
CPU simulation uses `f64` and `libm` transcendental functions; GPU compute uses `f32` WGSL shaders validated with `naga`.
All colors are linear RGBA `[r, g, b, a]` in `0.0..=1.0`.

## Graph schema

A particle system contains an ordered list of emitters, an optional particle cap, and render settings:

```json
{
  "id": "dust",
  "emitters": [
    {
      "id": "main",
      "spawn": { "burst": 500 },
      "shape": { "type": "sphere", "radius": 0.5 },
      "lifetime": [1, 3],
      "modules": [
        { "type": "gravity" },
        { "type": "drag", "coefficient": 1.5 }
      ]
    }
  ]
}
```

### Emitters

| Field | Default | Meaning |
|---|---|---|
| `id` | `emitter_<index>` | Unique emitter ID within the system (used by event sources). |
| `spawn.rate` | `0` | Continuous emission rate in particles per second (`>= 0`). |
| `spawn.burst` | `0` | One-shot particle count emitted at `burst_time`. |
| `spawn.start_time` | `0.0` | Start time in seconds for rate emission. |
| `spawn.duration` | none | Optional duration in seconds for rate emission. |
| `spawn.burst_time` | `0.0` | Time in seconds for burst emission. |
| `shape` | `{"type":"point"}` | Spawn volume or surface (see below). |
| `events` | `[]` | Optional event sources (`collision`, `death`, `external`). |
| `lifetime` | `[1.0, 1.0]` | Scalar seconds or `[min, max]` seconds. |
| `size` | `0.05` | Base particle radius in metres. |
| `color` | `[1, 1, 1, 1]` | Base particle RGBA color. |
| `modules` | `[]` | Ordered list of simulation modules. |

### Shapes

| Type | Fields | Notes |
|---|---|---|
| `point` | `offset` (default `[0, 0, 0]`) | Emits from a single point. |
| `box` | `center`, `half_extents`, `surface_only` (default `false`) | Uniform in box volume or on box surface. |
| `sphere` | `center`, `radius`, `surface_only` (default `true`) | Uniform on sphere surface (exact radius via `libm`) or inside volume. |
| `mesh_surface` | `entity` or `mesh` | Area-weighted uniform sampling over mesh triangles (CPU only). |

### Event sources

Event sources allow emitter `B` to spawn particles when events occur on emitter `A` or on an external channel:

- `{"type": "collision", "source_emitter": "A", "count": 1}`
- `{"type": "death", "source_emitter": "A", "count": 1}`
- `{"type": "external", "channel": "impact", "count": 10}`

Event links form a directed graph where `A -> B` means events on `A` spawn particles in `B`.
Any cycle (including self-links `A -> A` and mutual cycles `A -> B -> A`) fails with `particle.graph_cycle`.

### Modules

| Type | Fields | CPU | GPU |
|---|---|---|---|
| `initial_velocity` | `velocity`, `spread`, `speed_range` | Yes | Yes |
| `gravity` | `acceleration` (default `[0, 0, -9.81]`) | Yes | Yes |
| `drag` | `coefficient` (`>= 0`, exponential damping) | Yes | Yes |
| `force_field` | `field`: `uniform`, `point`, or `vortex` | Yes | No |
| `noise` | `strength`, `frequency`, `scroll_speed` | Yes | No |
| `collision` | `plane_z` (default `0.0`), `plane_point`, `plane_normal`, `restitution`, `friction`, `use_scene_colliders` (default `false`) | Yes | Plane only |
| `size_over_life` | `keys`: `[{ "t": 0..1, "value": f64 }]` | Yes | Yes |
| `color_over_life` | `keys`: `[{ "t": 0..1, "color": [r, g, b, a] }]` | Yes | Yes |
| `kill` | `min_z`, `max_z`, `box_min`, `box_max`, `on_collision` | Yes | No |

Passing a module with an unknown `type` fails with `particle.unknown_module`.

### Rendering

`EvaluatedScene::particles` carries evaluated particle positions, optional previous positions, velocities, radii, colors, render mode (`point`, `billboard`, or `mesh`), and optional `mesh_asset`.
`formora-render` renders particles in `cpu_raster` as small points, camera-facing billboard discs, or instanced mesh triangles, and reads cached particle clouds when rendering via `render.image --cache <id> --frame <n>`.

## Determinism and counter-based RNG

Every random draw is keyed by `(seed: u64, emitter_idx: u32, particle_seq: u64, usage: u32)` using pure 32-bit integer mixing (no OS RNG, no mutable shared RNG state, no floating-point hash state).
Because every particle depends only on its key and deterministic parent order, splitting evaluation across 1 thread or 8 threads produces bit-identical positions, velocities, and cache SHA-256 hashes.
Changing `seed` changes the output hash.
The same 32-bit mixing function is mirrored in the WGSL compute shader so CPU and GPU match closely.

## Integration

Constant-acceleration gravity steps use `p += v * dt + 0.5 * a * dt^2; v += a * dt` so gravity-only motion matches the analytical parabola `z0 + vz0 * t + 0.5 * g * t^2` to floating-point precision.
Drag applies exponential damping `v *= exp(-coefficient * dt)` using `libm::exp` on CPU and `exp` in WGSL.
Plane collisions project penetrated positions back onto the plane (`z >= plane_z` for ground planes) and reflect/damp the velocity using `restitution` and `friction`.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `particle.system_set` | edit | Create, replace, or remove a particle system graph in the scene. Rejects invalid graphs with exit code `1`. |
| `particle.validate` | query | Validate a stored or candidate graph and return issues and estimated max particles. Returns `ok: true, result.passed: false` (exit code `2`) when issues exist. |
| `particle.query` | query | Evaluate a system at a given frame and seed; returns count, bounds, mean position, mean velocity, and paginated particle samples. |
| `sim.bake` | edit | Extended with optional `ids`, `backend` (`cpu` or `gpu`), and `threads` to bake particle `points` channels into the content-addressed simulation cache. |

```sh
formora ops run particle.system_set --project wall.formora --input '{"id":"dust","emitters":[{"spawn":{"burst":500},"shape":{"type":"sphere","radius":0.5},"modules":[{"type":"gravity"},{"type":"drag","coefficient":1.5}],"lifetime":[1,3]}]}'
formora particle validate --project wall.formora --system dust
formora particle query --project wall.formora --system dust --frame 60 --seed 7
formora sim bake --project wall.formora --ids dust --start 1 --end 120 --seed 7 --backend cpu
```

## Limits

| Limit | Value |
|---|---|
| Max particles per system | `1,000,000` |
| Max emitters per system | `256` |
| Max modules per emitter | `128` |
| System / emitter ID length | `1` to `128` bytes |
| Max bake threads | `64` |

## Errors

| Code | When |
|---|---|
| `particle.limit_exceeded` | Estimated or configured max particles exceeds `1,000,000`, or emitter/module count exceeds limit. |
| `particle.unknown_module` | An emitter module has an unknown `type`. |
| `particle.graph_cycle` | Event-triggered emitter links form a cycle (including self-links). |
| `particle.gpu_unsupported` | `sim.bake --backend gpu` requested on a system using CPU-only modules, shapes, colliders, or events. |
| `particle.not_found` | No particle system has this ID. |
| `gpu.unavailable` | GPU compute backend requested when no GPU adapter is available or the build lacks the `render` feature. |

## Not there

Ribbon and beam renderers, particle-emitted scene lighting, boids and SPH fluids, custom script modules, and a node editor GUI.
