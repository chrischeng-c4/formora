# Constraints and Inverse Kinematics

Status: specified for version 0.4 (`#161`).

`formora-anim` and `formora-core` provide deterministic bone and entity constraints, analytical 2-bone law-of-cosines inverse kinematics (IK), and Aristidou & Lasenby (2011) FABRIK multi-bone IK, plus IK/FK pose matching.
All algorithms are original MIT implementations derived from public papers and run strictly deterministically on CPU using `f64`, `libm`, and ordered maps (`BTreeMap`/`BTreeSet`) with zero thread-order or hash-map dependence.

## Storage and Identifiers

- **Scene map**: `Scene::constraints` (`BTreeMap<String, Constraint>`) stores authored constraints keyed by constraint ID. Omitted from `project.json` when empty so scenes without constraints stay byte-identical.
- **Constraint IDs**: standard scene IDs (`1..=128` ASCII bytes of `A-Z a-z 0-9 _ -`). When omitted on `constraint.add`, a deterministic ID is generated from the owner and constraint type (with numeric suffixes `_2`, `_3`, ... if already taken).
- **Owners**: a constraint attaches to either a rig bone (`rig` + `bone`) or a scene entity (`entity`), never both.
- **Targets and poles**: a target or pole reference accepts either:
  - A string naming a scene entity ID (checked first), or—when the owner is a rig bone—a bone name on the same rig.
  - An explicit object `{"rig": "<rig_id>", "bone": "<bone_name>"}` to reference any rig bone unambiguously.
- **Stack order**: each constraint has an integer `order` within its owner's stack. Constraints on the same owner evaluate in ascending `(order, id)` order.

## Units, Axes and Conventions

- Coordinates are metres, right-handed, Z up (matching [scene.md](scene.md) and [rig.md](rig.md)).
- Angles stored in `project.json` are radians where matrices/quaternions are used; user-facing limit and pole fields use explicit `*_degrees` names (`min_degrees`, `max_degrees`, `pole_angle_degrees`).
- A bone's local `+Y` axis points from `head` to `tail`.
- For an IK constraint attached to bone `B` with `chain_length = k`, the chain walks `k - 1` parent links upward from `B`: `[root, ..., parent(B), B]`. The root joint is `head(root)` and the end effector is `tail(B)`.
- `influence` is in `0.0..=1.0` (default `1.0`). At `influence == 0.0`, the constrained transform equals the input FK transform exactly (error `0.0 < 1e-9`).

## Evaluation Stage and Dependency Ordering

Formora's canonical 0.4 evaluation order is:

```text
action / blending  ->  driver  ->  constraint & IK (Stage::Constraint)  ->  shape key (Stage::ShapeKey)  ->  skinning (Stage::Skinning)
```

`formora-anim` registers `Evaluator { stage: Stage::Constraint, name: "constraint", .. }` between `Stage::Modifier` and `Stage::ShapeKey`.

Cross-owner evaluation order is computed by deterministic Kahn topological sort (`BTreeSet` min-queue) over the directed dependency graph:

- An edge `dep_owner -> affected_owner` is added for every `target` and `pole` referenced by a constraint (including all bones in an IK chain as affected owners).
- Any self-edge (e.g., an IK target inside its own chain) or cycle among constraints is rejected at edit time (`constraint.add` / `constraint.set`) with `constraint.cycle`, leaving `revision` unchanged.
- `rig.query`, `constraint.query`, `Stage::Skinning`, and `EvaluatedScene` all evaluate through the same deterministic solver so bone and entity transforms agree across every query and render path.

## Constraint Types

| Type | Owner | Key Fields | Behavior |
|---|---|---|---|
| `ik` | bone | `target`, `chain_length` (`1..=32`), optional `pole`, `pole_angle_degrees` (`0.0`), `tolerance` (`1e-5` m), `max_iterations` (`64`) | `chain_length == 1`: aim single bone at target. `chain_length == 2`: exact analytical law-of-cosines 2-bone IK. `chain_length` in `3..=32`: Aristidou & Lasenby (2011) FABRIK. |
| `copy_location` | bone / entity | `target`, `axes` (`[true, true, true]`), `offset` (`false`) | Copies world position on selected axes (or adds target delta when `offset` is true). |
| `copy_rotation` | bone / entity | `target`, `axes` (`[true, true, true]`) | Copies world orientation via shortest-arc quaternion slerp (or masked fixed-XYZ Euler when a subset of axes is enabled). |
| `copy_transforms` | bone / entity | `target` | Copies full world transform (translation lerp, rotation slerp, scale lerp). |
| `limit_location` | bone / entity | `min` (`[Option<f64>; 3]`), `max` (`[Option<f64>; 3]`), `space` (`local` default / `world`) | Clamps position axes in metres to authored bounds (`min <= max`). |
| `limit_rotation` | bone / entity | `min_degrees`, `max_degrees`, `space` (`local` default / `world`) | Clamps fixed-XYZ Euler rotation angles (degrees) to authored bounds (`min <= max`). |
| `aim` | bone / entity | `target`, `aim_axis` (`pos_y`), `up_axis` (`pos_z`) | Rotates owner so `aim_axis` points at `target` world position while aligning `up_axis` toward world `+Z` (orthogonalized). |
| `child_of` | bone / entity | `target`, `set_inverse` (`true`), optional `inverse_matrix` | Evaluates `W_new = W_target * inverse_matrix * W_owner`, blended by `influence`. |

