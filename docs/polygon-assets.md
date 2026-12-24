# Polygon assets

A [mesh asset](mesh-assets.md) can store polygons with three corners or more, stored
triangles and loose edges, in any mixture. Runtime, preview and picking triangulate the
polygons when they need them. The stored topology never changes for this.

Milestone status: this page describes the scene format and its queries. Editing tools and
primitive generation are separate work.

## Example

This request makes an L-shaped face, 2 metres wide, and places it 1 metre above the ground.
Send it with `scene_apply`, or save it and run
`formora scene apply --scene PATH --request FILE`.

<!-- example: apply -->
```json
{
  "expected_revision": 0,
  "commands": [
    {
      "operation": "set_material",
      "id": "paint",
      "material": {"base_color": [0.8, 0.2, 0.1, 1], "roughness": 0.6, "metallic": 0}
    },
    {
      "operation": "set_mesh_asset",
      "id": "corner_plate",
      "asset": {
        "vertices": {
          "a": [0, 0, 0],
          "b": [2, 0, 0],
          "c": [2, 1, 0],
          "d": [1, 1, 0],
          "e": [1, 2, 0],
          "f": [0, 2, 0]
        },
        "edges": {
          "ab": ["a", "b"],
          "bc": ["b", "c"],
          "cd": ["c", "d"],
          "de": ["d", "e"],
          "ef": ["e", "f"],
          "fa": ["f", "a"]
        },
        "polygons": {
          "top": {
            "vertices": ["a", "b", "c", "d", "e", "f"],
            "uv_layers": {
              "uv": [[0, 0], [1, 0], [1, 0.5], [0.5, 0.5], [0.5, 1], [0, 1]]
            },
            "corner_normals": null,
            "normal": null,
            "smooth": false,
            "material_slot": 0
          }
        },
        "triangles": {},
        "uv_layout": {"layers": ["uv"], "active": "uv"},
        "material_slots": ["paint"]
      }
    },
    {
      "operation": "create_entity",
      "id": "plate",
      "entity": {
        "name": "Plate",
        "parent": null,
        "transform": {
          "translation": [0, 0, 1],
          "rotation": {"kind": "euler", "angles": [0, 0, 0], "order": "xyz"},
          "scale": [1, 1, 1]
        },
        "content": {
          "kind": "mesh",
          "geometry": {"kind": "asset", "id": "corner_plate"},
          "material": null
        }
      }
    }
  ]
}
```

Look at the triangles with this `scene_inspect` request, or with
`formora scene inspect --scene PATH --mesh-asset corner_plate --tessellate`:

<!-- example: tessellate -->
```json
{"mesh_asset": "corner_plate", "tessellate": true}
```

The result has the asset and this part. `corners` are positions in the `vertices` list of
the polygon, so they also select the UV, normal and color of each corner.

<!-- example: tessellate result -->
```json
{
  "revision": 1,
  "tessellation": {
    "triangles": [
      {"polygon": "top", "corners": [0, 1, 2]},
      {"polygon": "top", "corners": [0, 2, 3]},
      {"polygon": "top", "corners": [0, 3, 4]},
      {"polygon": "top", "corners": [0, 4, 5]}
    ],
    "diagnostics": []
  }
}
```

Ask where the plate is with this request, or with
`formora scene inspect --scene PATH --entity plate --world`:

<!-- example: world -->
```json
{"entity": "plate", "world": true}
```

`world_matrix` has four rows. Multiply it with the column `[x, y, z, 1]`. All parents are included.

<!-- example: world result -->
```json
{
  "world_matrix": [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 1.0],
    [0.0, 0.0, 0.0, 1.0]
  ],
  "world_vertices": {
    "a": [0.0, 0.0, 1.0],
    "b": [2.0, 0.0, 1.0],
    "c": [2.0, 1.0, 1.0],
    "d": [1.0, 1.0, 1.0],
    "e": [1.0, 2.0, 1.0],
    "f": [0.0, 2.0, 1.0]
  }
}
```

