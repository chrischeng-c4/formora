# Game runtime and headless play

Formora runs games with a fixed-tick, deterministic headless runtime in `crates/formora-game`.
An agent can author game components and rules on a project, execute runs without opening a window,
inspect state at any tick, and verify replays against recorded SHA-256 checkpoints.

## Conventions and limits

- **Units**: metres (position), seconds (time), metres per second (linear velocity), radians per second (angular velocity), right-handed Z-up axes.
- **Time**: computed purely from integer tick indices (`tick / tick_rate`). The runtime never reads the system clock.
- **Determinism**: results repeat identically for the same binary on the same platform with the same project, seed, tick rate, and ordered inputs. Cross-platform bit-identity is not guaranteed. All trigonometry uses `libm`, entities are processed in sorted ID order, and no hash map iteration affects state or output.
- **Project immutability**: `play.run`, `play.state`, and `play.replay` never modify the project folder or `project.json`. Replay files written by `play.run --record` are `external` writes outside the project folder.

| Parameter | Default | Limit | Error |
|---|---|---|---|
| `tick_rate` | `60` Hz | `1..=240` Hz | `play.invalid_tick_rate` |
| `ticks` / `at_tick` | required | `0..=1_000_000` | `play.tick_limit` |
| Scene entities | - | `<= 10_000` | `play.entity_limit` |
| Checkpoint interval | `60` ticks | fixed | - |
| Game variables | - | `<= 1_024` | `scene.invalid` |
| End conditions | - | `<= 256` | `scene.invalid` |
| State machines | - | `<= 1_024` | `limit.exceeded` |
| States per state machine | - | `<= 256` | `limit.exceeded` |
| Transitions per state machine | - | `<= 1_024` | `limit.exceeded` |
| Event payload size | - | `<= 4 KiB` (4,096 bytes) | `limit.exceeded` |
| Event cascade per tick | - | `64` processed | `event.cascade_limit` |
| Script source / WASM module size | - | `<= 4 MiB` (4,194,304 bytes) | `script.too_large` |
| Script linear memory | - | `<= 16 MiB` (256 pages) | `script.memory_limit` |
| Script fuel per call | `1_000_000` | configurable `1..=100_000_000` | `script.fuel_exhausted` |
| Scripts per project | - | `<= 256` | `limit.exceeded` |
| Input map actions / axes | - | `<= 256` each, `<= 32` codes/device | `limit.exceeded` |
| Input action / axis value | - | `-1.0..=1.0` | `input.value_out_of_range` |
| Character radius / height | - | `> 0..=100` m | `input.invalid` |
| Trigger box size / sphere radius | - | `> 0..=1_000_000` m | `trigger.invalid_shape` |
| Camera follow distance | `4.0` m | `> 0..=1_000` m | `input.invalid` |
| Camera smoothing | `0.15` | `(0.0, 1.0]` per tick | `input.invalid` |
| Camera pitch clamp (first-person) | `[-89, 89]` deg | `-89.9..=89.9` deg, `min <= max` | `input.invalid` |
| Input log events | - | `<= 1_000_000` | `limit.exceeded` |
| Input log / replay file size | - | `<= 64 MiB` | `limit.exceeded` |

## Operations

