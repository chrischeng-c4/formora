# Headless rendering

Formora renders offscreen images from an [evaluated scene](evaluated-scene.md) without opening a window.
For multi-layer 32-bit float OpenEXR output, AOV passes, and color management (`standard`, `agx`, `raw`, exposure, white balance), see [color-management.md](color-management.md).
The unified rendering core lives in `formora-render` (`crates/formora-render/src/core/`) in three layers:

1. **CPU extraction** (`crates/formora-render/src/core/extract.rs`): converts an `EvaluatedScene` into deterministic GPU-ready vertices, lights, bounds, object IDs, and triangle-aligned buffer batch ranges with no GPU dependency.
2. **GPU resources** (`crates/formora-render/src/core/gpu.rs`): manages `wgpu` adapters, devices, limits, centralized pipeline creation, and batched buffer uploads when vertex streams exceed `max_buffer_size`.
3. **Pass graph** (`crates/formora-render/src/core/gpu.rs`, `crates/formora-render/src/core/unified.wgsl`, `crates/formora-render/src/core/unlit.wgsl`): uses internal HDR format `Rgba16Float` for color, unlit, normal, and wireframe passes (and exact `Rgba8Unorm` for un-quantized `object_id` and 16-bit packed `depth`), followed by a deterministic output pass to RGBA8/Gray16 PNG.

When no graphics adapter is present (or built without `preview`), `--engine auto` falls back to the deterministic CPU rasterizer.

Conventions: metres, right-handed axes, **Z up**, column-vector matrices.

## Operations

- `render.image` (`formora render image`): render one view and one pass to a PNG file.
- `render.contact_sheet` (`formora render contact-sheet`): render up to 16 views into a grid PNG.
- `render.info` (`formora render info`): report available GPU adapters, device limits, supported features, internal HDR format, and supported passes (works without a project; exits 0 with an empty adapter list when none exist).
- `render.settings` (`formora render settings`): store real-time render settings (`quality`, `exposure`, `ssao`, `shadows`) in the project.

`render.image` and `render.contact_sheet` read only the `EvaluatedScene` (hidden elements are omitted; expanded instances and evaluator outputs are rendered; a hidden camera still looks).

### `render.image`

```sh
formora render image --project room.formora --view front --passes color --output out.png --width 1024 --height 1024 --engine auto
```

| Field | Default | Meaning |
|---|---|---|
| `output` | required | Output PNG path (must be outside the project folder; parent folder must exist) |
| `overwrite` | `false` | Replace an existing output file |
| `width`, `height` | `1024` | Image dimensions in pixels, `16..=8192`, checked before allocating memory |
| `view` | active camera, or `front` | `front`, `back`, `left`, `right`, `top`, `bottom`, `iso`, or `camera:<id>` |
| `passes` | `["color"]` | List of passes (`color`, `unlit`, `depth`, `normal`, `object_id`, `wireframe`). Writes exactly 1 pass per call; passing more than 1 returns `render.pass_unsupported` |
| `engine` | `auto` | `auto` (GPU if available, else CPU), `cpu` (always CPU rasterizer), or `gpu` (require GPU adapter) |
| `cluster_lod` | `false` | Enable cluster-LOD culling and drawing for visible meshes with a built `FORLOD\0` asset (see [lod.md](lod.md)) |
| `pixel_error` | `1.0` | Maximum projected screen-space error in pixels (`>= 0.0`, finite) when `cluster_lod` is `true` |
| `occlusion_culling` | `true` | Enable two-phase Hi-Z occlusion culling when `cluster_lod` is `true` |

Result fields:

| Field | Present | Meaning |
|---|---|---|
| `output` | always | Output PNG path |
| `width`, `height` | always | Image dimensions in pixels |
| `view` | always | Resolved view name (`front`, `iso`, `camera:<id>`, etc.) |
| `pass` | always | Rendered pass name |
| `engine` | always | Actual engine used: `"cpu"` or `"gpu"` |
| `gpu` | when `engine == "gpu"` | Graphics adapter description |
| `near`, `far` | when `pass == "depth"` | Camera clipping distances in metres for linear depth decoding |
| `object_ids` | when `pass == "object_id"` | Sorted map from `"#rrggbb"` hex color to `EvaluatedScene` element ID |
| `clusters_total` | when `cluster_lod == true` | Total DAG clusters across all visible cluster-LOD mesh instances |
| `clusters_drawn` | when `cluster_lod == true` | Clusters surviving frustum culling, LOD cut selection, and (when enabled) Hi-Z occlusion culling |
| `triangles_drawn` | when `cluster_lod == true` | Sum of triangles in the drawn clusters |

### `render.contact_sheet`

```sh
formora render contact-sheet --project room.formora --views front,right,top,iso --output sheet.png --cell-size 512 --passes color --engine auto
```

| Field | Default | Meaning |
|---|---|---|
| `output` | required | Output PNG path (must be outside the project folder; parent folder must exist) |
| `overwrite` | `false` | Replace an existing output file |
| `views` | `["front", "right", "top", "iso"]` | 1 to 16 views using the same syntax as `render.image` |
| `cell_size` | `512` | Width and height of each cell in pixels (`16..=8192`) |
| `passes` | `["color"]` | Single pass (same rules as `render.image`) |
| `engine` | `auto` | `auto`, `cpu`, or `gpu` |

Layout: for `N` views, `columns = ceil(sqrt(N))` and `rows = ceil(N / columns)`.
For 4 views with `cell_size = 512`, the output is a 2x2 grid of `1024x1024` pixels.
Total output width (`columns * cell_size`) and height (`rows * cell_size`) must each be within `16..=8192` pixels (checked before allocating memory).
Each cell is rendered with the same framing and rasterizer as `render.image`, so its pixels match `render.image` for the same view, size, pass, and engine.

### `render.info`

```sh
formora render info
```

Needs no project. Reports `adapters` (each with `name`, `vendor`, `device`, `device_type`, `backend`, `driver`, `driver_info`, `limits`, and `features`), `default_engine` (`"gpu"` or `"cpu"`), `max_image_side` (`8192`), `hdr_format` (`"Rgba16Float"`), and supported `passes`. Exits 0 even when no adapter is available (`adapters: []`, `default_engine: "cpu"`).

### `render.settings`

```sh
formora render settings --project room.formora --input '{"quality":"high"}'
```

Stores real-time render settings on `Scene.render_settings` (omitted when unset so existing `project.json` files remain byte-identical). Supports `--dry-run`, `--expect-revision`, and undo/redo.

| Field | Default | Meaning |
|---|---|---|
| `quality` | `"medium"` | Preset: `"low"`, `"medium"`, `"high"`, or `"ultra"` |
| `exposure` | `0.0` | Exposure offset in EV stops (`-20.0..=20.0`, finite) |
| `ssao` | `true` | Enable screen-space ambient occlusion when supported |
| `shadows` | `true` | Enable directional shadows when supported |

## Views and auto-framing

Named views use orthographic projection centered on the world-space axis-aligned bounding box of all visible geometry in the evaluated scene:

| View | Camera looks along | Camera up |
|---|---|---|
| `front` | `+Y` (camera on `-Y` side) | `+Z` |
| `back` | `-Y` (camera on `+Y` side) | `+Z` |
| `right` | `-X` (camera on `+X` side) | `+Z` |
| `left` | `+X` (camera on `-X` side) | `+Z` |
| `top` | `-Z` (camera on `+Z` side) | `+Y` |
| `bottom` | `+Z` (camera on `-Z` side) | `-Y` |
| `iso` | `(-1, 1, -1)` normalized | `+Z` |

Auto-framing projects all 8 corners of the scene's world bounding box onto the view basis `(right, up, forward)` around the box center to obtain half-extents `(half_w, half_h)` and adds a **10% margin**:

- `padded_w = max(half_w, 1e-4) * 1.1`
- `padded_h = max(half_h, 1e-4) * 1.1`
- Aspect ratio `a = width / height` is preserved by setting `ortho_half_w = max(padded_w, padded_h * a)` and `ortho_half_h = max(padded_h, padded_w / a)`.

For a `1 x 1 x 1` m cube viewed from `front` on a square `W x W` image, the cube spans `[-1/1.1, +1/1.1]` in both axes and covers `W^2 / 1.21` pixels (~82.64%).

`camera:<id>` uses the referenced `EntityKind::Camera` element's world transform and perspective projection (`vertical_fov_degrees`, `near`, `far`).

## Passes

| Pass | PNG format | Encoding |
|---|---|---|
| `color` | 8-bit RGBA | Simple shading with a fixed directional light (plus visible scene lights when present), rendered via internal `Rgba16Float` HDR target and encoded to sRGB |
| `unlit` | 8-bit RGBA | Unlit linear base color (or sampled sRGB texture with nearest clamp and single V flip) multiplied by linear factor, encoded to sRGB once with no lighting, PBR, or tone mapping |
| `depth` | 16-bit grayscale (big-endian) | Linear camera-space depth `z` in metres mapped over `[near, far]` to `[0, 65535]`: `d = near + (pixel / 65535) * (far - near)`. Background is `65535`. |
| `normal` | 8-bit RGBA | World-space unit normal `n` mapped via `(n + 1) / 2` to `[0, 255]`. Background is `(0, 0, 0, 255)`. |
| `object_id` | 8-bit RGBA, no anti-aliasing | Deterministic non-zero RGB per visible drawable element in `EvaluatedScene` ID order; `result.object_ids` maps `"#rrggbb"` to element ID. Background is `(0, 0, 0, 255)`. |
| `wireframe` | 8-bit RGBA | Depth-tested triangle edges over a dark fill and background |

## Engines and determinism

- `cpu`: pure-Rust software rasterizer using `libm` for transcendental/rounding math. Identical input produces bit-identical PNG bytes across runs on the same platform.
- `gpu`: unified offscreen `wgpu` renderer (`formora-render` `core/`) supporting all 6 passes with matching camera projection, automatic triangle-aligned vertex buffer splitting when exceeding `max_buffer_size`, and internal `Rgba16Float` HDR format. Rendering twice with the same adapter and input produces byte-identical RGBA8 PNG output.
- `auto`: uses GPU when built with `preview` and a hardware/software adapter is available, otherwise falls back to `cpu`. `result.engine` reports `"gpu"` or `"cpu"`.

## Limits and errors

All size and triangle limits are checked before allocating pixel or vertex buffers. Failing calls exit with code 1 and create no output file.

| Condition | Error code | Path |
|---|---|---|
| Width, height, cell size, or total contact-sheet size outside `16..=8192` | `render.size_limit` | `/width`, `/height`, `/cell_size`, or `/views` |
| More than 16 views in `render.contact_sheet` | `limit.exceeded` | `/views` |
| More than 1 pass in `passes` | `render.pass_unsupported` | `/passes` |
| Scene has no visible drawable geometry | `render.empty_scene` | `""` |
| Scene has more than `2,000,000` visible triangles | `limit.exceeded` | `""` |
| `engine: "gpu"` with no adapter available | `render.no_adapter` | `""` |
| More than `1,000,000` visible clusters when `cluster_lod` is `true` | `lod.cluster_limit` | `""` |
| Visible mesh changed since `lod.build` when `cluster_lod` is `true` | `lod.stale` | `/mesh` |
| Negative or non-finite `pixel_error` | `input.invalid` | `/pixel_error` |
| `camera:<id>` refers to a missing entity | `camera.not_found` | `/view` or `/views/N` |
| `camera:<id>` refers to a non-camera entity, or unknown view name | `input.invalid` | `/view` or `/views/N` |
| Output exists and `overwrite` is `false` | `render.output_exists` | `/output` |
| Output is inside the project folder | `input.invalid` | `/output` |
| Output parent directory does not exist, or write fails | `render.failed` | `/output` |
