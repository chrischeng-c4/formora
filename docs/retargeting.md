# Animation Retargeting and Root Motion

Status: specified for version 0.4 (`#164`).

`formora-anim` and `formora-core` provide deterministic skeletal animation retargeting across rigs with different proportions, bone counts, and rest poses (including T-pose to A-pose), plus conversion between in-place animations and root-motion animations.
All algorithms are original MIT implementations using `f64`, `libm`, and ordered maps (`BTreeMap`/`BTreeSet`) with zero `unsafe` code and identical output across platforms.

## Storage and Canonical Conventions

- **Retarget maps**: stored in `Scene::retarget_maps` (`BTreeMap<String, RetargetMap>`), keyed by map ID. Omitted from `project.json` when empty so existing projects stay byte-identical.
- **Units & axes**: metres, right-handed, Z up, radians in files (degrees only in explicitly named fields), `f64` authoring precision.
- **Rest bone frame**: inherited from [rig.md](rig.md) (local `+Y` along `tail - head`). All retargeting and root-motion math evaluates in **world space** via `Rig::rest_world_matrices()` and `Rig::posed_world_matrices_f64()` so arbitrary rest orientations work without axis assumptions.
- **Required chains**: every retarget map must define non-empty `hips`, `left_leg`, and `right_leg` chains on both source and target rigs. Missing any required chain fails with `retarget.chain_missing` and leaves project revision unchanged.
- **Output actions**: `retarget.apply`, `anim.root_motion_extract`, and `anim.root_motion_remove` always create a new action and never mutate the source action. An existing target action ID fails with `anim.action_exists`.

## Auto-Mapping and Bone Overrides (`retarget.map_set`)

When `auto` is `true`, source bones are matched to target bones using normalized name matching and deterministic hierarchy order:

1. Lowercase ASCII and strip common prefixes (`mixamorig:`, `mixamorig_`, `bip01_`, `bip001_`, `def-`, `def_`, `mch-`, `mch_`, `org-`, `org_`, `armature_`, `rig_`, `bone_`, `jnt_`, `sk_`).
2. Split camelCase boundaries and normalize left/right side tokens (`.l`/`_l`/`-l`/`left_` -> `.l`; `.r`/`_r`/`-r`/`right_` -> `.r`).
3. Map canonical synonyms (e.g., `pelvis`/`hip` -> `hips`, `upleg`/`femur` -> `thigh`, `calf`/`lowerleg`/`tibia` -> `shin`, `ankle` -> `foot`, `upperarm`/`humerus` -> `upper_arm`, `lowerarm`/`elbow` -> `forearm`, `wrist` -> `hand`, `clavicle`/`collar` -> `shoulder`).
4. Apply explicit `bones` and `chains` overrides on top of automatic matches (supports manual mapping for quadruped or non-biped chains).
5. Unmatched source bones are returned sorted in `result.unmapped`.

## Retargeting Algorithm (`retarget.apply`)

1. **Rest-pose validation**: verify both source and target rigs compile with finite, orthonormal rest matrices, non-zero bone lengths (`> 1e-6` m), and positive finite leg lengths (`> 1e-6` m). Degenerate rigs fail with `retarget.rest_pose_invalid`.
2. **World-space rotation mapping (T-pose <-> A-pose)**:
   - For each bone pair `(s, t)`, compute the rest-direction swing alignment `Q_align = from_rotation_arc(y_rest_t, y_rest_s)`.
   - Compute source world rotation delta `Q_delta_s = R_pose_s * R_rest_s^-1`.
   - Target posed world rotation is `R_pose_t = Q_delta_s * Q_align * R_rest_t`.
   - For identical rigs or uniformly scaled rigs, `Q_align = I` and every joint rotation matches exactly (`< 1e-6` rad).
   - For A-pose vs T-pose rigs (e.g., arms lowered `45°`), the target bone world direction aligns with the source bone world direction (`< 0.1°`).