| Operation | Effect | CLI alias | Purpose |
|---|---|---|---|
| `game.set_component` | `edit` | `formora game set-component` | Set or remove an entity game component (`velocity`, `random`, `character`, `melee`) or game rule (`variable`, `end_condition`) |
| `input.set_map` | `edit` | `formora input set-map` | Define `actions` and `axes` mappings to keyboard, mouse, and gamepad codes |
| `game.set_camera` | `edit` | `formora game set-camera` | Configure a camera entity in `follow` (distance, height, smoothing, obstacle clipping) or `first_person` (eye height, pitch clamp, zero lag/clipping) mode |
| `game.set_trigger` | `edit` | `formora game set-trigger` | Attach a `box` or `sphere` trigger volume emitting enter/exit events once per crossing |
| `game.template` | `edit` (new project) | `formora game template` | Generate a built-in playable sample project (`robot_course`) with bundled winning input log |
| `state_machine.set` | `edit` | `formora state-machine set` | Create or replace a JSON state machine document and bind it to an entity |
| `script.add` | `edit` | `formora script add` | Import a `.wasm` or `.wat` script as a content-addressed asset and attach it to an entity |
| `script.check` | `query` | `formora script check` | Validate script syntax, exports, imports, and size without executing (exit 2 when invalid) |
| `play.run` | `external` | `formora play run` | Run `ticks` fixed ticks, apply optional input log, return final state hash and summary, optionally write a replay file |
| `play.state` | `query` | `formora play state` | Run to `at_tick` and return entities (with optional entity filter and pagination), variables, and system snapshots |
| `play.events` | `query` | `formora play events` | Run `ticks` fixed ticks and list emitted events (filterable by name and entity, paginated) |
| `play.query_sight` | `query` | `formora play query-sight` | Query distance and line-of-sight visibility between two entities at a given tick using `Occluders` |
| `play.replay` | `query` | `formora play replay` | Replay a recorded replay file and verify every 60-tick checkpoint and final state hash |
| `play.window` | `external` | `formora play --window` | Open a read-only interactive play window reading keyboard, mouse, and gamepad input, optionally recording an input log |

Examples:

```sh
formora game set-component --project course.formora --entity crate --component velocity --value '{"linear":[1.5,0,0]}'
formora input set-map --project course.formora --input input_map.json
formora game set-camera --project course.formora --camera main --target robot --distance 4 --height 2
formora game set-trigger --project course.formora --entity goal --shape box --size 1,1,2 --emit goal.reached
formora game template --name robot_course --project course.formora --input-log inputs.json
formora state-machine set --project course.formora --input door_sm.json
formora script add --project course.formora --id mover --file mover.wat --entity robot
formora script check --project course.formora --id mover
formora play run --project course.formora --ticks 600 --seed 7 --input-log inputs.json --record run.replay.json
formora play state --project course.formora --at-tick 120 --seed 7 --entity crate
formora play events --project course.formora --ticks 600 --seed 7 --name door.opened
formora play query-sight --project course.formora --from guard --to robot --at-tick 0
formora play replay --project course.formora --replay run.replay.json
formora play --project course.formora --window --record run.inputs.json
```

### `game.set_component`

| Component | Target | Value fields |
|---|---|---|
| `velocity` | requires `entity` | `linear`: `[f64; 3]` m/s, optional `angular`: `[f64; 3]` rad/s (default `[0,0,0]`). Finite, abs `<= 1e9`. |
| `random` | requires `entity` | `stream_id`: valid ID, optional `min`: `f64` (default `0.0`), optional `max`: `f64` (default `1.0`), optional `variable`: global variable name to update each tick. Requires `min <= max`. |
| `character` | requires `entity` | `radius`: `f64` m (`0 < r <= 100`), `height`: `f64` m (`0 < h <= 100`), optional `speed`: `f64` m/s (default `2.0`). Moves via `planar::slide`; starting inside an obstacle fails with `character.start_blocked`. |
| `melee` | requires `entity` | `reach`: `f64` m (`0 < reach <= 100`), `half_angle_degrees`: `f64` (`0..=180`), optional `height`: `f64` m (default `1.0`). Uses `strike::ArcStrike`. |
| `variable` | optional `entity` | `value` is a scalar (`bool`, `int`, `float`, `string`), or `{"name": ..., "value": ...}` if `name` is omitted. With `entity`, stored as an entity variable; without `entity`, stored as a global game rule variable. |
| `end_condition` | no `entity` | `id` (or `name`), `outcome` (default `"ended"`), and `kind`: `max_ticks` (`ticks`), `variable_equals` (`variable`, `value`), `variable_compare` (`variable`, `op`, `value`), or `entity_position` (`entity`, `axis`, `op`, `value`). |

Set `remove: true` or `value: null` to remove a component or rule. Unknown component names fail with `game.component_unknown`.

### `input.set_map`

Defines action and axis mappings to keyboard, mouse, and gamepad codes in `game.input_map`:

