# Inspection Viewer (`view.*` and `annotation.*`)

Status: implemented for issue #203 (`0.9-09`).
Design reference: Stitch project `Formora Design` (`projects/4117820528698702905`, screen `1472487198495140210`, design system `assets/16182175964297323993`).

The inspection viewer lets a person look at an agent's project and leave notes without holding a write lock or editing geometry. Every edit still goes through an operation.

## Conventions

- **Units:** metres (`m`) for positions, distances, and world bounds (`ΔX × ΔY × ΔZ`).
- **Axes:** right-handed, Z up (`+X` right when looking toward `+Y` at azimuth `0°`, elevation `0°`).
- **Angles:** degrees in `view.json` (`azimuth_degrees`, `elevation_degrees`, `fov_degrees`).
- **Determinism:** camera orbit, pan, zoom, projection, and rasterization use `f64` math with `libm` and `BTreeMap` ordering. Identical inputs produce bit-identical PNG bytes on the CPU compositor.
- **No editing gizmos:** the viewer never moves, rotates, scales, or deletes geometry. The only write triggered from a viewer workflow is `annotation.add`.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `view.open` | external | Open a read-only inspection window over a project (polls `revision` every 250 ms without locking). |
| `view.snapshot` | external | Render the exact same layout and HUD compositor offscreen to a PNG file. |
| `annotation.add` | edit | Add a note at a world position or attached to an entity (`<= 2,000` characters, `revision + 1`). |
| `annotation.list` | query | List ordered annotations, optionally filtered by entity ID. |

### `view.open`

```sh
formora view open --project room.formora
formora view open --project room.formora --state view.json --width 1280 --height 800
```

- Opens a read-only window with orbit, pan, zoom, camera switching, display modes (`shaded | wireframe | normal | object_id`), click-to-select readout (entity ID and world bounds `ΔX × ΔY × ΔZ`), play/pause preview toggle, and annotation display/add trigger.
- Never takes a persistent write lock on the project. Reads use lock-free `project::read` and poll `project.json` revision every `250 ms`.
- When `revision` changes on disk, the viewer reloads the scene while preserving camera parameters, display mode, and selection (clearing `selected` only if that entity no longer exists).
- When `FORMORA_NO_DISPLAY=1`, when no display server is present on Linux (`DISPLAY` and `WAYLAND_DISPLAY` unset), or when built without `--features preview`, returns `view.no_display` (exit 1).

### `view.snapshot`

```sh
formora view snapshot --project room.formora --output view.png
formora view snapshot --project room.formora --state view.json --width 1280 --height 800 --output view.png
formora view snapshot --project room.formora --state '{"mode":"object_id","selected":"box"}' --output id.png --overwrite
```

- Uses the exact same layout, camera projection, and compositor as `view.open`.
- `--state` accepts either a path to a JSON file or an inline JSON object.
- `--output` must lie outside the project folder. Existing files are refused unless `--overwrite` is set (`render.output_exists`).
- `--width` and `--height` default to `1280 × 800` and are bounded to `16..=8192` (`render.size_limit`).
- `--engine` accepts `auto` (default), `cpu`, or `gpu`. Both render through the shared deterministic compositor; `--engine gpu` returns `render.no_adapter` when no graphics adapter is available.
- In `object_id` mode, the result includes `object_id_map` mapping `"#rrggbb"` pixel colors to entity IDs. Center scene pixels remain unblended object ID colors so pixel lookup at `(width / 2, height / 2)` resolves directly to the entity ID.

### `annotation.add`

```sh
formora annotation add --project room.formora --entity table --text "Table leg is too thin"
formora annotation add --project room.formora --position 1,0,1.2 --text "The window goes here"
```

- Text must contain non-whitespace characters (`input.invalid` if blank) and at most `2,000` Unicode scalar values (`chars().count() <= 2000`; returns `annotation.too_long` with revision unchanged if exceeded).
- If `entity` is provided and does not exist, returns `entity.not_found`.
- Increments project `revision` by `1`.

