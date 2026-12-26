# Character Controller and Ragdoll

Status: specified for version 0.5 (`#167`).

Formora provides a deterministic kinematic capsule character controller in `formora-physics` (`character.*`) and an articulated capsule ragdoll system in `formora-game` (`ragdoll.*`).
`formora-physics` does **not** depend on `formora-anim`; `ragdoll.*` builds on `formora-physics` and reads authored rigs from `Scene::rigs` (`#160`).
All calculations run deterministically on CPU in `f64`, using `libm` trigonometry and ordered maps (`BTreeMap`/`BTreeSet`) with zero thread-order dependence.

## Units, Axes, and Conventions

- Metres, kilograms, seconds, newtons. Right-handed, Z up.
- Rotations are unit quaternions `[x, y, z, w]`.
- Stored angles in `project.json` use explicit `*_degrees` fields on character and ragdoll configuration (`max_slope_degrees`, `swing_degrees`, `twist_degrees`).
- Default gravity is `[0.0, 0.0, -9.81]` m/s².
- Default simulation frame rate is `60.0` fps (`dt = 1/60` s).

## Character Capsule Convention

A character controller is attached to a scene entity in `Scene::characters` (keyed by entity ID; omitted from `project.json` when empty).

- `radius`: capsule radius in metres (default `0.35` m, must be finite and `>= 1e-6`).
- `height`: **total** capsule height in metres including both hemisphere caps (default `1.8` m, must satisfy `height >= 2.0 * radius`).
- Straight cylinder half-height: `half_height = 0.5 * height - radius`.
- Position `pos = [x, y, z]` is the **foot (bottom-center)** point of the capsule. The capsule center is at `pos + [0, 0, 0.5 * height]`.
- `max_slope_degrees`: maximum walkable slope angle from horizontal in degrees (default `45.0°`, range `0.0..=89.9`).
- `step_height`: maximum obstacle height that the controller automatically steps up (default `0.35` m, range `0.0..=height`).
- `gravity`: acceleration vector in m/s² (default `[0.0, 0.0, -9.81]`).

Invalid dimensions (including `height < 2.0 * radius`, non-finite numbers, `radius <= 0`, out-of-range `max_slope_degrees`, or negative `step_height`) fail with `character.invalid_capsule` without modifying the project revision.

## Kinematic Sweep-and-Slide Controller

`character.simulate` runs without mutating the project and returns per-frame trajectory entries (`frame`, `position`, `velocity`, `grounded`) plus collision events.

- **Input timeline**: Each entry in `inputs` has `{ frame, move?, speed?, jump_speed? }`.
  - `frame` values must be **strictly increasing**; otherwise the operation fails with `character.invalid_input`.
  - `move` (`[dx, dy]`) and `speed` (m/s, `>= 0`) persist from the most recent entry at or before the current frame. If `|move| > 1.0`, it is normalized before multiplying by `speed`.
  - `jump_speed` (m/s, `>= 0`) triggers a jump impulse on that exact frame when `grounded == true`.
- **Contact offset (skin width)**: `0.001` m (`1 mm`) prevents false resting contacts and guarantees wall/step penetration stays well below `0.005` m.
- **Slopes**:
  - A surface normal `n` is walkable when `n.z >= cos(max_slope_degrees) - 1e-6`.
  - Walking onto a walkable slope (`<= max_slope_degrees`, e.g., `30°`) projects movement smoothly onto the slope plane and snaps down when moving downhill so `grounded` remains `true`.
  - On a steep slope (`> max_slope_degrees`, e.g., `60°`), horizontal motion into the slope is projected out with upward gain clamped to `<= 0`, and gravity slides the character down along the slope plane.
- **Auto-stepping**:
  - When grounded and a horizontal sweep hits a steep face, the controller tries cast up by `step_height` -> cast forward by remaining horizontal displacement -> cast down onto a walkable surface at height gain `<= step_height + 1e-4`.
  - Steps `<= step_height` (e.g., `0.30` m with `step_height = 0.35` m) succeed cleanly; steps `> step_height` (e.g., `0.50` m) leave the character stopped in front of the riser with penetration `< 0.005` m.
- **Jump kinematics**:
  - Vertical motion uses exact constant-acceleration integration over `dt`:
    `dz = vz * dt + 0.5 * gz * dt * dt`, `vz_next = vz + gz * dt`.
  - With `jump_speed = 5.0` m/s and `g = 9.81` m/s², the analytical apex is `v² / (2g) = 1.2742` m.
- **Start overlap**: If the initial capsule (slightly inset by skin width) overlaps a solid collider, `character.simulate` fails with `character.start_blocked`.

## Ragdoll Generation and Simulation

Ragdoll definitions live in `Scene::ragdolls` (keyed by ragdoll ID, defaulting to the rig ID; omitted from `project.json` when empty).

### Bone-to-Capsule Generation (`ragdoll.create`)