```json
{
  "actions": {
    "attack": { "keyboard": ["KeyJ"], "mouse": ["MouseLeft"], "gamepad": ["ButtonWest"] },
    "interact": { "keyboard": ["KeyE"], "gamepad": ["ButtonSouth"] }
  },
  "axes": {
    "move_forward": { "keyboard": ["KeyW", "KeyS"], "gamepad": ["LeftStickY"] },
    "move_right": { "keyboard": ["KeyD", "KeyA"], "gamepad": ["LeftStickX"] },
    "look_pitch": { "mouse": ["MouseY"], "gamepad": ["RightStickY"] },
    "look_yaw": { "mouse": ["MouseX"], "gamepad": ["RightStickX"] }
  }
}
```

- When `game.input_map` is present on a scene, any non-built-in input log action not listed in `actions` or `axes` fails with `input.unknown_action`, and any numeric value outside `-1.0..=1.0` (or non-finite) fails with `input.value_out_of_range`.
- Built-in legacy actions (`set_velocity`, `add_velocity`, `set_variable`, `add_variable`, `emit_event`) remain supported.
- When `game.input_map` is absent, legacy custom actions remain accepted for backward compatibility with older scenes and replays.
- Standard axis/action effects: `move_forward` drives `+X`, `move_right` drives `-Y` (right-handed Z-up when yaw `0` faces `+X`), `look_pitch` and `look_yaw` drive active camera rig angular rates in degrees/second, and `attack` (`value > 0`) runs `strike::ArcStrike` against non-self entities and emits `strike.hit` or `strike.miss`.

### `game.set_camera`

Configures a camera entity's runtime rig (`game.components.<camera>.camera_rig`). Requires an existing camera entity (`entity.not_found`) and existing `target` entity (`camera.target_not_found`).

- **`mode: "follow"` (default)**:
  - `distance`: horizontal follow distance behind target in metres (default `4.0`, `> 0..=1000`).
  - `height`: vertical offset above target origin in metres (default `2.0`).
  - `smoothing`: fixed per-tick smoothing factor in `(0.0, 1.0]` (default `0.15`), depending only on simulation state.
  - `clip_radius`: collision disc radius in metres for `planar::clip` obstacle avoidance (default `0.2`, `>= 0..=10`).
  - Desired position is clipped against solid obstacles via `planar::clip`, smoothed toward the clipped point, and clipped again so the camera is never inside a wall.
- **`mode: "first_person"`**:
  - `eye_height`: vertical offset above target position in metres (default `1.6`, `>= 0..=100`). Camera position is locked to `[target.x, target.y, target.z + eye_height]` (error `<= 1e-6` m).
  - `pitch_min_degrees` / `pitch_max_degrees`: vertical pitch clamp bounds in degrees (defaults `-89.0` and `89.0`, within `-89.9..=89.9`). Pitch input exceeding either bound clamps exactly at the bound.
  - `pitch_degrees` / `yaw_degrees`: initial pitch and yaw angles in degrees (`yaw = 0` faces `+X`, CCW around `+Z`).
  - `pitch_speed_degrees` / `yaw_speed_degrees`: angular rate in degrees/second when `look_pitch` / `look_yaw` equals `1.0` (default `90.0`).
  - **No obstacle clipping** and **no smoothing lag** are applied in `first_person` mode.
- Determinism: camera position and orientation depend solely on simulation state and ordered inputs; replaying the same input file twice produces identical camera state on every tick.

### `game.set_trigger`

Attaches a trigger volume centered on an entity (`game.components.<entity>.trigger`).

- Shapes: `box` with `size: [x, y, z]` (all finite `> 0`) or `sphere` with `radius: r` (finite `> 0`). Unknown shapes or invalid dimensions fail with `trigger.invalid_shape`.
- Event names: passing `emit` without a dot (e.g. `"goal"`) sets `on_enter = "goal.enter"` and `on_exit = "goal.exit"`. Passing `emit` containing a dot (e.g. `"goal.reached"`) sets `on_enter = "goal.reached"` and omits `on_exit` unless explicitly provided. Explicit `on_enter` and `on_exit` always take precedence.
- **Boundary rule**: an entity whose center lies exactly ON the box face or sphere surface counts as **inside**.
- **Edge-triggered**: `on_enter` fires **exactly once** on the tick an entity transitions from outside to inside; `on_exit` fires **exactly once** on the tick it transitions from inside to outside. Event payload is `{"trigger": "<trigger_id>", "entity": "<mover_id>"}`.