### Analytical 2-Bone IK (`solve_two_bone_ik`)

Given fixed root `J0`, middle joint `J1`, effector `J2`, target `T`, bone lengths `L1 = |J1 - J0|`, `L2 = |J2 - J1|`, and distance `d = |T - J0|`:

- If `d > L1 + L2 + 1e-12`: straighten both bones directly along `u = (T - J0) / d` so `J1' = J0 + u * L1`, `J2' = J1' + u * L2`, and emit warning `anim.ik_unreachable` with remaining distance `d - (L1 + L2)`.
- If `d < |L1 - L2| - 1e-12`: fold along the bend axis (`J1' = J0 + u * L1`, `J2' = J1' - u * L2`) and emit warning `anim.ik_unreachable` with remaining distance `|L1 - L2| - d`.
- Otherwise, solve by the law of cosines:
  - `cos_alpha = clamp((L1² + d² - L2²) / (2 * L1 * d), -1, 1)`
  - `sin_alpha = sqrt(max(0, 1 - cos_alpha²))`
  - Choose unit bend-plane vector `b ⊥ u` from `pole - J0` (fallback: FK hint `J1 - J0`, then deterministic world orthogonal axis).
  - Rotate `b` around `u` by `pole_angle_degrees` via Rodrigues' formula.
  - Place `J1' = J0 + u * (L1 * cos_alpha) + b * (L1 * sin_alpha)`, `J2' = T`.

### FABRIK Multi-Bone IK (`solve_fabrik`)

For `chain_length` in `3..=32` (Aristidou & Lasenby 2011):

- If `|T - J0| >= sum(L_i) - 1e-12`: straighten all bones along `(T - J0).normalize()` and emit warning `anim.ik_unreachable` if `|T - J0| > sum(L_i) + 1e-12`.
- Otherwise, if a pole is provided and the chain starts nearly collinear with `J0 -> T`, bias interior joints toward the pole plane before iterating.
- Alternate backward reaching (`J_n = T`, walk to `J_0` preserving `L_i`) and forward reaching (`J_0 = root`, walk to `J_n` preserving `L_i`) until `|J_n - T| <= tolerance` (default `1e-5` m) or `max_iterations` (default `64`) is reached.
- Solved joint positions preserve every bone length to floating-point precision (`< 1e-6` m).

### Mapping Positions to Bone Rotations

For each chain bone `b`, compute the minimal swing rotation quaternion `q_delta = from_rotation_arc(d_old, d_new)` (with deterministic antiparallel fallback around local `+X`) and preserve bone roll and scale. Blend FK and IK transforms by `influence` (translation lerp, shortest-arc quaternion slerp, scale lerp).

## Animation, Driver and Reference Integration

- `#159` actions and drivers can target `/constraints/<id>/influence`.
- `constraint.remove` rejects removal with `scene.in_use` if an action channel or driver references `/constraints/<id>/influence`.
- `rig.bone_remove` rejects removal with `scene.in_use` if a constraint owns or targets/poles the bone.
- `scene.delete` rejects deletion with `scene.in_use` if a constraint owns or targets/poles the entity.
- `scene.rename` / `scene.rename_many` updates entity IDs inside constraints automatically.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `constraint.add` | edit | Add a constraint to a rig bone or scene entity |
| `constraint.set` | edit | Update constraint parameters, `influence`, `enabled`, or stack `index` |
| `constraint.remove` | edit | Remove a constraint (refused with `scene.in_use` if animated/driven) |
| `constraint.query` | query | List constraint stack, evaluated world transforms, IK residual errors, and warnings |
| `rig.match_pose` | edit | Match IK result into FK `LocalPose` (`--to fk`) or move IK target to FK tail (`--to ik`) |

## Limits

| Limit | Value | Error on Violation |
|---|---|---|
| Constraints per scene | `4096` | `constraint.invalid_value` |
| IK `chain_length` | `1..=32` (and `<= available ancestors + 1`) | `constraint.chain_invalid` |
| IK `tolerance` | finite `> 0.0` (default `1e-5` m) | `constraint.invalid_value` |
| IK `max_iterations` | `1..=1024` (default `64`) | `constraint.invalid_value` |
| `influence` | `0.0..=1.0` (default `1.0`) | `constraint.invalid_value` |
| `constraint.query` pagination | `limit` in `1..=1000` (default `100`) | `input.invalid` |

## Error and Warning Codes

| Code | Kind | Meaning |
|---|---|---|
| `anim.ik_unreachable` | warning | IK target is outside chain reach; chain straightened/folded toward target with remaining distance reported. |
| `constraint.chain_invalid` | error | IK `chain_length` is invalid, attached to an entity, or exceeds available bone ancestors. |
| `constraint.cycle` | error | Constraints form a circular dependency graph (revision unchanged). |
| `constraint.exists` | error | A constraint with this ID already exists. |
| `constraint.invalid_value` | error | A constraint parameter, influence, axis, or limit bound is invalid. |
| `constraint.not_found` | error | No constraint with this ID exists. |
| `constraint.target_not_found` | error | A constraint target or pole entity/bone does not exist. |

## Out of Scope for #161

- Full-body IK
- Spline IK
- Programmable control rigs
- Track-to / follow-path camera tracking constraints
