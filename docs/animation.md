# Animation

Status: implemented for version 0.4 (`#159`).

`formora-anim` provides deterministic keyframe curves, actions, and expression-based property drivers.
The authoring data (`actions` and `drivers`) lives on the scene document (`project.json`) and is omitted when empty so un-animated projects stay byte-identical.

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

## Operations

All operations are registered once in `formora-anim` and exposed via both `formora ops run` and `formora anim <verb>`:

| Operation | Effect | Purpose |
|---|---|---|
| `anim.action_create` | edit | Create an action with `fps`, `start`, `end` and `loop`. |
| `anim.key_set` | edit | Add or overwrite keyframes on a channel and optionally set extrapolation. |
| `anim.key_remove` | edit | Remove keyframes within `[from, to]`. |
| `anim.query` | query | List actions, channels, keys and drivers with deterministic pagination. |
| `anim.sample` | query | Evaluate action channels and drivers at `time` without modifying the project. |
| `anim.driver_set` | edit | Create or replace a property driver with expression and cycle checks. |
| `anim.driver_remove` | edit | Remove a property driver. |

## Error codes

| Code | Meaning |
|---|---|
| `anim.action_exists` | An animation action already has this ID. |
| `anim.action_not_found` | No animation action has this ID. |
| `anim.driver_cycle` | Drivers form a circular dependency. |
| `anim.expression_invalid` | Driver expression syntax, arity, identifier, length or depth is invalid. |
| `anim.limit_exceeded` | A channel exceeded `100,000` keyframes. |
| `anim.rotation_mode_conflict` | Action mixes quaternion and Euler rotation channels on the same entity. |
| `anim.target_not_found` | Target pointer is invalid or refers to a missing entity, material or property. |
| `anim.value_not_finite` | Evaluation produced division by zero, NaN or infinity. |

## Out of scope for #159

- Curve editor UI
- F-curve modifiers (noise, cycles modifier stack, etc.)
- Arbitrary-code drivers
- Sequencer / shot-editing timeline
