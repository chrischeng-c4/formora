# Cooking and packaging

Formora cooks a `.formora` project into a deterministic, self-contained content folder and packages it with a runtime executable so an agent or user can run it headlessly without the original authoring project.

The pure cooking, pruning, manifest verification, and fixed-tick execution live in `crates/formora-game/src/cook.rs` and `crates/formora-game/src/package.rs`. Headless PNG capture for `package.run --render-every` is wired in `crates/formora/src/operations.rs` using `formora-render`, keeping `formora-game` free of renderer dependencies.

## Units and axes

Cooked scenes keep the authoring conventions unchanged:

- Metres, right-handed, Z up
- Radians in files (`_degrees` suffixes where authored in degrees)
- `f64` simulation state and deterministic `libm` math
- Fixed tick rate in Hz (`1..=240`, default `60`)

## Supported targets

| Target | Runner filename |
|---|---|
| `windows-x86_64` | `formora.exe` |
| `linux-x86_64` | `formora` |
| `macos-aarch64` | `formora` |
| `macos-x86_64` | `formora` |

Any other target returns `cook.unsupported_target`.

When running `package.build`, `--runner` defaults to the current `formora` executable only when `--target` matches the host target. Cross-target packaging requires an explicit `--runner` path; otherwise `package.build` returns `package.runner_required`. Cross-compilation is out of scope.

## Operations

All operations are registered once and exposed through both `formora ops run` and hyphenated CLI subcommands.

### `cook.build`

Collects reachable content from the project, verifies referenced asset blobs and SHA-256 digests, prunes unused assets, and writes a deterministic cooked folder.

```sh
formora cook build --project game.formora --target linux-x86_64 --output build/cooked
```

- Fails with `merge.unresolved` if `scene.conflicts` is non-empty.
- Walks entities, instanced collections, mesh assets, mesh selections, skin bindings, shape keys, materials, material node graphs (including parent chains and function subgraphs), textures (and UDIM tiles), images, and attached WASM/WAT scripts.
- Prunes unreferenced mesh assets (and their blobs, selections, shape keys, and skin bindings), unreferenced materials and material graphs, unreferenced textures, unreferenced collections, and unreferenced scripts.
- Verifies all referenced asset blobs exist and match their SHA-256 digest; any missing or corrupted blob fails with `cook.missing_asset` and lists the reference chain (for example `entity/crate -> mesh_asset/crate_mesh -> assets/<sha256>`), leaving no output folder behind.
- Strips `asset_libraries`, `asset_links`, and `authoring_context` so cooked content contains zero external library links and zero host absolute paths.
- Keeps `object_context` so `parent_inverse` transforms remain exact for deterministic replay.
- All cooked JSON files use sorted object keys, 2-space indentation, LF line endings, and a trailing newline. No timestamps or absolute host paths are written.

### `package.build`

Cooks the project, copies the target runner executable (`formora` or `formora.exe`, with executable permissions on Unix), and writes `manifest.json` covering the runner and every cooked file.

```sh
formora package build --project game.formora --target linux-x86_64 --runner /opt/formora/formora --output build/game
```

### `package.verify`

Checks `manifest.json` schema, `runtime_version`, and every listed file's presence, byte size, and SHA-256 digest.

```sh
formora package verify --dir build/game
```

`package.verify` is a check:

- When valid: exit code `0`, `ok: true`, `result.passed: true`, empty `issues`.
- When tampered or missing a file: exit code `2`, `ok: true`, `result.passed: false`, issue code `package.corrupt`.
- When `runtime_version` does not match the running binary: exit code `2`, `ok: true`, `result.passed: false`, issue code `package.version_mismatch`.

### `package.run`

Verifies the package manifest and all listed file digests before executing fixed simulation ticks from the cooked `project.json` and `assets/`.

```sh
formora package run --dir build/game --ticks 600 --seed 1 --render-every 300 --output build/shots
```

- When `--dir` is omitted, checks `./manifest.json` first and then `<exe_dir>/manifest.json` (beside the running executable), so a packaged binary launched directly reads its adjacent package.
- Any missing/tampered file fails before simulation starts with `package.corrupt` (exit `1`).
- Any incompatible `runtime_version` fails before simulation starts with `package.version_mismatch` (exit `1`).
- `--ticks` obeys the runtime limit (`0..=1,000,000`, `play.tick_limit`).
- `--tick-rate` obeys `1..=240` Hz (default `60`).
- `--inputs` accepts an optional input log JSON file or replay JSON file (extracting `inputs`).
- `--render-every N` (with `N >= 1`) writes headless PNG captures at ticks `N, 2N, ...` (e.g. `000300.png`, `000600.png`) into `--output` (defaulting to `<dir>/shots`).
- Returns `state_sha256` equal to `play.run`'s `final_state_sha256` for the same project, ticks, tick rate, seed, and inputs.

## Manifest format

`manifest.json` (`schema_version: 1`) uses sorted keys, forward-slash relative paths, LF line endings, and no timestamps or absolute host paths:

```json
{
  "files": [
    {
      "bytes": 123,
      "path": "assets/<sha256>",
      "sha256": "<sha256>"
    },
    {
      "bytes": 456,
      "path": "project.json",
      "sha256": "<sha256>"
    }
  ],
  "kind": "cooked",
  "runtime_version": "0.1.0",
  "schema_version": 1,
  "target": "macos-aarch64"
}
```

For `package.build`, `kind` is `"package"` and `"runner"` is `"formora"` or `"formora.exe"`.

## Overwrite safety and limits

- Output directories must be outside the source `--project` folder.
- A non-empty output directory requires `--overwrite true` and must already contain a valid cooked/package `manifest.json` (`kind` of `"cooked"` or `"package"`). Arbitrary non-empty directories are never wiped and return `cook.output_not_empty`.
- Manifest reads are bounded at `16 MiB`; runner copies are bounded at `512 MiB`; asset reads use the project limit (`1 GiB`).
- Failures during cooking or packaging clean up their temporary staging directory and leave no output folder behind.

## Error codes

| Code | Meaning |
|---|---|
| `cook.missing_asset` | A referenced asset blob is missing or corrupt; error message and details list the reference chain. |
| `cook.output_not_empty` | The output folder is non-empty without `--overwrite true`, or is not an existing cooked/package folder. |
| `cook.unsupported_target` | The target triple is not one of `windows-x86_64`, `linux-x86_64`, `macos-aarch64`, `macos-x86_64`. |
| `merge.unresolved` | The project has unresolved merge conflicts in `scene.conflicts`. |
| `package.corrupt` | `manifest.json` is malformed or a packaged file is missing, resized, or has a mismatched SHA-256. |
| `package.runner_required` | Cross-target `package.build` omitted `--runner`. |
| `package.version_mismatch` | The package `runtime_version` does not match the running Formora version. |
