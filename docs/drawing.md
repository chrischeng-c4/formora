# 2D Stroke Drawing and Frame-by-Frame Animation

Drawings store layered 2D vector strokes on a pixel canvas with sparse frame-by-frame keyframes, deterministic arc-length stroke interpolation, Ramer-Douglas-Peucker simplification, Laplacian smoothing, and clean-room 8x8 supersampled CPU rasterization to transparent RGBA8 PNG frames.

Implementation lives in:

- `crates/formora-core/src/drawing.rs` — scene data model (`Scene::drawings`), limits, validation, and coordinate/color types.
- `crates/formora-media/src/drawing.rs` — stroke editing (`move`, `delete`, `simplify`, `smooth`), arc-length resampling, and keyframe interpolation.
- `crates/formora-media/src/raster.rs` — deterministic clean-room 8x8 supersampled CPU rasterizer, even-odd fills, butt-capped pressure-scaled strokes, onion-skin preview compositing, and PNG encoding.
- `crates/formora-media/src/operations.rs` — registered `drawing.*` operations.

## Units, Axes, and Conventions

- **Canvas coordinates:** pixels, origin `(0, 0)` at the **top-left**, `+X` right, `+Y` downward.
  This is a 2D canvas coordinate system, distinct from the 3D scene coordinate system (metres, Z up).
- **Points:** accepted as `[x, y]` (default `pressure = 1.0`), `[x, y, pressure]`, or `{ "x": ..., "y": ..., "pressure": ... }`.
  - `pressure` is in `[0.0, 1.0]`. Local stroke width at a point is `width * pressure`.
- **Colors:** straight RGBA floats in `[0.0, 1.0]` (`[r, g, b, a]`). Output PNGs are transparent RGBA8 (`color_type = Rgba`, `bit_depth = 8`), initialized to `[0, 0, 0, 0]`.
- **Layer order and visibility:** layers render bottom-to-top in list order. Each layer has `opacity` in `[0.0, 1.0]` and `visible` (`bool`).
  - Effective stroke/fill alpha on a layer is `alpha * layer.opacity`.
  - `drawing.query` and `drawing.render` include only visible layers.
- **Keyframe hold:** sparse keyframes are keyed by zero-based integer frame `u64`.
  On each layer, the keyframe at `f0` holds unchanged for every frame `f >= f0` until the next keyframe `f1 > f0`.
  If no keyframe exists at or before `f`, that layer contributes no strokes on frame `f`.
- **Fills and stroke caps:**
  - When `closed` is `true` and `fill` is set, the interior is rasterized first using the **even-odd** winding rule.
  - When `width > 0.0`, segments are rasterized on top with **flat (butt) caps** and local width `width * pressure`.
  - Overlapping segments within the same stroke are unioned via a per-pixel 64-bit subpixel mask (`8x8`) so semi-transparent strokes do not double-darken at corners.
- **Rasterization:** strip-based (64-row bands) clean-room CPU rasterizer with deterministic `8x8` supersampling (`64` subpixels per pixel) and premultiplied `f64` Porter-Duff src-over compositing.
  - No GPU, window, `unsafe`, `HashMap`, or threads are used.
  - Identical inputs produce byte-identical PNG output and identical SHA-256 hashes.
- **Onion skinning:** `onion_before` and `onion_after` on `drawing.render` are preview-only options that never mutate the project. Previous frames are tinted cool blue and subsequent frames warm amber with decaying alpha behind the current frame.
- **Interpolation:** `drawing.interpolate` pairs strokes by index between exact keyframes `from` and `to` on `layer`.
  - When paired strokes have different point counts, both are resampled by cumulative arc length (`libm::hypot`) to `max(len_a, len_b)` points before linear interpolation of coordinates, pressure, width, color, and fill.
  - If the two keyframes have different stroke counts, returns `drawing.stroke_mismatch` without changing the project revision.
- **Editing:** `drawing.edit_strokes` locates all requested stroke IDs across layers and keyframes in the drawing.
  - `move`: translates points by `offset: [dx, dy]`.
  - `delete`: removes matched strokes (preserving empty keyframe entries so hold semantics clear prior frames).
  - `simplify`: iterative Ramer-Douglas-Peucker with perpendicular distance threshold `tolerance` (default `0.5`, finite, `>= 0.0`).
  - `smooth`: deterministic Laplacian smoothing (`iterations`, default `1`, range `1..=100`); open stroke endpoints remain fixed.

## Limits

| Rule | Limit |
|---|---|
| Drawing ID, Layer name, Stroke ID | `1..=128` ASCII `A-Z a-z 0-9 _ -` |
| Canvas `width`, `height` | `1..=8192` pixels |
| Points per stroke | `1..=100_000` |
| Total points per drawing | `<= 1_000_000` |
| `pressure`, `opacity`, color channels | Finite, `0.0..=1.0` |
| Stroke `width`, `tolerance` | Finite, `>= 0.0` |
| Smooth `iterations` | `1..=100` |
| Interpolate intermediate frames `to - from - 1` | `<= 10_000` frames per call |
| Render frame span `end - start + 1` | `<= 10_000` frames per call (inclusive `start..=end`) |
| `onion_before`, `onion_after` | `<= 32` frames |

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `drawing.create` | edit | Create a 2D drawing canvas with dimensions and optional layers (defaults to layer `"ink"`). |
| `drawing.add_strokes` | edit | Append strokes to a layer keyframe (creating the layer if absent; assigning deterministic `sN` IDs when omitted). |
| `drawing.edit_strokes` | edit | Move, delete, simplify (RDP), or smooth strokes by ID. |
| `drawing.interpolate` | edit | Generate intermediate keyframes between `from` and `to` on a layer using arc-length resampling. |
| `drawing.render` | external | Render inclusive frame range `start..=end` to transparent RGBA8 PNG files (`000000.png`..), optionally with onion skinning. |
| `drawing.query` | query | Return stroke count, point count, total length, bounding box, and active strokes at a frame. |

## Error Codes

| Code | Meaning |
|---|---|
| `drawing.already_exists` | A drawing already has this ID. |
| `drawing.not_found` | No drawing has this ID. |
| `drawing.layer_not_found` | No layer with this name exists in the drawing. |
| `drawing.stroke_not_found` | A requested stroke ID does not exist in the drawing. |
| `drawing.stroke_mismatch` | Keyframes being interpolated have different stroke counts. |
| `drawing.invalid_point` | A point, pressure, width, color, or offset value is non-finite, empty, or out of range. |
| `drawing.limit_exceeded` | A drawing exceeded its point count limit (100,000 per stroke or 1,000,000 per drawing). |
