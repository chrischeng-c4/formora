# Simulation Cache and Baking

The simulation cache stores baked simulation frames as content-addressed binary assets inside a Formora project folder (`assets/<sha256>`), indexed by a manifest in `project.json`.
External agents bake, inspect, resume, compare, free, export, and render cached simulation frames across process restarts.
This page is the design of [#172](https://github.com/chrischeng-c4/formora/issues/172): the binary channel format, manifest schema, staleness rules, `EvaluatedScene` playback, and operations.

## Units and axes

Metres, kilograms, seconds, newtons. Right-handed, Z up. Positions and vectors are `[x, y, z]`.
Rotations are unit quaternions `[x, y, z, w]`.
All floating-point coordinates are `f64` (except dense voxel grid scalar samples, which are `f32`).
All binary integers and floats are little-endian.

## Binary channel format (`FSMC`)

Every frame channel asset is stored in `assets/<sha256>` with a 56-byte header followed by a little-endian payload:

| Bytes | Content |
|---|---|
| 0–3 | Magic `FSMC` |
| 4–7 | Format version, `u32` little-endian (`1`) |
| 8–11 | Channel kind, `u32` little-endian (`1`..=`6`) |
| 12–15 | Reserved flags, `u32` little-endian (`0`) |
| 16–23 | Payload length, `u64` little-endian |
| 24–55 | SHA-256 of the payload (32 bytes) |
| 56– | Payload bytes (little-endian) |

Channel kinds (designed for all `0.5` solvers):

| Kind | Name | Payload |
|---|---|---|
| `1` | `rigid_bodies` | Sorted body IDs with `position [f64; 3]`, `rotation [f64; 4]`, `linear_velocity [f64; 3]`, `angular_velocity [f64; 3]`, `asleep u8`. |
| `2` | `vertex_positions` | Sorted entity IDs with fixed-topology vertex positions `[[f64; 3]]`. |
| `3` | `variable_mesh` | Sorted entity IDs with vertex positions `[[f64; 3]]` and triangle indices `[[u32; 3]]`. |
| `4` | `points` | Sorted cloud IDs with positions `[[f64; 3]]`, optional velocities `[[f64; 3]]`, optional radii `[f64]`. |
| `5` | `voxels` | Sorted grid IDs with `dims [u32; 3]`, `voxel_size f64`, `origin [f64; 3]`, channel name, dense `[f32]`. |
| `6` | `events` | Sorted simulation events with `kind`, `a`, `b`, and `detail` strings. |

Every length, string length, element count, and voxel product (`nx * ny * nz`) is checked against the remaining payload bytes and hard upper bounds before allocation. Truncated, corrupted, or missing files return `sim.cache_corrupt` without panicking.

## Manifest schema

Authored simulation caches are stored in `Scene::sim_caches: BTreeMap<String, SimCacheManifest>`. Empty maps are omitted when saving, so existing `project.json` files without caches stay byte-identical.

Each manifest records:

- `version`: `1`
- `input_hash`: SHA-256 hex digest of the canonical physics inputs (settings, sorted bodies with world transforms, colliders, derived mesh asset IDs, joints, fields)
- `seed`: explicit `u64` simulation seed
- `fps`: frame rate in Hz (default `60.0`)
- `substeps`: solver substeps per frame (`1..=32`, default `1`)
- `solver_version`: solver version string (e.g. `"formora-physics/1"`)
- `gravity`: `[x, y, z]` in m/s²
- `start_frame`, `end_frame`: inclusive baked frame range (1-indexed)
- `max_bytes`: byte budget for this cache (default `4 GiB`)
- `total_bytes`: total bytes referenced by this cache's frame assets and latest checkpoint
- `frames`: `BTreeMap<u32, BTreeMap<String, String>>` mapping frame number -> channel name -> SHA-256 asset ID
- `checkpoints`: `BTreeMap<u32, String>` mapping frame number -> physics snapshot SHA-256 asset ID for exact resume

## Staleness and atomic resume

- Any change to a rigid body's mass, density, kind, velocities, collider, joint, force field, or world transform changes `input_hash`. `sim.status` then reports `stale: true`, and `sim.frame_get` / `sim.export` / `render.image --cache` fail with `sim.cache_stale` unless `allow_stale: true`.
- `sim.bake` writes each completed frame channel asset and solver checkpoint atomically to `assets/` and flushes `project.json` atomically after each frame.
- Resuming `sim.bake` with identical inputs and `end > last_completed_frame` restores the solver from the latest checkpoint and steps only the remaining frames, producing bit-identical output to baking the whole range in one run.
- If a solver cannot provide a checkpoint (or `overwrite: true` is passed), baking restarts from frame 1 and emits a warning.
- Exceeding `max_bytes` fails with `sim.cache_budget_exceeded` while keeping already-completed frames and a valid, readable `project.json`.

## EvaluatedScene playback

`formora_core::sim_cache::apply_channels_to_evaluated` overlays decoded cache channels onto an `EvaluatedScene` (rigid-body world matrices preserving authored scale, vertex positions, variable meshes, particle clouds, and volumes, plus previous-frame data for motion vectors). `render.image --cache <id> --frame <n>` uses this path for both CPU and GPU rendering.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `sim.bake` | edit | Bake simulation frames into content-addressed cache assets with per-frame atomic checkpoints and exact resume. |
| `sim.status` | query | List simulation caches with frame ranges, byte sizes, seed, solver version, and staleness. |
| `sim.frame_get` | query | Read a frame channel's summary, asset SHA-256 hash, and paginated items. |
| `sim.compare` | query | Compare two caches with a tolerance; returns `ok: true, result.passed: false` (CLI exit code `2`) on mismatch. |
| `sim.export` | external | Export a cached frame as `obj`, `ply`, or raw `voxel`. |
| `sim.free` | edit | Remove a cache manifest reference from the project. |
| `render.image` | external | Extended with optional `cache`, `frame`, and `allow_stale` to render a cached simulation frame. |

```sh
formora sim bake --project wall.formora --start 1 --end 120 --seed 42
formora sim status --project wall.formora
formora sim frame-get --project wall.formora --entity box --frame 60
formora sim compare --project wall.formora --a main --b rerun --tolerance 0
formora sim export --project wall.formora --frame 60 --format obj --output out/
formora sim free --project wall.formora --cache main
formora render image --project wall.formora --view iso --cache main --frame 60 --output f60.png
```

## Limits

| Limit | Value |
|---|---|
| Frames per bake | 100,000 |
| Default `max_bytes` | 4 GiB (`4_294_967_296` bytes) |
| Single channel asset | 1 GiB |
| Channel ID / entity ID length | 1 to 1,024 bytes |
| Voxel grid dimensions | product checked before allocation; at most 64,000,000 cells |

## Errors

| Code | When |
|---|---|
| `sim.cache_budget_exceeded` | Baking would exceed `max_bytes`; already-completed frames and `project.json` remain valid. |
| `sim.cache_corrupt` | A cache asset file is missing, truncated, fails its SHA-256 check, or has malformed header/payload bytes. |
| `sim.cache_not_found` | No simulation cache has this ID. |
| `sim.cache_stale` | The scene or physics parameters changed after baking, and `allow_stale` was not set. |
| `sim.frame_missing` | The requested frame is not present in the cache. |

## Not there

Alembic and USD cache export (`0.9`), baking to animation keyframes, distributed baking, and compression optimization.
