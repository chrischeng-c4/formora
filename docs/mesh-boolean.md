# Mesh Boolean Operations

Formora provides exact, deterministic CSG boolean operations on closed, orientable manifold meshes (`mesh.boolean` and `mesh.self_union`), implemented in pure safe Rust under `crates/formora-mesh/src/boolean/`.

Positions are `f64` in metres, right-handed, Z up. Faces are counterclockwise when viewed from the outside.

## Operations

| Operation | Effect | CLI |
|---|---|---|
| `mesh.boolean` | `edit` | `formora mesh boolean --project P --mesh TARGET --tool TOOL --mode union\|difference\|intersect` |
| `mesh.self_union` | `edit` | `formora mesh self-union --project P --mesh MESH` |

### `mesh.boolean`

Inputs:
- `mesh`: target mesh asset ID. Must exist in `mesh_assets`.
- `tool`: tool mesh asset ID. Must exist in `mesh_assets`.
- `mode`: `"union"`, `"difference"`, or `"intersect"`.

Behavior:
- Operands are aligned using their scene entity world transforms. When an entity matches the mesh ID directly it is used; otherwise the first entity in sorted entity ID order referencing that mesh asset is used; if no entity references the mesh, the identity transform is used.
- A non-invertible target world transform fails with `mesh.invalid_value` at `/mesh`. If the relative tool-to-target transform has negative determinant (mirror), the transformed tool's face winding is reversed before the boolean.
- The resulting mesh replaces `mesh` in `mesh_assets`, expressed in the target object's local coordinate frame. `tool` is left unchanged. Saved mesh selections on `mesh` are pruned to remain valid.

### `mesh.self_union`

Inputs:
- `mesh`: mesh asset ID. Must exist in `mesh_assets`.

Behavior:
- Resolves self-intersections inside a single closed, orientable mesh by keeping the outer boundary of regions with positive winding number (`winding > 0`).
- Replaces `mesh` in `mesh_assets` and prunes saved selections.

### Result fields

Both operations return:
- `mesh`: target mesh asset ID (`tool` and `mode` are also included for `mesh.boolean`).
- `asset`: SHA-256 hex digest of the stored binary `FORMESH\0` mesh asset.
- `vertices`, `edges`, `faces`, `corners`: element counts of the result.
- `euler_characteristic`: `vertices - edges + faces`.
- `volume`: absolute enclosed signed volume in cubic metres (`0.0` for an empty result).
- `non_manifold_edges`: number of edges with more than two incident face sides.
- `non_manifold_vertices`: number of vertices with disconnected incident face fans.

## Validation, Limits, and Diagnostics

- **Closed & orientable inputs**: Every input edge must have exactly two incident face sides running in opposite directions. Boundary edges (1 incident side), non-manifold edges (more than 2 incident sides), or inconsistent winding cause the operation to fail with `mesh.boolean_not_closed`, listing offending edge IDs in the error message and `details.edges`, leaving the project revision unchanged.
- **Face limit**: Each input mesh may contain at most **500,000 faces**. Exceeding this limit fails upfront with `mesh.limit_exceeded` before triangulating or allocating boolean buffers.
- **Empty result**: When an operation produces zero faces (for example, identical overlapping cubes with `difference`, or disjoint cubes with `intersect`), it succeeds with `faces: 0`, `volume: 0.0`, and emits warning `mesh.boolean_empty`.
- **Non-manifold contact**: When two closed shells in the output touch only along a single edge or vertex, the result is returned and emits warning `mesh.non_manifold`.

## Exactness and Determinism

- Coplanar, collinear, co-edge, and tangent configurations are handled using exact adaptive floating-point expansion predicates (`orient2d`, `orient3d`) combined with exact arbitrary-precision rational arithmetic for intersection vertices, plane-grouped planar straight-line graph (PSLG) subdivision, hole bridging, ear-clipping triangulation, and symbolically perturbed (SoS) `+X` ray winding classification.
- No unsafe code is used (`unsafe_code = "forbid"`).
- All maps and sets use deterministic ordering (`BTreeMap`, `BTreeSet`), vertices and faces are canonically sorted before emission, and no randomness or thread-dependent ordering is used. Running the same input repeatedly produces a bit-identical SHA-256 asset hash.
- After exact arrangement classification, output vertices separated by at most `max_coord.max(1.0) * 1e-12` m (absorbing `f64` ULP roundoff from chained booleans and world-transform matrix multiplies) are deterministically welded, collapsing sliver triangles and cancelling opposite-winding duplicate triples before compacting unused vertices.

## Attribute Interpolation

- Face attributes (`material_slot`, `smooth`, and compatible face layers shared by the operands) are copied from the winning source face. For coplanar faces present in both operands, the target mesh (`mesh`) takes precedence.
- Corner attributes (`uv`, `uv:*`, `color`, `normal`, and compatible float/vector corner layers) are interpolated from the source triangle corners using barycentric coordinates. Discrete corner attributes (`bool`, `i64`, `string`) are copied from the corner with the largest barycentric weight (breaking ties by smallest corner ID).
- Interpolated `normal` corner attributes are renormalized when nonzero and negated when the emitted sub-triangle flips orientation relative to its source face.

## Errors and Warnings

| Code | Kind | Meaning |
|---|---|---|
| `mesh.boolean_not_closed` | error | An input mesh is open, has a non-manifold edge, or has inconsistent winding. Lists offending edges. |
| `mesh.limit_exceeded` | error | An input mesh exceeds 500,000 faces or output exceeds mesh limits. |
| `mesh.not_found` | error | Target or tool mesh asset does not exist. |
| `mesh.invalid_value` | error | An operand transform is singular or non-finite. |
| `mesh.boolean_empty` | warning | The boolean result contains zero faces. |
| `mesh.non_manifold` | warning | The boolean result touches along a non-manifold edge or vertex. |

## Scope Exclusions

- Booleans on open surfaces are not supported.
- Multi-operand booleans in a single call are not supported (chain calls with `batch.run`).
- Analytic curved-surface booleans are not supported; inputs are triangulated before evaluation.
