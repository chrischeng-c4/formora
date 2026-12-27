# Compositor Node Graph (JSON)

This document specifies the CPU linear-light compositing node graph engine, scene storage, pixel sampling operation, and registered CLI/MCP operations implemented in `formora-core` and `formora-media`.

Implementation lives in:

- `crates/formora-core/src/composite.rs` — scene document types (`CompositeGraphDoc`, `CompositeNode`, `CompositeLink`), node type specifications, static graph validation, and cycle detection.
- `crates/formora-media/src/composite/mod.rs` — linear-light premultiplied RGBA `f32` buffer, PNG/multi-layer EXR image I/O, and CPU evaluation of all node types.
- `crates/formora-media/src/composite/operations.rs` — registered CLI/MCP operations (`composite.set_graph`, `composite.validate`, `composite.node_types`, `composite.render`, `image.sample`).

## Units, Color Space, and Conventions

- **Working color space:** linear-light IEEE 754 `f32`, **premultiplied alpha** `[r * a, g * a, b * a, a]`, evaluated deterministically on the CPU.
- **Image inputs (`image_input`, `sequence_input`):**
  - `.png` defaults to `colorspace: "srgb"` and `premultiplied: false`: RGB is decoded from IEC 61966-2-1 sRGB to linear light and premultiplied by alpha.
  - `.exr` defaults to `colorspace: "linear"` and `premultiplied: true`: channels are read directly as linear `f32`. Multi-layer EXR files support selecting a layer via `pass` (e.g. `"color"`, `"depth"`, `"normal"`, `"albedo"`, `"object_id"`, `"position"`, `"emission"`).
- **Image outputs (`composite.render`):**
  - `--format png` (default) un-premultiplies RGB, clamps to `[0.0, 1.0]`, encodes IEC 61966-2-1 sRGB, and writes RGBA8 PNG frames (`000000.png`, ...).
  - `--format exr` writes linear-light uncompressed scanline OpenEXR 2.0 `FLOAT` frames with layer `color` (`R`, `G`, `B`, `A`) preserving exact `f32` precision.
- **Frame range (`composite.render`):** **inclusive** `[start, end]`, e.g. `--start 0 --end 95` renders `96` frames (`000000.png`..`000095.png`).
- **Pixel coordinates (`image.sample`):** zero-based `(x, y)` from top-left corner, averaging `[x, x + width) × [y, y + height)` (default `1×1`). Returns both `linear: [r, g, b, a]` and `srgb: [r, g, b, a]`.
- **Determinism:** uses `libm` math and `BTreeMap`/`BTreeSet` ordering with zero `HashMap` iteration or cross-frame mutable state. Thread count (`--threads`) never changes output bytes; `--threads 1` and `--threads 8` produce identical SHA-256 hashes.
- **Dimensions:** connected image/mask inputs must match dimensions exactly unless explicitly resized with a `transform` node; mismatches fail with `composite.size_mismatch`.

## Node Types

