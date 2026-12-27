# FBX and Alembic

Status: implemented for `#197` (`0.9-03`).

Formora exchanges rigged characters and animation via binary FBX 7.4/7.5 and per-frame animated geometry caches via Ogawa Alembic.

## Operations

| Operation | CLI command | Effect | Summary |
|---|---|---|---|
| `fbx.import` | `formora fbx import --project P --file F` | `edit` | Import binary FBX 7.4/7.5 meshes, materials, hierarchy, rigs, skin weights, and TRS keyframes. |
| `fbx.export` | `formora fbx export --project P --output F [--animation A] [--ids ID...]` | `external` | Export entities, rigs, skin weights, and an optional animation action as binary FBX 7.4. |
| `alembic.import` | `formora alembic import --project P --file F` | `edit` | Import Ogawa Alembic `Xform` and `PolyMesh` caches into `assets/` and `geometry_caches`. |
| `alembic.export` | `formora alembic export --project P --output F [--ids ID...] [--start N] [--end N] [--fps F]` | `external` | Evaluate frames `start..=end` and write an Ogawa Alembic file. |

## Units and axes

- Formora authoring space: **metres**, **right-handed**, **Z-up**, radians in files, `f64` authoring precision.
- **FBX import**: reads `GlobalSettings` properties:
  - `UnitScaleFactor` defines centimetres per file unit (default `1.0` cm/unit, so `meters_per_unit = UnitScaleFactor / 100.0`). Example: `UnitScaleFactor = 1.0` with a cube of edge length `100` imports as edge length `1.0 m` (`± 1e-6`).
  - `UpAxis`/`UpAxisSign`, `FrontAxis`/`FrontAxisSign`, and `CoordAxis`/`CoordAxisSign` build the basis transform into Formora right-handed Z-up (`coord` -> `+X`, `up` -> `+Z`, `front` -> `-Y`).
  - Time uses FBX `KTime` ticks at `46,186,158,000` ticks per second.
- **FBX export**: writes binary FBX 7.4 with `UnitScaleFactor = 100.0` (1 unit = 1 m), `UpAxis = 2 (+Z)`, `FrontAxis = 1 (-Y)`, `CoordAxis = 0 (+X)`.
- **Alembic import/export**: converts between Alembic Y-up (matching standard black-box DCC exports) and Formora Z-up via the exact determinant `+1` rotation `(x, y, z)_Y <-> (x, -z, y)_Z` (inverse `(x, y, z)_Z -> (x, z, -y)_Y`). Distances are in metres. Uniform `TimeSampling` uses `time_per_cycle = 1.0 / fps` (default `fps = 24.0`).

## Geometry caches

Imported Alembic animations store per-frame mesh snapshots as immutable content-addressed blobs under `assets/<sha256>` (magic `FORGCF\0\0`, version `1`) referenced from `Scene::geometry_caches`. A `Stage::SimulationCache` evaluator resolves the frame at `scene.time_seconds` so `alembic.export`, `measure`, and `render` see the animated mesh.

## Limits

All limits are checked **before** allocating buffers from file-declared counts or lengths:

| Limit | Value | Error code |
|---|---|---|
| Input file size | `512 MiB` (`536,870,912` bytes) | `limit.exceeded` |
| Geometry cache frames | `10,000` frames | `limit.exceeded` |
| Vertices per mesh / frame | `2,000,000` vertices | `limit.exceeded` |
| Zlib FBX array decompression | Bounded via `take(expected_bytes + 1)` | `fbx.parse_error` / `limit.exceeded` |
| Node / Ogawa traversal depth | `1,024` levels (with cycle detection) | `fbx.parse_error` / `alembic.parse_error` |

## Errors and warnings

| Code | Kind | Meaning |
|---|---|---|
| `fbx.unsupported_format` | error | Input is ASCII FBX or an unsupported binary version (e.g. 6.x). |
| `fbx.parse_error` | error | Input is truncated, corrupt, has invalid zlib data, or violates FBX binary structure. |
| `fbx.ignored` | warning | Unsupported FBX nodes or features (e.g. blend shapes, NURBS, IK, lights/cameras) were skipped. |
| `alembic.unsupported_format` | error | Input is an HDF5 container (`\x89HDF\r\n\x1a\n`) or unsupported archive version. |
| `alembic.parse_error` | error | Input is truncated, corrupt, cyclic, or violates Ogawa container/schema layout. |
| `alembic.ignored` | warning | Unsupported Alembic schemas (e.g. curves, points, cameras) were skipped. |
| `limit.exceeded` | error | File size, frame count, or vertex count exceeds the hard limit. |

## Out of scope

- ASCII FBX and binary FBX 6.x
- FBX blend shapes, NURBS, IK, light/camera animation, texture repackaging
- Alembic HDF5, curves, particles/points

## Black-box test fixtures

Per `AGENTS.md` Rule 1, no source code of Blender, Unreal Engine, or the Alembic library was read. Fixtures in `tests/fixtures/fbx/` and `tests/fixtures/alembic/` were produced by running Blender strictly as a black-box executable:

- Generator script: `tests/fixtures/io/generate_blackbox_fixtures.py` (MIT)
- Command: `/opt/homebrew/bin/blender --background --factory-startup --python tests/fixtures/io/generate_blackbox_fixtures.py`
- Recorded version: `Blender 5.2.3 LTS` (hash `e13b728c6880`)
- Generated files:
  - `tests/fixtures/fbx/blender_cube.fbx` (11,852 bytes) + `blender_cube.expected.json` (`vertex_count: 8`, `face_count: 6`)
  - `tests/fixtures/alembic/blender_cube.abc` (3,155 bytes) + `blender_cube.expected.json` (`vertex_count: 8`, `face_count: 6`, `frame_count: 2`)
