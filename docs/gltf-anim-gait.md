# glTF Skeleton/Animation Interchange & Gait Generation (`#165`, `0.4-07`)

Status: specified for version 0.4 (`#165`).

This document specifies the extensions to `formora-io` (`io.import`, `io.export`) for glTF 2.0 skins, morph targets, and animations, and the `anim.gait_generate` operation in `formora-anim` exposing `Rig` and `Gait` on the CLI.

## Units, Axes, and Similarity Transform

Formora uses metres, right-handed **Z up**, radians in files (`_degrees` for human-facing inputs), `f64` for authoring, and `libm` for cross-platform determinism. glTF 2.0 uses metres, right-handed **Y up**.

Let `C` be the exact right-handed (`det = +1`, `C^-1 = C^T`) rotation by `-90°` around `+X`:

- **Z-up -> Y-up (`C`)**: `(x, y, z) -> (x, z, -y)`
- **Y-up -> Z-up (`C^-1`)**: `(x, y, z) -> (x, -z, y)`
- **Quaternion**: `[qx, qy, qz, qw]` <-> `[qx, qz, -qy, qw]` (inverse `[qx, -qz, qy, qw]`)
- **Scale**: `[sx, sy, sz]` <-> `[sx, sz, sy]`
- **4x4 Matrix** (`inverseBindMatrices`, node matrices): similarity transform `M_gltf = C * M_z * C^-1` and `M_z = C^-1 * M_gltf * C`.
- **Morph deltas (`POSITION`)**: transformed with the same `C` / `C^-1` linear map and multiplied by `scale`.

## `io.import` (glTF 2.0 Skins, Morph Targets, Animations)

- **Skins (`skins`)**:
  - Validates `joints` indices and optional `inverseBindMatrices` (`MAT4` `FLOAT`).
  - Reads `JOINTS_0`/`WEIGHTS_0` and optional `JOINTS_1`/`WEIGHTS_1` (up to 8 influences per vertex).
  - Supports `UNSIGNED_BYTE`/`UNSIGNED_SHORT` joints and `FLOAT`/normalized `UNSIGNED_BYTE`/normalized `UNSIGNED_SHORT` weights.
  - Writes canonical `weight:<bone>` `Domain::Vertex` `AttributeType::F64` layers on the mesh asset, creates `RigData` in `scene.rigs`, and creates `SkinBinding` in `scene.skin_bindings` with converted inverse-bind matrices and `FORTOPO\0` topology digest.
- **Morph Targets (`meshes[*].primitives[*].targets`)**:
  - Imports `POSITION` deltas (converted to Z-up, scaled by `--scale`) as relative shape keys (`ShapeKeyDeltaHandle::from_data` in `scene.shape_keys`).
  - Names come from `mesh.extras.targetNames` when present, otherwise `morph_0`, `morph_1`, ...
  - Default weights come from `mesh.weights` when present.
- **Animations (`animations`)**:
  - Supports `LINEAR` (`Interpolation::Linear`), `STEP` (`Interpolation::Constant`), and `CUBICSPLINE` (`Interpolation::Bezier`, converting Hermite in/out tangents using `dt = h/3, dv = tangent * h/3`).
  - Maps joint node tracks to `/rigs/<rig>/bones/<bone>/{translation,rotation,scale}/<c>` (relative to bone rest local transform), morph `weights` tracks to `/shape_keys/<mesh>/keys/<key>/value`, and entity node tracks to `/entities/<id>/{translation,rotation,scale}/<c>`.
- **Untrusted Input Hardening**:
  - Default file size budget is **512 MiB** (`512 * 1024 * 1024` bytes), checked from metadata before reading/allocating (`io.limit_exceeded`).
  - Out-of-bounds accessors, bufferViews, buffers, joint indices, channel/sampler indices, malformed JSON/chunks, truncated GLB, and node hierarchy cycles return `io.invalid_file` (never panic, project unchanged).
  - External URIs leaving the source folder return `io.path_escape`.

## `io.export` (glTF 2.0 Skins, Morph Targets, Actions, Baking)

```sh
formora io export --project hero.formora --ids body --actions walk,run --format glb --output hero.glb [--bake-fps 30] [--overwrite true]
```

- Exports skins (`joints`, `inverseBindMatrices`, bone node hierarchy, `JOINTS_0`/`WEIGHTS_0`, and `JOINTS_1`/`WEIGHTS_1` when a vertex has > 4 influences).
- Vertex weights are sorted descending (tie-break ascending joint index), capped at 8, and normalized to sum to `1.0`.
- Exports morph targets (`targets`, `weights`, `extras.targetNames`).
- Exports requested `--actions` (or fails with `anim.action_not_found` if a named action is missing).
- Non-glTF drivers, constraints, or state machines (`anim_graphs`) affecting exported entities, rigs, or shape keys are baked at `--bake-fps` (default `30.0`, range `1..=240`) to `LINEAR` keyframes, emitting warning `io.baked`.
- All collections are iterated in deterministic sorted order (`BTreeMap`), `-0.0` is normalized to `+0.0`, and JSON/BIN chunks are padded to 4-byte boundaries so exporting twice produces byte-identical `.glb` output.

## `anim.gait_generate`

```sh
formora anim gait-generate --project hero.formora --rig hero --action walk \
  --stride 1.4 --duration 1.0 --stance 0.6 --lift 0.12 \
  --heel-pitch-degrees 15 --toe-pitch-degrees 25
```

Uses `formora_core::motion::Gait::sample` and the analytical 2-bone IK solver (`solve_two_bone_ik`) to produce a seamless cyclic biped locomotion action (`thigh.L/R`, `shin.L/R`, `foot.L/R`, plus `hips` pelvis height drop when needed for long strides) and foot contact event intervals (`contact.L`, `contact.R`).

- Invalid parameters (e.g. `--stance 1.0`, `--stance 0.0`, negative `--lift`, pitch outside `[0, 90]`, non-positive `--duration`, non-finite values) fail with `anim.gait_invalid`.
- Targets exceeding leg reach emit warning `anim.ik_unreachable`.
- Sample `t = duration` reuses phase `0.0` verbatim so joint rotations at `t = 0` and `t = duration` match identically (`< 1e-6 rad`).
- During stance intervals, the foot progresses linearly backward relative to the hips by `stride / duration`, matching constant forward body motion with horizontal ground slide `< 0.005 m`.

## Error and Warning Codes

| Code | Kind | Meaning |
|---|---|---|
| `anim.gait_invalid` | error | Gait generation parameter is invalid or out of range. |
| `anim.ik_unreachable` | warning | Foot target lies beyond leg reach; leg straightened toward target. |
| `io.baked` | warning | Non-glTF drivers, constraints, or state machines were baked to keyframes on export. |
| `io.invalid_file` | error | File is truncated, malformed, cyclic, or has out-of-bounds accessors/indices. |
| `io.limit_exceeded` | error | Input file exceeds the import size limit (default 512 MiB). |
| `io.path_escape` | error | External URI leaves the source directory. |
