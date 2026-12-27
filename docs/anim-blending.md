# Animation Blending, NLA, State Machine and Blend Space

Status: specified for version 0.4 (`#163`).

`formora-anim` and `formora-core` provide deterministic non-linear animation (NLA) tracks and strips, 1D and 2D blend spaces with phase-synchronized locomotion, animation state machines with crossfading transitions, contact-interval `foot_lock` IK, baking into reusable actions, and foot-slide validation.
All algorithms are original MIT implementations using `f64`, `libm`, and ordered maps (`BTreeMap`/`BTreeSet`) with zero `unsafe` code and byte-identical output across repeated runs.

## Storage and Canonical Conventions

- **Action events**: stored as `events: Vec<ActionEvent>` on each `Action` (`name`, `from`, `to` in seconds). Omitted from `project.json` when empty so existing projects stay byte-identical.
- **NLA tracks**: stored in `Scene::nla_tracks` (`BTreeMap<String, Vec<NlaTrack>>`), keyed by rig ID. Omitted when empty.
- **Animation graphs**: stored in `Scene::anim_graphs` (`BTreeMap<String, AnimGraph>`), keyed by graph ID. Omitted when empty.
- **Units & axes**: metres, right-handed, Z up, radians in files (degrees only in explicitly named fields), `f64` authoring precision.
- **Default locomotion forward axis**: inferred deterministically for `blend_space_1d` samples from planted-foot contact motion (`normalize_xy(foot_world(ev.from) - foot_world(ev.to))`), falling back to `-Y` when `foot.L`/`foot.R` rest vectors point toward `-Y` (Formora biped), else `+Y`.

## NLA Tracks and Strips

Tracks evaluate in declaration order on top of the rig's rest pose:

| Field | Default | Meaning |
|---|---|---|
| `action` | required | Existing action ID in `scene.actions`. |
| `start` | `0.0` | Strip start time in seconds. |
| `repeat` | `1.0` | Positive cycle count (`duration = action_duration * repeat * scale`). |
| `scale` | `1.0` | Positive time scale factor. |
| `blend_in` | `0.0` | Fade-in duration in seconds (`>= 0`). |
| `blend_out` | `0.0` | Fade-out duration in seconds (`>= 0`). |
| `blend_mode` | `replace` | `replace` (lerp/slerp toward strip pose) or `additive` (`current * delta_from_ref`). |
| `influence` | `1.0` | Overall strip weight multiplier in `[0.0, 1.0]`. |
| `mask` | `[]` | Optional bone names to affect; empty means all bones. |

For `additive` mode, the reference pose is the strip's action sampled at `action.start`:

- Translation: `current_t + (strip_t - ref_t) * w`
- Rotation: `current_q * slerp(identity, ref_q^-1 * strip_q, w)` (shortest arc, normalized)
- Scale: `current_s * (1.0 + (strip_s / ref_s - 1.0) * w)` (when `|ref_s| > 1e-12`)

## Blend Spaces (1D and 2D)

### 1D Blend Space

Samples are sorted by `position`. A query value `p` is clamped to `[min_position, max_position]`.
- Exact hit gives weight `1.0`.
- Otherwise, `p` linearly interpolates the two bracketing samples `i` and `i + 1`:
  `w_1 = (p - x_i) / (x_{i+1} - x_i)`, `w_0 = 1 - w_1`.
- Duplicate/overlapping sample positions (`|x_{i+1} - x_i| <= 1e-12`) return `anim.blend_space_degenerate`.

### 2D Blend Space

Samples are triangulated deterministically into non-overlapping triangles (Bowyer-Watson / Delaunay triangulation over sorted sample coordinates).
- Fewer than 3 samples, duplicate/overlapping positions (distance `<= 1e-12`), or all-collinear samples (max triangle area `<= 1e-12`) return `anim.blend_space_degenerate`.
- Queries inside a triangle use barycentric coordinates `(u, v, w)` summing to `1.0`.
- Queries outside the convex hull are clamped to the nearest boundary edge (2-sample linear interpolation) or nearest vertex (weight `1.0`).

### Phase Synchronization and Locomotion Playback Rate

For a state with `sync_phase: true` (or sharing a `sync_group`):

