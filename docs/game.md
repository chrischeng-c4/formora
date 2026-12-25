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
| Input log events | - | `<= 1_000_000` | `limit.exceeded` |
| Input log / replay file size | - | `<= 64 MiB` | `limit.exceeded` |

## Operations

| Operation | Effect | CLI alias | Purpose |
|---|---|---|---|
| `game.set_component` | `edit` | `formora game set-component` | Set or remove an entity game component (`velocity`, `random`) or game rule (`variable`, `end_condition`) |
| `state_machine.set` | `edit` | `formora state-machine set` | Create or replace a JSON state machine document and bind it to an entity |
| `script.add` | `edit` | `formora script add` | Import a `.wasm` or `.wat` script as a content-addressed asset and attach it to an entity |
| `script.check` | `query` | `formora script check` | Validate script syntax, exports, imports, and size without executing (exit 2 when invalid) |
| `play.run` | `external` | `formora play run` | Run `ticks` fixed ticks, apply optional input log, return final state hash and summary, optionally write a replay file |
| `play.state` | `query` | `formora play state` | Run to `at_tick` and return entities (with optional entity filter and pagination), variables, and system snapshots |
| `play.events` | `query` | `formora play events` | Run `ticks` fixed ticks and list emitted events (filterable by name and entity, paginated) |
| `play.replay` | `query` | `formora play replay` | Replay a recorded replay file and verify every 60-tick checkpoint and final state hash |

Examples:

```sh
formora game set-component --project course.formora --entity crate --component velocity --value '{"linear":[1.5,0,0]}'
formora state-machine set --project course.formora --input door_sm.json
formora script add --project course.formora --id mover --file mover.wat --entity robot
formora script check --project course.formora --id mover
formora play run --project course.formora --ticks 600 --seed 7 --input-log inputs.json --record run.replay.json
formora play state --project course.formora --at-tick 120 --seed 7 --entity crate
formora play events --project course.formora --ticks 600 --seed 7 --name door.opened
formora play replay --project course.formora --replay run.replay.json
```

### `game.set_component`

| Component | Target | Value fields |
|---|---|---|
| `velocity` | requires `entity` | `linear`: `[f64; 3]` m/s, optional `angular`: `[f64; 3]` rad/s (default `[0,0,0]`). Finite, abs `<= 1e9`. |
| `random` | requires `entity` | `stream_id`: valid ID, optional `min`: `f64` (default `0.0`), optional `max`: `f64` (default `1.0`), optional `variable`: global variable name to update each tick. Requires `min <= max`. |
| `variable` | optional `entity` | `value` is a scalar (`bool`, `int`, `float`, `string`), or `{"name": ..., "value": ...}` if `name` is omitted. With `entity`, stored as an entity variable; without `entity`, stored as a global game rule variable. |
| `end_condition` | no `entity` | `id` (or `name`), `outcome` (default `"ended"`), and `kind`: `max_ticks` (`ticks`), `variable_equals` (`variable`, `value`), `variable_compare` (`variable`, `op`, `value`), or `entity_position` (`entity`, `axis`, `op`, `value`). |

Set `remove: true` or `value: null` to remove a component or rule. Unknown component names fail with `game.component_unknown`.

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

- `game.components`: map of entity ID to `{ velocity?, random?, variables?, state_machine?, script? }`.
- `game.rules`: `{ variables?, end_conditions? }`.
- `game.state_machines`: map of state machine ID to `{ entity?, initial, states, transitions }`.
- `game.scripts`: map of script ID to `{ asset, size_bytes, source_format, fuel_limit }`.

The section is omitted when empty (`skip_serializing_if`). `project.json` remains `schema_version: 2`,
so older `schema_version: 2` projects without `game` load directly with empty game data, and
`schema_version: 1` scene files continue to migrate via `project.migrate`.

References to entities inside `game.components`, `game.rules.end_conditions` (`entity_position`),
and `game.state_machines` (`entity`) participate in scene validation, `scene.rename`, `scene.duplicate`,
and `scene.delete` (`scene.in_use` blocks deleting an entity referenced by an end condition or state machine).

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
| `event.cascade_limit` | 1 | More than 64 events were triggered in a single tick (64 events processed before aborting). |
| `state_machine.unknown_state` | 1 | A state machine `initial`, `from`, or `to` references a state not in `states`. |
| `state_machine.invalid_condition` | 1 | A state machine transition condition is invalid (bad operator, empty event, missing condition, or incompatible value). |
| `script.invalid_module` | 1 | A `.wasm` or `.wat` module is malformed or missing required exports (`on_tick`, `on_event`). |
| `script.forbidden_import` | 1 or 2 | A module imports outside the permitted `formora` host ABI (exit 1 for `script.add`, exit 2 check result for `script.check`). |
| `script.fuel_exhausted` | 1 | Script execution exceeded its per-call fuel limit (default 1,000,000). Includes `entity` and `tick`. |
| `script.memory_limit` | 1 | Script linear memory exceeds or attempted to grow past 16 MiB. Includes `entity` and `tick`. |
| `script.trap` | 1 | Script trapped (e.g. unreachable, divide by zero, invalid memory access, or writing `NaN`/`Inf`/out-of-bounds values). Includes `entity` and `tick`. |
| `script.too_large` | 1 | Script source or compiled WASM module exceeds 4 MiB. |