A test runs these requests and compares the results.

## Fields

`vertices`, `triangles` and `material_slots` are required. `{}` and `[]` are valid values.
All other fields can be left out.

| Field | Content |
| --- | --- |
| `edges` | Edge ID to two vertex IDs. Every side of a polygon needs an edge, and two edges cannot join the same vertices. An edge that no polygon uses is a loose edge. |
| `polygons` | Polygon ID to polygon, see below. |
| `uv_layout` | `layers`: the UV layer names in order. `active`: one of them, or `null`. Required when polygons have UVs. Every face then has exactly these layers. |
| `active_material_index` | The slot that an editor assigns to new faces. |
| `recipe` | How a generated mesh was made. `set_mesh_vertices` sets its `edited` flag. |
| `diagnostics` | Codes from the generator of the mesh. |
| `editing` | Selection, hidden elements, selection history and active face. |
| `vertex_groups`, `vertex_weights` | Group names, and vertex ID to group to weight from 0 to 1. |
| `edge_seams` | Edge IDs. |
| `smooth_triangles` | IDs of stored triangles with smooth shading. |
| `integer_attributes` | For `vertices`, `edges`, `polygons` and `triangles`: attribute name to element ID to integer. An attribute covers every element. |

A polygon has these fields. Each list has one value for each corner, in the order of `vertices`.

| Field | Content |
| --- | --- |
| `vertices` | 3 to 1024 different vertex IDs, counterclockwise when seen from the front. |
| `uv_layers` | Layer name to `[u, v]` for each corner. |
| `corner_normals` | Unit vectors, or `null`. A zero vector uses the next rule. |
| `normal` | An authored unit normal, or `null`. Without it, each triangle uses its own normal. |
| `corner_colors` | Linear RGBA from 0 to 1. It replaces the material base color. Stored triangles can have it too. |
| `smooth` | Smooth shading flag. |
| `material_slot` | Slot index, or `null` for the default material. |

Formora checks every reference. An error names the asset, the element and the problem, for example
`mesh asset corner_plate: polygon top: no edge joins vertices c and d`.

Runtime and preview do not use these stored fields yet: `smooth`, `smooth_triangles`,
`editing` (hidden faces are drawn), `edge_seams`, `vertex_weights` and `integer_attributes`.
A smooth look needs `corner_normals`.

`edge_seams` and `editing` can contain a name like `edge_` and 64 hexadecimal digits.
Older programs generated these names for sides of stored triangles that have no edge.
Formora keeps them, but cannot check them.

## Triangulation

The triangulation is ear clipping with exact orientation tests. It has no tolerance.
The same polygon always gives the same triangles, at any size and distance from the origin.
Triangles keep the winding of the polygon. A convex polygon becomes a fan from its first corner.
Corners on a straight side stay in the triangles, so that no crack opens to a neighbour face.

For a polygon that is not flat, the shape is seen along the axis nearest to its normal.
It must not cross itself in that view.

A polygon can have at most 1024 corners, because triangulation time grows faster than the
corner count. Split a larger face into several polygons.

The reply of `scene_apply` has a `diagnostics` list when a mesh asset that the batch added or
changed has a problem. Each item also names the `mesh_asset`. The batch is still saved.

A diagnostic has a `polygon`, a `code` and the `corners` that no triangle uses:

| Code | Meaning | Runtime and preview |
| --- | --- | --- |
| `degenerate_polygon` | All corners are on one line or in one point. No triangles. | The face has no surface. |
| `self_intersecting_polygon` | The outline crosses or overlaps itself. No triangles. | Error that names the polygon. |
| `collapsed_polygon_corners` | Some corners repeat a point or form a spike of zero width. The surface is complete. | The surface is used. |

A hole can be part of a polygon through a bridge: two corners with different vertex IDs
at the same position on each end of the bridge.
A corner that touches the middle of another side from the inside counts as self-intersecting.