- Blended cycle period: `P = sum_i(w_i * period_i)`.
- Blended stride speed: `v_stride = sum_i(w_i * stride_speed_i)`.
- When `playback_rate_override` is unset and `v_stride > 1e-12`:
  `playback_rate = clamp(requested_speed / v_stride, min_playback_rate, max_playback_rate)`
  (defaults: `min_playback_rate = 0.5`, `max_playback_rate = 2.0`).
- Normalized phase advances by `dt * playback_rate / P` modulo `1.0`.
- Every sample in the blend space or sync group evaluates at `action.start + phase * action_duration`.

## State Machine

- States reference either a single `action`, a `blend_space_1d`, or a `blend_space_2d`.
- Transitions declare `from` (state name or `"*"`), `to` (state name), `condition`, and `crossfade` (default `0.2` s).
- Transition conditions reuse the `0.4-01` driver expression parser extended with comparison operators (`<`, `<=`, `>`, `>=`, `==`, `!=`) and logical operators (`&&`, `||`).
- At most **one** transition triggers per simulation step, checked in declaration order.
- During a crossfade of duration `D`: at elapsed time `e` after transition start, the outgoing state has weight `1 - clamp(e / D, 0, 1)` and the incoming state has weight `clamp(e / D, 0, 1)`. At `e = 0.1 s` with `D = 0.2 s`, both weights are `0.5`.

## Foot Lock

When `foot_lock.enabled` is `true`, each configured foot specifies `bone`, `contact_event`, optional `chain_length` (default `2`), `ease_in` (default `0.05` s), `ease_out` (default `0.05` s), and optional `pole`.

- During a contact event interval `[from, to]` (in normalized or action time):
  - At interval entry, the foot bone's world position is captured as the lock anchor.
  - Lock weight eases in linearly over `ease_in` (`0.05` s) and eases out linearly over `ease_out` (`0.05` s).
  - The leg chain is solved using the `0.4-03` IK solver (`solve_two_bone_ik` for `chain_length == 2`, `solve_fabrik` for `3..=32`) to hold the foot at the anchor, blended by lock weight.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `anim.nla_set` | edit | Replace NLA tracks and strips on a rig (`replace`/`additive`, `blend_in`/`blend_out`, `repeat`, bone `mask`). |
| `anim.graph_set` | edit | Create or replace an animation graph (`parameters`, `states`, `transitions`, 1D/2D blend spaces, `foot_lock`). |
| `anim.event_set` | edit | Add or replace a named event interval (`from`, `to`) on an action. |
| `anim.simulate` | query | Run a fixed-timestep simulation (`dt` default `1/60`, max `100,000` steps) returning state timeline, blend weights, root and bone transforms. |
| `anim.bake` | edit | Evaluate a graph or NLA stack over `[0, duration]` and bake bone transforms into a reusable `Action`. |
| `anim.foot_slide` | query | Measure max horizontal (XY) foot displacement during contact intervals. Returns `ok: true, result.passed: false` with CLI **exit code 2** when exceeding `max` (default `0.01` m). |

## Limits

| Limit | Value | Error on Violation |
|---|---|---|
| Simulation steps (`ceil(duration / dt)`) | `100,000` | `anim.limit_exceeded` |
| Time step `dt` | finite `> 0.0` (default `1/60`) | `input.invalid` |
| Foot slide threshold `--max` | finite `>= 0.0` (default `0.01` m) | `input.invalid` |
| Action event interval | finite `from <= to` | `input.invalid` |

## Error Codes

| Code | Meaning |
|---|---|
| `anim.action_not_found` | No animation action has this ID. |
| `anim.blend_space_degenerate` | Blend space samples overlap or 2D samples are all collinear. |
| `anim.expression_invalid` | Transition condition expression is invalid. |
| `anim.limit_exceeded` | Simulation step count exceeds `100,000` (or channel exceeded keyframe limit). |
| `anim.parameter_unknown` | Animation graph or simulation references an unknown parameter. |
| `anim.target_not_found` | Referenced rig, bone, or target pointer does not exist. |
| `anim.value_not_finite` | Evaluation produced a non-finite value or division by zero. |
| `rig.not_found` | Referenced rig does not exist. |
| `rig.bone_not_found` | Referenced bone does not exist on the rig. |
