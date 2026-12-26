# Mesh

`formora_core::mesh::topology::Mesh` is the mesh that modeling, modifiers, UV tools, importers and renderers work on.
This page is the design of [#133](https://github.com/chrischeng-c4/formora/issues/133), including the five operations
`mesh.create`, `mesh.query`, `mesh.attribute_set`, `mesh.attribute_remove` and `mesh.validate`, and the binary asset encoding
used by projects. Scenes still accept the [older mesh asset](mesh-assets.md) via `mesh.set_asset` and legacy JSON v1 files,
which load and convert without loss.

Positions are f64 in metres, right-handed, Z up. Faces are counterclockwise when seen from the front.

## Example

```rust
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value};
use formora_mesh::{check, triangulate};

// A square of 2 m by 2 m.
let mut mesh = Mesh::from_faces(
    &[[0., 0., 0.], [2., 0., 0.], [2., 2., 0.], [0., 2., 0.]],
    &[[0, 1, 2, 3]],
)?;
mesh.add_layer("weight", Domain::Vertex, AttributeType::F64)?;
mesh.set_value("weight", mesh.vertex("v1")?, Value::F64(1.))?;

// Cut it from the middle of the first side to the corner at v3.
let (middle, _) = mesh.split_edge(mesh.edge("e0")?, 0.5)?;
assert_eq!(mesh.id(middle), "v4");
assert_eq!(mesh.position(middle), [1., 0., 0.]);
assert_eq!(mesh.value("weight", middle)?, Value::F64(0.5));
let corners: Vec<_> = mesh.face_corners(mesh.face("f0")?).collect();
mesh.split_face(corners[1], corners[4])?;

assert_eq!(mesh.count(Domain::Face), 2);
assert!(check::validate(&mesh, 100).passed());
assert_eq!(triangulate(&mesh).triangles.len(), 3);
assert_eq!(Mesh::decode(&mesh.encode())?, mesh);
# Ok::<(), formora_core::mesh::topology::MeshError>(())
```

## Elements

| Element | Has | ID |
|---|---|---|
| Vertex | A position | `v0`, `v1`, ... |
| Edge | Two different vertices, in the direction in which it was made | `e0`, ... |
| Face | 3 to 1024 corners in a loop, with a first one | `f0`, ... |
| Corner | One face, one vertex, and the edge to the next corner | `c0`, ... |

These rules always hold, because every constructor and edit refuses to break them:

- Every reference points to an element of the mesh, and every number is finite.
- Two vertices have at most one edge. Every side of a face has an edge.
- Two corners that follow each other have different vertices.

These are permitted, because imported and half-finished meshes have them. [Validation](#validation) reports all but the first two:

- An edge without a face (a wire edge), and a concave or non-planar face.
- An edge with more than two faces.
- A vertex that a face has more than once, but not twice in a row. A bridge to a hole needs that. Faces with holes do not exist.
- A vertex without an edge, a face without an area, a duplicate face.

The order of vertices, edges and faces is their order of creation. It is part of the mesh. The corners follow their faces.

### IDs

An ID is a text for the caller and a number in memory. Each kind of element has a counter that is stored with the mesh and only grows,
so an ID is never used again after its element is gone. `from_faces` gives the vertex at index 7 of the input the ID `v7`.
Edges get their IDs in the order in which the sides of the faces first need them, and corners in the order of the faces.

An ID that came from outside is kept:

- The prefix of the kind and a decimal number without extra zeros, up to 9007199254740991 (2^53 - 1), is that number. The counter moves past it.
  When the counter is past that number, new elements fail with `mesh.limit_exceeded`.
- Each other ID is a name in a table, for example `top`, `v007`, or `f3` as the ID of a vertex. It follows the ID rule of scenes: 1 to 128 of `A-Z a-z 0-9 _ -`.

IDs have an order, which the attribute rule needs: numbers first, by value (`v2` before `v10`), and then names, by their bytes.

### Memory

Inside a program an element is a handle, a 32-bit place in arrays: one array for each property.
A handle stays valid while its element exists. A removed element leaves a hole that the encoding skips.
The `index` of a handle is less than `Mesh::places` of its kind, so an algorithm can keep its own data for each element in an array.

IDs with consecutive numbers are stored as one run (first place, first number), so a new mesh pays almost nothing for them.
Edges and corners also carry links: the first edge of a vertex, the next edge at each end of an edge, the first corner of an edge,
the next and the previous corner of the same edge, and the next corner of the face.
Building makes the links in linear time, and an edit changes only those around it. They are not stored in a file.
Taking a side from an edge needs no search, so an edit of an edge with very many faces takes linear time for them.
The list of the edges of a vertex has one direction, to save memory. To take an edge from a vertex, an edit reads that list up to the edge,
so removing all edges of a vertex one by one can take time that grows with the square of their number.

There is one type instead of a compact mesh and a second one for editing. It costs about twice the memory of positions and
indices alone, and in return there is no adjacency that can be out of date and no conversion before an edit.

Measured with a grid of 1,000 by 1,000 quads (1,002,001 vertices, 2,002,000 edges, 4,000,000 corners, no layers)
in a release build with Rust 1.85 on one thread of an Apple M1 Max:

| Step | Time | Result | Highest use during the step, with the result |
|---|---|---|---|
| `from_faces`, with links | 80 ms | 168 MB | 168 MB |
| Read the edges of each vertex and the faces of each edge | 70 ms | – | – |
| `validate` | 600 ms | – | 25 MB |
| `boundaries` | 40 ms | – | 42 MB |
| `parts` | 40 ms | 16 MB | 34 MB |
| `encode` | 65 ms | 76 MB | 117 MB |
| `decode` | 85 ms | 168 MB | 184 MB |
| `triangulate` | 200 ms | 25 MB | 37 MB |

Positions and indices without links are 72 MB of the 168 MB. The use does not include the input of the step.
The ignored test `a_million_quads` of `formora-mesh` prints the times.

### Queries

Of `Mesh`: `vertex_edges`, `edge_corners`, `edge_faces`, `edge_between`, `face_corners`, `next_corner`.
Of `formora_mesh::queries`:

| Function | Result |
|---|---|
| `vertex_fan` | The faces around a vertex, counterclockwise. A closed fan starts with its first face in the order of the mesh, an open one at the boundary. `None` when the faces are not one fan: there are none, a face has the vertex twice, an edge at the vertex has more than two sides of faces or two in the same direction, or there are several fans. |
| `boundaries` | Chains of edges with one face. At a vertex a chain goes on along the other end of the same fan of faces, so two triangles that touch in one point have two boundaries. A chain that reaches a non-manifold edge is not closed. A closed chain starts with its first edge in the order of the mesh and runs in the direction of that edge's face. An open one starts at the end whose edge is first. |
| `parts` | Connected parts, also through wire edges, in the order of their first vertex |

The result of a query depends only on the mesh, not on the edits that led to it. It is the same after saving and loading.

## Edits

| Edit | Effect |
|---|---|
| `add_vertex`, `add_edge`, `add_face` | `add_edge` returns an existing edge. `add_face` makes missing edges in the order of the sides. New elements have the default value in every layer. |
| `remove_face`, `remove_edge`, `remove_vertex` | Only the element itself. An edge with a face, or a vertex with an edge, gives `mesh.element_in_use`. Nothing disappears that the caller did not name. |
| `split_edge(edge, at)` | A new vertex at the part `at` (more than 0, less than 1) from the first to the second vertex, and a new corner in every face of the edge. The edge keeps the first half. |
| `split_face(from, to)` | An edge between two corners of a face: the one that already joins their vertices, or a new one from `to` to `from`. The face keeps the corners from `from` to `to`. A new face gets the rest, with copies of the two corners. Both need 3 corners or more, and the two vertices must differ. The first corner of the face stays first if it is still there, otherwise `from` is first. The new face starts with the copy of `to`, and its new corners get their IDs in that order. |
| `join_vertices(keep, gone)` | `keep` takes the place of `gone`. The edge between them goes. When both had an edge to the same vertex, the one of `keep` stays. Of corners that now follow each other at `keep`, one that was there before stays, the one with the smallest ID. A face with fewer than 3 corners left goes, and its other edges stay. |
| `join_faces(edge)` | One face in place of the two at the edge, with the smaller ID. All sides that they share next to this edge go too, and vertices between those sides stay without these edges. An edge that another face also uses stays. At both ends of the shared sides, the corner of the face that stays is kept. If the first corner of that face goes, the one at the end of the shared sides is first. The edge must have exactly two sides, of different faces and in opposite directions, and 3 to 1024 corners must remain. |
| `blend(target, sources)` | Sets the layers of an element from other elements. See [layers](#layers). |

An edit that fails changes nothing, not even a counter.

### Why these edits

Each later tool is a combination of them:

| Tool | Edits |
|---|---|
| Extrude | `add_vertex` and `blend` for the copies, `add_face` for the sides and the cap, `blend` from the old faces and corners, `remove_face` |
| Inset | The same, with moved copies |
| Bevel | `split_edge` on the edges that leave the bevel, `split_face`, `join_faces`, `add_face` for the new strip |
| Loop cut | `split_edge` on each edge of the ring, then `split_face` in each face |
| Dissolve | `join_faces` for an edge. For a vertex with two edges, `join_vertices` with a neighbour. |
| Merge | `blend` and `set_position` on the vertex that stays, then `join_vertices` |

Adding and removing alone would be enough for the shape. But then each face beside a cut would be a new face with a new ID, and an agent
that remembers the face loses it. So the two splits exist, and one join for each of them. `join_vertices` undoes `split_edge` when `keep` is
the second vertex of the split edge, and `join_faces` undoes `split_face`. There is no separate edit to join two edges.
`blend` is separate, because only the tool knows which elements a new one comes from.

## Layers

A layer has a name, a domain (vertex, edge, face, corner) and a type: bool, i64, f64, vec2, vec3, vec4 or string.
It has a value for every element of the domain. The default is false, 0 or an empty text.
A name has 1 to 160 bytes and is unique in the mesh, also across domains, because `mesh.attribute_remove` takes only a name.
Floats must be finite. Equal strings are stored once.

`blend`, `split_edge` and `join_faces` make one value from several sources with weights:

- Float types: the weighted mean. The weights are divided by their sum. Each component stays between the smallest and the largest source,
  so equal sources give exactly their value and the result is always finite.
- Bool, i64 and string: the value of the source with the smallest ID.
- A weight must be finite and not negative, and one must be more than 0. A source with weight 0 has no part in either rule.

| Edit | Sources |
|---|---|
| `split_edge` | The new vertex: the ends with `1 - at` and `at`. A new corner: the two corners of that side, the same way. The new edge: a copy of the edge. |
| `split_face` | The new face and the two new corners: copies. The new edge: defaults. |
| `join_vertices` | None. Everything at `keep` stays as it is. Call `blend` before it for another result. |
| `join_faces` | The face, and the corners at both ends of the shared sides: those that meet, with equal weights. These are two, or three when all sides of one face are shared. |

## Limits

| What | Limit |
|---|---|
| Faces | 2,000,000 |
| Vertices, edges, corners | 8,000,000 each, enough for the largest number of separate quads |
| Corners of a face | 1024, because the time of triangulation grows faster than the corner count |
| Layers | 64 |
| Layer name, string value | 160 and 1024 bytes |

More gives `mesh.limit_exceeded`. Counts are checked before memory is reserved for them.
Removed elements keep their places in memory until the mesh is encoded and decoded again. After 4 billion places of one kind, new elements also fail with this code.

## Validation

`formora_mesh::check::validate(mesh, max_findings)` reports problems of the shape. It has no tolerance.

| Finding | Meaning | Names |
|---|---|---|
| `NonManifoldEdge` | More than two sides of faces use the edge | The edge and its faces |
| `NonManifoldVertex` | The faces at the vertex fall into groups that share no edge at this vertex. Wire edges do not count. | The vertex and its faces |
| `InconsistentWinding` | An edge with exactly two sides that run in the same direction | The edge and its faces |
| `ZeroAreaFace` | All corners are on one line or in one point: the `degenerate_polygon` of the triangulation | The face |
| `DuplicateFaces` | Faces with the same loop of vertices, in either direction. One finding for each group. | The faces |
| `RepeatedVertex` | A face that has a vertex more than once. One finding for each face. | The face and those vertices |
| `LooseVertex` | A vertex without an edge | The vertex |

Findings come in the order of this table and then in the order of the mesh, by the first named edge, vertex or face. The report has the first `max_findings`, and `total` counts all.
A finding names at most 16 elements in each list, and `omitted` counts the others. The mesh passes when `total` is 0.

A face that crosses itself is not a finding. The diagnostics of the triangulation report it.
A bad reference or a number that is not finite cannot be a finding, because no `Mesh` can contain one.
`from_faces`, the edits and `decode` refuse it with an error that names the place.

## Triangulation

`formora_mesh::triangulate` uses the triangulation of [polygon assets](polygon-assets.md#triangulation), with the same rules and diagnostics.
A triangle is three corners, so its positions, UVs and normals are at hand.

## Operations

The five topology operations are registered once in `crates/formora-mesh/src/operations.rs`.
Each project stores meshes under `assets/<sha256>` using the deterministic binary encoding (`FORMESH\0`, or `FORASST\0` when
older `AssetRest` metadata is present). Creating the same mesh twice produces the same SHA-256.

| Operation | Effect | CLI |
|---|---|---|
| `mesh.create` | `edit` | `formora mesh create --project P --mesh ID --positions '[[x,y,z],...]' --faces '[[i,j,k,...],...]'` |
| `mesh.query` | `query` | `formora mesh query --project P --mesh ID --domain vertex\|edge\|face\|corner [--offset N] [--limit N]` |
| `mesh.attribute_set` | `edit` | `formora mesh attribute-set --project P --mesh ID --name ATTR --domain vertex\|edge\|face\|corner --type bool\|i64\|f64\|vec2\|vec3\|vec4\|string --values '{...}'` |
| `mesh.attribute_remove` | `edit` | `formora mesh attribute-remove --project P --mesh ID --name ATTR` |
| `mesh.validate` | `query` | `formora mesh validate --project P --mesh ID [--max-findings N]` |

- `mesh.create` checks element limits (2,000,000 faces; 8,000,000 vertices/edges/corners; 1024 corners per face) before
  allocating (`mesh.limit_exceeded`). Invalid vertex indices fail with `mesh.invalid_reference`; faces with fewer than 3
  corners or repeated consecutive vertices fail with `mesh.invalid_face`; non-finite coordinates fail with `mesh.invalid_value`.
  It returns `mesh`, `asset` (SHA-256), `vertices`, `edges`, `faces`, `corners` and `euler_characteristic` (`V - E + F`).
- `mesh.query` paginates elements of one domain in creation order (`offset` defaults to `0`, `limit` defaults to `100` in
  `1..=1000`). It returns mesh `stats` (counts, `euler_characteristic`, `layers`), `total`, `offset`, `limit` and `elements`
  with adjacency and any attribute values on that domain.
- `mesh.attribute_set` creates a named layer or updates values in an existing layer with the same `domain` and `type`.
  A different `domain` or `type`, or a JSON value that does not match `type`, fails with `mesh.attribute_mismatch`.
  An unknown element ID fails with `mesh.invalid_reference`. A bad layer name, non-finite float or string longer than 1024 bytes
  fails with `mesh.invalid_value`. Adding a 65th layer fails with `mesh.limit_exceeded`.
- `mesh.attribute_remove` removes the named layer, or fails with `mesh.attribute_not_found`.
- `mesh.validate` reports `non_manifold_edge`, `non_manifold_vertex`, `inconsistent_winding`, `zero_area_face`,
  `duplicate_faces`, `repeated_vertex` and `loose_vertex`. `max_findings` defaults to `100` in `1..=10000`.
  When `total > 0`, `ok` is `true`, `result.passed` is `false` and the CLI exits with code `2`; when clean, it exits with `0`.

## Encoding

`encode` gives the same bytes for the same mesh on every platform. All numbers are little-endian, and floats are IEEE 754 binary64 with the sign of zero kept.
`decode` accepts only what `encode` writes: for each input it either fails, or `encode` of the result gives the input again.
There is no checksum, because the project stores an asset under its SHA-256.

Project asset storage (`formora_core::mesh::{to_bytes, from_bytes}`) uses these forms:

- Bare `FORMESH\0` bytes (`Mesh::encode`) when there is no legacy `AssetRest` metadata. This is what `mesh.create` writes.
- A `FORASST\0` envelope (`b"FORASST\0"`, `u32` version `1`, `u64` mesh byte length, exact `FORMESH\0` bytes, and canonical sorted
  compact JSON of non-default `AssetRest`) when converting a `MeshAsset` that carries `material_slots`, `uv_layout`, `recipe`,
  `diagnostics`, `editing`, `vertex_groups`, `vertex_weights` or `unknown_seams`.
- `from_bytes` also reads legacy schema v1 compact sorted JSON mesh assets and converts them without loss (preserving vertex IDs,
  triangle IDs, UVs, normals, colors and seams).

| Offset | Content |
|---|---|
| 0 | The 8 bytes `FORMESH` and zero |
| 8 | u32 version, 1 |
| 12 | u32 number of vertices, edges, faces, corners, layers |
| 32 | u64 next ID number of vertices, edges, faces, corners. At most 2^53, and more than each used number. |
| 64 | Positions: 3 f64 for each vertex |
| | Edges: 2 u32, the vertices |
| | Faces: u32, the number of corners |
| | Corners, face by face from the first corner: the u32 vertex of all, then the u32 edge of all |
| | IDs of vertices, edges, faces, corners |
| | Layers, sorted by the bytes of the name |

References are places in the order of the mesh, from 0. Nothing follows the last layer.

IDs of one kind are a u32 number of runs, the runs, and the names. A run is a u64 and a u32 count, not 0.
The u64 is the first of consecutive numbers, or 2^64 - 1 for elements with names. Each run is as long as possible.
A name is a u8 length and its bytes, in the order of the elements.

A layer is a u16 length and the name, a u8 domain (0 vertex, 1 edge, 2 face, 3 corner), a u8 type (0 bool, 1 i64, 2 f64, 3 vec2, 4 vec3, 5 vec4, 6 string),
and a value for each element, for corners in the order above. A bool is one byte, 0 or 1. Strings have a table first: a u32 count, and a u32 length and the bytes of each
different text, sorted by bytes. The value of an element is then a u32 place in the table. Every text of the table is used.

The decoder checks the version, then the limits, and then that the counts fit in the remaining bytes, before it reserves memory. A new version gets a new decoder, and old ones stay.

## Conversion of the older mesh asset

`Mesh::from_asset` converts a mesh asset of scene schema 1, and `to_asset` converts back. All IDs are kept.
Data of single elements becomes layers. The rest (material slots, UV layout, recipe, diagnostics, stored selection, vertex groups and weights) comes back as an `AssetRest`.

The elements are in the order of the asset, which sorts by ID text: polygons first, then triangles; stored edges first, then new ones for sides of triangles that have none.

| Layer | Domain and type | Content |
|---|---|---|
| `uv:NAME` | corner vec2 | A UV layer |
| `normal` | corner vec3 | Corner normals. Zero uses the face normal. |
| `color` | corner vec4 | Linear RGBA |
| `face_normal` | face vec3 | The authored normal of a polygon |
| `material_slot` | face i64 | The slot, or -1 for none |
| `smooth` | face bool | Smooth shading, of polygons and triangles |
| `seam` | edge bool | `edge_seams` |
| `vertex:NAME`, `edge:NAME`, `polygon:NAME`, `triangle:NAME` | vertex, edge, face, face i64 | An integer attribute |
| `triangle` | face bool | The face was a stored triangle |
| `implied` | edge bool | The edge was made for a triangle and was not stored |
| `has:LAYER` | face bool | Which faces have the data, for `uv:NAME`, `normal`, `color` and `face_normal`. Only when some have it and others not. |
| `triangle_id` | face string | The old ID of a triangle whose ID a polygon has too. The face gets a new ID. |

A layer exists only when an element has something else than the default (for `material_slot`, else than -1). Layers of UVs, normals, colors
and integer attributes exist whenever the asset has the data.

`to_asset` writes a face with 3 corners and `triangle` as a triangle, and each other one as a polygon. It leaves out an `implied` edge that no polygon uses, unless the edge is a seam or has an integer that is not 0.
When a triangle was cut, the first part keeps its `triangle_id`, and the others get the IDs of their faces.
Polygons with UVs need a UV layout. If the rest has none, it gets the UV layers in name order and no active one.
It fails with `mesh.not_representable`, and names the reason, for anything that the old format cannot hold: another layer, an integer outside 32 bits,
a face with a repeated vertex, an integer or a face normal on the wrong kind of face, normals that are not of unit length after an edit, or a selection that names a removed element.

The way there and back gives an equal asset, with one exception: `integer_attributes` without any attribute becomes absent.
An asset that needs more than 64 layers gives `mesh.limit_exceeded`.
Vertex weights stay outside the layers, because a character can have more than 64 vertex groups and few weights at each vertex.

## Primitives

Eight edit operations create common procedural shapes with predictable topology, deterministic floating-point coordinates (computed with `libm` in `f64`), and a default corner `vec2` UV layer named `uv` with values in `[0, 1]`.

All primitives share these rules:

- Coordinate frame: origin at the shape center, axis `+Z`, units in metres, right-handed Z-up.
- Winding: outward counterclockwise for all faces; closed shapes have positive signed volume and zero non-manifold edges.
- Scene entity: each operation inserts the mesh into `mesh_assets` under `mesh` and creates an entity with the same ID (`entity == mesh`, `geometry.kind = "asset"`) positioned at `translation` (default `[0.0, 0.0, 0.0]`, all components finite).
- Existing IDs: if `mesh` already exists in `mesh_assets`, the operation fails with `mesh.already_exists` at `/mesh`. If an entity already has that ID, it fails with `entity.exists` at `/mesh`.
- Invalid parameters: non-finite or out-of-range parameters fail with `mesh.invalid_parameter` and point at the offending field (for example `/segments`, `/size`, `/radius`, `/translation`).

| Operation | Parameters and defaults | Range / rules |
|---|---|---|
| `mesh.primitive_cube` | `mesh`, `size: [2, 2, 2]`, `translation: [0, 0, 0]` | Each `size` component finite and `> 0`. `V=8, E=12, F=6`. |
| `mesh.primitive_plane` | `mesh`, `size: [2, 2]`, `cuts: [0, 0]`, `translation: [0, 0, 0]` | Each `size` component finite and `> 0`; each `cuts` value `<= 2000`. Lies in XY (`z = 0`), normal `+Z`. |
| `mesh.primitive_circle` | `mesh`, `radius: 1`, `segments: 32`, `fill: "ngon"`, `translation: [0, 0, 0]` | `radius` finite and `> 0`; `segments` `3..=4096` (`<= 1024` when `fill == "ngon"`). `fill`: `ngon`, `triangle_fan`, or `none` (wire edges only). |
| `mesh.primitive_cylinder` | `mesh`, `radius: 1`, `height: 2`, `segments: 32`, `translation: [0, 0, 0]` | `radius`, `height` finite and `> 0`; `segments` `3..=4096`. Uses n-gon caps for `segments <= 1024` (`V=64, E=96, F=34` at 32) and triangle-fan caps above 1024. |
| `mesh.primitive_cone` | `mesh`, `radius: 1`, `top_radius: 0`, `height: 2`, `segments: 32`, `translation: [0, 0, 0]` | `radius >= 0`, `top_radius >= 0` (not both `0`), `height > 0`, finite; `segments` `3..=4096`. Uses triangle-fan caps above 1024. |
| `mesh.primitive_uv_sphere` | `mesh`, `radius: 1`, `segments: 32`, `rings: 16`, `translation: [0, 0, 0]` | `radius` finite and `> 0`; `segments` `3..=4096`; `rings` `2..=4096`. At `32x16`: `V=482, F=512, Euler=2`. |
| `mesh.primitive_ico_sphere` | `mesh`, `radius: 1`, `level: 2`, `translation: [0, 0, 0]` | `radius` finite and `> 0`; `level` `1..=8` (`1`: base 20-face icosahedron `V=12, F=20`; `2`: `V=42, F=80`; `3`: `V=162, F=320`). Every vertex sits at distance `radius` from origin. |
| `mesh.primitive_torus` | `mesh`, `major_radius: 1`, `minor_radius: 0.25`, `major_segments: 48`, `minor_segments: 24`, `translation: [0, 0, 0]` | Radii finite and `> 0`; segment counts `3..=4096`. At `48x24`: `V=1152, F=1152, Euler=0`. |

A bare corner `vec2` layer named `uv` converts to the legacy mesh asset UV layer `"uv"` when no `uv:uv` layer is present.

## Errors

| Code | Meaning |
|---|---|
| `mesh.already_exists` | A mesh asset already has this ID |
| `mesh.attribute_exists` | A layer already has this name |
| `mesh.attribute_mismatch` | The value has another type, or the element another domain, than the layer. Or `blend` got elements of different domains. |
| `mesh.attribute_not_found` | No layer has this name |
| `mesh.element_in_use` | An edge or face still uses the element |
| `mesh.invalid_asset` | The older asset breaks its own rules |
| `mesh.invalid_edit` | The elements do not fit the edit, for example two corners side by side in `split_face`, or one vertex joined with itself |
| `mesh.invalid_encoding` | The bytes are not a mesh in the form that `encode` writes |
| `mesh.invalid_face` | A face has fewer than 3 corners, or the same vertex twice in a row |
| `mesh.invalid_parameter` | A primitive parameter is not finite or out of range |
| `mesh.invalid_reference` | An ID, index or removed handle names no element |
| `mesh.invalid_value` | A number is not finite or out of range, or a name or text has a wrong length |
| `mesh.limit_exceeded` | A limit of this page |
| `mesh.not_representable` | The older format cannot hold the mesh |
| `mesh.unsupported_version` | A version of the encoding that this program does not know |

An edge from a vertex to itself is `mesh.invalid_edit`. A message of `from_faces` names the place in the input, for example `faces[1][2]` or `positions[5]`.
All of these codes live in `crates/formora-core/src/error.rs` and appear in [the operation reference](reference/operations.md).

For conditional selection and persistent named selections on a `Mesh`, see [Selection](selection.md).
For UV seams, unwrapping, projection, packing, and quality checks, see [UV Mapping](uv.md).