### `play.query_sight`

Queries exact `f64` distance and `visible: bool` between entities `from` and `to` at tick `at_tick` (default `0`). Builds an `Occluders` bounding tree from all non-trigger mesh entities (excluding `from` and `to`) using their world-space geometry at `at_tick`, including hinged door angles. Optional `eye_height` adds a vertical offset in metres to both endpoints (default `0.0`).

### `play.window`

Opens a read-only play window for interactive testing with keyboard, mouse, and gamepad input mapped through `game.input_map`. The CLI alias `play` routes `formora play --project ... --window [--record ...]` to `play.window`, while subcommands (`formora play run`, `state`, `events`, `query-sight`, `replay`) continue to route to their respective `play.*` operations.

- **Required flag**: `window: true` (`--window`). Passing `false` or omitting it fails with `input.invalid`.
- **Optional `--record <path>`**: writes a canonical `schema_version: 1` `InputLog` JSON file atomically outside the project folder when the window closes (`input.invalid` if inside the project folder or if the file already exists without `overwrite: true`). Replaying that file with headless `play.run` produces the exact same `final_state_sha256`.
- **Fixed-tick simulation & interpolation**: all simulation logic lives in `crates/formora-game` (`PlaySession`). Frame deltas accumulate into fixed ticks (`1 / tick_rate` seconds, with `dt` clamped to `[0.0, 0.25]` s). Between ticks, the display scene interpolates entity translations (linear) and rotations (shortest-arc slerp) by `alpha in [0.0, 1.0)` for rendering only; simulation state and `project.json` are never altered.
- **Mouse delta accumulation**: sub-tick `MouseMotion { dx, dy }` deltas accumulate within each tick, scale by `DEFAULT_MOUSE_SENSITIVITY` (`1 / 20` per unit, clamped to `-1.0..=1.0`, default `-0.0` normalized to `0.0`), and reset to `0.0` when the tick consumes them.
- **Gamepad abstraction**: pure safe Rust `GamepadSource` trait (`NullGamepadSource` by default, zero C/sys dependencies, `unsafe_code = "forbid"`).
- **Focus loss & Escape**: `FocusLost` immediately releases all held keyboard keys, mouse buttons, gamepad buttons/axes, clears pending mouse delta, and sets `cursor_grabbed = false`. `Escape` releases cursor grab without closing the session. Only `CloseRequested` stops the loop.
- **Read-only project**: the window is not an editor and never modifies `project.json` or project assets.
- **Build features & error handling**: window creation and `wgpu` rendering live behind `--features preview`. Without it, `play.window` returns `render.unavailable` (exit 1). If no GPU adapter is found, it returns `render.no_adapter` (exit 1). If window creation, event loop startup, or rendering fails, it returns `render.failed` (exit 1) as JSON without panicking.

### `game.template`

Creates a new project folder from a built-in template. Unknown template names fail with `game.template_unknown`.

- **`robot_course`**: walls, floor, doorway with hinged `door` (`Hinge::panel` + FSM `door_sm`), `robot` (`character` + `melee`), `guard`, `target`, `goal` trigger (`goal_sm` setting `won = true` on `goal.enter`), follow camera `main_cam`, `input_map`, and end condition `reach_goal` (`won == true`, outcome `"win"`).
- Returns `winning_input_log` and `recommended_ticks` (`240`). When `--input-log <path>` is provided, writes the winning input log atomically to `<path>`.
- Generated `robot_course` passes `validate.run` with zero problems.

## Coordinate adapter: planar (`f32`) <-> world (`f64`)

The reused `planar`, `strike`, and `occluders` modules live in `crates/formora-game/src/` and are re-exported from `crates/formora/src/runtime/` so existing public Rust paths remain unchanged.

