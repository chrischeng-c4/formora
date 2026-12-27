# Plugins

Status: implemented for `#198` (`0.9-04`).

Formora lets a project install sandboxed WebAssembly (`.wasm`) plugins that expose new
`domain.verb` operations through the same CLI (`formora ops list`, `formora ops describe`,
`formora ops run`, `formora <plugin> <verb>`) and MCP (`ops_search`, `ops_describe`, `ops_run`)
interfaces as built-in operations.

## Scope

- Plugins live inside a project folder and are locked in `project.json` under `plugins` by SHA-256.
- Plugin code is executed by `wasmi` inside `crates/formora-plugin` (which depends only on
  `crates/formora-core` and existing workspace crates).
- Plugins cannot mutate the project directly. Each invocation reads a bounded JSON snapshot of the
  scene and returns a list of built-in operations that the host executes atomically as a single
  batch revision (one undo step).
- Excluded: custom scene data types, custom import formats, custom render passes, inter-plugin
  dependencies, online plugin repositories, signing, and WASI.

## Operations

All plugin management operations are registered once in `crates/formora-plugin/src/operations.rs`:

| Operation | Effect | Project | Summary |
|---|---|---|---|
| `plugin.install` | `edit` | required | Validate a manifest and `.wasm` module, store the module by SHA-256 in `assets/`, and record it in `project.json`. |
| `plugin.list` | `query` | required | List installed plugins in sorted ID order with version, ABI, SHA-256, permissions, and operations. |
| `plugin.remove` | `edit` | required | Remove an installed plugin record from `project.json`. |
| `plugin.inspect` | `query` | none | Validate a manifest and `.wasm` module and report its SHA-256, imports, and exports without installing. |

```sh
formora plugin install --project room.formora --file stairs.wasm --manifest stairs.json
formora plugin list --project room.formora
formora plugin remove --project room.formora --id stairs
formora plugin inspect --file stairs.wasm --manifest stairs.json
```

## Manifest format

A manifest is a JSON object with `deny_unknown_fields`:

| Field | Rule |
|---|---|
| `id` | Matches `^[a-z]+$`, length 1 to 64. Must not collide with any built-in operation domain, alias, or reserved CLI command (`ops`, `help`, `baseline`, `parity`, `preview`, `render`, `mcp`). |
| `version` | Non-empty printable ASCII string, length 1 to 64. |
| `abi` | Must equal `1`. |
| `operations` | 1 to 64 entries with unique `verb` values. |

Each entry in `operations` has:

| Field | Rule |
|---|---|
| `verb` | Snake case (`a-z` words joined by `_`). Exposed as `<id>.<verb>` and CLI `<id> <verb-with-hyphens>`. |
| `summary` | Single line, 1 to 120 characters, no control characters. |
| `effect` | `"query"` or `"edit"`. |
| `input_schema` | JSON Schema object with `"type": "object"`, no unknown keywords, no reserved call option names (`dry_run`, `expect_revision`, `glb`, `help`, `input`, `project`, `request`, `scene`), and a non-empty `description` on every property. |
| `output_schema` | JSON Schema object with no unknown keywords. |
| `examples` | Non-empty list of valid input objects matching `input_schema`. |

## Sandbox and limits

| Resource | Limit | Error code |
|---|---|---|
| Imports | 0 imports permitted (no filesystem, network, clock, WASI, or host functions) | `plugin.forbidden_import` |
| Fuel per call | `1_000_000_000` | `plugin.fuel_exhausted` |
| Linear memory | `256 MiB` (`4096` WASM pages of 64 KiB) | `plugin.memory_limit` |
| WASM module size | `16 MiB` | `plugin.too_large` |
| Manifest size | `256 KiB` | `plugin.too_large` |
| Output payload | `16 MiB` | `plugin.output_limit` |
| Emitted operations | `1_000` | `plugin.output_limit` |
| Scene snapshot | `4 MiB` | truncated to bounded summary |
| Randomness | Deterministic only; derived from input `seed` (default `0`) | — |
| Integrity | SHA-256 checked on every call against `assets/<sha256>` | `plugin.corrupt` |

## ABI v1

A compliant plugin module has zero imports and exports:

- `memory`: linear memory (`minimum <= 4096` pages).
- `alloc(size: i32) -> i32`: returns a writable offset in linear memory for `size` bytes.
- `run(ptr: i32, len: i32) -> i64`: reads a UTF-8 JSON request at `[ptr .. ptr + len]` and returns
  `(out_len << 32) | out_ptr` pointing to a UTF-8 JSON response.

### Request JSON

```json
{
  "verb": "build",
  "input": { "steps": 10, "step_height": 0.18, "step_depth": 0.28, "width": 1.0, "seed": 0 },
  "seed": 0,
  "scene": {
    "revision": 0,
    "time_seconds": 0.0,
    "entities": [],
    "materials": [],
    "meshes": [],
    "collections": []
  }
}
```

### Response JSON

```json
{
  "operations": [
    {
      "operation": "scene.create",
      "input": { "id": "step_0", "kind": "cube", "size": [1, 0.28, 0.18], "translation": [0, 0.14, 0.09] }
    }
  ],
  "result": { "steps": 10, "total_height": 1.8 }
}
```

- Units and axes follow Formora conventions: metres, right-handed, Z up.
- All emitted operations must be built-in operations (never `plugin.*`, another plugin operation,
  `batch.run`, or `external` operations).
- For `effect: "query"`, emitted operations must have `effect: "query"`.
- For `effect: "edit"`, emitted operations execute atomically via the project batch runner. If any
  step fails (for example the 3rd of 3 operations), earlier steps are rolled back and `revision`
  stays unchanged. A successful call advances `revision` by 1 and can be reverted with a single
  `history.undo`.

## Discovery and frontends

- `formora ops list` without `--project` lists only built-in operations.
- `formora ops list --project room.formora` includes built-in operations and that project's
  installed plugin operations.
- `formora ops describe stairs.build --project room.formora` returns the plugin operation schema.
- `formora ops run stairs.build --project room.formora --input ...` and
  `formora stairs build --project room.formora --steps 10 --step-height 0.18` invoke the same
  operation generated from the manifest's `input_schema`.
- MCP keeps its exact 6 fixed tools (`ops_search`, `ops_describe`, `ops_run`, `ops_batch`,
  `project_query`, `render`). When serving a project (`formora mcp --project room.formora`),
  `ops_search`, `ops_describe`, and `ops_run` discover and execute installed plugin operations,
  producing byte-identical `project.json` to the CLI.

## Errors

| Code | Meaning |
|---|---|
| `plugin.already_exists` | A plugin with this ID is already installed in the project. |
| `plugin.corrupt` | The installed `.wasm` asset is missing or its SHA-256 does not match `project.json`. |
| `plugin.forbidden_import` | The module imports a host function (not allowed in the sandbox). |
| `plugin.fuel_exhausted` | Execution exceeded `1_000_000_000` fuel. |
| `plugin.invalid_manifest` | Manifest JSON is invalid, has a bad ID/ABI/schema, or collides with a built-in domain. |
| `plugin.invalid_module` | WASM bytes are malformed or missing required `memory`, `alloc`, or `run` exports. |
| `plugin.memory_limit` | Linear memory exceeded `256 MiB` (`4096` pages). |
| `plugin.not_found` | No plugin with this ID is installed in the project. |
| `plugin.output_limit` | Output payload exceeded `16 MiB` or emitted more than `1_000` operations. |
| `plugin.too_large` | Module or manifest exceeded its size limit. |
| `plugin.trap` | Execution trapped, returned an invalid pointer/length, or returned invalid response JSON. |

## Implementation files

- `crates/formora-core/src/plugin.rs`: manifest, record, constants, and validation types.
- `crates/formora-plugin/src/lib.rs`: crate root and dynamic registry extension.
- `crates/formora-plugin/src/sandbox.rs`: `wasmi` validation, fuel/memory limiting, and ABI v1 execution.
- `crates/formora-plugin/src/operations.rs`: `plugin.install`, `plugin.list`, `plugin.remove`, `plugin.inspect`.
- `tests/fixtures/plugins/stairs.wat`, `tests/fixtures/plugins/stairs.json`, `tests/fixtures/plugins/stairs.wasm`:
  clean-room example staircase plugin (`stairs.build`).
