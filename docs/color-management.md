# Color management, render passes, and OpenEXR

Formora renders scene-linear RGB radiance in **Rec.709** primaries (`D65` white point) and applies explicit view transforms only when converting to display-referred output formats such as 8-bit PNG.

Conventions: metres, right-handed axes, **Z up**, linear scene-referred `f32` for `.exr`, display-referred sRGB/raw `u8` for `.png`. All transcendental functions use `libm` so results are deterministic across platforms.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `render.image` (`--passes`) | `external` | Render one or more AOV passes to a multi-layer 32-bit float `.exr`, or a single pass to `.png` |
| `color.set_view` | `edit` | Store project view transform, exposure (EV), and white balance (Kelvin) on `Scene.color_view` |
| `image.convert` | `external` | Extract a layer from `.exr` (or `.png`), apply a view transform and exposure, and write `.png` (or `.exr`) |
| `image.info` | `query` | Report image format, dimensions, layers, channels, and per-channel min/max/mean statistics |

### `color.set_view`

```sh
formora color set-view --project scene.formora --transform standard --exposure 0 --white-balance-kelvin 6500
```

Stores view settings on `Scene.color_view` (omitted from `project.json` when unset so existing projects remain byte-identical). Supports `--dry-run`, `--expect-revision`, and undo/redo.

| Field | Default | Range | Meaning |
|---|---|---|---|
| `transform` | `"standard"` | `"standard"`, `"agx"`, `"raw"` | View transform applied when writing display PNGs |
| `exposure` | `0.0` | `-32.0..=32.0` (finite) | Exposure offset in EV stops (`gain = 2^exposure`) |
| `white_balance_kelvin` | `6500.0` | `1000.0..=40000.0` (finite) | Correlated color temperature (CCT) in Kelvin adapted to D65 |

### `image.convert`

```sh
formora image convert --file shot.exr --layer color --transform standard --exposure 0 --output shot.png
```

| Field | Default | Meaning |
|---|---|---|
| `file` | required | Source image (`.exr` or `.png`) |
| `output` | required | Destination image (`.png` or `.exr`) |
| `layer` | `"color"` | Layer name to extract from multi-layer `.exr` |
| `transform` | `"standard"` | View transform (`standard`, `agx`, `raw`) applied when writing `.png` |
| `exposure` | `0.0` | Exposure offset in EV stops (`-32.0..=32.0`, finite) |
| `white_balance_kelvin` | `6500.0` | White balance temperature in Kelvin (`1000.0..=40000.0`, finite) |
| `overwrite` | `false` | Replace an existing output file |

### `image.info`

```sh
formora image info --file shot.exr
```

Needs no project. Reports `file`, `format` (`"exr"` or `"png"`), `width`, `height`, `channel_count`, and `layers` (each with `name` and `channels`, where each channel reports `name`, `min`, `max`, `mean`, `finite_count`, and `non_finite_count`).

## Color management pipeline

All scene-linear color values use Rec.709 primaries with D65 white point. When converting to display PNG:

1. **White balance**: Von Kries / Bradford-style diagonal chromatic adaptation from `white_balance_kelvin` to `6500K` (D65). At `6500.0K`, the scale factor is strictly `(1.0, 1.0, 1.0)`.
2. **Exposure**: Multiply linear RGB by `2^exposure` (using `libm::exp2`). At `exposure = 0.0`, the gain is strictly `1.0`.
3. **View transform**:
   - **`standard`**: Clamp linear RGB to `[0.0, 1.0]`, apply the IEC 61966-2-1 sRGB transfer function (`<= 0.0031308 ? 12.92 * x : 1.055 * x^(1/2.4) - 0.055`), and quantize with `round(v * 255.0)`.
     - Linear `0.18` at `exposure = 0.0` produces byte `118` (`118 ± 1`).
     - Linear `0.18` at `exposure = +1.0` (`0.36`) produces byte `162` (`162 ± 1`).
   - **`agx`**: Clean-room implementation of Troy Sobotka's AgX tone mapping transform (source: public AgX specification and reference math by Troy Sobotka, MIT license, <https://github.com/sobotka/AgX>):
     1. Clamp negative values to `0.0`.
     2. Apply the AgX Rec.709 inset matrix to compress high-saturation primaries inside the AgX working gamut.
     3. Encode into AgX log2 space over `[-12.47393, +4.026069]` EV (`clamp((log2(max(x, 1e-10)) - min_ev) / (max_ev - min_ev), 0.0, 1.0)`).
     4. Apply the 6th-order polynomial default contrast sigmoid approximation:
        `p(x) = (((((15.5*x - 40.14)*x + 31.96)*x - 6.868)*x + 0.4298)*x + 0.1191)*x - 0.00232`.
     5. Apply the AgX Rec.709 outset matrix, clamp to `[0.0, 1.0]`, and encode to display sRGB (`pow(x, 2.2)` inverted by AgX outset or IEC 61966-2-1 transfer).
   - **`raw`**: Clamp linear RGB (after white balance and exposure) to `[0.0, 1.0]` and quantize directly with `round(clamp(linear, 0.0, 1.0) * 255.0)` with no transfer curve.