- World space is right-handed **Z-up** in metres (`f64`): `[X, Y, Z]`.
- Planar space in `planar` and `strike` is **`f32` `(x, along)`**:
  - `planar[0]` (`x`) maps to world **`X`**.
  - `planar[1]` (`along`) maps to world **`Y`**.
  - Planar `angle` (CCW radians) maps to yaw around **`+Z`** (`0` faces `+X`).
  - Planar `height` extends along **`+Z`** from `0.0` to `height`. Only barriers whose world vertical span `[min_z, max_z]` overlaps the queried entity's vertical span `[z_base, z_base + height]` are included (floors with `max_z <= z_base + 1e-6` and ceilings with `min_z >= z_top` do not block).
- `f64 <-> f32` conversion: world coordinates and dimensions narrow via `as f32` when constructing `Barrier`, `Hinge`, `ArcStrike`, `Target`, and `Occluders` inputs. Returned planar positions widen via `as f64` with `-0.0` normalized to `0.0`; world `Z` stays untouched in `f64`.
- Doors in `scene.doors` map to `planar::Hinge` centered at the entity's closed origin with `closed = yaw(closed_rotation)` and `swing = angle_diff(yaw(open_rotation), closed)`; each tick's barrier is constructed via `Hinge::panel(openness)`.

### `state_machine.set`

Creates or replaces a state machine document in `game.state_machines` and optionally binds it to an entity (`game.components.<entity>.state_machine`):

```json
{
  "id": "door_sm",
  "entity": "door",
  "initial": "closed",
  "states": [
    { "name": "closed" },
    { "name": "closing", "on_enter_emit": "door.closing" },
    { "name": "open", "on_enter_emit": "door.opened" }
  ],
  "transitions": [
    { "from": "closed", "to": "closing", "event": "door.trigger" },
    { "from": "closing", "to": "open", "after_ticks": 30 },
    {
      "from": "open",
      "to": "closed",
      "variable": { "name": "locked", "op": "==", "value": true }
    }
  ]
}
```

- **State references**: `initial`, `from`, and `to` must name states listed in `states` (`state_machine.unknown_state` otherwise).
- **Timers**: measured in integer ticks spent in the current state. When an event transitions `closed -> closing` during tick `t`, `ticks_in_state` resets to `0` at the end of tick `t`. On each subsequent tick, `ticks_in_state` increments by `1` before timer transitions are checked. Therefore, after 29 elapsed ticks the machine is still `closing`, and on the 30th elapsed tick it enters `open`.
- **Transition conditions**: a transition may specify `event` (event name), `after_ticks` (minimum elapsed ticks in state), and/or `variable` (global variable comparison with `op` in `==`, `!=`, `<`, `<=`, `>`, `>=`). Invalid operators, empty event names, non-numeric values for ordered comparisons, or transitions with no condition fail with `state_machine.invalid_condition`.
- **Priority**: when multiple transitions match for the same state, the **first matching transition in document order** wins.
- **Side effects**: states may specify `on_enter_emit` (with optional `on_enter_payload`, `<= 4 KiB`) and `on_enter_set_variables`. Transitions may specify `emit` (with optional `emit_payload`, `<= 4 KiB`) and `set_variables`.

### `script.add` and `script.check`

`script.add` imports a `.wasm` binary or `.wat` text file, validates syntax/size/imports/exports, stores the canonical `.wasm` bytes as a content-addressed asset in `assets/<sha256>`, and records it in `game.scripts.<id>`. If `entity` is provided, it attaches `game.components.<entity>.script = id`.

- Maximum source or compiled WASM size: **4 MiB** (`script.too_large`).
- Required exports: `on_tick: () -> ()` and `on_event: () -> ()`. Optional export: `memory` (WebAssembly linear memory).
- Permitted imports: **only** functions from module `"formora"` listed in the host ABI table below. Any other module, unknown function name, or mismatched signature fails with `script.forbidden_import` (exit 1 in `script.add`).
- `script.check` validates either an existing project script (`id`) or a local file (`file`) without executing it. If validation finds problems, it returns `ok: true`, `result.passed: false`, `result.problems: [{ code, message, path? }]`, and **exit code 2**.

