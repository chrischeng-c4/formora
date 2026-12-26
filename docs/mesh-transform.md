# Mesh Transforms, Spaces, Pivots, Proportional Editing, and Snapping

Formora transforms scene objects and mesh elements deterministically in double precision (`f64`), using metres, right-handed axes, Z up, and `libm` trigonometric/root functions. Angles passed by users use `_degrees` fields.

All element orderings follow mesh creation order (`Mesh::vertices()`, `Mesh::edges()`, `Mesh::faces()`).

## Operations

| Operation | CLI | Purpose |
|---|---|---|
| `mesh.transform` | `formora mesh transform` | Translate, rotate, and scale selected mesh vertices in a chosen coordinate space and pivot, with optional proportional falloff |
| `scene.set_transform` | `formora scene set-transform` | Extended with optional `space`, `pivot`, and `pivot_point` fields while keeping full backward compatibility |
| `object.apply_transform` | `formora object apply-transform` | Bake selected entity transform channels into its mesh asset, flipping face winding on negative determinant |
| `object.set_origin` | `formora object set-origin` | Move an object's origin without changing world-space vertex positions |
| `mesh.snap` | `formora mesh snap` | Snap selected mesh vertices to a grid or to the nearest vertex, edge, or face of a target mesh |

## Transform Order

Transformations always apply in the fixed order: **scale**, then **rotate**, then **translate**.

For a vertex position $p$, pivot $c$, orthonormal space basis $B$ (columns are the three space axes in the mesh's local frame), scale $S$, rotation $R$, translation $T$, and proportional weight $w \in [0, 1]$:

$$p_{\text{local}} = B^T (p - c)$$
$$p_{\text{target}} = c + B \bigl(R (S \, p_{\text{local}}) + T\bigr)$$
$$p' = p + w (p_{\text{target}} - p)$$

## Coordinate Spaces (`space`)

| Value | Meaning |
|---|---|
| `world` | World axes (identity basis) |
| `local` | Orthonormalized axes of the entity's world transform. Fails with `transform.singular` if the transform matrix is singular (e.g., any scale component is `0`). |
| `parent` | Orthonormalized axes of the parent entity's world transform (identity when there is no parent). Fails with `transform.singular` if the parent matrix is singular. |
| `normal` | Orthonormal basis aligned with the average normal of the selected vertices/faces (`mesh.transform` only; rejected on `scene.set_transform`). |
| `{"x": [..], "y": [..], "z": [..]}` | Custom right-handed orthonormal basis. Vectors must be finite, unit length (within `1e-6`), mutually orthogonal (within `1e-6`), and right-handed (`det > 0`). |

## Pivot Modes (`pivot`)

| Value | Meaning |
|---|---|
| `origin` | Entity/mesh local origin `[0, 0, 0]` (for `mesh.transform`) or world origin `[0, 0, 0]` (for `scene.set_transform`) |
| `median` | Arithmetic mean of selected vertex positions (default for `mesh.transform`) |
| `bounds_center` | Center `(min + max) / 2` of the axis-aligned bounding box of selected vertices or entity geometry |
| `individual` | Scales/rotates each selected face around its own centroid (or each vertex around itself for vertex selections) (`mesh.transform` only) |
| `active` | First selected element's position or centroid in mesh creation order (`mesh.transform` only) |
| `point` | Explicit coordinates supplied via `pivot_point` |

## Proportional Editing (`proportional`)

Available on `mesh.transform`:

- `radius`: Falloff radius in metres (`> 0`, finite).
- `falloff`: Weight curve for distance $d$ to the nearest selected vertex (default `smooth`). For $d \ge r$, weight is `0`. For $0 \le d < r$, let $t = 1 - d / r$:
  - `constant`: $1$
  - `linear`: $t = 1 - d / r$
  - `smooth`: $3t^2 - 2t^3$
  - `sphere`: $\sqrt{1 - (d/r)^2}$
  - `root`: $\sqrt{t}$
  - `sharp`: $t^2$
- `connected`: Boolean (default `false`). When `false`, distance is Euclidean distance in mesh local space. When `true`, distance is geodesic edge-length shortest-path distance along mesh edges from the selected vertices (disconnected vertices receive weight `0`).

## Object Operations

### `scene.set_transform` extension

Existing fields (`id`, `translation`, `rotation`, `rotation_euler_degrees`, `scale`, `transform`, `relative`) retain their exact behavior when `space` and `pivot` are omitted.

When `space` or `pivot` is provided:
- `space` accepts `world`, `local`, `parent`, or a custom orthonormal basis (default `world` when `pivot` is set, otherwise `parent`).
- `pivot` accepts `origin`, `bounds_center`, or `point` (with `pivot_point`).
- `transform` cannot be combined with `space` or `pivot` (`input.invalid`).
- If the entity's transform (for `space: "local"`) or its parent's transform (for `space: "parent"` or converting back to parent-local space) is singular (e.g., any scale component is `0`), the operation fails with `transform.singular` and leaves the revision unchanged.

### `object.apply_transform`

- `entity`: Required entity ID referencing a mesh asset.
- `channels`: Subset of `["translation", "rotation", "scale"]` (default: all three).
- Bakes the selected local transform channels into the mesh asset vertex positions (in scale → rotate → translate order) and resets those channels on the entity to identity (`[0, 0, 0]`, `[0, 0, 0, 1]`, `[1, 1, 1]`).
- If the applied matrix has negative determinant (`det < 0`), face winding is reversed across all faces so outward normals and positive signed volume are preserved. Attribute layers on vertices, edges, faces, and corners are preserved.

### `object.set_origin`

- `entity`: Required entity ID referencing a mesh asset.
- `to`: Target origin mode: `bounds_center`, `median`, `world_origin`, or `point` (requires `point: [x, y, z]` in world space).
- Moves the entity's origin to the target world point and shifts mesh vertices in the opposite direction in local space so every vertex keeps its exact world-space position (within `1e-9` m).
- Fails with `transform.singular` if the entity or parent matrix is singular.

## Snapping (`mesh.snap`)

- `mesh`: Required mesh asset ID.
- `select`: Optional selector (`"all"`, saved selection name, or inline `{ domain, where }`). Defaults to all vertices.
- `to`: Target snap mode: `grid`, `vertex`, `edge`, or `face`.
- `target`: Target mesh asset ID or mesh entity ID (required for `vertex`, `edge`, `face`; forbidden for `grid`).
- `grid_size`: Grid spacing in metres for `to: "grid"` (default `0.1` m, finite and `> 0`).
- `max_distance`: Optional maximum snap distance in metres (`>= 0`, finite). Vertices whose nearest target is farther than `max_distance` remain unchanged, and a warning (`mesh.snap_out_of_range` or summary warning) is returned.
- Tie-breaking: when multiple target elements are equidistant, the element with the smallest ID (byte order) wins.
- After snapping, each snapped vertex lies within `1e-12` m of its target point (grid point, vertex, edge segment, or face triangle).

## Errors

| Code | Meaning |
|---|---|
| `transform.singular` | The transform matrix is singular (e.g., any scale component is `0`) and cannot be inverted. The project and revision are unchanged. |
| `input.invalid` | Invalid basis, missing `pivot_point`/`point`/`target`, invalid `grid_size`/`max_distance`/`radius`, or conflicting options. |
| `mesh.not_found` | The mesh (or target mesh) does not exist. |
| `entity.not_found` | The entity does not exist. |
| `mesh.selection_not_found` | The named selection does not exist on the mesh. |
| `mesh.selection_empty` | Warning emitted when a selector matches zero elements. |
