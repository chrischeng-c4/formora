# Asset libraries, dependencies, and checks

Projects can share reusable assets (entities, mesh assets, materials, and collections) across `.formora` project folders without modifying source libraries. All operations are defined in `crates/formora-core/src/asset_lib.rs` and registered in `crates/formora-core/src/operations.rs`.

Conventions match the rest of Formora: metres, right-handed, Z up, radians in files (`_degrees` where explicitly named), `f64` authoring precision, deterministic `BTreeMap` / `BTreeSet` ordering, and zero writes to any source library folder.

## Data model

Three optional top-level maps are stored on `Scene` (in `crates/formora-core/src/scene.rs`) and omitted when empty so existing project documents stay byte-identical:

- `asset_libraries`: maps library name (`1..=128` ASCII `A-Z a-z 0-9 _ -`) to `{ "path": "<relative/slash/path>" }`. Paths are stored relative to the current `.formora` project directory and always normalized with `/` separators.
- `asset_links`: maps local ID to `{ library, source_id, kind, sha256, cache_asset, overrides?, tags? }`.
  - `sha256` is the 64-hex-character canonical SHA-256 of the source asset and its transitive dependencies at link time or last `asset.relink --accept-changes`.
  - `cache_asset` is the content-addressed snapshot asset ID stored inside the project's `assets/` store so the project opens, evaluates, measures, and renders even if the source library is temporarily unavailable.
  - `overrides` permits only `transform`, `material`, and `visible`. Any other override key returns `asset.override_unsupported`.
- `asset_tags`: maps `"<kind>/<id>"` (where `<kind>` is `entity`, `mesh`, `material`, or `collection`) to a sorted set of tag strings.

Source libraries are always accessed strictly read-only: no lock file, temp file, or metadata file is ever created or modified inside a library `.formora` folder.

## Operations

| Operation | Effect | CLI |
|---|---|---|
| `asset.add_library` | `edit` | `formora asset add-library --project P --name LIB --path OTHER.formora` |
| `asset.search` | `query` | `formora asset search --project P [--library LIB] [--name Q] [--query Q] [--kind K] [--tag T] [--offset N] [--limit N]` |
| `asset.link` | `edit` | `formora asset link --project P --library LIB --id SRC [--as LOCAL] [--kind K] [--transform JSON] [--material MAT] [--visible BOOL] [--overrides JSON] [--tags LIST]` |
| `asset.append` | `edit` | `formora asset append --project P --library LIB --id SRC [--as LOCAL] [--kind K]` |
| `asset.deps` | `query` | `formora asset deps --project P --id ID [--direction forward\|reverse] [--depth N] [--scan-dir DIR]` |
| `asset.relink` | `edit` | `formora asset relink --project P --library LIB [--path NEW] [--id LOCAL] [--source-id NEW_SRC] [--accept-changes BOOL]` |
| `asset.check` | `query` | `formora asset check --project P [--naming REGEX]` |

### `asset.add_library`

Registers another `.formora` project folder as a named asset library.

- Fails with `asset.library_exists` if `name` is already registered.
- Fails with `asset.library_not_found` if `path` does not exist or lacks `project.json`.
- Checks the transitive library graph (maximum depth `32`) and fails with `asset.cycle` if adding `name -> path` would create a self-reference or cycle (leaving project revision unchanged).
- Stores the path relative to the current project directory using `/` separators.

### `asset.search`

Searches the current project and/or a registered library by name substring/glob (`*`, `?`), `kind` (`entity`, `mesh`, `material`, `collection`), and `tag`.

- Results are deterministically sorted by `(id, kind, library)`.
- Pagination uses `offset` (default `0`) and `limit` (default `100`, range `1..=1000`).
- Returns `{ items, total, offset, limit, has_more, next_offset }`.

### `asset.link`

Creates a read-only link from a local item (`--as`, defaulting to `id`) to an asset in a registered library.