### Events

Events carry:

- `tick`: zero-based tick index when emitted.
- `seq`: monotonically increasing sequence number within the run.
- `name`: non-empty string identifying the event.
- `entity`: optional source entity ID.
- `payload`: JSON value (compact UTF-8 size `<= 4 KiB`, default `null`).

Input logs can emit events using action `emit_event` with `value: { "name": "...", "payload": ... }` (and optional `entity`). Events emitted during a tick are processed in **FIFO emission order**. Each tick processes at most **64** events across all cascades (input -> state machines -> scripts -> emitted events). Attempting to process a 65th event in the same tick stops with `event.cascade_limit` (with 64 events processed and `details: { "tick": ..., "processed": 64, "limit": 64 }`).

### WASM host ABI (`formora` module)

Sandboxed scripts have **zero** filesystem, network, clock, environment, or thread access.
All pointer/length arguments `(ptr: i32, len: i32)` refer to bytes in the guest's exported `memory`.
Out-of-bounds memory access, invalid UTF-8/JSON, invalid axes, or writing non-finite (`NaN`, `Inf`) or out-of-range (`|v| > 1e9`) values trap with `script.trap`.

| Function | Signature | Behavior |
|---|---|---|
| `get_position` | `(axis: i32) -> f64` | Returns self entity world position axis (`0=x, 1=y, 2=z`) in metres. |
| `set_position` | `(axis: i32, value: f64) -> ()` | Sets self entity position axis and rebases the motion anchor. Traps on `NaN`/`Inf`/`|v| > 1e9`. |
| `get_velocity` | `(axis: i32) -> f64` | Returns self entity linear velocity axis in m/s. |
| `set_velocity` | `(axis: i32, value: f64) -> ()` | Sets self entity linear velocity axis and rebases the motion anchor. Traps on `NaN`/`Inf`/`|v| > 1e9`. |
| `get_var_f64` | `(name_ptr: i32, name_len: i32) -> f64` | Reads a global numeric variable (`0.0` if absent or non-numeric). |
| `set_var_f64` | `(name_ptr: i32, name_len: i32, value: f64) -> ()` | Writes a global float variable. Traps on `NaN`/`Inf`/`|v| > 1e9` or invalid ID. |
| `get_var_i64` | `(name_ptr: i32, name_len: i32) -> i64` | Reads a global integer/boolean variable (`0` if absent). |
| `set_var_i64` | `(name_ptr: i32, name_len: i32, value: i64) -> ()` | Writes a global integer variable. |
| `emit_event` | `(name_ptr: i32, name_len: i32, payload_ptr: i32, payload_len: i32) -> ()` | Emits an event from this entity (`payload_len == 0` produces `null`; max 4 KiB JSON). |
| `event_name_len` | `() -> i32` | Byte length of the active event name inside `on_event` (`0` outside). |
| `event_name_copy` | `(dst_ptr: i32, dst_len: i32) -> i32` | Copies active event name bytes into guest memory, returning bytes written. |
| `event_payload_len` | `() -> i32` | Byte length of compact JSON payload of the active event. |
| `event_payload_copy` | `(dst_ptr: i32, dst_len: i32) -> i32` | Copies active event JSON payload bytes into guest memory, returning bytes written. |
| `rng_next_f64` | `() -> f64` | Draws a deterministic float in `[0.0, 1.0)` from `(seed, "script", entity, tick, counter)`. |
| `rng_next_u64` | `() -> i64` | Draws deterministic 64-bit integer bits from the same stream. |
| `get_tick` | `() -> i64` | Returns the current zero-based tick index. |
| `log` | `(msg_ptr: i32, msg_len: i32) -> ()` | Appends a bounded UTF-8 log message (`<= 1,024` bytes) with tick and entity ID. |

Resource limits:

- **Fuel**: defaults to `1,000,000` per call to `on_tick` / `on_event`. Exhausting fuel aborts with `script.fuel_exhausted` (exit 1).
- **Linear memory**: capped at `16 MiB` (256 pages of 64 KiB). Declaring or growing past 16 MiB aborts with `script.memory_limit` (exit 1).
- **Error attribution**: runtime script errors (`script.fuel_exhausted`, `script.memory_limit`, `script.trap`, `event.cascade_limit`) include the `entity` ID and `tick` number in both the message and `error.details`.

