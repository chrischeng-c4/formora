# Procedural node graphs

`procedural.*` operations let agents define deterministic JSON node graphs, evaluate them with
parameter overrides, bind them to scene entities through the `EvaluatedScene` pipeline, and
realize the resulting geometry and instances into concrete `Mesh` assets.

Units are metres, right-handed, Z up, radians for rotations, `f64` math via `libm`, and explicit
integer seeds for all random and noise nodes. Evaluation order depends only on topological sort
and sorted `BTreeMap` keys, never on hash maps or thread count.

## Graph document

A graph document has format `version` `1`, `nodes`, `links`, `inputs`, and `outputs`:

```json
{
  "version": 1,
  "inputs": {
    "count": { "type": "int", "default": 10 }
  },
  "outputs": {
    "geometry": { "type": "geometry" }
  },
  "nodes": [
    { "id": "grid", "type": "grid", "inputs": { "size_x": 10.0, "size_y": 10.0, "vertices_x": 10, "vertices_y": 10 } },
    { "id": "cube", "type": "cube", "inputs": { "size": [0.5, 0.5, 0.5] } },
    { "id": "inst", "type": "instance_on_points" },
    { "id": "out", "type": "group_output" }
  ],
  "links": [
    { "from_node": "grid", "from_socket": "geometry", "to_node": "inst", "to_socket": "points" },
    { "from_node": "cube", "from_socket": "geometry", "to_node": "inst", "to_socket": "instance" },
    { "from_node": "inst", "from_socket": "instances", "to_node": "out", "to_socket": "geometry" }
  ]
}
```

Socket types are `geometry`, `float`, `int`, `bool`, `vec3`, and `string`.
A link must connect compatible types (`int` widens to `float`; all other mismatches fail with
`procedural.type_mismatch` and `error.path` pointing to `/links/<index>`).
Multi-input sockets (such as `join_geometry.geometry`) accept multiple incoming links, evaluated
in link order. All other input sockets accept at most one incoming link.

## Operations

| Operation | Effect | CLI |
|---|---|---|
| `procedural.set_graph` | `edit` | `formora procedural set-graph --project P --graph ID --input GRAPH.json` |
| `procedural.nodes` | `query` | `formora procedural nodes [--search TEXT] [--category CAT]` |
| `procedural.evaluate` | `query` | `formora procedural evaluate --project P --graph ID [--params JSON]` |
| `procedural.bind` | `edit` | `formora procedural bind --project P --entity ID --graph ID [--params JSON]` |
| `procedural.realize` | `edit` | `formora procedural realize --project P --entity ID [--mesh ID]` |

- `procedural.set_graph` validates version, node IDs, node types, socket references, socket types,
  duplicate links, cycles, and static repeat bounds before saving. On failure the project revision
  is unchanged.
- `procedural.nodes` works without a project and lists every node type, its category, sockets,
  types, defaults, and an executable minimal example graph.
- `procedural.evaluate` evaluates a graph with optional parameter overrides (`params` overrides
  `inputs.<name>.default`) and returns `vertices`, `edges`, `faces`, `corners`, `instances`,
  `points`, `bounds`, and a deterministic `sha256` content digest.
- `procedural.bind` binds an entity to a graph (with optional `params`). During
  `Registry::evaluate`, the `Modifier`-stage `"procedural"` evaluator populates the entity's
  mesh geometry and spawns evaluated instance elements under `<entity>/inst_<i>`.
- `procedural.realize` converts the evaluated geometry and all instances of a bound entity into a
  single concrete `Mesh` asset stored under `assets/<sha256>`, assigns it to the entity, and
  removes the procedural binding.

## Node catalog (37 nodes)

| Category | Nodes |
|---|---|
| `io` | `graph_input`, `group_output` |
| `primitive` | `cube`, `grid`, `plane`, `ico_sphere`, `uv_sphere`, `cylinder`, `cone`, `line` |
| `geometry` | `transform_geometry`, `join_geometry`, `mesh_boolean`, `extrude_mesh`, `subdivide_mesh`, `set_position`, `realize_instances` |
| `points` | `distribute_points_on_faces`, `mesh_to_points` |
| `instance` | `instance_on_points`, `translate_instances`, `rotate_instances`, `scale_instances` |
| `field` | `position`, `normal`, `index` |
| `attribute` | `store_named_attribute`, `named_attribute` |
| `math` | `math`, `vector_math`, `combine_xyz`, `separate_xyz`, `random_value`, `noise_texture`, `compare` |
| `utility` | `switch` |
| `control` | `repeat` |

### Fields and domains

Field nodes (`position`, `normal`, `index`, `named_attribute`, `math`, `vector_math`,
`combine_xyz`, `separate_xyz`, `random_value`, `noise_texture`, `compare`, `switch`) evaluate
lazily per element on the target domain (`vertex`, `face`, or `point` / instance).
When `noise_texture.vector` is unlinked, it samples the current element position.
`math` uses `libm` (`add`, `sub`, `mul`, `div`, `pow`, `sin`, `cos`, `tan`, `sqrt`, `abs`,
`floor`, `ceil`, `min`, `max`, `mod`).

## Limits

| Limit | Value |
|---|---|
| Graph format version | `1` |
| Nodes per graph | `4,096` |
| Links per graph | `16,384` |
| `repeat` iterations | `1,000` |
| Evaluated faces | `4,000,000` |
| Evaluated instances | `1,000,000` |

Limits are checked before allocating output buffers. Exceeding any limit fails with
`procedural.limit_exceeded`.

## Errors

| Code | Meaning |
|---|---|
| `procedural.cycle` | The procedural node graph contains a dependency cycle. |
| `procedural.invalid_graph` | The graph JSON or binding is malformed or references a missing node, socket, or graph. |
| `procedural.limit_exceeded` | A repeat count, face count, or instance count exceeded its limit. |
| `procedural.not_found` | No procedural node graph has this ID. |
| `procedural.type_mismatch` | A link or input value has an incompatible socket type (`error.path` names the link or field). |
| `procedural.unknown_node` | A node references an unknown procedural node type. |
