# Animation

Status: implemented for version 0.4 (`#159`, `#162`).

`formora-anim` provides deterministic keyframe curves, actions, expression-based property drivers, and relative shape keys (morph targets).
The authoring data (`actions`, `drivers`, and `shape_keys`) lives on the scene document (`project.json`) and is omitted when empty so un-animated projects stay byte-identical. Large sparse shape-key deltas live in `assets/<sha256>`.

## Units, axes and limits

| Concept | Rule |
|---|---|
| Time | `f64` seconds (`time` may be any finite number when sampling or keying). |
| Frame rate (`fps`) | `f64` in `1..=240`, default `30`. Used only for display, baking and export; curves are always evaluated in continuous seconds. |
| Space | Metres, right-handed, Z up (same as [scene.md](scene.md)). |
| Quaternion rotation | Unit quaternion in `x, y, z, w` order. Shortest-arc hemisphere alignment between keys; result is normalized. |
| Euler rotation | `rotation_euler_degrees` in degrees about fixed X, then Y, then Z parent axes. Unbounded (may exceed 360 degrees). |
| Driver trigonometry | `sin(x)` and `cos(x)` take **radians** and use `libm` so results match across platforms. |
| Keys per channel | At most `100,000` (`anim.limit_exceeded`). |
| Shape keys per mesh | At most `256` (`shapekey.limit_exceeded`). |
| Shape key weight | Default `0.0`. Default range `[0.0, 1.0]`, configurable within `[-10.0, 10.0]` (`min <= max`). Out-of-range authoring returns `shapekey.value_out_of_range`. |
| Driver expression | At most `1,024` characters and nesting depth `32` (`anim.expression_invalid`). |
| Query pagination | `limit` in `1..=1000`, default `100`. |

## Canonical evaluation order (0.4)

Every 0.4 evaluator runs in this fixed order:

```text
action / blending  ->  driver  ->  constraint & IK  ->  shape key  ->  skinning
```

For `#159`, `anim.sample` evaluates the first two stages:

1. **Action channels** at `time` (with quaternion channels aligned along the shortest arc and normalized).
2. **Drivers** in deterministic topological order (sorted by target pointer when independent). A driver reads animated values from step 1 (or earlier drivers in topological order) and falls back to the scene's resting value for un-animated properties.

## Property targets

Targets are JSON Pointers into numeric properties of the scene:

| Category | Target pointer | Notes |
|---|---|---|
| Entity translation | `/entities/<id>/translation/<0..2>` | Metres |
| Entity scale | `/entities/<id>/scale/<0..2>` | Scale factor |
| Entity quaternion rotation | `/entities/<id>/rotation/<0..3>` | `x, y, z, w` |
| Entity Euler rotation | `/entities/<id>/rotation_euler_degrees/<0..2>` | Degrees, X/Y/Z, unbounded |
| Light intensity | `/entities/<id>/intensity` | Light entities only |
| Light color | `/entities/<id>/color/<0..2>` | Linear RGB, light entities only |
| Camera vertical FOV | `/entities/<id>/fov_y_radians` | Radians, camera entities only |
| Camera orthographic scale | `/entities/<id>/orthographic_scale` | Camera entities only |
| Camera clip planes | `/entities/<id>/near`, `/entities/<id>/far` | Metres, camera entities only |
| Material base color | `/materials/<id>/base_color/<0..3>` | Linear RGBA |
| Material roughness | `/materials/<id>/roughness` | Scalar |
| Material metallic | `/materials/<id>/metallic` | Scalar |
| Shape key weight | `/shape_keys/<mesh>/keys/<key>/value` | Scalar weight (clamped to `[min, max]` during evaluation) |

Mixing `/entities/<id>/rotation/<0..3>` and `/entities/<id>/rotation_euler_degrees/<0..2>` on the same entity within the same action fails with `anim.rotation_mode_conflict`.

## Curves: interpolation and extrapolation

Keys in a channel are kept sorted strictly ascending by `time`. Setting a key at an exact existing `time` overwrites that key.

### Interpolation

Each segment `[k0, k1]` uses `k0.interpolation`:

- `constant`: holds `k0.value` across `[k0.time, k1.time)`.
- `linear`: `v0 + (v1 - v0) * ((t - t0) / (t1 - t0))`.
- `bezier` (default): 2D cubic Bezier curve `(t(u), v(u))` with control points:
  - `P0 = (t0, v0)`
  - `P1 = (t0 + dt_out, v0 + dv_out)`
  - `P2 = (t1 - dt_in, v1 - dv_in)`
  - `P3 = (t1, v1)`

Tangents are `[dt, dv]` relative to their key. Both `dt_out` and `dt_in` are clamped into `[0, segment_dt]`, which guarantees `t(u)` is monotonically non-decreasing on `[0, 1]`. `t(u) = t` is solved by bisection to `1e-12` and then evaluated at `v(u)`.

When `out_tangent` or `in_tangent` is omitted, an automatic tangent is computed with `dt = segment_dt / 3`:

- Interior key: Catmull-Rom slope from neighboring keys (`(v_next - v_prev) / (t_next - t_prev)`).
- First or last key: horizontal (`dv = 0`).

### Extrapolation

Outside `[t_first, t_last]`:

- `hold` (default): returns `v_first` before `t_first` and `v_last` after `t_last`.
- `cycle`: wraps `t` into `[t_first, t_last)` with period `P = t_last - t_first`.
- `cycle_offset`: wraps `t` like `cycle` and adds `k * (v_last - v_first)` where `k = floor((t - t_first) / P)`.

If a channel has a single key or zero period, it always returns `v_first`.

## Drivers

A driver binds one numeric property `target` to an expression evaluated from named `variables`, each mapped to a numeric property target pointer.

### Expression grammar

```text
expr    := add
add     := mul (('+' | '-') mul)*
mul     := unary (('*' | '/') unary)*
unary   := ('+' | '-') unary | primary
primary := number | ident | ident '(' arg_list? ')' | '(' expr ')'
```

Supported functions:

- `min(a, b)`
- `max(a, b)`
- `abs(x)`
- `clamp(x, lo, hi)`
- `sin(x)` (radians, `libm::sin`)
- `cos(x)` (radians, `libm::cos`)

Arbitrary code execution is not supported. Syntax errors, unknown functions, wrong arity, unknown variables, length over `1,024` chars, and nesting depth over `32` return `anim.expression_invalid` with a character offset. Dependency cycles among drivers return `anim.driver_cycle` (exit code `1`, revision unchanged). Division by zero or non-finite results return `anim.value_not_finite`.

## References, rename, duplicate and delete

Action channels and drivers participate in scene reference tracking:

- `scene.rename` / `scene.rename_many` updates entity and material IDs inside action channel keys, driver target keys, and driver variable target pointers.
- `scene.delete` fails with `scene.in_use` when an entity is referenced by an action channel or driver.
- `scene.duplicate` copies action channels and drivers targeting duplicated entities to the new entity IDs.

## Shape keys (morph targets)

Relative shape keys deform a mesh asset's vertices before skinning:

```text
position = basis + sum_{!muted} (w_i * delta_i)
```

Only relative shape keys are supported. Absolute shape keys, sculpting creation, pose-space corrective generation, and normal-delta editing are out of scope for `#162`.

### Units, indices and limits

- Positions and deltas are metres `[dx, dy, dz]` as finite `f64` values in mesh-local right-handed Z-up coordinates.
- Sparse `offsets` address vertices by zero-based index into the mesh's sorted vertex ID order (matching `MeshAsset::vertices` BTreeMap order and `topology::Mesh` vertex slot order).
- Value defaults to `0.0`. Range `[min, max]` defaults to `[0.0, 1.0]` and may be configured within `[-10.0, 10.0]` with `min <= max`.
- Authoring via `shapekey.create` or `shapekey.set` rejects non-finite values with `shapekey.value_not_finite` and values outside `[min, max]` (or bounds outside `[-10.0, 10.0]`) with `shapekey.value_out_of_range`, leaving `revision` unchanged.
- During evaluation (`Stage::ShapeKey` and `shapekey.query`), animated or driven weights are checked to be finite (`shapekey.value_not_finite`) and clamped to the key's authored `[min, max]` range.
- At most `256` keys may exist on a single mesh (`shapekey.limit_exceeded`).
- When all effective non-muted weights are `0.0`, the mesh handle is left untouched so vertex positions remain bit-identical (`==`) to basis.

### Sparse binary delta asset format

Only non-zero vertex deltas (`dx != 0.0 || dy != 0.0 || dz != 0.0`, with `-0.0` normalized to `0.0`) are stored in content-addressed `assets/<sha256>` files using little-endian binary encoding:

| Offset | Field | Type | Description |
|---|---|---|---|
| `0..8` | `magic` | `[u8; 8]` | `b"FORSKEY\0"` |
| `8..12` | `version` | `u32` | Format version (`1`) |
| `12..16` | `basis_vertex_count` | `u32` | Number of vertices in the basis mesh |
| `16..20` | `entry_count` | `u32` | Number of sparse non-zero delta records |
| `20..` | `entries` | `[Entry; entry_count]` | Sorted strictly ascending by `vertex` |

Each 28-byte `Entry` contains `(vertex: u32, dx: f64, dy: f64, dz: f64)` in little-endian order.
Decoders check `magic`, `version`, exact byte length using checked arithmetic, `entry_count <= basis_vertex_count`, strictly ascending `vertex < basis_vertex_count`, finiteness, and non-zero delta **before** allocating.

### Stale topology detection

Each `MeshShapeKeys` entry stores `basis_vertex_count` and a deterministic `topology_sha256` digest computed from domain tag `b"FORTOPO\0"`, version `1`, vertex count, and each face's corner vertex indices (in sorted polygon then triangle ID order, with vertex indices derived from sorted vertex ID order).
Vertex positions and custom attributes (UVs, normals, colors, material slots, integer attributes) are excluded, so non-topology edits keep shape keys valid.

