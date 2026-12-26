# Mesh Modeling

Formora provides eight hard-surface mesh modeling operations in `formora_mesh::modeling` for building and editing manifold polygon meshes through the CLI and MCP. All positions and distances are `f64` in metres, right-handed, Z up. Faces are counterclockwise when seen from the front.

All trigonometric and power calculations use `libm` so results are deterministic across platforms. Ordering never depends on hash maps or threads.

## Operations

| Operation | CLI | Purpose |
|---|---|---|
| `mesh.extrude` | `formora mesh extrude` | Extrude selected faces, edges, or vertices |
| `mesh.inset` | `formora mesh inset` | Inset selected faces inward with optional depth |
| `mesh.bevel` | `formora mesh bevel` | Bevel selected edges or vertices with segments and profile |
| `mesh.loop_cut` | `formora mesh loop-cut` | Insert parallel edge loops along a quad edge ring |
| `mesh.subdivide` | `formora mesh subdivide` | Planar subdivision preserving shape and volume |
| `mesh.knife` | `formora mesh knife` | Cut faces by a plane or projected 3D polyline |
| `mesh.bridge` | `formora mesh bridge` | Connect two closed edge loops with a strip of quads |
| `mesh.fill` | `formora mesh fill` | Cap a closed simple boundary edge loop with an n-gon or triangles |

All eight operations are `edit` operations that update the mesh asset in place, prune stale element IDs from `scene.mesh_selections[mesh]`, and return:

- `mesh`: Mesh asset ID.
- `asset`: New binary mesh asset SHA-256 digest.
- `vertices`, `edges`, `faces`, `corners`: Updated element counts.
- `euler_characteristic`: `vertices - edges + faces`.
- `created`: `{ "vertices": [...], "edges": [...], "faces": [...] }` listing newly created element IDs in creation order.

## Selectors

Operations that accept `select` (and `loop_a` / `loop_b` on `mesh.bridge`) accept any of:

1. `"all"` shorthand to select all elements of the operation's default domain.
2. A saved selection name on the mesh (from `mesh.select`).
3. An explicit array of element ID strings (for example `["e0", "e1"]`).
4. An inline `{ "domain": "vertex" | "edge" | "face", "where": <condition> }` selector (see [Selection](selection.md)).
5. A bare condition JSON object (for example `{"all": []}`), interpreted on the operation's default domain.

An empty selection fails with `mesh.invalid_parameter`, leaving the asset unchanged.

## Attribute Interpolation