## Storage in `project.json`

Game authoring data lives in the optional `game` section of `project.json`:

- `game.components`: map of entity ID to `{ velocity?, random?, character?, melee?, trigger?, camera_rig?, state_machine?, script?, variables? }`.
- `game.input_map`: optional `{ actions?, axes? }` mapping names to keyboard/mouse/gamepad code lists.
- `game.rules`: `{ variables?, end_conditions? }`.
- `game.state_machines`: map of state machine ID to `{ entity?, initial, states, transitions }`.
- `game.scripts`: map of script ID to `{ asset, size_bytes, source_format, fuel_limit }`.

The section is omitted when empty (`skip_serializing_if`). `project.json` remains `schema_version: 2`,
so older `schema_version: 2` projects without `game` load directly with empty game data, and
`schema_version: 1` scene files continue to migrate via `project.migrate`.

References to entities inside `game.components` (including `camera_rig.target`), `game.rules.end_conditions` (`entity_position`),
and `game.state_machines` (`entity`) participate in scene validation, `scene.rename`, `scene.duplicate`,
and `scene.delete` (`scene.in_use` blocks deleting an entity referenced by an end condition, state machine, or camera rig).

## Fixed system execution order

Each simulation tick executes index `t` (`0..ticks`). After tick `t` completes, `completed_tick = t + 1`.
Within each tick, systems execute in this fixed order:

1. **`input`**: Applies input events with `event.tick == t` in log order. Supported built-in actions:
   - `set_velocity`: sets entity linear (and optional angular) velocity.
   - `add_velocity`: adds to entity linear velocity.
   - `set_variable`: sets a global or entity variable.
   - `add_variable`: adds a numeric delta to a global or entity variable.
   - `emit_event`: enqueues a game event (`value: { "name": ..., "payload"?: ... }`) for this tick.
   - Any other action name is still accepted and folded into the canonical `input_digest`.
   Every applied event updates `input_count` and chains into the SHA-256 `input_digest`.
2. **`random`**: Visits entities with a `random` component in sorted ID order. Computes a deterministic sample in `[min, max]` from `(seed, stream_id, entity_id, tick)` using SplitMix64 (no external non-deterministic RNG). Stores it on the entity runtime state and optionally writes it to the configured global variable.
3. **`motion`**: Visits entities in sorted ID order. Advances `position[i] += linear[i] / tick_rate` and, when angular velocity is non-zero, integrates orientation using `libm` sine and cosine.
4. **`rules`**: Evaluates `end_conditions` in sorted ID order. The first satisfied condition records `GameOutcome { condition, outcome, tick: t + 1 }` and stops further ticks.
5. **Registered extensions**: Runs any custom systems registered through the `RuntimeSystem` trait in registration order. When state machines, scripts, or events are active, `EventFsmScriptSystem` runs state machine timers/conditions, calls script `on_tick`, and drains the FIFO event queue (dispatching events to state machines and scripts `on_event`, up to 64 events per tick). Script globals and linear memory SHA-256, state machine states/timers, and event counts/digests are included in `snapshot()` and the canonical `state_sha256`.

## State extension trait (`RuntimeSystem`)

Future runtime modules (events, scripts, input mapping, AI, audio, UI, physics integration) attach
state and behavior through `RuntimeSystem`:

- `name(&self) -> &str`: unique stable system name.
- `tick(&mut self, ctx: &mut TickContext<'_>)`: runs after built-in systems each tick.
- `snapshot(&self) -> Value`: returns deterministic JSON included in `play.state` and in the canonical state SHA-256 hash.
- `restore(&mut self, state: &Value) -> Result<()>`: restores internal state from a snapshot.

## Input log, canonical state hash, and replay format

Input logs are JSON documents:

```json
{
  "schema_version": 1,
  "events": [
    { "tick": 300, "action": "set_variable", "value": { "name": "phase", "value": 2 } }
  ]
}
```