`.exr` output **always** stores scene-linear 32-bit float values without applying exposure, white balance, or view transform.

## Multi-layer OpenEXR format

Formora writes uncompressed scanline OpenEXR 2.0 files using 32-bit IEEE `FLOAT` channels:

- Header includes `chromaticities` set to Rec.709 primaries and D65 white point (`R(0.64, 0.33)`, `G(0.30, 0.60)`, `B(0.15, 0.06)`, `W(0.3127, 0.3290)`).
- Channel names in `chlist` are sorted in ASCII order as required by OpenEXR (`<layer>.<channel>`).
- Header includes custom string attribute `formora.layerOrder` (comma-separated layer names) so logical layer order is preserved on round-trip even though `chlist` is alphabetically sorted. Standard OpenEXR readers ignore unknown header attributes.
- Every `f32` value is written and read back bit-identically (including `+Inf` background depth).
- Single-layer legacy EXRs with bare `R`, `G`, `B`, `A` channels are mapped to layer `"color"` when read.

## Render passes (AOVs)

| Pass | EXR channels | Units / convention | `cpu`/`gpu`/`auto` | `path` |
|---|---|---|---|---|
| `color` | `color.{R,G,B,A}` | Linear Rec.709 radiance (`direct + indirect + emission` under `path`) | Yes | Yes |
| `unlit` | `unlit.{R,G,B,A}` | Unlit base color | Yes | No (`render.pass_unsupported`) |
| `depth` | `depth.Z` | Linear camera-space depth in metres (`+Inf` background) | Yes | Yes |
| `normal` | `normal.{X,Y,Z}` | World-space unit normal (`(0, 0, 0)` background) | Yes | Yes |
| `albedo` | `albedo.{R,G,B}` | Linear diffuse/base albedo (`(0, 0, 0)` background) | Yes | Yes |
| `object_id` | `object_id.ID` | Integer element index as exact `f32` (`0.0` background, `1..=N` objects) + JSON `object_ids` table | Yes | Yes |
| `position` | `position.{X,Y,Z}` | World-space hit position in metres (`(0, 0, 0)` background) | Yes | Yes |
| `direct` | `direct.{R,G,B}` | Linear direct radiance | No (`render.pass_unsupported`) | Yes |
| `indirect` | `indirect.{R,G,B}` | Linear indirect radiance | No (`render.pass_unsupported`) | Yes |
| `emission` | `emission.{R,G,B}` | Linear emitted radiance | No (`render.pass_unsupported`) | Yes |
| `wireframe` | `wireframe.{R,G,B,A}` | Depth-tested wireframe overlay | Yes | No (`render.pass_unsupported`) |

## Limits and errors

| Condition | Error code | Path |
|---|---|---|
| Pass not supported by the selected engine, or multiple passes requested for `.png` output | `render.pass_unsupported` | `/passes` |
| Output file extension other than `.exr` or `.png` | `render.unsupported_format` | `/output` |
| `exposure` outside `-32.0..=32.0`, `white_balance_kelvin` outside `1000.0..=40000.0`, or non-finite | `render.invalid_setting` | `/exposure` or `/white_balance_kelvin` |
| Input image unreadable, corrupt, or requested layer missing | `image.invalid` | `/file` or `/layer` |
| Output exists and `overwrite` is `false` | `render.output_exists` | `/output` |
