# Rigging, Skinning and Automatic Weights

Status: specified for version 0.4 (`#160`).

`formora-anim` and `formora-core` provide deterministic skeletal rigs, forward-kinematic posing, linear blend skinning (LBS), dual quaternion skinning (DQS, Kavan et al. 2007/2008), and automatic heat-diffusion vertex weighting (Baran & Popović 2007).
All algorithms are original MIT implementations derived from public papers and run strictly deterministically on CPU using `f64`, `libm`, and ordered maps (`BTreeMap`/`BTreeSet`) with no thread-order dependence.

## Storage and Canonical Reuse

- **Single hierarchy solver**: `LocalPose`, `Rig`, `Gait`, and `FootSample` live in `formora_core::motion` and are re-exported unchanged from `formora::runtime::motion`. `Rig` is extended with `f64` authoring helpers (topological sort, parent-cycle detection, `DMat4` rest/world/inverse-bind palettes, and dual-quaternion palettes).
- **Single weight storage**: Vertex weights are `#145`'s canonical `weight:<bone>` `Domain::Vertex` `AttributeType::F64` layers on the mesh asset (`formora_core::mesh::topology`). No duplicate copy of weights is stored on `Scene` or `SkinBinding`.
- **Scene maps**:
  - `Scene::rigs` (`BTreeMap<String, RigData>`) stores authored bones and current local FK poses. Omitted from `project.json` when empty.
  - `Scene::skin_bindings` (`BTreeMap<String, SkinBinding>`) keyed by mesh asset ID stores `rig`, `method` (`linear` or `dual_quaternion`), `topology_sha256` (`FORTOPO\0`), `vertex_count`, and per-bone `inverse_bind` matrices (`[[f64; 4]; 4]` column-major). Omitted from `project.json` when empty.
  - `Scene::previous_time_seconds` (`Option<f64>`) optionally specifies the previous sample time for motion vectors. Omitted from `project.json` when unset.
- **Identifiers**:
  - Rig IDs use standard scene IDs (`1..=128` ASCII bytes of `A-Z a-z 0-9 _ -`).
  - Bone names (and matching `weight:<bone>` vertex group names) allow `.` in addition to `A-Z a-z 0-9 _ -` (excluding `"."` and `".."`), so side suffixes such as `thigh.L`, `shin.L`, `foot.L`, `toe.L`, `thigh.R`, `shin.R`, `foot.R`, and `toe.R` work identically across rigs, vertex groups, animation pointers, and mirroring.

## Units, Axes and Rest Bone Frame

Coordinates are metres, right-handed, Z up. Angles stored in files are radians; input operations also accept explicit `_degrees` fields (`roll_degrees`, `rotation_euler_degrees`).

For a bone with `head`, `tail`, and `roll`:

1. `v = tail - head`, `L = |v|`. If `!L.is_finite() || L <= 1e-9`, reject with `rig.bone_zero_length`.
2. Local `+Y` points along the bone: `y = v / L`.
3. Choose a deterministic reference vector `hint`:
   - If `|y.y| < 0.999`, `hint = (0, -1, 0)`
   - Else `hint = (0, 0, 1)`
4. Orthonormal unrolled basis (`x0 × y = z0`):
   - `x0 = normalize(y × hint)`
   - `z0 = normalize(x0 × y)`
5. Apply `roll` (radians) around `+Y`:
   - `x = cos(roll) * x0 + sin(roll) * z0`
   - `z = -sin(roll) * x0 + cos(roll) * z0`
6. Rest world matrix `W_rest[b] = [x, y, z, head]` (column-major homogeneous `DMat4`).
7. Inverse bind matrix `B_inv[b] = W_rest[b].inverse()`.
8. Rest local matrix: `L_rest[b] = W_rest[b]` for roots, else `W_rest[parent].inverse() * W_rest[b]`.

## Forward Kinematics and Animation Targets

Each bone pose holds `translation: [f64; 3]`, `rotation: [f64; 4]` (unit quaternion `x, y, z, w`), and `scale: [f64; 3]`.
Its local delta matrix is `L_pose[b] = T(translation) * R(rotation) * S(scale)`.
In topological parent-before-child order:

```text
W_pose[b] = W_pose[parent] * (L_rest[b] * L_pose[b])   (parent optional)
M[b]      = W_pose[b] * B_inv[b]
```

At rest pose (`translation = [0, 0, 0]`, `rotation = [0, 0, 0, 1]`, `scale = [1, 1, 1]`), `M[b] = I`.

Animation actions and drivers (`#159`) can target bone local pose channels:

- `/rigs/<rig>/bones/<bone>/translation/<0..2>` (metres)
- `/rigs/<rig>/bones/<bone>/rotation/<0..3>` (quaternion `x, y, z, w`)
- `/rigs/<rig>/bones/<bone>/rotation_euler_degrees/<0..2>` (fixed XYZ Euler degrees)
- `/rigs/<rig>/bones/<bone>/scale/<0..2>` (scale factor)

Mixing quaternion and Euler rotation channels on the same bone in the same action fails with `anim.rotation_mode_conflict`.

## Skinning Methods

Vertices entering `Stage::Skinning` come from `Stage::ShapeKey`, so shape-key displacements are transformed by skinning.
Unbound vertices (sum of positive bone weights `== 0.0`) remain unchanged.

### Linear Blend Skinning (`linear`, default)

For each vertex position `p`:

```text
p' = sum_b w_b * (M[b] * p)
```

### Dual Quaternion Skinning (`dual_quaternion`, Kavan et al. 2007/2008)

If any bone has non-uniform scale (`max(|sx - sy|, |sy - sz|, |sx - sz|) > 1e-6`), skinning fails with `rig.scale_unsupported`.

For each bone rigid transform `(q_r, t)` (with optional uniform scale `s`):

- Dual quaternion `dq = (real, dual)` where `real = q_r` and `dual = 0.5 * (t.x, t.y, t.z, 0) * real`.
- For each vertex, pick the highest-weight positive bone (tie-break ascending bone name) as hemisphere reference `q_ref`. Any bone with `dot(q_ref, real_b) < 0` negates both `real_b` and `dual_b`.
- Blend: `b_real = sum_b w_b * real_b`, `b_dual = sum_b w_b * dual_b`, `s_blend = sum_b w_b * s_b`.
- Normalize: `q = b_real / |b_real|`, `d = b_dual / |b_real|`, and enforce orthogonality `d = d - dot(q, d) * q`.
- Recover translation: `t_blend = 2 * (d * conjugate(q)).xyz`.
- Deform: `p' = rotate(q, p * s_blend) + t_blend`.

### Previous-time Positions

`formora-anim` registers `Evaluator { stage: Stage::Skinning, name: "skinning", .. }`.
When `Scene::previous_time_seconds` is unset, `EvaluatedMesh::previous_positions` equals the current deformed positions.
When set, `Stage::Skinning` evaluates bone poses at `previous_time_seconds` too and writes those deformed positions into `previous_positions`.

## Automatic Weights (Baran & Popović 2007 Heat Diffusion)

`rig.weights_auto` computes vertex weights independently per connected component of the mesh (edge connectivity):

1. Build symmetric positive semi-definite cotangent Laplacian `L` from component triangles, clamping negative cotangents to `[0.0, 1e6]` so `L` is an M-matrix.
2. For each vertex `i` and bone segment `[head_b, tail_b]`, compute closest point distance `d(i, b)`. Check segment visibility against all component triangles not incident to vertex `i` (Möller–Trumbore, `t ∈ (1e-6, 1 - 1e-6)`).
3. If the component has at least one visible bone:
   - For each vertex with visible bones, let `d_min(i)` be the minimum visible distance. Set `p_b(i) = 1 / m(i)` equally across all visible bones achieving `d_min(i)` within `1e-9` (exact symmetric tie-breaking) and `H_ii = A_i / (d_min(i)^2 + 1e-6)`.
   - For vertices without a visible bone in that component, `H_ii = 0` and `p_b(i) = 0`.
   - For each bone with nonzero prior `p_b`, solve `(L + H) w_b = H p_b` with deterministic `f64` Jacobi-preconditioned Conjugate Gradient (tolerance `1e-10`, fixed maximum `2000` iterations).