3. **Arc-length chain distribution**: when a mapped chain has different bone counts between source (`m`) and target (`n`), incremental world rotation deltas are distributed proportionally across normalized cumulative arc-length overlaps so total chain bend is preserved.
4. **Hip translation scaling**: compute leg-length ratio `k = L_target / L_source` from the average rest lengths of `left_leg` and `right_leg`. Target hip world position is `W_rest_t[hips].pos + (W_pose_s[hips].pos - W_rest_s[hips].pos) * k`.
5. **Foot IK tracking and `foot_lock`**:
   - Compute scaled desired foot target `W_rest_t[foot].pos + (W_pose_s[foot].pos - W_rest_s[foot].pos) * k`.
   - Use the `0.4-03` IK solver (`solve_two_bone_ik` for 2-bone legs, `solve_fabrik` for 3+) with the FK-retargeted knee as bend-plane hint. When FK error is already `<= 1e-9` m, rotations stay untouched.
   - When `foot_lock` is `true`, copy contact event intervals (`contact.L`, `contact.R`, etc.) from the source action and anchor each locked foot's world position at contact entry for the duration of the contact interval (keeping horizontal slide `< 0.005` m). If a locked anchor exceeds leg reach, shift the target hip minimally along the anchor direction to stay within reach.
6. **Local pose conversion**: walk target bones parent-before-child and write quaternion (`rotation/0..3`) and translation (`translation/0..2`) channels into the new action.

## Root Motion Extraction and Removal

Default axes are `xy,yaw` (`x` and `y` world horizontal translation plus `yaw` rotation around world `+Z`). World `z` remains on the hips bone unless explicitly included.

- **Root bone**: requires a bone named `root` on the rig; missing fails with `anim.root_missing`.
- **Hips bone**: locates `hips` (or normalized equivalent `pelvis`/`hip`).

### `anim.root_motion_extract`

- At each sampled timestamp, transfers the hips world translation delta from rest on enabled axes and swing-twist world-`Z` yaw delta onto `root`, while keeping all bone **world** transforms unchanged by recomputing local offsets on `hips` (and any other direct children of `root`).
- For looping actions (`loop_playback == true`), extracted translation channels on `root` use `Extrapolation::CycleOffset` so multi-cycle playback accumulates root travel accurately (e.g., `1.4 m` stride × `1.0 s` cycle for `3.0 s` moves `root` by `4.2 m`).

### `anim.root_motion_remove`

- `mode = in_place`: resets `root` translation on enabled axes (and world-`Z` yaw if `yaw` is enabled) back to rest, leaving `hips` local motion unchanged so the clip plays in place.
- `mode = merge_to_hips`: resets `root` back to rest on enabled axes (and `yaw`) while recomputing `hips` (and other direct children of `root`) local poses so all bone **world** positions and rotations match the original action (`< 1e-5` m round-trip error).

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `retarget.map_set` | edit | Create or replace a persistent source-to-target bone and chain retarget map (`auto` + explicit overrides). |
| `retarget.apply` | edit | Retarget an action through a saved map into a new action on the target rig (optional `--foot-lock`). |
| `anim.root_motion_extract` | edit | Extract hips horizontal translation and yaw onto the `root` bone into a new action. |
| `anim.root_motion_remove` | edit | Discard root motion (`in_place`) or merge it back onto hips (`merge_to_hips`) into a new action. |

## Limits

| Limit | Value | Error on Violation |
|---|---|---|
| Minimum bone rest length | `> 1e-6` m | `retarget.rest_pose_invalid` |
| Minimum leg chain length | `> 1e-6` m | `retarget.rest_pose_invalid` |
| Keyframes per output channel | `<= 100,000` (from [animation.md](animation.md)) | `anim.limit_exceeded` |
| Axes tokens | `x`, `y`, `z`, `xy`, `xz`, `yz`, `xyz`, `yaw` | `input.invalid` |

## Error Codes

| Code | Meaning |
|---|---|
| `anim.action_exists` | Target `--new-action` ID already exists. |
| `anim.action_not_found` | Source action ID does not exist. |
| `anim.root_missing` | Rig does not contain a `root` bone required for root motion operations. |
| `retarget.chain_missing` | Retarget map is missing a required chain (`hips`, `left_leg`, or `right_leg`). |
| `retarget.map_not_found` | Referenced retarget map ID does not exist. |
| `retarget.rest_pose_invalid` | Source or target rig has a degenerate, non-finite, or zero-length rest pose. |
| `rig.not_found` | Referenced rig ID does not exist. |
| `rig.bone_not_found` | Referenced bone does not exist on the rig. |

## Out of Scope for #164

- Facial retargeting
- Automatic mapping for quadruped or non-biped skeletons (manual chain mapping is supported)
- Finger contact preservation
- Video motion capture