All operations preserve attribute layers using the rules in [Mesh](mesh.md#layers):

- Edits implemented via `Mesh::split_edge` and `Mesh::split_face` inherit native interpolation (linear weighted mean for float/vec layers, smallest source ID for `bool`, `i64`, and `string`).
- Newly constructed vertices, edges, faces, and corners call `Mesh::blend` from their source elements.

## `mesh.extrude`

- `mesh`: Mesh asset ID (required).
- `select`: Faces, edges, or vertices to extrude (default domain: `face`).
- `distance`: Signed finite offset in metres along the extrusion direction (required when `direction` is omitted; defaults to the length of `direction` if supplied alone, or scales unit `direction`).
- `direction`: Optional finite non-zero `[x, y, z]` vector overriding the automatic normal.
- `mode`: `"region"` (default), `"individual"`, or `"along_normals"`.

Semantics:

- **Face extrusion** (`region`): boundary edges of the selected region produce side quads connecting original vertices to new vertices; interior vertices move directly. Non-manifold edges inside the selection or inconsistent winding fail with `mesh.non_manifold`. A unit cube's top face extruded by `0.5` yields `V=12, E=20, F=10` and volume `1.5`.
- **Face extrusion** (`individual`): each selected face is extruded independently along its own face normal (or `direction`) with no shared new vertices between adjacent selected faces.
- **Face extrusion** (`along_normals`): like `region`, but each displaced vertex moves along the normalized average normal of its incident selected faces.
- **Edge extrusion**: each selected edge produces one quad face connecting its endpoints to two new vertices displaced along the average incident face normal (or `[0, 0, 1]` for wire edges).
- **Vertex extrusion**: each selected vertex produces one new edge to a new vertex displaced along the average incident face normal (or `[0, 0, 1]` for loose vertices).

## `mesh.inset`

- `mesh`: Mesh asset ID (required).
- `select`: Faces to inset (default domain: `face`).
- `thickness`: Finite inset distance in metres (`>= 0`, required).
- `depth`: Optional finite displacement along the face normal in metres (default `0.0`; positive moves outward).
- `individual`: Boolean (default `false`). When `true`, each selected face is inset independently.

Semantics:

- Computes uniform-width straight-skeleton miter offsets in each face plane so every border strip has perpendicular width `thickness`.
- A unit square (`1 × 1`, area `1.0`) inset by `0.1` produces an inner quad of area `0.64` and four border quads summing to `0.36` (total area `1.0`).
- Rejects non-manifold edges inside the selection with `mesh.non_manifold`.
- If `thickness` collapses or inverts an inset face, fails with `mesh.invalid_edit` without changing the mesh.

## `mesh.bevel`

- `mesh`: Mesh asset ID (required).
- `select`: Edges or vertices to bevel (default domain: `edge`).
- `width`: Finite positive offset distance in metres along adjacent faces (`> 0`, required).
- `segments`: Integer in `1..=32` (default `1`).
- `profile`: Finite number in `0.0..=1.0` (default `0.5`; circular arc). Values below `0.5` flatten toward a chamfer/concave curve; values above `0.5` tighten toward the original sharp corner.
- `clamp`: Boolean (default `false`).

Semantics:

- For edge bevel, `width` is the offset along each adjacent face perpendicular to the beveled edge.
- For vertex bevel, only `segments: 1` is supported; passing `segments > 1` with a vertex selection fails with `mesh.invalid_parameter`.
- Corner attributes (such as `uv`, colors, and normals) are preserved and interpolated onto all resulting faces, strips, and corner patches.
- Unit cube with all 12 edges beveled (`width: 0.1, segments: 1`) produces `V=24, E=48, F=26` and exact volume `1 - 6w^2 + (16/3)w^3 = 0.9453333333333333` (within `1e-9` of `0.945333333`).
- For `segments > 1`, intermediate profile vertices follow a deterministic quadratic rational Bézier arc controlled by `profile`, matching corner boundary patches cleanly with zero gaps.
- Overlap detection computes the maximum safe width across all edges and corners affected by the bevel. If `width >= max_safe_width - 1e-12`:
  - When `clamp` is `false` (default), fails with `mesh.bevel_overlap` without mutating the asset (SHA-256 unchanged).
  - When `clamp` is `true`, clamps the effective width just below `max_safe_width`, completes the bevel, and emits a `mesh.bevel_overlap` warning.
- Unsupported non-manifold edges or vertices touching the selection fail with `mesh.non_manifold`.
- Not in scope: custom arbitrary profile curves and miter styles.

## `mesh.loop_cut`

- `mesh`: Mesh asset ID (required).
- `edge`: Starting edge ID on the quad mesh (required).
- `cuts`: Integer in `1..=1000` (default `1`).
- `slide`: Finite shift factor in `[-1.0, 1.0]` (default `0.0`).

Semantics:

- Walks the edge ring starting at `edge` across 4-corner quad faces in both directions.
- Stops cleanly at any non-quad face, boundary edge, non-manifold edge, or when returning to `edge`.
- Rejects a non-manifold starting edge or a Möbius-like flipped closed ring with `mesh.non_manifold`.
- Uses `Mesh::split_edge` and `Mesh::split_face` so adjacent face/edge IDs stay stable and attributes interpolate natively.
- A cube edge ring with `cuts: 1` yields `V=12, E=20, F=10`.

## `mesh.subdivide`

- `mesh`: Mesh asset ID (required).
- `select`: Faces to subdivide (default domain: `face`).
- `cuts`: Integer in `1..=16` (default `1`).

Semantics:

- Performs planar subdivision without smoothing so flat faces remain planar and closed volume is preserved exactly.
- Subdividing a cube (`select: "all", cuts: 1`) yields `V=26, E=48, F=24` and volume `1.0`.
- Checks element limits (`MAX_VERTICES`, `MAX_EDGES`, `MAX_FACES`, `MAX_CORNERS`, `MAX_FACE_CORNERS`) before allocating.
- Splits shared boundary edges on neighboring unselected faces so the mesh remains watertight with no T-junctions.

## `mesh.knife`

- `mesh`: Mesh asset ID (required).
- `plane`: Optional `{ "point": [x, y, z], "normal": [x, y, z] }` cutting plane.
- `polyline`: Optional `{ "points": [[x, y, z], ...], "direction": [x, y, z] }` 3D polyline with explicit projection direction (never depends on a camera). At least 2 finite points; `direction` must be finite and non-zero.
- `select`: Optional face selector (defaults to all faces).

Exactly one of `plane` or `polyline` must be specified.

Semantics:

- **Plane mode**: splits every edge of selected faces strictly crossing the plane (`|distance| > 1e-12`), then splits faces between crossing corners using `Mesh::split_face`. Cutting a centered unit cube with plane `{ point: [0, 0, 0], normal: [1, 0, 0] }` yields `V=12, F=10` with all new vertices satisfying `|x| < 1e-12`.
- **Polyline mode**: projects each consecutive segment along `direction` into a bounded cutting ribbon plane, splits crossing edges and faces whose intersection lies inside the segment span, and interpolates attributes along every split.

## `mesh.bridge`

- `mesh`: Mesh asset ID (required).
- `loop_a`: First closed simple edge loop selector (default domain: `edge`).
- `loop_b`: Second closed simple edge loop selector (default domain: `edge`).
- `twist`: Integer rotational shift applied when pairing vertices (default `0`).

Semantics:

- Both inputs must resolve to single closed simple loops; otherwise fails with `mesh.not_a_loop`.
- Overlapping loops sharing any vertex or edge fail with `mesh.invalid_edit`.
- Different edge counts fail with `mesh.loop_mismatch`, naming both counts.
- Automatically aligns loop directions (respecting boundary face windings when present) and picks the cyclic starting alignment minimizing total squared distance between paired vertices before applying `twist`.
- Two aligned 16-edge circles produce 16 quad faces.

## `mesh.fill`

- `mesh`: Mesh asset ID (required).
- `select`: Edges forming the boundary loop (default domain: `edge`).
- `mode`: `"ngon"` (default) or `"triangles"`.

Semantics:

- Selected edges must form a single simple closed loop; empty, open, branching, or disconnected inputs fail with `mesh.not_a_loop`.
- Respects consistent incident boundary winding so the cap normal matches the surrounding surface.
- `ngon` inserts one face (fails with `mesh.limit_exceeded` if the loop has more than 1024 edges).
- `triangles` ear-clips the loop into `n - 2` triangles with no added vertices.
- Not in scope: grid fill.

## Errors and Warnings

| Code | Kind | Meaning |
|---|---|---|
| `mesh.bevel_overlap` | Error (exit 1) / Warning (`clamp: true`) | Bevel width causes adjacent bevels or faces to overlap or self-intersect |
| `mesh.loop_mismatch` | Error (exit 1) | The two edge loops have different edge counts or cannot be bridged |
| `mesh.not_a_loop` | Error (exit 1) | The selected edges do not form a closed simple boundary loop |
| `mesh.non_manifold` | Error (exit 1) | Unsupported non-manifold edges, vertices, or inconsistent winding in the selection |
| `mesh.invalid_parameter` | Error (exit 1) | Invalid numeric parameter, missing plane/polyline, empty selection, or out-of-range value |
| `mesh.invalid_edit` | Error (exit 1) | Edit cannot be applied cleanly (for example collapsing inset or overlapping bridge loops) |
| `mesh.limit_exceeded` | Error (exit 1) | Result would exceed mesh element or face-corner limits |
