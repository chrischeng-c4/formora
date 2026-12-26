# Selection

Formora selects mesh elements (vertices, edges, faces) by declarative JSON conditions and persists reusable named selections per mesh asset in the scene document. There is no viewport box select or texture-color select.

All positions are `f64` in metres, right-handed, Z up. Angles are in degrees (`_degrees`) in `[0, 180]`. All geometric math uses `libm` (`acos`, `sqrt`) so results are deterministic across platforms.

Every selection result returns element IDs in **mesh creation order** (`Mesh::vertices()`, `Mesh::edges()`, `Mesh::faces()`). Ordering never depends on hash maps or threads.

## Operations

| Operation | CLI | Purpose |
|---|---|---|
| `mesh.select` | `formora mesh select` | Evaluate a condition on a mesh and optionally save it as a named selection |
| `mesh.selection_combine` | `formora mesh selection-combine` | Combine selections with `union`, `intersection`, `difference`, or `invert` |
| `mesh.selection_grow` | `formora mesh selection-grow` | Expand (`grow`), contract (`shrink`), or flood-fill (`linked`) a selection |

### `mesh.select`

- `mesh`: Mesh asset ID (required).
- `domain`: `vertex`, `edge`, or `face` (required).
- `where`: Selector condition JSON object (required).
- `save_as`: Optional selection name (`1..=128` of `A-Z a-z 0-9 _ -`). When omitted, the scene document is not modified.

Returns `{ mesh, domain, count, ids, saved_as }`.

### `mesh.selection_combine`

- `mesh`: Mesh asset ID (required).
- `a`: First selector input (`SelectorInput`: saved selection name string OR inline `{ "domain": ..., "where": ... }`).
- `b`: Second selector input. Required for `union`, `intersection`, and `difference`; forbidden for `invert`. Must share the same domain as `a`.
- `mode`: `union`, `intersection`, `difference`, or `invert` (required).
- `save_as`: Optional selection name.

Returns `{ mesh, domain, count, ids, saved_as }`.

### `mesh.selection_grow`

- `mesh`: Mesh asset ID (required).
- `selection`: Input selector (`SelectorInput`: saved selection name string OR inline `{ "domain": ..., "where": ... }`).
- `mode`: `grow` (default), `shrink`, or `linked`.
- `steps`: Signed integer in `-10000..=10000` (default `1`). Negative values shrink when `mode` is `grow`. Ignored for `linked`.
- `save_as`: Optional selection name.

Adjacency rules:

- `vertex`: two vertices are adjacent if joined by an edge.
- `edge`: two edges are adjacent if they share a vertex.
- `face`: two faces are adjacent if they share an edge.

For a set $S$ and neighborhood $N(x)$:

- One `grow` step produces $S \cup \{x : N(x) \cap S \neq \emptyset\}$.
- One `shrink` step produces $\{x \in S : N(x) \subseteq S\}$.
- `linked` runs breadth-first search across adjacency to collect all connected elements reachable from $S$.

Returns `{ mesh, domain, count, ids, saved_as }`.

## Reusable `--select` (`SelectorInput`)

Edit operations accept a `SelectorInput` that resolves through one shared function (`formora_mesh::selection::resolve_selector`):

1. A string naming a saved selection stored in `scene.mesh_selections[mesh][name]`. Returns `mesh.selection_not_found` if absent. Live element IDs are filtered and returned in mesh creation order.
2. An inline object `{ "domain": "vertex" | "edge" | "face", "where": { ... } }`.

## Combinators and Nesting Limit

Conditions are single-key JSON objects. Combining multiple predicates in one object without a combinator fails with `mesh.invalid_selector`.

| Combinator | Value | Semantics |
|---|---|---|
| `all` | Array of conditions | Logical AND (`true` for an empty array) |
| `any` | Array of conditions | Logical OR (`false` for an empty array) |
| `not` | Single condition | Logical NOT |

Maximum nesting depth is **8** (top-level condition is depth 1; each `all`, `any`, `not`, or `linked.seed` increments depth by 1). Depth `> 8` fails with `mesh.invalid_selector`.

## Predicates

Default geometric tolerance `epsilon` is **`1e-9` m**. All numbers must be finite.