### `annotation.list`

```sh
formora annotation list --project room.formora
formora annotation list --project room.formora --entity table
```

- Returns `{ total, annotations }` in deterministic 0-based order (`index`, `position`, optional `entity`, `text`).
- If `entity` is provided and does not exist, returns `entity.not_found`.

## View State JSON

```json
{
  "camera": {
    "entity": null,
    "target": [0.0, 0.0, 0.0],
    "azimuth_degrees": 35.0,
    "elevation_degrees": 24.0,
    "distance": 4.0,
    "fov_degrees": 50.0
  },
  "mode": "shaded",
  "selected": "box",
  "overlays": {
    "grid": true,
    "selection_outline": true,
    "annotations": true,
    "hud": true
  }
}
```

- `camera.azimuth_degrees` wraps modulo `360.0` into `[0, 360)`. Orbiting `360°` returns the camera to the start position within `< 1e-9 m`.
- `camera.elevation_degrees` is clamped to `[-89.9, 89.9]`.
- `camera.distance` is clamped to `[0.02, 10000.0]` metres, strictly above the `0.01 m` near plane.
- `camera.entity`, when set, must refer to a camera entity in `scene.entities` (`entity.not_found` if absent, `input.invalid` if not a camera).
- `selected`, when set, must refer to an entity in `scene.entities` (`entity.not_found` if absent).
- `mode` is one of `shaded`, `wireframe`, `normal`, `object_id`.

## Design States and Palette (`Formora Design`)

The shared compositor keeps the 3D frustum centered symmetrically at `(width / 2, height / 2)` while translucent chrome overlays only the outer edges:

- Background canvas: `#16181D`
- Translucent chrome (`48 px` header, `240 px` left panel, `280 px` right panel, `40 px` bottom transport bar): `#1E2128`
- Cards: `#262A33`, borders: `#343946`
- Primary text: `#F3F5F8`, muted text: `#9BA3B2`
- Selection accent: `#285DE7`
- Annotation pin & badge: `#F0A428`
- Live sync indicator (`250 ms` unlocked watch): `#2EB872`
- Diagnostic error accent: `#E04F5F`

Rendered states:

1. **Main viewport (`shaded`):** header, bottom play/pause bar, Z-up 3D stage.
2. **Object list & metrics (left panel):** sorted entity list, selected entity ID and world bounds `ΔX × ΔY × ΔZ`.
3. **Display modes:** `shaded`, `wireframe`, `normal`, `object_id` (with color-to-ID legend in panel chrome).
4. **Annotations (right panel & 3D pins):** ordered notes list and projected `#idx` pins (hidden in `object_id` mode to preserve exact ID pixels).
5. **Empty project:** `0 entities` card over the reference grid (`rev N`).
6. **Load error diagnostic:** structured error card with `code`, `path`, `message`, and recovery hint.
7. **No GPU / no display diagnostic:** structured `render.no_adapter` / `view.no_display` card recommending `formora view snapshot`.

## Limits and Errors

| Limit / Condition | Error Code |
|---|---|
| Annotation text exceeds `2,000` characters | `annotation.too_long` |
| No display server, `FORMORA_NO_DISPLAY=1`, or built without `preview` | `view.no_display` |
| `state.selected` or `state.camera.entity` missing from scene | `entity.not_found` |
| `state.camera.entity` is not a camera entity | `input.invalid` |
| `view.json` exceeds `1 MiB` | `limit.exceeded` |
| Image width or height outside `16..=8192` | `render.size_limit` |
| Output file exists without `overwrite: true` | `render.output_exists` |
| `--engine gpu` with no graphics adapter | `render.no_adapter` |
| Camera distance minimum | `0.02 m` (near plane `0.01 m`) |
| Revision poll interval | `250 ms` (lock-free) |
