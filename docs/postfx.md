# Post-processing and camera lens effects

Formora provides deterministic, independently toggleable post-processing and camera lens effects
for headless offscreen rendering:

- **TAA** (Temporal Anti-Aliasing via stateless Halton `(2, 3)` sub-pixel jitter accumulation)
- **Bloom** (bright-pass threshold extraction with separable Gaussian blur)
- **Depth of Field** (physical thin-lens Circle of Confusion and bokeh disc scatter)
- **Motion Blur** (screen-space velocity blur from `EvaluatedScene` previous transforms/positions)

All four effects default to **disabled** so existing scenes and renders remain byte-identical.

Conventions: metres for distances, millimetres for focal length and sensor width, degrees for shutter angle,
right-handed axes, **Z up**.

## Operations

### `render.settings`

Extends the existing `render.settings` operation with optional nested post-processing settings:

```sh
formora render settings --project scene.formora --input '{"taa":{"samples":16},"bloom":{"intensity":0.1,"threshold":1.0}}'
```

| Field | Default | Limits / meaning |
|---|---|---|
| `taa.enabled` | `false` (`true` when `taa` object is provided without `enabled`) | Enable Halton `(2, 3)` jitter accumulation |
| `taa.samples` | `16` | Integer `1..=256` |
| `bloom.enabled` | `false` (`true` when `bloom` object is provided without `enabled`) | Enable bright-pass bloom |
| `bloom.intensity` | `0.0` | Finite number `>= 0.0` |
| `bloom.threshold` | `1.0` | Finite number `>= 0.0` |
| `dof.enabled` | `false` (`true` when `dof` object is provided without `enabled`) | Enable thin-lens depth of field |
| `motion_blur.enabled` | `false` (`true` when `motion_blur` object is provided without `enabled`) | Enable velocity-based motion blur |

Invalid `taa`, `bloom`, `dof`, or `motion_blur` values fail with `render.invalid_setting` and leave the project revision unchanged.

### `camera.set`

Sets physical lens parameters on an existing camera entity (stored in `Scene.camera_lens`, omitted when empty):

```sh
formora camera set --project scene.formora --id main --input '{"focal_mm":50,"f_stop":2,"focus_m":2,"shutter_degrees":180}'
```

| Field | Default | Limits / meaning |
|---|---|---|
| `id` | required | Existing `EntityKind::Camera` entity ID |
| `focal_mm` | `50.0` | Finite, `> 0.0` (focal length in millimetres) |
| `f_stop` | `8.0` | Finite, `> 0.0` (relative aperture f-number) |
| `focus_m` | `10.0` | Finite, `> focal_mm / 1000.0` (focus distance in metres) |
| `shutter_degrees` | `180.0` | Finite, `0.0..=360.0` (shutter angle in degrees) |
| `sensor_width_mm` | `36.0` | Finite, `> 0.0` (horizontal sensor width in millimetres) |

Omitted fields keep their current value (or the default above).

## Optical and temporal formulas

### Depth of Field

For a fragment at linear camera-space depth `depth_mm = depth_m * 1000`:

```
coc_mm = (f_mm * f_mm / (f_stop * (focus_mm - f_mm))) * |depth_mm - focus_mm| / depth_mm
coc_px = coc_mm * (image_width_px / sensor_width_mm)
```

At `focal_mm = 50`, `f_stop = 2`, `focus_m = 2`, `depth_m = 4`, `sensor_width_mm = 36`, `width = 1920`:
`coc_px = 17.094 px`.

### Motion Blur

Screen-space motion vector per pixel is derived from the difference between the current and previous clip-space projections
(`EvaluatedScene` `previous_world` / `previous_positions`), scaled by `shutter_degrees / 360.0`.
When no previous transform/position exists, or when offline subframe accumulation is active, zero blur is applied.

### TAA

Single offscreen frame rendering accumulates `taa.samples` sub-pixel jittered projection renders using a fixed, stateless
Halton `(2, 3)` sequence centered in `(-0.5, 0.5)` pixels. Separate CLI calls produce identical output regardless of prior calls.

### Bloom

When `bloom.enabled` is `false`, `bloom.intensity == 0.0`, or `bloom.threshold` is greater than or equal to the maximum RGB
channel value in the linear HDR buffer, the image is returned unmodified (byte-identical to bloom disabled).

## Errors

| Condition | Error code |
|---|---|
| Invalid `taa.samples`, `bloom.intensity`, `bloom.threshold`, `focal_mm`, `f_stop`, `focus_m`, `shutter_degrees`, or `sensor_width_mm` | `render.invalid_setting` |
| Camera ID does not exist | `camera.not_found` |
| Entity ID is not a camera | `input.invalid` |
