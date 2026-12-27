# Mesh Cleanup, Symmetry and Normals

Formora provides seven deterministic editing operations to clean up topology, separate or join meshes, symmetrize geometry, and control shading normals.

All positions are `f64` in metres, right-handed, Z up. Angles are in degrees (`_degrees`) in `[0, 180]`. All geometric math uses `libm` (`sqrt`, `acos`) and deterministic `BTreeMap`/`BTreeSet` ordering so results are identical across platforms.

## Operations

| Operation | CLI | Purpose |
|---|---|---|
| `mesh.merge` | `formora mesh merge` | Merge vertices by distance or to a single target position |
| `mesh.dissolve` | `formora mesh dissolve` | Dissolve vertices, edges, faces, or flat edges by angle while preserving surface |
| `mesh.delete` | `formora mesh delete` | Delete vertices, edges, faces, or only faces |
| `mesh.split` | `formora mesh split` | Rip edges or separate selected faces into a new mesh |
| `mesh.symmetrize` | `formora mesh symmetrize` | Replace one side of the mesh across `x = 0`, `y = 0`, or `z = 0` with the mirror of the other |
| `mesh.normals` | `formora mesh normals` | Recalculate outside/inside winding, flip faces, and compute angle-weighted smooth/sharp corner normals |
| `mesh.join` | `formora mesh join` | Join multiple meshes into one while preserving all vertices, faces, and attribute layers |

## `mesh.merge`