- Validates library existence (`asset.library_not_found`), library graph acyclicity (`asset.cycle`), asset existence (`asset.not_found`), and override keys (`asset.override_unsupported` for any key outside `transform`, `material`, `visible`).
- `transform` accepts either a full `Transform` object or a partial override object (`translation`, `rotation`, `rotation_euler_degrees`, `scale`) merged onto the source entity's transform.
- `material` overrides the entity's material reference with a local or imported material ID.
- `visible` is enforced during evaluation in `crates/formora-core/src/evaluated.rs` (`Element.visible`).
- Locks canonical `sha256`, caches a snapshot in `assets/<cache_asset>`, copies any required binary blobs into `assets/<sha256>` (deduplicated by content hash), and materializes the local item so `measure`, `validate`, `usd.export`, and `render` work offline.

### `asset.append`

Deep-copies an asset and all of its transitive dependencies (meshes, materials, collections, binary `assets/<sha256>` blobs) as independent native local items without creating an `asset_links` entry.

- Content-addressed blobs in `assets/` are reused across appends: appending the same asset multiple times stores each unique binary blob only once.
- Deleting the source library after append leaves `validate.run` passing with 0 issues and `measure.mesh` volume unchanged within `1e-9`.

### `asset.deps`

Traverses dependencies starting from `id` in either `forward` (default) or `reverse` direction up to `depth` (`1..=32`, default `8`).

- Forward traversal follows local scene references and cross-project `asset_links` across linked libraries.
- Reverse traversal combines local references with a read-only scan of sibling `.formora` projects in `scan_dir` (defaulting to the parent directory of `--project`, bounded to 256 projects), returning layers by hop distance.
- Returns `{ root, layers, items, max_reached_depth, cycles_checked }`.
- Circular graphs return `asset.cycle`.

### `asset.relink`

Updates a registered library path, retargets a linked asset to a new `source_id`, and/or accepts upstream source changes (`accept_changes: true`) by refreshing the locked `sha256`, cached snapshot, and materialized local item while preserving `overrides`.

- If a path changes and a linked asset's hash differs without `accept_changes: true`, emits warning `asset.source_changed`.

### `asset.check`

Inspects asset libraries, links, local assets, and scene references without modifying the project. Always runs unchecked so damaged projects can be diagnosed.

Reports issues across six categories:

1. `missing_file`: missing library folder / `project.json`, or missing local asset file in `assets/`.
2. `hash_mismatch`: corrupted local asset file, or tampered/changed source asset or source binary blob (also emits warning `asset.source_changed`). Counted once per affected link.
3. `missing_id`: link referencing an unregistered library or missing source ID, or missing local reference.
4. `cycle`: cycle in the library or cross-project link graph (depth limit `32`).
5. `unused`: local mesh assets or materials not referenced by any entity, mesh slot, or link.
6. `naming`: IDs failing the optional `--naming <regex>` check.

The naming matcher is a bounded safe-Rust Thompson NFA (max pattern length `256` bytes, max `512` states, zero backtracking) supporting `^`, `$`, `.`, `*`, `+`, `?`, `[...]`, `[^...]`, `(...)`, `|`, `\d`, `\w`, `\s`, and escaped punctuation. Malformed patterns return `asset.invalid_pattern`.

When any issue is found, `ok` is `true`, `result.passed` is `false`, and the CLI exits with code `2`.

## Errors and warnings

All codes are registered in `crates/formora-core/src/error.rs`:

| Code | Kind | Meaning |
|---|---|---|
| `asset.cycle` | error | Asset library or linked asset references form a circular dependency. |
| `asset.invalid_pattern` | error | A naming regex pattern is malformed or exceeds the complexity bound. |
| `asset.library_exists` | error | An asset library with this name is already registered. |
| `asset.library_not_found` | error | The asset library is not registered or its project folder does not exist. |
| `asset.not_found` | error | No asset with this ID exists in the library or project. |
| `asset.override_unsupported` | error | Only `transform`, `material`, and `visible` can be overridden on a linked asset. |
| `asset.source_changed` | warning | A linked asset changed in its source library since it was linked. |

## Limits

- Maximum dependency traversal depth: `32`.
- `asset.search` default limit: `100`, maximum limit: `1000`.
- Reverse scan limit: `256` sibling `.formora` projects.
- Naming pattern limits: `256` bytes, `512` NFA states.
