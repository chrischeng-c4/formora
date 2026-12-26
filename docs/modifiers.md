# Non-destructive modifier stack

Each mesh entity in a scene may carry an ordered stack of modifiers stored in `scene.modifiers[entity_id]`.
Evaluation runs in memory via the `Stage::Modifier` evaluator registered with `formora_core::evaluated::Registry`.
The base mesh asset is never modified unless `modifier.apply` is called.

Coordinates are metres, right-handed, Z up, `f64` precision. All floating-point math that can differ across platforms uses `libm`. Ordering uses `BTreeMap` / `BTreeSet`, and noise uses an explicit `seed`.

## Operations

All six operations are defined in `crates/formora-mesh/src/modifier/mod.rs`.

| Operation | Effect | CLI |
|---|---|---|
| `modifier.add` | `edit` | `formora modifier add --project P --entity E --type T [--params JSON] [--id ID] [--enabled BOOL]` |
| `modifier.set` | `edit` | `formora modifier set --project P --entity E --modifier M [--params JSON] [--enabled BOOL]` |
| `modifier.move` | `edit` | `formora modifier move --project P --entity E --modifier M --index N` |
| `modifier.remove` | `edit` | `formora modifier remove --project P --entity E --modifier M` |
| `modifier.apply` | `edit` | `formora modifier apply --project P --entity E [--through M]` |
| `modifier.evaluate` | `query` | `formora modifier evaluate --project P --entity E [--source evaluated\|base]` |

### `modifier.add`

Appends a modifier to `entity`'s stack.

- `entity`: ID of an existing entity with mesh geometry (`asset`, `cube`, or `plane`).
- `type`: one of `mirror`, `array`, `solidify`, `subdivision`, `decimate`, `remesh`, `shrinkwrap`, `displace`, `boolean`, `triangulate`, `weld`.
- `params`: JSON object of parameters for `type` (defaults to `{}`). Unknown fields or out-of-range values fail with `modifier.invalid_parameter`.
- `id`: optional unique modifier ID on this entity (1..=128 of `A-Z a-z 0-9 _ -`). When omitted, the smallest unused ID `m1`, `m2`, ... is assigned.
- `enabled`: optional boolean (default `true`).

### `modifier.set`