Events must be sorted in non-decreasing `tick` order (`play.input_unordered` otherwise).

The canonical state hash is the lowercase hex SHA-256 of compact UTF-8 JSON with all object keys
sorted lexicographically and `-0.0` normalized to `0.0`. It covers `tick`, `tick_rate`, `seed`,
`time_seconds`, `entities` (sorted by ID), `variables` (sorted by name), `input_count`,
`input_digest`, `ended`, and `systems` (sorted by system name).

Replay files (`schema_version: 1`) store:

- `schema_version`: `1`
- `project_revision`: project revision at record time
- `tick_rate`: fixed tick rate in Hz
- `ticks`: total ticks executed
- `seed`: explicit `u64` seed
- `inputs`: ordered input events applied during the run
- `checkpoints`: array of `{ tick, state_sha256 }` recorded every 60 completed ticks (`60, 120, 180, ...`)
- `final_state_sha256`: canonical state hash after the last completed tick

Because checkpoints occur after ticks `59, 119, 179, 239, 299, 359, ...` (completed counts `60, 120, 180, 240, 300, 360, ...`),
an input at `tick: 300` does not affect checkpoint `300` and is first detected at checkpoint `360`.

## Errors and check results

| Code | Exit | Meaning |
|---|---|---|
| `game.component_unknown` | 1 | Unknown component or rule name passed to `game.set_component`. |
| `play.invalid_tick_rate` | 1 | `tick_rate` is outside `1..=240` Hz. |
| `play.tick_limit` | 1 | `ticks` or `at_tick` exceeds `1_000_000`. |
| `play.entity_limit` | 1 | Scene has more than `10_000` entities. |
| `play.input_unordered` | 1 | Input log events are not in non-decreasing tick order. |
| `play.revision_mismatch` | 1 | Replay `project_revision` differs from the project's revision. |
| `play.replay_mismatch` | 2 | Check result (`ok: true`, `result.passed: false`, `result.code: "play.replay_mismatch"`, `result.tick: <first mismatch>`). |
| `render.unavailable` | 1 | `play.window` was built without the `preview` feature. |
| `render.no_adapter` | 1 | No GPU adapter is available to open the `play.window` renderer. |
| `render.failed` | 1 | Opening the `play.window` event loop, window, or drawing a frame failed. |
| `event.cascade_limit` | 1 | More than 64 events were triggered in a single tick (64 events processed before aborting). |
| `state_machine.unknown_state` | 1 | A state machine `initial`, `from`, or `to` references a state not in `states`. |
| `state_machine.invalid_condition` | 1 | A state machine transition condition is invalid (bad operator, empty event, missing condition, or incompatible value). |
| `script.invalid_module` | 1 | A `.wasm` or `.wat` module is malformed or missing required exports (`on_tick`, `on_event`). |
| `script.forbidden_import` | 1 or 2 | A module imports outside the permitted `formora` host ABI (exit 1 for `script.add`, exit 2 check result for `script.check`). |
| `script.fuel_exhausted` | 1 | Script execution exceeded its per-call fuel limit (default 1,000,000). Includes `entity` and `tick`. |
| `script.memory_limit` | 1 | Script linear memory exceeds or attempted to grow past 16 MiB. Includes `entity` and `tick`. |
| `script.trap` | 1 | Script trapped (e.g. unreachable, divide by zero, invalid memory access, or writing `NaN`/`Inf`/out-of-bounds values). Includes `entity` and `tick`. |
| `script.too_large` | 1 | Script source or compiled WASM module exceeds 4 MiB. |
| `input.unknown_action` | 1 | Input log uses an action or axis not defined in `game.input_map`. |
| `input.value_out_of_range` | 1 | Input action or axis value is outside `-1.0..=1.0` or non-finite. |
| `trigger.invalid_shape` | 1 | Trigger shape is unknown or has invalid dimensions (non-positive or non-finite). |
| `camera.target_not_found` | 1 | `game.set_camera` target entity does not exist. |
| `character.start_blocked` | 1 | Character starts overlapping a solid obstacle at tick 0. |
| `game.template_unknown` | 1 | Unknown template name passed to `game.template`. |
