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
| Input log events | - | `<= 1_000_000` | `limit.exceeded` |
| Input log / replay file size | - | `<= 64 MiB` | `limit.exceeded` |

## Operations

| Operation | Effect | CLI alias | Purpose |
|---|---|---|---|
| `game.set_component` | `edit` | `formora game set-component` | Set or remove an entity game component (`velocity`, `random`) or game rule (`variable`, `end_condition`) |
| `play.run` | `external` | `formora play run` | Run `ticks` fixed ticks, apply optional input log, return final state hash and summary, optionally write a replay file |
| `play.state` | `query` | `formora play state` | Run to `at_tick` and return entities (with optional entity filter and pagination) and game variables |
| `play.replay` | `query` | `formora play replay` | Replay a recorded replay file and verify every 60-tick checkpoint and final state hash |

Examples:

```sh
formora game set-component --project course.formora --entity crate --component velocity --value '{"linear":[1.5,0,0]}'
formora play run --project course.formora --ticks 600 --seed 7 --input-log inputs.json --record run.replay.json
formora play state --project course.formora --at-tick 120 --seed 7 --entity crate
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

## Storage in `project.json`

Game authoring data lives in the optional `game` section of `project.json`:

- `game.components`: map of entity ID to `{ velocity?, random?, variables? }`.
- `game.rules`: `{ variables?, end_conditions? }`.

The section is omitted when empty (`skip_serializing_if`). `project.json` remains `schema_version: 2`,
so older `schema_version: 2` projects without `game` load directly with empty game data, and
`schema_version: 1` scene files continue to migrate via `project.migrate`.

References to entities inside `game.components` and `game.rules.end_conditions` (`entity_position`)
participate in scene validation, `scene.rename`, `scene.duplicate`, and `scene.delete` (`scene.in_use`
blocks deleting an entity referenced by an end condition).

## Fixed system execution order

Each simulation tick executes index `t` (`0..ticks`). After tick `t` completes, `completed_tick = t + 1`.
Within each tick, systems execute in this fixed order:

1. **`input`**: Applies input events with `event.tick == t` in log order. Supported built-in actions:
   - `set_velocity`: sets entity linear (and optional angular) velocity.
   - `add_velocity`: adds to entity linear velocity.
   - `set_variable`: sets a global or entity variable.
   - `add_variable`: adds a numeric delta to a global or entity variable.
   - Any other action name is still accepted and folded into the canonical `input_digest`.
   Every applied event updates `input_count` and chains into the SHA-256 `input_digest`.
2. **`random`**: Visits entities with a `random` component in sorted ID order. Computes a deterministic sample in `[min, max]` from `(seed, stream_id, entity_id, tick)` using SplitMix64 (no external non-deterministic RNG). Stores it on the entity runtime state and optionally writes it to the configured global variable.
3. **`motion`**: Visits entities in sorted ID order. Advances `position[i] += linear[i] / tick_rate` and, when angular velocity is non-zero, integrates orientation using `libm` sine and cosine.
4. **`rules`**: Evaluates `end_conditions` in sorted ID order. The first satisfied condition records `GameOutcome { condition, outcome, tick: t + 1 }` and stops further ticks.
5. **Registered extensions**: Runs any custom systems registered through the `RuntimeSystem` trait in registration order.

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