- `mesh`: Mesh asset ID (required).
- `select`: Optional [`SelectorInput`](selection.md#reusable---select-selectorinput) on the `vertex` domain. When omitted, all vertices are selected.
- `by_distance`: Optional distance threshold in metres (default `0.0001`, finite and `>= 0`). Used when `target` is omitted.
- `target`: Optional target mode: `center`, `first`, `last`, or `point`. When set, all selected vertices merge into one vertex.
- `point`: `[x, y, z]` coordinates in metres (required when `target == "point"`, finite).

Clustering by distance uses deterministic ID/creation-order union-find: clusters are keyed by their smallest creation index and merged in ID order.

Returns `{ mesh, asset, merged_vertices, removed_vertices, vertices, edges, faces, corners, euler_characteristic }`.

## `mesh.dissolve`

- `mesh`: Mesh asset ID (required).
- `select`: Optional [`SelectorInput`](selection.md#reusable---select-selectorinput) on `vertex`, `edge`, or `face`. When omitted with `angle_degrees`, all faces/edges are considered.
- `angle_degrees`: Optional dihedral/edge angle threshold in degrees (`0..=180`). Triggers limited dissolve: dissolves interior manifold edges whose dihedral angle is `<= angle_degrees + 1e-12`, removes orphaned interior vertices, and dissolves collinear valence-2 boundary vertices whose turning angle is `<= angle_degrees + 1e-12`.

If dissolving would create an invalid face or a face with a hole (for example two faces sharing disconnected edge runs or a patch whose interior loop cannot be represented as a single simple face), the operation fails with `mesh.dissolve_invalid` and leaves the mesh unchanged.

Returns `{ mesh, asset, dissolved_edges, dissolved_vertices, dissolved_faces, vertices, edges, faces, corners, euler_characteristic }`.

## `mesh.delete`

- `mesh`: Mesh asset ID (required).
- `select`: Required [`SelectorInput`](selection.md#reusable---select-selectorinput).
- `mode`: `verts`, `edges`, `faces`, or `only_faces` (required).

Rules:
- `verts`: removes selected vertices, incident edges, and incident faces.
- `edges`: removes selected edges, incident faces, and any vertices left loose.
- `faces`: removes selected faces, edges left with zero faces, and vertices left loose.
- `only_faces`: removes only the selected faces, keeping all edges and vertices.

Returns `{ mesh, asset, removed_vertices, removed_edges, removed_faces, vertices, edges, faces, corners, euler_characteristic }`.

## `mesh.split`

- `mesh`: Mesh asset ID (required).
- `select`: Required [`SelectorInput`](selection.md#reusable---select-selectorinput) on `edge` or `face`.
- `to_mesh`: Optional destination mesh asset ID (valid new ID). When set, `select` must be in the `face` domain; selected faces are moved into `to_mesh` (preserving all vertex, edge, face, and corner attribute layers) and removed from `mesh` along with unused elements.

When `to_mesh` is omitted:
- On `face` domain: detaches selected faces into a disconnected shell inside `mesh` by duplicating shared boundary vertices while preserving attribute layers.
- On `edge` domain: rips selected manifold edges apart by duplicating vertices along the selected edges so adjacent faces no longer share those edges.

## `mesh.symmetrize`

- `mesh`: Mesh asset ID (required).
- `axis`: `x`, `y`, or `z` (required).
- `keep`: `positive` or `negative` (required).
- `tolerance`: Optional seam weld tolerance in metres (default `0.0001`, finite and `>= 0`).

The symmetry plane is object-space `axis = 0`. Vertices within `|coord| <= tolerance` are snapped onto the plane (`0.0`). Faces straddling the plane are clipped against `axis = 0` with corner attribute interpolation. The kept half is mirrored across the plane with reversed face winding so outward orientation is preserved. Seam vertices on the plane are shared.

Returns `{ mesh, asset, welded_seam_vertices, clipped_faces, vertices, edges, faces, corners, euler_characteristic }`.

## `mesh.normals`

- `mesh`: Mesh asset ID (required).
- `mode`: `recalculate_outside`, `recalculate_inside`, `flip`, `smooth`, or `sharp` (required).
- `sharp_angle_degrees`: Optional sharp edge threshold in degrees (default `30.0`, finite in `0..=180`).

Behavior:
- `recalculate_outside` / `recalculate_inside`: checks orientability across every connected manifold component via BFS. If an edge forces conflicting orientation bits (for example on a Möbius strip), returns `mesh.not_orientable`. Orients each component so its signed volume is positive (`recalculate_outside`) or negative (`recalculate_inside`), then recomputes face-angle-weighted corner normals into the `normal` corner `vec3` layer.
- `flip`: reverses the corner loop of every face and negates existing corner normals.
- `smooth` / `sharp`: marks edges whose dihedral angle is `>= sharp_angle_degrees - 1e-12` in the `sharp` edge `bool` layer, updates the `smooth` face `bool` layer, and computes face-angle-weighted corner normals split across sharp edges into the `normal` corner `vec3` layer.

Returns `{ mesh, asset, flipped_faces, sharp_edges, signed_volume, vertices, edges, faces, corners, euler_characteristic }`.

## `mesh.join`

- `meshes`: Non-empty list of source mesh asset IDs to join (required).
- `into`: Destination mesh asset ID (required).
- `remove_sources`: Optional boolean (default `false`). When `true`, removes source mesh assets other than `into`.

Appends all vertices, edges, faces, and corners from each source mesh in order, preserving the union of all attribute layers (including corner UV and color layers). Conflicting layer domain or type across sources fails with `mesh.attribute_mismatch`.

Returns `{ mesh, asset, sources, vertices, edges, faces, corners, euler_characteristic, uv_count }`.

## Limits and Errors

| Code | Meaning |
|---|---|
| `mesh.not_found` | Source mesh asset does not exist |
| `mesh.already_exists` | Destination `to_mesh` already exists |
| `mesh.attribute_mismatch` | Joined meshes define the same layer name with different domain or type |
| `mesh.dissolve_invalid` | Dissolving would create an invalid face or a face with a hole |
| `mesh.invalid_edit` | Edit parameters or element combination is invalid for the operation |
| `mesh.invalid_parameter` | Numeric parameter is non-finite or out of range |
| `mesh.not_orientable` | Surface is non-orientable (for example a Möbius strip) during `recalculate_outside` / `recalculate_inside` |
| `mesh.selection_not_found` | Named selection does not exist on the target mesh |
| `mesh.invalid_selector` | Selector syntax or domain is invalid |
