# Painting

Formora provides deterministic authoring operations for vertex colors, vertex weights (groups), and texture painting backed by content-addressed 8-bit sRGB RGBA PNG assets.

All 3D positions and brush radii are `f64` in metres, right-handed, Z up. Color and weight values are dimensionless `f64` in `[0.0, 1.0]`. All math uses `libm` (`pow`, `sqrt`, `round`) and ordered maps (`BTreeMap`, `BTreeSet`) so output is reproducible across platforms and never depends on hash map iteration or threads.

## Operations

All six operations are defined once in `formora-mesh` and exposed through `ops run`, MCP, and generated `formora paint <action>` CLI commands.

| Operation | CLI | Effect | Purpose |
|---|---|---|---|
| `paint.vertex_color` | `formora paint vertex-color` | edit | Fill or brush linear RGBA colors onto a corner `Vec4` layer |
| `paint.weight` | `formora paint weight` | edit | Set or blend vertex group weights by fill, map, gradient, or 3D strokes |
| `paint.weight_normalize` | `formora paint weight-normalize` | edit | Prune each vertex to at most `max_influences` groups and normalize positive sums to `1.0` |
| `paint.image_create` | `formora paint image-create` | edit | Create a deterministic 8-bit sRGB RGBA PNG image asset in `assets/<sha256>` |
| `paint.texture` | `formora paint texture` | edit | Fill or paint 3D object-space strokes onto a project image through a mesh UV layer |
| `paint.image_export` | `formora paint image-export` | external | Export a stored image asset to a PNG file |

## Storage

### Vertex Colors

- Stored on `Mesh` as a `Domain::Corner`, `AttributeType::Vec4` layer.
- Default layer name is `color` (matching `mesh::topology::conversion` and `formora-io`).
- Values are linear RGBA `[r, g, b, a]` with straight alpha, each component finite in `[0.0, 1.0]`.

### Vertex Groups and Weights (Contract for Skinning `#160`)

- Stored canonically on `Mesh` as `Domain::Vertex`, `AttributeType::F64` layers named `weight:<group>`.
- Group names are valid scene IDs (`1..=128` ASCII bytes of `A-Z a-z 0-9 _ -`). With the `weight:` prefix (7 bytes), layer names stay within `MAX_LAYER_NAME` (160 bytes).
- Values are finite `f64` weights in `[0.0, 1.0]`.
- Skinning (`#160`) reads these layers directly (group name == bone name) with no duplicate weight storage.
- `formora_core::mesh::topology` exposes canonical helpers: `VERTEX_GROUP_PREFIX`, `vertex_group_layer_name`, `vertex_groups`, `vertex_group_weights`, `vertex_group_weight`, `vertex_weights_for`, `ensure_vertex_group`, `set_vertex_group_weight`, and `remove_vertex_group`.

### Images

- Stored in `Scene::images` (`BTreeMap<String, ImageAsset>`) and omitted from `project.json` when empty so existing project documents remain byte-identical.
- Each `ImageAsset` records `asset` (64-char lowercase SHA-256 hex digest pointing to `assets/<sha256>`), `width`, `height`, and `color_space` (`"srgb"`).
- Asset bytes are deterministic 8-bit sRGB RGBA PNG files.

## Color Space (IEC 61966-2-1)

Blending is always performed in **linear RGBA** `[0.0, 1.0]`. Conversion to and from stored 8-bit sRGB PNG bytes uses `libm::pow` and `libm::round`:

- Linear to sRGB (RGB channels only; alpha remains linear):
  - If `c <= 0.0031308`: `s = 12.92 * c`
  - Else: `s = 1.055 * pow(c, 1.0 / 2.4) - 0.055`
  - Quantized byte: `round(clamp(s, 0.0, 1.0) * 255.0) as u8`
- sRGB to linear (RGB channels only; alpha remains linear):
  - Let `s = byte / 255.0`
  - If `s <= 0.04045`: `c = s / 12.92`
  - Else: `c = pow((s + 0.055) / 1.055, 2.4)`

Pixels not modified by a `paint.texture` call keep their original stored bytes without round-tripping through linear space.

## Blend Modes and Falloff