If vertex count or face connectivity changes after shape keys are created:

- `Scene::validate()` stays passing so the project can still be inspected and repaired.
- `shapekey.query`, `shapekey.set`, `shapekey.create` (when adding to a mesh with existing stale keys), and the `Stage::ShapeKey` evaluator refuse to apply deltas and return `shapekey.stale`.
- `shapekey.remove` remains allowed (unless an action channel or driver references `/shape_keys/<mesh>/keys/<key>/value`).

### Evaluator ordering

`formora-anim` registers `Evaluator { stage: Stage::ShapeKey, name: "shapekey", .. }` on the core `Registry`.
Core executes `Stage::ShapeKey` before `Stage::Skinning`, so shape-key displacements are rotated and transformed by subsequent skinning.
When `scene.drivers` targets `/shape_keys/<mesh>/keys/<key>/value`, `Stage::ShapeKey` evaluates drivers at `scene.time_seconds` before blending.

### References, rename and delete

- `scene.rename` / `scene.rename_many` with `of: "meshes"` moves `scene.shape_keys` entries and updates `/shape_keys/<mesh>/keys/<key>/value` pointers in actions and drivers.
- `shapekey.remove` fails with `scene.in_use` if an action channel or driver references `/shape_keys/<mesh>/keys/<key>/value`, and removes the empty `MeshShapeKeys` entry when the last key on a mesh is deleted.
- Deleting a mesh asset that still has shape keys referenced by actions or drivers fails with `scene.in_use`; otherwise its `shape_keys` entry is removed with the mesh.

## Operations

All operations are registered once in `formora-anim` and exposed via both `formora ops run` and `formora anim <verb>` / `formora shapekey <verb>`:

| Operation | Effect | Purpose |
|---|---|---|
| `anim.action_create` | edit | Create an action with `fps`, `start`, `end` and `loop`. |
| `anim.key_set` | edit | Add or overwrite keyframes on a channel and optionally set extrapolation. |
| `anim.key_remove` | edit | Remove keyframes within `[from, to]`. |
| `anim.query` | query | List actions, channels, keys and drivers with deterministic pagination. |
| `anim.sample` | query | Evaluate action channels and drivers at `time` without modifying the project. |
| `anim.driver_set` | edit | Create or replace a property driver with expression and cycle checks. |
| `anim.driver_remove` | edit | Remove a property driver. |
| `anim.gait_generate` | edit | Generate a cyclic two-leg locomotion action and foot contact events from `Gait` and 2-bone IK. |
| `shapekey.create` | edit | Create a relative shape key from sparse vertex `offsets` or a same-topology `target_mesh`. |
| `shapekey.set` | edit | Update `value`, `min`, `max` and/or `muted` on a shape key. |
| `shapekey.remove` | edit | Remove a shape key (refused with `scene.in_use` if referenced by an action or driver). |
| `shapekey.query` | query | List shape keys (paginated) and/or query blended vertex positions at an optional `action` and `time`. |

## Error codes

| Code | Meaning |
|---|---|
| `anim.action_exists` | An animation action already has this ID. |
| `anim.action_not_found` | No animation action has this ID. |
| `anim.driver_cycle` | Drivers form a circular dependency. |
| `anim.expression_invalid` | Driver expression syntax, arity, identifier, length or depth is invalid. |
| `anim.gait_invalid` | A gait generation parameter is invalid or out of range. |
| `anim.limit_exceeded` | A channel exceeded `100,000` keyframes. |
| `anim.rotation_mode_conflict` | Action mixes quaternion and Euler rotation channels on the same entity. |
| `anim.target_not_found` | Target pointer is invalid or refers to a missing entity, material, shape key or property. |
| `anim.value_not_finite` | Evaluation produced division by zero, NaN or infinity. |
| `shapekey.limit_exceeded` | Mesh exceeded `256` shape keys. |
| `shapekey.name_conflict` | Shape key name already exists on the mesh. |
| `shapekey.not_found` | No shape key with this name exists on the mesh. |
| `shapekey.stale` | Mesh topology changed after shape keys were created. |
| `shapekey.value_not_finite` | Shape key value, bound or delta is not finite. |
| `shapekey.value_out_of_range` | Shape key value is outside `[min, max]`, or bounds are outside `[-10.0, 10.0]` or `min > max`. |
| `shapekey.vertex_count_mismatch` | `target_mesh` topology or vertex count does not match the basis mesh. |
| `shapekey.vertex_out_of_range` | Vertex index is outside the basis mesh. |

## Out of scope for #159 / #162

- Curve editor UI
- F-curve modifiers (noise, cycles modifier stack, etc.)
- Arbitrary-code drivers
- Sequencer / shot-editing timeline
- Absolute shape keys
- Sculpting-based shape key creation
- Pose-space corrective shape key generation
- Normal delta editing