- Missing rig returns `ragdoll.skeleton_not_found`.
- Bones are traversed in deterministic topological parent-before-child order from `Scene::rigs[rig]`.
- Any bone whose rest length `|tail - head|` is `< 0.02` m is merged into its nearest non-merged ancestor bone (recorded in `merged_into`) and reported in `warnings` with code `ragdoll.short_bone_merged`.
- For each remaining bone of length `L >= 0.02` m:
  - Capsule radius defaults to `(L * 0.18).clamp(0.005, 0.12).min(0.4 * L)`.
  - Capsule straight half-height is `(0.5 * L - radius).max(1e-6)`, so total capsule height `2 * (half_height + radius)` equals `L`.
  - Mass is distributed proportionally to bone length so the sum equals `total_mass` (default `70.0` kg).
  - Default joint limits: `swing_degrees = 45.0`, `twist_degrees = 30.0`.
- `ragdoll.configure` overrides per-bone `radius`, `length`, `mass`, `swing_degrees` (`0..=180`), and `twist_degrees` (`0..=180`). Capsule overrides must satisfy `length >= 2.0 * radius`; invalid values fail with `ragdoll.invalid_value` without changing the revision.

### Simulation (`ragdoll.simulate`)

- Initializes each bone capsule from the rig's current FK pose (or an optional `pose` override on `ragdoll.simulate`), transforming rest positions/orientations by `W_pose[b] * W_rest[b].inverse()` while keeping joint limits rest-relative.
- Builds a deterministic `formora_physics::World` (`rapier3d-f64` with `enhanced-determinism`) containing scene static/kinematic colliders plus one dynamic capsule body per ragdoll bone (with explicit mass, friction `0.8`, restitution `0.0`, and linear/angular damping).
- Parent-child pairs are connected by spherical (`Point`) joints anchored at the child bone's posed `head` (self-collision disabled between ragdoll bones via dedicated internal bit `1 << 31`; ragdoll bones collide against environment layers `0..=30`).
- Substeps (default `8`, range `1..=32`) run per frame alongside exact quaternion **swing-twist limit enforcement** around each child bone's rest `+Z` axis and positional anchor correction so:
  - joint anchor separation stays `< 0.02` m,
  - angular swing/twist limit violation stays `< 2°`,
  - all outputs remain finite (zero NaN),
  - resting on flat ground after landing (`600` frames) settles to max bone speed `< 0.05` m/s with shape ground penetration `< 0.01` m.
- Optional `impulses` (`[{ bone, impulse, frame? }]`) apply linear impulses in N·s at the specified bone's center of mass (default `frame = 0`).
- Returns deterministic per-frame bone poses (`position`, `rotation`, `linear_velocity`, `angular_velocity`) without mutating the project.

## Scene References and Incremental Persistence

- `Scene::characters` follows `physics_bodies` conventions: keys move atomically on `scene.rename` / `scene.rename_many` and are removed when their entity is deleted.
- Empty `characters` and `ragdolls` maps are omitted from `project.json` so existing project documents stay byte-identical.
- Both maps are tracked in incremental dirty deltas, undo/redo rollback, and canonical `project.json` byte splicing.

## Operations

| Operation | Crate | Effect | Summary |
|---|---|---|---|
| `character.set` | `formora-physics` | edit | Configure or remove a kinematic capsule character controller on an entity |
| `character.simulate` | `formora-physics` | query | Simulate kinematic character movement over N frames without modifying the project |
| `ragdoll.create` | `formora-game` | edit | Generate capsule bodies and swing/twist joint limits from a skeletal rig |
| `ragdoll.configure` | `formora-game` | edit | Override per-bone capsule dimensions, mass, or swing/twist degree limits |
| `ragdoll.simulate` | `formora-game` | query | Simulate an articulated capsule ragdoll against scene colliders without modifying the project |

## Limits

| Limit | Value |
|---|---|
| `character.simulate` `frames` | `0..=100_000` |
| `ragdoll.simulate` `frames` | `0..=100_000` |
| `fps` | `1.0..=1000.0` (default `60.0`) |
| `substeps` | `1..=32` (default `8` for ragdoll) |
| `swing_degrees` / `twist_degrees` | `0.0..=180.0` |
| Minimum non-merged ragdoll bone length | `0.02` m |
| Maximum capsule/parameter magnitude | `1e9` |

## Error and Warning Codes

| Code | Kind | Meaning |
|---|---|---|
| `character.invalid_capsule` | error | Capsule dimensions (`height < 2 * radius`, non-positive/non-finite) or slope/step/gravity settings are invalid. |
| `character.invalid_input` | error | Character simulation inputs are invalid or not strictly increasing by frame. |
| `character.start_blocked` | error | The character starts overlapping a solid obstacle. |
| `physics.entity_not_found` | error | No scene entity has this ID. |
| `ragdoll.invalid_value` | error | A ragdoll bone override, mass, angle limit, or impulse value is invalid. |
| `ragdoll.not_found` | error | No ragdoll has this ID. |
| `ragdoll.short_bone_merged` | warning | A bone shorter than `0.02` m was merged into its parent bone. |
| `ragdoll.skeleton_not_found` | error | No rig with this ID exists for ragdoll creation. |
