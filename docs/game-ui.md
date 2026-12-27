# Declarative game UI

Formora lets agents author HUDs and menus as declarative JSON documents in `crates/formora-game`,
query resolved layout rectangles and text at any resolution and simulation tick, trigger button
presses deterministically during headless play, and render UI documents offscreen to RGBA8 PNG
images on the CPU (no GPU required).

## Conventions and limits

- **Reference coordinate space**: `1920 x 1080` pixels (top-left origin `(0, 0)`, `+X` right, `+Y` down).
- **Resolution scaling**: every coordinate, size, margin, padding, spacing, and font size is multiplied by `scale = viewport_height / 1080.0`.
  - Example: a `top_right`-anchored panel with `margin: 16` and `width: 200`:
    - At `1920x1080` (`scale = 1.0`): `x = 1920 - 16 - 200 = 1704.0`, `width = 200.0`.
    - At `1280x720` (`scale = 720 / 1080 = 2/3`): `width = 133.333...`, `x = 1280 - 10.667 - 133.333 = 1136.0`.
- **Colors**: `[r, g, b, a]` floats in `0.0..=1.0`, encoded directly as 8-bit sRGB RGBA (`round(c * 255)`). Pure red is `[1.0, 0.0, 0.0, 1.0]` -> `(255, 0, 0, 255)`.
- **Determinism**: layout evaluation, variable binding, button event emission, and CPU PNG rasterization are fully deterministic and never depend on threads, hash maps, or the system clock. All floating-point math uses `libm` where transcendental operations are needed.
- **Project immutability**: `ui.layout` and `ui.render` never modify the project folder or `project.json`. `ui.render` writes its PNG output atomically outside the project folder (`external` effect).

| Parameter | Default | Limit | Error |
|---|---|---|---|
| UI documents per project | - | `<= 256` | `limit.exceeded` |
| Nodes per UI document | - | `<= 2_000` | `limit.exceeded` |
| Node nesting depth (root = 1) | - | `<= 32` | `ui.too_deep` |
| Node ID | required | valid ID, unique per document | `ui.duplicate_id` / `input.invalid` |
| Node `kind` | required | `panel`, `text`, `image`, `button`, `bar` | `ui.unknown_node` |
| Viewport `width`, `height` | required | `1..=8192` px | `ui.invalid_size` |
| `font_size` | `24.0` ref px | finite, `> 0..=1024` | `input.invalid` |
| `margin`, `padding`, `spacing` | `0.0` ref px | finite, `>= 0..=100_000` | `input.invalid` |
| `color`, `background_color` | node default | 4 finite floats in `0.0..=1.0` | `input.invalid` |
| Button `on_press_payload` | `null` | `<= 4 KiB` JSON | `limit.exceeded` |

## Operations

| Operation | Effect | CLI alias | Purpose |
|---|---|---|---|
| `ui.set` | `edit` | `formora ui set` | Create or replace a declarative UI document in `game.ui_documents` |
| `ui.layout` | `query` | `formora ui layout` | Evaluate node rectangles, visibility, and bound text at a resolution and tick |
| `ui.render` | `external` | `formora ui render` | Render a UI document offscreen on the CPU to an 8-bit RGBA PNG file |
| `play.run` | `external` | `formora play run` | Extended: input logs support `action: "ui.press"` to press buttons deterministically |

Examples:

```sh
formora ui set --project course.formora --input hud.json
formora ui layout --project course.formora --id hud --width 1280 --height 720 --at-tick 120
formora ui render --project course.formora --id hud --width 1280 --height 720 --at-tick 120 --output hud.png
formora play run --project course.formora --ticks 600 --seed 7 --input-log menu_inputs.json
```

### `ui.set`

Stores a declarative UI document under `game.ui_documents.<id>`. Passing `remove: true` removes it.

```json
{
  "id": "hud",
  "root": {
    "id": "root_panel",
    "kind": "panel",
    "anchor": "top_right",
    "margin": 16,
    "padding": 8,
    "width": 200,
    "height": 80,
    "layout": "column",
    "spacing": 4,
    "color": [0.1, 0.1, 0.15, 0.85],
    "children": [
      {
        "id": "coins_text",
        "kind": "text",
        "text": "金幣 {coins}",
        "font_size": 24,
        "color": [1.0, 1.0, 1.0, 1.0]
      },
      {
        "id": "start_btn",
        "kind": "button",
        "width": 160,
        "height": 32,
        "text": "Start",
        "on_press": "game.start"
      }
    ]
  }
}
```

#### Node properties

- `id`: unique node identifier within the document (`1..=128` ASCII `[A-Za-z0-9_-]`). Duplicate IDs fail with `ui.duplicate_id`.
- `kind`: one of:
  - `panel`: container/rectangle background.
  - `text`: text display with optional `{var}` bindings and `text_if` conditional text.
  - `image`: references a project image asset ID stored in `images` (via `image: "<id>"`).
  - `button`: interactive rectangle with optional label text and `on_press` event name (plus optional `on_press_payload`).
  - `bar`: horizontal progress bar filled proportionally by `value / max_value` (or bound to `value_variable`).
