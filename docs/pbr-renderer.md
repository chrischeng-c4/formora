# GLB renderer

`render-glb` draws a glTF 2.0 binary file (`.glb`) to a PNG without a window.
GLB parsing lives outside the unified renderer core in `formora-render`'s `glb` module (re-exported at `pbr_renderer::glb`).
`preview-glb` opens the same scene in an interactive window.
Both need the `preview` feature and a GPU (Metal, Vulkan or DirectX 12).

```sh
cargo build --locked --features preview
./target/debug/formora render-glb --glb model.glb --output model.png
./target/debug/formora preview-glb --glb model.glb
```

## Result

`render-glb` writes an 8-bit sRGB RGBA PNG, creates the output folder if needed
and prints one JSON report on stdout: `output`, `width`, `height`, `gpu`,
`meshes`, `primitives`, `triangles`, `textures`, `total_ms`, `gpu_render_ms`,
`camera_distance` and `max_ndc_fill` (how much of the frame the bounding box
fills, `1.0` = to the edge).

| Exit code | Meaning | Output |
|---|---|---|
| 0 | Success | `render-glb`: the report. `preview-glb`: nothing |
| 1 | The input or the GPU failed | `{"error": "..."}` on stdout |
| 64 | Usage error: unknown or missing option, value out of range | Message and usage on stderr |

A build without the `preview` feature exits 1 with an error.
`--output` must not be the input file, or a hard or symbolic link to it. The PNG
is written beside the output and then renamed over it, so a link at the output
path is replaced and its target is not changed. An existing output must be a
regular file.

The camera distance, the clipping planes, the shadow map and the occlusion
radius follow the size of the scene, so a 1 cm part and a 1 km site both fill
the frame.

## Options

| Option | Default | Meaning |
|---|---|---|
| `--width`, `--height` | 1920 x 1080 (`preview-glb`: 1440 x 900) | Pixels, 1 to 8192 |
| `--azimuth` | -132 | Camera direction seen from the target, in degrees: 0 = +X, 90 = +Y |
| `--elevation` | 32 | Camera angle above the horizon, in degrees |
| `--dist-scale` | 1 | Multiplies the distance that fits the scene in the frame (minimum 0.1) |
| `--lens` | 42 | Focal length in mm for a 36 mm wide sensor (minimum 12) |
| `--sun-azim` | 135 | Sun compass bearing in degrees: 0 = +Y, 90 = +X |
| `--sun-elev` | 24 | Sun angle above the horizon, in degrees (used from 2 to 89) |
| `--sun-intensity` | 1 | Multiplier on sun light |
| `--sky-strength` | 1 | Multiplier on sky light |
| `--exposure` | -0.25 | Exposure in EV stops, applied before tone mapping |
| `--ocean-horizon` | off | Draw a water plane at Z = -0.08 m with distance haze |
| `--focus-core` | off | Frame the scene without backdrop meshes (see "Name hints") |
| `--no-ssao` | off | Turn off screen-space ambient occlusion |
| `--backdrop` | `sky` | `sky` or `studio` |

Numbers must be finite and from -1e6 to 1e6.

In the window: drag to orbit, right-drag to pan, scroll to zoom, Shift-drag to
move the sun, `O` water plane, `B` backdrop, `R` reset, Escape to close.
`S` saves `formora-pbr-capture.png` in the system temporary folder.

## Units and axes

Lengths are metres, as in glTF. The file is right-handed Y-up. Formora converts
it to right-handed Z-up: `(x, y, z)` becomes `(x, -z, y)`.

Geometry far from the origin keeps its detail: vertices are stored relative to
the centre of the scene. Parts that are themselves thousands of kilometres apart
still lose precision.

## Supported

- Node transforms (matrix or translation, rotation, scale) and instanced meshes.
- Triangle lists with `POSITION`, `NORMAL`, `TANGENT`, `TEXCOORD_0`, `COLOR_0`
  and 8, 16 or 32-bit indices. Missing normals and tangents are computed.
- Metallic-roughness materials: base color, metallic-roughness and normal
  textures; base color, metallic, roughness, normal scale and emissive factors;
  `OPAQUE`, `MASK` and `BLEND`; double-sided.
- Embedded PNG images, with the wrap mode and magnification filter of each
  texture.
- The default material for a primitive that names none.
- The `KHR_mesh_quantization` extension.
- One sun with shadows, procedural sky light, SSAO, 4x MSAA, AgX tone mapping.

## Not supported

These are errors:

- A required extension (`extensionsRequired`) other than the one above, for
  example Draco compression. The error names it.
- Sparse accessors, and accessors without a `bufferView`.
- Buffers outside the BIN chunk (`uri`).
- Images that are not PNG (for example JPEG or KTX2) when a material uses them.
- A node graph that is not a forest: a cycle, or a node with two parents.
- A position, normal, texture coordinate, tangent, color or transform that is
  not finite.
- An index, material, mesh, node or scene reference that does not exist.

These are ignored without an error, so the picture can differ from other viewers:

- Primitives that are not triangle lists (points, lines, strips, fans).
- Occlusion and emissive textures, `TEXCOORD_1` and later, extensions
  that the file does not require, skins, morph targets, animation, and cameras
  and lights in the file.
- `BLEND` surfaces are not sorted by depth.

## Name hints

The renderer reads material and node names. This is a heuristic, not part of glTF.

- A material name containing `water`, `ocean`, `sea`, `river`, `lake`, `harbor`
  or `canal` renders as water.
- `glass`, `tower` or `landmark` renders smoother.
- `terrain`, `ground`, `ortho`, `dem`, `park` or `forest` renders rougher.
- A node or material name containing `ocean`, `sea_plane` or `backdrop` marks a
  backdrop mesh for `--focus-core` and `--ocean-horizon`.

## Limits

A GLB is treated as untrusted input. Passing a limit is an error that names it.

| Limit | Value |
|---|---|
| File size | 2 GiB |
| JSON chunk | 256 MiB |
| Texture side | 16384 px, and the GPU's own limit |
| Decoded textures in total, without mipmaps | 2 GiB |
| Node depth | 1024 |
| Primitives, counted once for each node that draws them | 1,000,000 |
| Vertices, counted the same way | 40,000,000 |
| Indices, counted the same way | 200,000,000 |
| World coordinate | 1e12 m from the origin on each axis |
| Output side | 8192 px, and the GPU's own limit |

Node and material names longer than 256 characters are cut.
These limits bound what a file can ask for. A scene near them still needs that
much memory, and can fail on a smaller machine.