| Type | Inputs | Outputs | Parameters |
|---|---|---|---|
| `image_input` | — | `image: image` | `path` (string, req), `pass` (string, default `"color"`), `colorspace` (`"auto"\|"srgb"\|"linear"`), `premultiplied` (bool, optional) |
| `sequence_input` | — | `image: image` | `dir` (string) or `pattern` (string, supports `{frame:06}`, `<frame:06>`, `####`), `pass` (default `"color"`), `colorspace`, `premultiplied`, `frame_offset` (i64, default `0`), `missing` (`"error"\|"black"`, default `"error"`) |
| `solid_color` | — | `image: image` | `width` (`1..=8192`, req), `height` (`1..=8192`, req), `color` (straight linear `[r,g,b,a]`, default `[0,0,0,1]`) |
| `alpha_over` | `fg: image` (req), `bg: image` (req), `mask: mask` (opt) | `image: image` | `factor` (`0..=1`, default `1.0`). Premultiplied Porter-Duff over: `out_rgb = fg_rgb + bg_rgb * (1 - fg_a)`, `out_a = fg_a + bg_a * (1 - fg_a)`. |
| `mix` | `a: image` (req), `b: image` (req), `mask: mask` (opt) | `image: image` | `mode` (`"mix"\|"add"\|"multiply"\|"screen"`, default `"mix"`), `factor` (`0..=1`, default `1.0`) |
| `exposure` | `image: image` (req), `mask: mask` (opt) | `image: image` | `stops` (finite `f64`, `-32..=32`, default `0.0`). Multiplies linear RGB by `exp2(stops)`. |
| `color_balance` | `image: image` (req), `mask: mask` (opt) | `image: image` | `lift` (`[r,g,b]`, default `[0,0,0]`), `gamma` (`[r,g,b]`, `> 0`, default `[1,1,1]`), `gain` (`[r,g,b]`, default `[1,1,1]`). Identity at `lift=0, gamma=1, gain=1`. |
| `hue_saturation` | `image: image` (req), `mask: mask` (opt) | `image: image` | `hue_degrees` (default `0.0`), `saturation` (`0..=10`, default `1.0`), `value` (`0..=10`, default `1.0`) |
| `gaussian_blur` | `image: image` (req) | `image: image` | `radius` (`0..=500`, default `0.0`). Separable normalized 1D Gaussian kernel with clamp-to-edge boundaries. |
| `transform` | `image: image` (req) | `image: image` | `width` (`1..=8192`, opt), `height` (`1..=8192`, opt), `translate_x`, `translate_y`, `rotate_degrees`, `scale_x` (`!= 0`), `scale_y` (`!= 0`). Bilinear filtering in premultiplied linear RGBA. |
| `chroma_key` | `image: image` (req) | `image: image`, `mask: mask` | `key_color` (linear `[r,g,b]`, default `[0,1,0]`), `low` (`>= 0`, default `0.15`), `high` (`>= low`, default `0.45`), `tolerance` (optional alias setting `low = 0.5*t, high = t`) |
| `color_spill` | `image: image` (req), `mask: mask` (opt) | `image: image` | `channel` (`"green"\|"blue"\|"red"`, default `"green"`), `strength` (`0..=1`, default `1.0`) |
| `box_mask` | — | `mask: mask` | `width` (`1..=8192`, req), `height` (`1..=8192`, req), `center_x`, `center_y`, `size_x`, `size_y`, `feather` (`>= 0`), `invert` (bool) |
| `ellipse_mask` | — | `mask: mask` | `width` (`1..=8192`, req), `height` (`1..=8192`, req), `center_x`, `center_y`, `radius_x`, `radius_y`, `feather` (`>= 0`), `invert` (bool) |
| `id_mask` | `image: image` (req) | `mask: mask` | `object_id` (u32, opt) or `color` (linear `[r,g,b]`, opt), `tolerance` (`>= 0`) |
| `output` | `image: image` (req) | — | Terminal sink node. Exactly one `output` node is required per graph. |

## Limits

| Rule | Limit |
|---|---|
| Nodes per graph | `1..=256` (`limit.exceeded` above 256) |
| Image/canvas dimensions | `1..=8192 × 1..=8192` (`limit.exceeded` above 8192) |
| `gaussian_blur.radius` | `0.0..=500.0` pixels |
| `exposure.stops` | `-32.0..=32.0` |
| `composite.render` threads | `1..=64` |

## Operations

| Operation | Effect | Project | Purpose |
|---|---|---|---|
| `composite.set_graph` | edit | required | Validate and create or replace a named composite node graph. Rejects invalid graphs with exit 1 and leaves `revision` unchanged. |
| `composite.validate` | query | required | Check missing inputs, socket types, cycles, size mismatches, and missing input files on disk. Returns `ok: true, result.passed: false` and exit 2 when issues are found. |
| `composite.node_types` | query | none | List all node types, input/output sockets, and parameter schemas. |
| `composite.render` | external | required | Evaluate a graph over inclusive frame range `[start, end]` and atomically write frames (`000000.png` or `000000.exr`). |
| `image.sample` | query | none | Sample a pixel or rectangular region average from a PNG or EXR file, returning both `linear` and `srgb` RGBA. |

## Error Codes

| Code | Meaning |
|---|---|
| `composite.cycle` | The graph contains a cycle; message and `details.cycle` list the cycle node IDs. |
| `composite.invalid_parameter` | A node parameter is missing, wrong type, non-finite, or out of range. |
| `composite.missing_input` | A required node input is unconnected, an `output` node is missing/duplicated, or a link names an unknown node/socket. |
| `composite.not_found` | No composite graph with this ID exists in the project. |
| `composite.size_mismatch` | Connected images or masks differ in dimensions without a `transform` resize node. |
| `composite.type_mismatch` | A link connects incompatible socket types (`image` vs `mask`). |
| `composite.unknown_node` | A node specifies an unknown node `type`. |
| `limit.exceeded` | Graph exceeds 256 nodes or 8192×8192 dimensions. |