| Predicate | Domains | Parameters & Behavior |
|---|---|---|
| `ids` | `vertex`, `edge`, `face` | Array of non-empty element ID strings. Matches live elements in creation order. |
| `index` | `vertex`, `edge`, `face` | `{ min?, max? }` (0-based creation-order index, inclusive; at least one bound, `min <= max`). |
| `normal` | `vertex`, `face` | `{ direction: [x,y,z], angle_degrees }` (non-zero direction, `0 <= angle_degrees <= 180`). Face normal is Newell's area-weighted normal; vertex normal is the normalized sum of incident face normals. Matches `angle <= angle_degrees + 1e-12`. Zero-length normals never match. |
| `box` | `vertex`, `edge`, `face` | `{ min: [x,y,z], max: [x,y,z], epsilon? }` (`min <= max`, `epsilon >= 0`, default `1e-9`). Inclusive bounds `[min - eps, max + eps]`; edges and faces match when all their vertices are inside. |
| `sphere` | `vertex`, `edge`, `face` | `{ center: [x,y,z], radius, epsilon? }` (`radius >= 0`, `epsilon >= 0`, default `1e-9`). Distance `<= radius + eps`; edges and faces match when all their vertices are inside. |
| `halfspace` | `vertex`, `edge`, `face` | `{ point?: [x,y,z], normal: [x,y,z], epsilon? }` (`point` defaults to `[0,0,0]`, non-zero normal, `epsilon >= 0`, default `1e-9`). Matches `dot(p - point, unit_normal) >= -eps`; edges and faces match when all their vertices are inside. |
| `area` | `face` | `{ min?, max? }` (m², inclusive, non-negative, `min <= max`). Sum of triangulated triangle areas. |
| `length` | `edge` | `{ min?, max? }` (m, inclusive, non-negative, `min <= max`). Euclidean distance between endpoints. |
| `valence` | `vertex`, `edge`, `face` | Integer shorthand `n` or `{ count? }` or `{ min?, max? }`. Vertex: incident edges; edge: incident faces; face: edge-adjacent faces. |
| `sides` | `face` | Integer shorthand `n` or `{ count? }` or `{ min?, max? }`. Number of corners of the face. |
| `boundary` | `vertex`, `edge`, `face` | Boolean. Edge: exactly 1 incident face side; vertex: touches a boundary edge; face: has a boundary edge. `false` selects interior elements. |
| `non_manifold` | `vertex`, `edge`, `face` | Boolean. Edge: `> 2` incident face sides or 2 sides with the same winding direction; vertex: touches a non-manifold edge or has multiple edge-connected face fans; face: has a non-manifold edge. |
| `sharp` | `edge` | `{ angle_degrees }` (`0 <= angle_degrees <= 180`). Manifold edges with exactly 2 distinct incident faces whose dihedral angle between face normals is `>= angle_degrees - 1e-12`. |
| `material` | `face` | `slot`, `null`, `-1`, or `{ slot: usize | null }`. Matches the `material_slot` face layer (`-1` / `null` when unassigned or when the layer is absent). |
| `attribute` | `vertex`, `edge`, `face` | `{ name, op, value }` where `op` is `eq`, `ne`, `lt`, `le`, `gt`, or `ge`. Layer must exist on the target domain and match value type (`bool`/`vec2`/`vec3`/`vec4` allow `eq`/`ne`; `i64`/`f64`/`string` allow all 6). |
| `linked` | `vertex`, `edge`, `face` | `{ ids: [...] }` or `{ seed: <condition> }`. Selects all connected components reachable from the seed set via domain adjacency. |
| `edge_loop` | `edge` | `{ edge: "<id>" }` (or shorthand `"<id>"`). Walks in both directions from `edge`. At an interior valence-4 vertex with 4 incident faces, continues along the unique incident edge sharing no face with the current edge. At a boundary valence-3 vertex with 2 incident faces, continues along the other boundary edge sharing no face when entering along a boundary edge. Stops at poles, non-4-valence junctions, or loops. |
| `edge_ring` | `edge` | `{ edge: "<id>" }` (or shorthand `"<id>"`). Walks across opposite edges of adjacent 4-corner quad faces in both directions. Stops at non-quad faces, boundaries, non-manifold edges, or loops. |
| `shortest_path` | `vertex`, `edge`, `face` | `{ from: "<id>", to: "<id>" }`. Deterministic Dijkstra shortest path (edge length for vertices; midpoint distance for edges; centroid distance for faces), tie-broken by creation index. Returns path elements in mesh creation order (or empty if disconnected). |
| `random` | `vertex`, `edge`, `face` | `{ ratio, seed }` (`0.0 <= ratio <= 1.0`, required `u64` `seed`). SplitMix64 + Fisher-Yates selects exactly `round(n * ratio)` elements, returned in mesh creation order. |

## Persistence and Topology Pruning

Named selections are stored on `Scene::mesh_selections` as `BTreeMap<String, BTreeMap<String, NamedSelection>>`, where each `NamedSelection` has `{ domain, ids }`. When empty, `mesh_selections` is omitted from serialized JSON so existing scene documents remain byte-identical.

- `Scene::validate()` verifies every outer mesh key exists in `scene.mesh_assets` and every selection name is a valid ID.
- Renaming a mesh asset (`scene.rename` / `scene.rename_many`) moves its `mesh_selections` entry atomically.
- Deleting a mesh asset (`mesh.delete_asset`) removes its `mesh_selections` entry.
- Replacing or editing a mesh topology (`mesh.create`, `mesh.set_asset`) prunes any IDs from `mesh_selections[mesh]` that no longer exist in the new topology. Resolving a named selection also filters to live IDs in mesh creation order.

## Errors and Warnings

| Code | Kind | Meaning |
|---|---|---|
| `mesh.selection_empty` | Warning | Operation succeeded with `ids: []` and `count: 0`. |
| `mesh.selection_not_found` | Error (exit 1) | No saved selection on this mesh has the requested name. |
| `mesh.invalid_selector` | Error (exit 1) | Condition is unknown, malformed, too deep (`> 8`), has invalid parameters, or does not apply to the target domain. |