For effective blend weight `w = falloff(d, radius) * strength` in `[0.0, 1.0]`:

| Blend Mode | Formula (per channel, clamped to `[0.0, 1.0]`) |
|---|---|
| `mix` (default) | `dst * (1.0 - w) + src * w` |
| `add` | `clamp(dst + src * w, 0.0, 1.0)` |
| `multiply` | `dst * (1.0 - w + src * w)` |
| `subtract` | `clamp(dst - src * w, 0.0, 1.0)` |

| Falloff | Formula for 3D distance `d` and radius `r > 0` |
|---|---|
| `linear` (default) | `clamp(1.0 - d / r, 0.0, 1.0)` (`0.5` at `d = r / 2`; `0.0` at `d >= r`) |
| `smooth` | `t * t * (3.0 - 2.0 * t)` where `t = clamp(1.0 - d / r, 0.0, 1.0)` |
| `constant` | `1.0` if `d < r`, else `0.0` |

When `w == 0.0`, the target corner, vertex, or texel is skipped so untouched values stay bit-identical.

For a stroke with 1 point, `d` is the Euclidean distance to that point. For a stroke with 2 or more points, `d` is the minimum Euclidean distance to the consecutive line segments in the polyline.

## Texture Rasterization and Seam Bleed

- UV coordinates `[u, v]` map `[0, 1] x [0, 1]` onto image pixel centers:
  - `u = (px + 0.5) / width`
  - `v = 1.0 - (py + 0.5) / height`
- Triangles from `formora_mesh::triangulate` are rasterized with edge tolerance `1e-9` so shared diagonals and unit-plane boundaries cover every texel inside `[0, 1]^2` without gaps.
- Within a single stroke, each covered texel stores the minimum 3D distance across all triangles so shared edges are never double-blended.
- After rasterization, deterministic 8-neighbor pull-dilation extends painted texels into unwritten gutter pixels for `bleed` iterations (default `4`, range `0..=64`). Each ring reads only the previous ring in `(y, x)` order and writes the linear-space average of written 8-neighbors.

## Weight Normalization

`paint.weight_normalize` processes each target vertex independently:

1. Collect all positive (`w > 0.0`) weights across the target groups (`groups`, or all `weight:*` layers on the mesh by default).
2. Sort descending by weight (`total_cmp`), tie-breaking ascending by group name.
3. Zero out any entries beyond index `max_influences` (default `4`, must be `>= 1`).
4. Divide remaining positive weights by their sum so the resulting sum is `1.0` (error `<= 1e-9`).

Vertices with no positive weights remain unchanged at `0.0`.

## Limits

| Limit | Value | Error on Violation |
|---|---|---|
| Image width / height | `1..=8192` px | `0` -> `paint.invalid_value`, `> 8192` -> `paint.limit_exceeded` (checked before allocation) |
| Color / weight / strength components | finite, `[0.0, 1.0]` | `paint.invalid_value` |
| Stroke radius | finite, `> 0.0` m | `paint.invalid_value` |
| Texture bleed | `0..=64` px | `paint.invalid_value` |
| Weight `max_influences` | `>= 1` | `paint.invalid_value` |
| Mesh layer count | `64` (from [Mesh](mesh.md#limits)) | `mesh.limit_exceeded` |

## Error Codes

| Code | Meaning |
|---|---|
| `paint.image_exists` | An image with this ID already exists and `overwrite` is false. |
| `paint.image_not_found` | No image with this ID exists in the project. |
| `paint.invalid_value` | A color, weight, radius, strength, dimension, bleed, gradient, or stroke value is invalid or out of range. |
| `paint.limit_exceeded` | An image dimension exceeds the maximum of `8192` px. |
| `uv.layer_not_found` | The requested corner `Vec2` UV layer does not exist on the mesh. |
| `mesh.not_found` | Mesh asset does not exist in the project. |
| `mesh.attribute_mismatch` | Existing layer has a different domain or type. |
| `mesh.selection_not_found` | Named selection does not exist on the mesh. |
| `mesh.invalid_selector` | Selector syntax or domain is invalid. |
| `io.output_exists` | Export destination already exists and `overwrite` is false. |