Updates `params` (merged onto the modifier's current parameter object and re-validated) and/or `enabled` for modifier `modifier` on `entity`. At least one of `params` or `enabled` must be supplied.

### `modifier.move`

Moves modifier `modifier` on `entity` to 0-based position `index` (`0..stack.len()`).

### `modifier.remove`

Removes modifier `modifier` from `entity`. When the stack becomes empty, the entity entry is removed from `scene.modifiers`.

### `modifier.apply`

Evaluates modifiers from index `0` through `through` (inclusive, or the entire stack when `through` is omitted), writes the resulting `Mesh` into the entity's mesh asset (creating asset `<entity>_mesh` if the entity used a `cube` or `plane` primitive), and removes the applied prefix from the stack. Disabled modifiers within the applied prefix are skipped during evaluation and removed.

### `modifier.evaluate`

Evaluates `entity` without mutating the project and returns:

- `entity`: entity ID
- `source`: `"evaluated"` (default) or `"base"`
- `content_hash`: SHA-256 hex digest of the evaluated `FORMESH\0` bytes
- `cache_hit`: whether the result came from the content-hash evaluation cache
- `vertices`, `edges`, `faces`, `corners`, `triangles`
- `euler_characteristic` (`V - E + F`)
- `non_manifold_edges`
- `bounds`: `{ min, max, size }` in local space (metres)
- `volume`: signed volume in m³ when the mesh is closed and consistently oriented, otherwise `null`

## Modifier types

### `mirror`

Mirrors the mesh across local planes through `offset` and merges vertices near each symmetry plane. Reflected faces reverse winding to preserve outward normals. Opposite-winding duplicate faces lying wholly on a symmetry plane are removed.

| Field | Default | Rules |
|---|---|---|
| `axes` | `[true, false, false]` | `[x, y, z]` booleans; at least one recommended |
| `offset` | `[0, 0, 0]` | Finite point on the mirror planes (m) |
| `merge_threshold` | `1e-5` | Finite, `>= 0` (m) |
| `clip` | `false` | Optional flag clamped to plane on merge |

### `array`

Repeats the mesh `count` times with per-step translation `i * (offset + relative_offset * bbox_size)`.

| Field | Default | Rules |
|---|---|---|
| `count` | `2` | `1..=10000` |
| `offset` | `[1, 0, 0]` | Finite constant offset per step (m) |
| `relative_offset` | `[0, 0, 0]` | Finite factor of input bounding box size |
| `merge` | `false` | Weld vertices after instancing |
| `merge_threshold` | `1e-5` | Finite, `>= 0` (m) |

### `solidify`

Offsets a copy of the surface along area-weighted vertex normals by `thickness`, reverses its winding, and stitches open boundary loops with rim quads.

| Field | Default | Rules |
|---|---|---|
| `thickness` | `0.1` | Finite, nonzero (m) |
| `offset` | `0.0` | Finite, `-1.0..=1.0` (`-1`: inward, `0`: centered, `1`: outward) |

### `subdivision`

Catmull-Clark subdivision surface.

| Field | Default | Rules |
|---|---|---|
| `levels` | `1` | `0..=6` |
| `crease_attribute` | `"crease"` | Optional edge `f64` layer clamped to `0.0..=1.0` |
| `boundary_rule` | `"keep_corners"` | `"smooth"`, `"keep_corners"`, or `"sharp"` |

Exact rules:
- Face point: arithmetic mean of face vertices.
- Interior manifold edge point: `(1 - c) * (v0 + v1 + F1 + F2) / 4 + c * (v0 + v1) / 2`.
- Boundary or non-manifold edge point: `(v0 + v1) / 2`.
- Smooth interior vertex (valence `n`): `(F_avg + 2 * R_avg + (n - 3) * v) / n`.
- Vertex with 2 creased incident edges blends toward `(u1 + 6 * v + u2) / 8` by the mean crease; 3 or more creases lock the vertex at `v`.
- A cube of edge length 2 subdivided 1 level yields `V=26`, `F=24`, and original corner coordinates of absolute value `5/9`.

### `decimate`

Garland-Heckbert quadric error metrics (QEM) edge-collapse decimation. Non-triangle faces are triangulated first. Boundary edges receive perpendicular penalty planes. Collapses execute deterministically ordered by `(error_bits, v0, v1)`.

| Field | Default | Rules |
|---|---|---|
| `ratio` | `0.5` | Finite, `(0.0, 1.0]` |
| `target_faces` | `null` | Optional explicit target face count (overrides `ratio`) |

### `remesh`

Narrow-band voxel signed-distance remeshing using dual Surface Nets. Grid signs are computed via deterministic Z-column triangle parity sweep; distances are computed against triangles in a padded narrow band.

| Field | Default | Rules |
|---|---|---|
| `voxel_size` | `0.1` | Finite, `> 0` (m) |
| `iso_level` | `0.0` | Finite (m) |

### `shrinkwrap`

Projects each vertex (in world space) onto the evaluated mesh of `target`, offsets along the target surface normal/direction, and transforms back to local space.

| Field | Default | Rules |
|---|---|---|
| `target` | required | Target entity ID with mesh geometry |
| `mode` | `"nearest_surface"` | `"nearest_surface"` or `"nearest_vertex"` |
| `offset` | `0.0` | Finite offset distance (m) |

### `displace`

Displaces vertices along `direction` by `strength * (sample - midlevel)`.

| Field | Default | Rules |
|---|---|---|
| `mode` | `"constant"` | `"constant"`, `"attribute"`, or `"noise"` |
| `strength` | `0.1` | Finite scale (m) |
| `midlevel` | `0.0` | Finite baseline subtracted from sample |
| `attribute` | `null` | Required vertex `f64` layer name when `mode == "attribute"` |
| `direction` | `"normal"` | `"normal"`, `"x"`, `"y"`, or `"z"` |
| `seed` | `0` | Deterministic `u64` seed for `"noise"` mode |
| `frequency` | `1.0` | Finite, `> 0` spatial frequency for `"noise"` mode |

### `boolean`

Applies exact CSG boolean via `formora_mesh::boolean::boolean_with_transforms` against the evaluated mesh of `target`, using the relative transform between entities.

| Field | Default | Rules |
|---|---|---|
| `target` | required | Target entity ID with mesh geometry |
| `operation` | `"difference"` | `"union"`, `"difference"`, or `"intersect"` |

### `triangulate`

Splits faces with more than 3 corners into triangles while preserving mesh attributes.

| Field | Default | Rules |
|---|---|---|
| `method` | `"ear_clip"` | `"ear_clip"` or `"fan"` |

### `weld`

Merges vertices within `distance` metres using a deterministic `BTreeMap` spatial grid and smallest-index representative. Degenerate faces (`< 3` unique vertices) are removed.

| Field | Default | Rules |
|---|---|---|
| `distance` | `1e-5` | Finite, `>= 0` (m) |

## Evaluator, caching, and source selection

- The `Stage::Modifier` evaluator registered by `formora-mesh` evaluates modifier stacks in topological dependency order.
- Each modified entity receives a unique evaluated mesh key in `EvaluatedScene::meshes` so entities sharing a base mesh asset remain independent and the base asset is never mutated.
- `measure.bounds`, `scene.query`, `scene.diagnose`, `render.image`, and exporters read the evaluated scene by default.
- An in-process bounded LRU cache keys results by SHA-256 of: base mesh bytes, canonical enabled modifier stack JSON, and each referenced target entity's evaluated content hash and relative world transform.

## Limits

| Limit | Value | Error |
|---|---|---|
| Modifiers per entity | `32` | `modifier.limit_exceeded` |
| Evaluated faces per mesh | `4,000,000` | `modifier.limit_exceeded` |
| Remesh grid points | `64,000,000` | `modifier.limit_exceeded` |
| Array count | `10,000` | `modifier.invalid_parameter` |
| Subdivision levels | `0..=6` | `modifier.invalid_parameter` |

Face counts and grid sizes are checked before allocating.

## Errors

| Code | Meaning |
|---|---|
| `modifier.cycle` | Modifiers form a circular dependency between entities |
| `modifier.exists` | A modifier with this ID already exists on the entity |
| `modifier.invalid_parameter` | A modifier parameter is missing, unknown, not finite, or out of range |
| `modifier.invalid_type` | The entity does not hold a mesh that modifiers can evaluate |
| `modifier.limit_exceeded` | A modifier stack or its evaluated mesh exceeded a limit |
| `modifier.not_found` | No modifier with this ID exists on the entity |
| `modifier.target_not_found` | A modifier target entity does not exist or has no mesh |
