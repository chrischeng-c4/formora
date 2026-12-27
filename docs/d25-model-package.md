# D25 Static Model Package Specification

Status: implemented on `feat/issue-119-d25-model-import` (issue #119).

This document defines the clean-room `formora-static-d25-v1` static model package
profile used by `model.import` and `model.schema`. It is written solely from the
serialized JSON contract of Formora's `Scene` and `MeshAsset` types, without
copying or referencing external or compatibility source code.

## Profile and Producer Identity

| Manifest field | Required value |
| --- | --- |
| `manifest_schema_version` | `1` |
| `scene_schema_version` | `1` |
| `scene_file` | `"model.scene.json"` |
| `scene_sha256` | 64 lowercase hexadecimal digits, SHA-256 of the raw `model.scene.json` bytes |
| `scene_profile` | `"formora-static-d25-v1"` |
| `producer_commit` | `"d25a2a7ed7c16fa8d61f70e9c2f65926e962303d"` |
| `roots` | Nonempty list of distinct top-level entity IDs (`parent: null`) |
| `meters_per_unit` | Explicit `1.0` (never inferred or guessed) |
| `up_axis` | Explicit `"Z"` |
| `coordinate_system` | Explicit `"right_handed"` |
| `capabilities` | Distinct list matching the exact features present in the scene |
| `display_exports` | Absent or empty (`[]`) |

The existing legacy profile `formora-static-triangles-main-v1` (producer
`5761e683b01bb82e5efc3cfc931e40a3cc55a8c2`) remains fully supported with its
original strict field allowlist. The two profiles are validated independently;
a package must pair the matching `scene_profile` and `producer_commit`.

## Units and Coordinates

- Lengths are metres (`meters_per_unit: 1.0`).
- Coordinate system is right-handed with `+Z` up.
- Rotations are either unit `[x, y, z, w]` quaternion arrays or authored rotation
  objects (`euler`, `axis_angle`, or `channels`) in radians.
- Signed zero (`-0.0`) and full `f64` precision are preserved because the raw
  `model.scene.json` and `manifest.json` bytes are saved verbatim.

## Allowed Scene Fields

Unknown fields are rejected at every level.

| Level | Allowed fields |
| --- | --- |
| Scene | `schema_version`, `revision`, `time_seconds`, `entities`, `materials`, `mesh_assets`, `doors`, `active_camera`, `annotations` |
| Entity | `name`, `parent`, `transform`, `content` (`empty`, or `mesh` with `geometry.kind == "asset"`) |
| Transform | `translation`, `rotation` (quaternion array or authored object), `scale`, `precision` (optional), `delta` (optional) |
| Mesh asset | `vertices`, `triangles`, `edges`, `polygons`, `uv_layout`, `material_slots`, `active_material_index`, `recipe`, `diagnostics`, `editing`, `vertex_groups`, `vertex_weights`, `edge_seams`, `smooth_triangles`, `integer_attributes` |
| Triangle | `vertices`, `uv_layers`, `corner_normals`, `corner_colors`, `material_slot` |
| Polygon | `vertices`, `uv_layers`, `corner_normals`, `corner_colors`, `normal`, `smooth`, `material_slot` |
| Material | `base_color`, `roughness`, `metallic` |

All vertices (including isolated vertices referenced by no face or edge) and all
`material_slots` (including unused slots not referenced by any face) are
preserved and validated. Data is never downgraded to triangles, stripped, or
normalized.

## Capabilities

Declared `capabilities` in `manifest.json` must exactly equal the set derived
from the scene:

| Capability | Present when |
| --- | --- |
| `triangle_meshes` | Any mesh asset has at least one triangle |
| `polygon_meshes` | Any mesh asset has at least one polygon |
| `loose_edges` | Any mesh asset has at least one edge not used as a side of a triangle or polygon |
| `hierarchy` | Any entity has a non-null `parent` |
| `corner_uvs` | Any triangle or polygon has nonempty `uv_layers` |
| `corner_normals` | Any triangle or polygon has non-null `corner_normals` |
| `corner_colors` | Any triangle or polygon has non-null `corner_colors` |
| `smooth_shading` | Any polygon has `smooth: true`, or any mesh asset has nonempty `smooth_triangles` |
| `solid_color_materials` | Scene `materials` map is nonempty |

A D25 package must contain at least one triangle or polygon (`triangles + polygons > 0`).

## Content Closure

- `roots` must be nonempty, distinct, exist in `scene.entities`, and each must have `parent: null`.
- `scene.entities` must contain exactly the union of `roots` and all their descendants.
- `scene.mesh_assets` must contain exactly the asset IDs referenced by mesh entities.
- `scene.materials` must contain exactly the non-null entity materials and all non-null entries of `mesh.material_slots` (including slots unused by faces).

## Unsupported Scene States

The following are rejected without mutating any project or existing output:

- `time_seconds != 0.0`
- Nonempty `doors`
- Non-null `active_camera`
- Nonempty `annotations`
- Camera, light, or instance entities, or non-asset mesh geometry (`cube`, `plane`)
- Scene-level dynamic/runtime/editor fields (`authoring_context`, `object_context`, `collections`, `images`, `actions`, `drivers`, `shape_keys`, `rigs`, `skin_bindings`, `constraints`, `physics_*`, `game`, `render_settings`, `previous_time_seconds`)
- Nonempty `display_exports`

## Errors and Receipt

Failures are returned via the standard operation error envelope with the `model.` prefix:

| Condition | Code |
| --- | --- |
| Invalid expected hash format or empty path | `model.invalid_request` |
| Manifest file missing | `model.manifest_missing` |
| Malformed manifest JSON, duplicate keys, unknown field, bad `scene_file` | `model.invalid_manifest` |
| Raw manifest or scene SHA-256 mismatch | `model.hash_mismatch` |
| Unsupported manifest or scene schema version | `model.unsupported_schema` |
| Unknown `scene_profile` | `model.unsupported_profile` |
| Producer does not match the selected profile | `model.unsupported_producer` |
| Non-metre scale, non-Z up axis, or non-right-handed coordinates | `model.unsupported_units` |
| Nonempty `display_exports`, unsupported entity/geometry, empty geometry, or capability mismatch | `model.unsupported_feature` |
| Scene file missing | `model.scene_missing` |
| Malformed scene JSON, duplicate keys, disallowed field, invalid corner attributes or references | `model.invalid_scene` |
| Empty, duplicate, missing, or non-top-level `roots` | `model.invalid_roots` |
| Extra entities, mesh assets, or materials outside the closure | `model.closure_mismatch` |
| Non-static scene state (nonzero time, doors, camera, annotations) | `model.unsupported_scene_state` |
| Output directory already exists | `model.output_exists` |
| Filesystem read/write failure | `model.io_error` |

On success, `counts` includes `entities`, `mesh_assets`, `vertices`, `triangles`,
and `materials`, and also includes `polygons` and `edges` whenever they are nonzero.
On failure, no output directory is created or modified, and no project revision is changed.
