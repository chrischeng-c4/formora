# Game saves (`.fsave`)

Formora snapshots running deterministic game simulations to a versioned, checksummed
`.fsave` file (`save.write`), inspects save metadata without loading the full project
(`save.inspect`), and resumes simulation from any saved tick (`play.run --from-save`).

All save logic lives in `crates/formora-game/src/save.rs` with zero new crates.io
dependencies, sorted `BTreeMap`/`BTreeSet` serialization, zero `HashMap`, and zero `unsafe`.

## Conventions and limits

- **Units**: metres (positions), seconds (`time_seconds = tick / tick_rate`), metres/second (linear velocity), radians/second (angular velocity), right-handed Z-up axes.
- **Determinism**: identical project, seed, tick rate, and ordered inputs produce byte-identical `.fsave` payloads and identical `state_sha256` hashes whether run straight through or saved and resumed.
- **Project immutability**: `save.write`, `save.inspect`, and `play.run --from-save` never modify `project.json` or project assets.
- **Size limit**: `64 MiB` (`67,108,864` bytes). Both `save.write` and `save.inspect`/`play.run --from-save` enforce this limit; readers check filesystem metadata length **before** reading or allocating, and never allocate from an untrusted length field.
- **Schema version**: `save_schema_version = 1`. Older versions upgrade through `migrate_save(...)`. Newer versions fail with `save.version_unsupported` (checked **after** SHA-256 verification).

| Parameter | Default | Limit | Error |
|---|---|---|---|
| Save file size | - | `<= 64 MiB` | `save.too_large` |
| `at_tick` / `ticks` | required | `0..=1_000_000` | `play.tick_limit` |
| `tick_rate` | `60` Hz | `1..=240` Hz | `play.invalid_tick_rate` |
| `overwrite` | `false` | boolean | `save.exists` |

## Operations

| Operation | Effect | Project | CLI alias | Purpose |
|---|---|---|---|---|
| `save.write` | `external` | required | `formora save write` | Run to `at_tick` and atomically write a `.fsave` snapshot outside the project folder |
| `save.inspect` | `query` | none | `formora save inspect` | Verify framing and checksum, then return version, project identity, tick, size, SHA-256, and variables summary |
| `play.run` | `external` | required | `formora play run` | Extended with optional `--from-save <path>` to resume `ticks` additional ticks from a saved snapshot |

Examples:

```sh
formora save write --project course.formora --at-tick 300 --seed 7 --input-log inputs.json --output slot1.fsave
formora save inspect --file slot1.fsave
formora play run --project course.formora --from-save slot1.fsave --ticks 300 --input-log inputs.json
```

### Atomic write behavior

When writing a `.fsave` file:

1. Reject paths inside the project folder with `input.invalid`.
2. If the output path already exists and `overwrite` is `false`, fail immediately with `save.exists` before running or modifying anything.
3. Write the complete framed file to a sibling temporary file in the destination directory.
4. Call `File::sync_all()`, close the file, and atomically `rename` it into place. On error, remove the temporary file.

### Input log ticks on resume

Input log `tick` values are **absolute** zero-based simulation ticks. When resuming from a save at tick `T`, any input event with `tick < T` has already executed and is skipped. Events with `tick >= T` are applied in order during ticks `T .. T + ticks`.

## `.fsave` envelope format (52-byte header)

| Offset | Size | Field | Encoding |
|---|---|---|---|
| `0` | `8` | `magic` | ASCII `FRMSAVE\0` |
| `8` | `4` | `envelope_version` | `u32` little-endian (`1`) |
| `12` | `8` | `payload_len` | `u64` little-endian byte length of the JSON body |
| `20` | `32` | `sha256` | Raw SHA-256 digest of `bytes[0..20] \|\| payload` |
| `52` | `payload_len` | `payload` | Canonical sorted UTF-8 JSON body |

Read validation order:

1. Check `metadata.len() <= 64 MiB` (`save.too_large`).
2. Read the file and require `len >= 52` (`save.truncated`).
3. Verify `52u64.checked_add(payload_len) == Some(len as u64)` (`save.truncated`).
4. Verify `Sha256(bytes[0..20] || bytes[52..]) == bytes[20..52]` and `magic == b"FRMSAVE\0"` (`save.checksum_mismatch`).
5. Parse JSON payload and check `save_schema_version`:
   - `> 1` -> `save.version_unsupported`
   - `< 1` -> upgrade via `migrate_save(...)`
6. When loading into a project (`play.run --from-save`), compare `project_id` (canonical SHA-256 of scene content without `revision`) and `revision` against the target project (`save.project_mismatch` if either differs).

## Snapshot contents

The version 1 JSON payload stores:

- Metadata: `save_schema_version` (`1`), `project_id`, `revision`, `tick`, `tick_rate`, `seed`.
- `runtime`: entities (`position`, `rotation`, `linear_velocity`, `angular_velocity`, `random_value`, `variables`, `base_position`, `base_tick`), global `variables`, `ended`, `input_count`, `input_digest`, `pending_noise`, and spatial runtime state (`axis_values`, `doors`, `cameras`, `trigger_inside`, `ever_moved`, `pending_attacks`).
- `events`: `EventFsmScriptSystem` state (`fsms` current states/timers/`entered_this_tick`, `scripts` linear memory + mutable exported globals + `rng_calls`, `events_count`, `events_digest`, `events`, `logs`, `pending_external`, `last_tick_events`, `last_tick_noise`).
- `ai`: optional `AiSystem` state (`perceived` sight/hearing memory timers, `trees` wait/repeat counters, cached navmesh paths, active node path, last status, blackboard).

## Errors

| Code | Exit | Meaning |
|---|---|---|
| `save.checksum_mismatch` | 1 | File magic or SHA-256 checksum does not match its contents. |
| `save.exists` | 1 | Output file already exists and `overwrite` was not `true`. |
| `save.project_mismatch` | 1 | Save `project_id` or `revision` does not match the target project. |
| `save.too_large` | 1 | Save file exceeds the 64 MiB limit. |
| `save.truncated` | 1 | Save file is shorter than the 52-byte header or its length does not match `payload_len`. |
| `save.version_unsupported` | 1 | Save `save_schema_version` is newer than this binary supports. |
