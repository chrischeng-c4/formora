# Scene Diff and Three-Way Merge

Formora compares and merges projects semantically by ID down to field-level RFC 6901 JSON Pointers.
Units and axes follow [architecture.md](architecture.md): metres, right-handed, Z up, radians in files, f64 authoring values.

## Operations

| Operation | Effect | Project | Summary |
|---|---|---|---|
| `diff.projects` | `query` | none | Compare two `.formora` project folders by ID and field-level JSON Pointer |
| `merge.run` | `external` | none | Three-way merge of project folders, or single JSON files with `--file` |
| `merge.resolve` | `edit` | required | Resolve one recorded conflict in `project.json` by choosing `base`, `ours`, `theirs`, or an explicit JSON `value` |

CLI commands are generated from registration:

```sh
formora diff projects --left a.formora --right b.formora
formora merge run --base base.formora --ours a.formora --theirs b.formora --output merged.formora
formora merge run --file true --base base.json --ours ours.json --theirs theirs.json
formora merge resolve --project merged.formora --conflict /entities/table/transform/translation --take theirs
formora merge resolve --project merged.formora --conflict /entities/table/transform/translation --value '[1,0,0]'
```

## Comparison Rules (`diff.projects`)

- Compares two `.formora` project folders (`--left`, `--right`), ignoring top-level `revision`.
- Keys all top-level collections (`entities`, `materials`, `mesh_assets`, `collections`, `doors`, `physics_*`, `actions`, `drivers`, `shape_keys`, `images`, `rigs`, `skin_bindings`, `characters`, `ragdolls`, `constraints`, `curves`, `modifiers`, `conflicts`) by ID. Absent fields, `null`, and empty objects `{}` are treated as equal.
- Recurses into JSON objects to produce RFC 6901 JSON Pointer paths (escaping `~` as `~0` and `/` as `~1`).
- Treats arrays (such as `translation`, `rotation`, `scale`, `base_color`, `size`, `annotations`) as atomic values.
- Treats tagged objects whose `"kind"` differs and `mesh_assets/<id>` entries (`{"asset": "<sha256>"}`) as atomic values so mesh buffers and binary assets are compared by whole content SHA-256 hash rather than vertex-by-vertex.
- Float comparisons preserve `-0.0` vs `0.0` bit identity.
- Reports `left_only_assets` and `right_only_assets` from each project's `assets/` folder (valid 64-lowercase-hex SHA-256 names only).
- Exit code `0` when identical (`passed: true`, `total: 0`); exit code `2` when differences exist (`ok: true`, `result.passed: false`).
- Returns `schema.version_mismatch` if the two projects have different `schema_version` values.

## Three-Way Merge Rules (`merge.run`)

### Modes

- **Project folder mode** (default, `file: false`): requires `--base`, `--ours`, `--theirs`, and `--output`. Writes a complete canonical `.formora` folder (atomically via a sibling temporary directory) and copies all required `assets/<sha256>` blobs from `base`, `ours`, and `theirs` (including blobs referenced inside conflict entries so later `merge.resolve --take ours|theirs` works).
- **Single-file git merge driver mode** (`file: true`): treats `--base`, `--ours`, and `--theirs` as standalone `project.json` files. If `--output` is omitted, updates `--ours` in place (as expected by `git` merge drivers).

### Resolution Rules

For each field or ID-keyed entry (ignoring `revision` and previous `conflicts`):

| Case | Result | Conflict Kind |
|---|---|---|
| `ours == theirs` (including identical edits on both sides) | Keep `ours` | none |
| Only `theirs` changed (`base == ours`) | Take `theirs` | none |
| Only `ours` changed (`base == theirs`) | Take `ours` | none |
| Both modified the same leaf/atomic value differently | Write `base` value | `modify_modify` |
| One side deleted an ID while the other modified it | Keep `base` value | `delete_modify` |
| Both sides added the same ID with different content | Omit (keep `base` absence) | `add_add` |

### Post-Merge Integrity Checks

After the field-level merge, Formora checks:

- **Parent-child hierarchy cycles** and **collection instance cycles**: reverts every changed parent link (or collection membership/instance) participating in the cycle back to its `base` value and records a `cycle` conflict at that JSON Pointer so the merged output passes `formora validate` with zero cycles.
- **Broken references**: when one side removes a target (entity, material, mesh asset, collection) that the other side newly references, restores the `base` target (or reverts the referrer field if the target did not exist in `base`) and records a `reference` conflict so the output project stays loadable and valid.

### Output, Symmetry, and Exit Codes

- `revision` in the merged document is `max(base.revision, ours.revision, theirs.revision) + 1`.
- Conflicts are stored in `project.json` under `"conflicts"`, a map keyed by JSON Pointer path (omitted when empty). Each entry has `{ path, kind, base, ours, theirs }`.
- Swapping `--ours` and `--theirs` yields the exact same set of conflict paths; when zero conflicts exist, the merged `project.json` is byte-identical.
- `merge(base, x, base)` produces identical scene content and assets to `x` (apart from `revision`).
- Exit code `0` when zero conflicts remain (`ok: true`, `result.passed: true`).
- Exit code `2` when one or more conflicts remain (`ok: true`, `result.passed: false`). Downstream `cook.build` returns `merge.unresolved` while `conflicts` is non-empty.

## Conflict Resolution (`merge.resolve`)

- Requires `--project`, `--conflict <json_pointer>`, and **exactly one** of:
  - `--take base|ours|theirs`: applies that recorded side (a `null` value deletes the map entry or unsets an optional field).
  - `--value <json>`: applies an explicit JSON value (`null` deletes the map entry or unsets an optional field).
- Re-validates the scene after applying the resolution. If the resolution would introduce a cycle, broken reference, or invalid value, returns `scene.invalid` and leaves the project unchanged.
- Removes the resolved conflict from `project.json` `conflicts`. When the last conflict is resolved, `conflicts` is omitted from `project.json`.
- Supports `--dry-run`, `--expect-revision`, undo/redo, and `batch.run`.

## Git Merge Driver Configuration

Configure Git to invoke `formora merge run --file true` for `project.json` files.

`.gitattributes`:

```gitattributes
**/project.json merge=formora
project.json merge=formora
```

`.gitconfig` (or repository `.git/config`):

```ini
[merge "formora"]
    name = Formora 3-way semantic JSON merge
    driver = formora merge run --file true --base %O --ours %A --theirs %B --overwrite true
```

In Git's merge driver placeholders:
- `%O` is the ancestor (`base`) file path.
- `%A` is the current (`ours`) file path (updated in place when `--output` is omitted).
- `%B` is the other branch's (`theirs`) file path.

Exit code `0` tells Git the merge succeeded cleanly; exit code `2` (non-zero) leaves the merged document with `conflicts` recorded in `%A` and marks the file as conflicted so an agent can run `formora merge resolve` on each conflict path.

## Limits

- `project.json` files are limited to `64 MiB` (`limit.exceeded`).
- Individual asset files copied between projects are limited to `1 GiB` (`limit.exceeded`).
- Mesh buffers are compared and copied by whole content SHA-256 hash; vertex-level mesh merge is out of scope.
- Real-time multi-user editing, git/Perforce command invocation, and semantic merging inside node graphs are out of scope.

## Error Codes

| Code | Path | Cause |
|---|---|---|
| `merge.conflict_not_found` | `/conflict` | No unresolved conflict in `scene.conflicts` matches the given JSON Pointer |
| `merge.unresolved` | empty | An operation (such as `cook.build`) cannot proceed while `scene.conflicts` is non-empty |
| `schema.version_mismatch` | empty | Input projects or files have different `schema_version` values |
| `project.exists` | `/output` | Output folder or file already exists and `overwrite` is not `true` |
| `project.not_found` | `/left`, `/right`, `/base`, `/ours`, `/theirs` | An input project folder or file does not exist |
| `project.corrupt` | `/left`, `/right`, `/base`, `/ours`, `/theirs`, `/assets/<sha256>` | An input JSON document is invalid or a required asset blob is missing or damaged |
| `scene.invalid` | empty | A `merge.resolve` choice would break scene validation (cycle, broken reference, invalid value) |
| `input.invalid` | field path | Invalid arguments (e.g., missing `--output` in folder mode, both/neither of `take` and `value`) |