4. If a connected component has zero visible bones:
   - Emit warning `rig.weights_fallback`.
   - Fall back to smooth inverse-distance weights `w_b(i) = 1 / (d(i, b)^2 + 1e-6)^2`.
5. For each vertex, clamp weights to `>= 0.0`, keep top `max_influences` (default `4`, range `1..=8`, tie-break ascending bone name), normalize positive sums to `1.0`, and normalize `-0.0` to `+0.0`. Isolated vertices with all zero weights fall back to the nearest bone with weight `1.0`.
6. Write canonical `weight:<bone>` layers back onto the mesh asset (only creating layers for bones with nonzero weight). Updated mesh bytes are staged via `cx.add_asset(...)`.

## Biped Template (`rig.template --kind biped`)

Generates a symmetric Z-up humanoid standing on `z = 0.0` scaled to `height` (default `1.8` m):

- 22 bones (all lengths `>= 0.02` m at `height = 1.8` m): `root`, `hips`, `spine`, `chest`, `neck`, `head`, `shoulder.L`/`.R`, `upper_arm.L`/`.R`, `forearm.L`/`.R`, `hand.L`/`.R`, `thigh.L`/`.R`, `shin.L`/`.R`, `foot.L`/`.R`, `toe.L`/`.R`.
- Closed, connected, manifold humanoid `Mesh` asset `<mesh>` enclosing the skeleton, plus scene entity `<mesh>` referencing `Geometry::Asset { id: mesh }`.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `rig.create` | edit | Create an empty rig |
| `rig.bone_set` | edit | Add or update a bone (`parent`, `head`, `tail`, `roll` / `roll_degrees`) |
| `rig.bone_remove` | edit | Remove a bone and reparent its direct children to the removed bone's parent |
| `rig.template` | edit | Generate a symmetric `biped` skeleton, humanoid mesh asset, and scene entity |
| `rig.bind` | edit | Bind a mesh asset to a rig with inverse-bind matrices and `FORTOPO\0` fingerprint |
| `rig.weights_auto` | edit | Compute Baran & Popović (2007) heat-diffusion vertex weights into `weight:<bone>` layers |
| `rig.weights_edit` | edit | Smooth weights across adjacency or mirror `.L`/`.R` weights across an axis |
| `rig.pose_set` | edit | Set local FK pose overrides (`translation`, `rotation` / `rotation_euler_degrees`, `scale`) or `reset` |
| `rig.query` | query | Query bones, world matrices, weights, deformed vertices, and/or bounds |
| `rig.validate` | query | Check unbound vertices, weight sums, zero-length bones, cycles, and stale bindings (exit code 2 on failure) |

## Limits

| Limit | Value | Error on Violation |
|---|---|---|
| Bones per rig | `1024` | `rig.limit_exceeded` |
| Vertices on bound mesh | `1,000,000` | `rig.limit_exceeded` |
| `max_influences` | `1..=8` (default `4`) | `rig.invalid_value` |
| `rig.weights_edit` smooth `iterations` | `0..=100` (default `1`) | `rig.invalid_value` |
| Active weight layers per mesh | `64` (inherited from `docs/mesh.md`) | `mesh.limit_exceeded` |
| Minimum bone length | `> 1e-9` m | `rig.bone_zero_length` |

## Error and Warning Codes

| Code | Kind | Meaning |
|---|---|---|
| `rig.binding_stale` | error | Mesh topology changed after `rig.bind`; re-bind the mesh. |
| `rig.bone_not_found` | error | No bone with this name exists on the rig. |
| `rig.bone_zero_length` | error | Bone head and tail coincide (length `<= 1e-9` m) or are non-finite. |
| `rig.exists` | error | A rig with this ID already exists. |
| `rig.invalid_value` | error | A rig parameter, weight edit option, or bone pose value is invalid. |
| `rig.limit_exceeded` | error | Rig bone count (`> 1024`) or mesh vertex count (`> 1,000,000`) exceeded limit. |
| `rig.not_found` | error | No rig with this ID exists. |
| `rig.parent_cycle` | error | Bone parent relationship forms a cycle. |
| `rig.scale_unsupported` | error | Dual quaternion skinning encountered non-uniform bone scale. |
| `rig.weights_fallback` | warning | A connected mesh component had no visible bones and fell back to smooth distance weights. |
