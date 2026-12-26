# Sequences, Camera Cuts, and Camera Motion

Sequences define deterministic timelines of camera cuts, bound animation actions, single-level sub-sequence shots, and camera rigs.

Implementation lives in:

- `crates/formora-core/src/sequence.rs` — scene data model (`Scene::sequences`), validation, exact rational frame-to-seconds conversion, and reference tracking.
- `crates/formora-media/src/lib.rs` — timeline crate entry point.
- `crates/formora-media/src/eval.rs` — camera rig evaluation (`follow_path` / `path_points`, `look_at`, deterministic shake), lens FOV calculation, and sequence evaluation.
- `crates/formora-media/src/operations.rs` — registered operations.

## Units, Axes, and Conventions

- **Space:** metres, right-handed, Z up.
- **Camera local axes:** right is `+X`, up is `+Y`, forward is `-Z` (matching `formora-render`).
- **Time:** integer zero-based frames with rational frame rate `fps_num / fps_den`.
  - `seconds = (frame * fps_den) / fps_num`, reduced by `gcd(frame * fps_den, fps_num)` using `u128` arithmetic before converting to `f64`.
  - Example: `30000 / 1001` at frame `30000` evaluates to `seconds = 1001.0` exactly.
- **Angles:** radians in `vertical_fov_radians`, degrees in `vertical_fov_degrees`.
- **Lens:** reuses `camera.set` (`focal_mm`, `focus_m`, `sensor_width_mm`, defaulting to `36.0 mm`).
  - When `focal_mm` is set (via `camera.set` or a bound action curve `/entities/<camera>/focal_mm`):
    `vertical_fov_radians = 2 * atan((sensor_width_mm / aspect) / (2 * focal_mm))`.
  - Default aspect ratio is `16.0 / 9.0` unless overridden by `aspect` or `width`/`height`.
  - When `focal_mm` is unset, `vertical_fov_degrees` from the camera entity (or `/entities/<camera>/fov_y_radians` action curve) is used.
- **Curves:** reuses `anim.action_create` and `anim.key_set` from `formora-anim`.
  - For an action bound at frame `at`, when `frame >= at`, `local_seconds = rational_seconds(frame - at, fps_num, fps_den)`.
  - Bindings with `frame < at` are not active yet.
  - Supported camera lens action pointers: `/entities/<camera>/focal_mm` and `/entities/<camera>/focus_distance_m`, in addition to all standard `formora-anim` targets.
- **Camera shake:** pure stateless function of `(seconds, seed)` using SplitMix64 integer hashing and `libm::sin`. Each axis is strictly bounded by `[-amplitude_m, +amplitude_m]`. Random evaluation order produces byte-identical JSON output.
- **Matrices:** `world_matrix` is a 4x4 row-major affine matrix matching `scene.inspect --world`.

## Limits

| Rule | Limit |
|---|---|
| Sequence ID | `1..=128` ASCII `A-Z a-z 0-9 _ -` |
| `frames` | `1..=1_000_000` |
| `fps_num`, `fps_den` | `>= 1` |
| `fps_num / fps_den` | `<= 1000` (checked exactly as `fps_num <= 1000 * fps_den`) |
| Sub-sequence shot nesting | Maximum depth `1` (no self-references, cycles, or nested shots) |
| Shake `amplitude_m`, `frequency_hz` | Finite, `>= 0.0` |
| `aspect` / `width` / `height` | Finite, `> 0` |

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `sequence.create` | edit | Create a sequence with rational FPS and frame length. |
| `sequence.set_cuts` | edit | Replace all camera cuts (sorted by frame). |
| `sequence.bind_action` | edit | Bind an existing action starting at a frame (optional target entity remap). |
| `sequence.add_shot` | edit | Place a sub-sequence shot clip onto a parent sequence (1-level nesting). |
| `camera.set_rig` | edit | Set `path_points` / `follow_path`, `look_at`, and deterministic `shake` for a camera in a sequence. |
| `sequence.evaluate` | query | Evaluate active camera, world matrix, forward vector, lens FOV, and bound action values at a frame. |

## Error Codes

| Code | Meaning |
|---|---|
| `sequence.already_exists` | A sequence already has this ID. |
| `sequence.not_found` | No sequence has this ID. |
| `sequence.invalid_range` | Frame rate, frame count, or frame index is out of range. |
| `sequence.duplicate_cut` | Two camera cuts fall on the same frame. |
| `sequence.nesting_too_deep` | Sub-sequence shots exceed depth 1 or form a cycle. |
| `camera.not_found` | Cut or rig target does not exist or is not a camera entity. |
| `anim.action_not_found` | Bound action ID does not exist. |
| `entity.not_found` | `look_at` or action-binding `target` entity does not exist. |