- `anchor`: `top_left` (default), `top_center`, `top_right`, `center_left`, `center`, `center_right`, `bottom_left`, `bottom_center`, `bottom_right`.
- `x`, `y`: optional offset in reference pixels from the anchored position (default `0.0`).
- `width`, `height`: optional dimensions in reference pixels. Auto-sized from content when omitted.
- `margin`, `padding`: single number `v` (all four sides) or `[top, right, bottom, left]` in reference pixels.
- `layout`: child arrangement inside the parent content box:
  - `stack` (default): each child is positioned using its own `anchor` inside the parent content box.
  - `row`: children flow left-to-right separated by `spacing` reference pixels.
  - `column`: children flow top-to-bottom separated by `spacing` reference pixels.
- `spacing`: gap between adjacent children in `row` or `column` layout (reference pixels, default `0.0`).
- `visible`: boolean (default `true`). Hidden nodes hide their entire subtree.
- `enabled`: boolean (default `true`). Disabled nodes disable interaction for their subtree.
- `visible_if`: optional `{ "variable": "<name>", "equals": <scalar> }`. Hides the node when the variable does not equal `equals`.
- `text`: optional string supporting `{var}` placeholders (`{{` / `}}` escape literal braces).
- `text_if`: optional `{ "variable": "<name>", "equals": <scalar>, "text": "<when_true>", "else_text": "<when_false>" }`. Overrides `text` when evaluated.
- `font_size`: reference pixels (default `24.0`).
- `color`: `[r, g, b, a]` in `0.0..=1.0`.
- `background_color`: track color for `bar` nodes (`[r, g, b, a]` in `0.0..=1.0`).
- `value`, `value_variable`, `max_value`: progress bar value source (`max_value` default `1.0`).
- `on_press`, `on_press_payload`: event emitted when a button is pressed via `ui.press`.

All variables referenced by `{var}`, `text_if.variable`, `visible_if.variable`, and `value_variable`
must exist in `game.rules.variables`; otherwise `ui.set` fails with `ui.unknown_variable`.

### `ui.layout`

Evaluates the simulation up to `at_tick` (default `0`, optional `tick_rate`, `seed`, `input_log`)
and computes the layout rectangle `[x, y, width, height]` (in viewport pixels), effective `visible`,
effective `enabled`, and resolved `text` for every node in document `id` (in deterministic pre-order).

If any resolved text contains characters missing from the built-in ASCII font (and no custom `.ttf`
font supplies them), the text value is still returned verbatim and a `ui.missing_glyph` warning is
emitted.

### `ui.render`

Runs the same layout pass as `ui.layout`, then rasterizes visible nodes on the CPU into a
`width x height` 8-bit sRGB RGBA PNG initialized to transparent black `(0, 0, 0, 0)`:

- `panel`, `button`, and `bar` rectangles are filled using exact pixel-center coverage and Porter-Duff `source-over` alpha blending.
- `image` nodes sample their project RGBA8 image asset nearest-neighbor, tinted by `color`.
- Text uses a built-in clean-room 5x7 monochrome ASCII bitmap font covering printable ASCII `0x20..=0x7E`.
- Passing optional `font` (path to a local `.ttf` file) uses Formora's built-in clean-room TrueType outline rasterizer (`cmap` format 4/12, `glyf` quadratic curves, scanline fill).
- Missing glyphs are drawn as a box placeholder (`□`) and emit a `ui.missing_glyph` warning without failing the render.
- Output path must be outside the project folder (`input.invalid` otherwise) and will not overwrite an existing file unless `overwrite: true`.

### `ui.press` in `play.run`

Input logs accept `action: "ui.press"` to simulate pressing a UI button at a fixed tick:

```json
{
  "schema_version": 1,
  "events": [
    { "tick": 10, "action": "ui.press", "value": { "ui": "hud", "node": "start_btn" } }
  ]
}
```

- Pressing an active, visible, enabled `button` emits its configured `on_press` event (with `on_press_payload`) into the FIFO event queue **exactly once**.
- Pressing a node that does not exist or a document that does not exist fails with `ui.unknown_node`.
- Pressing a non-button node, a disabled button, a hidden button, or a button with a hidden/disabled ancestor (including via `visible_if`) fails with `ui.not_interactable`.

## `robot_course` template HUD

The built-in `robot_course` template (`game.template`) includes a default UI document `"hud"` bound
to the global `won` variable. Before winning (`won == false`) the status label displays
`"REACH THE GOAL"`; once the robot reaches the goal (`won == true`) it displays `"YOU WIN!"`.

## Errors and warnings

| Code | Kind | Exit | Meaning |
|---|---|---|---|
| `ui.unknown_node` | error | 1 | A node has an unknown `kind` or references a missing UI document or node. |
| `ui.duplicate_id` | error | 1 | Two nodes in a UI document share the same ID. |
| `ui.unknown_variable` | error | 1 | A text, visibility, or bar binding references a variable absent from `game.rules.variables`. |
| `ui.not_interactable` | error | 1 | `ui.press` targeted a hidden, disabled, or non-button node. |
| `ui.too_deep` | error | 1 | The UI node tree exceeds the maximum nesting depth of 32. |
| `ui.invalid_size` | error | 1 | Viewport `width` or `height` is outside `1..=8192` pixels. |
| `ui.missing_glyph` | warning | 0 | One or more characters are absent from the active UI font (layout text remains exact). |
