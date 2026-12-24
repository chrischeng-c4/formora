# The capability table and `formora parity`

`docs/parity/capabilities.json` records what Formora has, what it lacks and which issue owns each gap.
[gap-analysis.md](gap-analysis.md) is the summary for a reader.
The table holds no lengths, angles or axes, so units and axes do not apply.

## Format

```json
{"schema_version": 1, "reference": {"blender": "5.2.3", "unreal": "5.8.4"}, "capabilities": [ROW, ...]}
```

| Field of a row | Meaning |
|---|---|
| `id` | `domain.name`, stable and unique, at most 128 bytes. Lowercase ASCII letters, digits, `-` and `_`, in two or more parts joined by dots. The domain is the text before the first dot. |
| `version` | The roadmap version that delivers it, `0.1` to `0.9` |
| `title`, `today`, `gap` | Text: the capability, what exists, what is missing |
| `required` | `false` means that the version does not plan it |
| `status` | `done`, `partial` or `missing` |
| `blender`, `unreal` | `{"feature", "url"}` or `null`. The URL is one in `baseline/inventory.json`, compared exactly. |
| `issue` | GitHub issue number (1 or more), or `null` |
| `operations` | Names of the operations that deliver it |
| `tests` | Tests that prove it, each `path::test_name` |

`blender`, `unreal` and `issue` can be left out, which means `null`. The table, `reference`, each row and each counterpart are JSON objects.
An unknown field makes the file invalid.

A row is `done` only when it names at least one operation and at least one test.
A `partial` or `missing` row with `required: true` needs an issue.

### Operation names

There is no operation registry yet (#125). Until then an operation is one of these:

- a command as written after `formora`: `scene init`, `scene inspect`, `scene apply`, `scene serve`, `scene schema`,
  `usd export`, `mcp`, `preview`, `render`, `render-glb`, `preview-glb`, `model schema`, `model import`, `material schema`, `material inspect`,
  `material sample`, `material import`, `baseline check`, `parity check`, `parity list`
- the name of an MCP tool, for example `scene_apply`

`preview`, `render`, `render-glb` and `preview-glb` are listed in every build, although they run only with the `preview` feature.
`formora::parity::operations()` returns the names. It is the one place that #125 replaces.

### Test names

`path` is a `.rs` file inside the repository, relative to its root. `test_name` is the name of a function
in that file that has the `#[test]` attribute. Other attributes and comments can stand between the two.
Text in a comment or a string does not count. A function with an `ignore` attribute does not count.
A raw identifier is named without `r#`.
A module path is not part of the name, for example `crates/formora/tests/mesh.rs::shared_assets_round_trip`.
The check reads the source. It does not run the test, and it does not expand it: a `#[test]` function inside
`macro_rules!`, under a `cfg` that is never true, or ignored through `cfg_attr` still counts.
A reviewer has to reject such a proof.

## Commands

```sh
formora parity check [--root PATH]
formora parity list [--root PATH] [--version V] [--domain D] [--status S]
```

`--root` is the repository root and defaults to the current directory. Both commands only read.
Standard output is one JSON document.

`check` reports every problem at once, in the order of the rows.

`list` returns the whole rows that match every filter, in the order of the file. Without a filter it returns all rows.
`--status` accepts `done`, `partial` or `missing`. `--version` and `--domain` match exactly; a value that no row has gives an empty list.
`list` does not check the table and does not need the inventory.

## Problems

A problem means that the file could be read but its content is wrong. `check` exits with 2,
`ok` is `true` and `result.passed` is `false`. Each problem has `code`, `id` (the row) and `detail`.

| Code | Cause |
|---|---|
| `parity.empty_table` | The table has no row. `id` is empty. |
| `parity.bad_id` | `id` does not have the form above |
| `parity.bad_version` | `version` is not `0.1` to `0.9` |
| `parity.bad_issue` | `issue` is 0 |
| `parity.duplicate_id` | Two rows have the same `id` |
| `parity.unknown_status` | `status` is not `done`, `partial` or `missing` |
| `parity.missing_issue` | A required `partial` or `missing` row has no issue |
| `parity.missing_operation` | A `done` row names no operation, or any row names one that the binary does not have |
| `parity.missing_test` | A `done` row names no test, or any row names a test that does not exist. A bad form or a path outside the repository counts as not existing. |
| `parity.unknown_source` | A `blender` or `unreal` URL is not in the inventory |

## Errors and limits

An error means that there is nothing to report on. The command exits with 1:

```json
{"ok": false, "operation": "parity.check", "error": {"code": "parity.invalid_file", "message": "...", "path": "docs/parity/capabilities.json", "hint": "..."}}
```

`path` is the file that failed, relative to the root. For a row of the table, `message` names the index, the `id`
and the field, for example ``capabilities[3] (mesh.bevel): missing field `gap` ``. From the inventory, `check` reads only `schema_version`
and the URL of each source; `formora baseline check` checks the rest.

| Code | Cause |
|---|---|
| `parity.unreadable_file` | A file is absent, is not a regular file, cannot be read or leaves the repository |
| `parity.invalid_file` | Not JSON, a duplicate key, a value that is not an object where one is needed, a missing, unknown or mistyped field, an `id` over 128 bytes, or a `schema_version` other than 1 |
| `parity.file_too_large` | `capabilities.json` is over 4 MiB, `inventory.json` is over 16 MiB, or the test files that rows name are over 16 MiB together |

A test source file over 4 MiB is not read; its tests count as missing.
A wrong command line (unknown action or option, an option twice or without a value, an unknown `--status`)
exits with 64, writes the reason to standard error and writes nothing to standard output.

## Example

A table with one row that claims too much:

```json
{"schema_version": 1, "reference": {"blender": "5.2.3", "unreal": "5.8.4"}, "capabilities": [
  {"id": "mesh.bevel", "version": "0.2", "title": "Bevel", "required": true, "status": "done",
   "blender": null, "unreal": null, "today": "", "gap": "", "issue": 137,
   "operations": [], "tests": ["crates/formora/tests/mesh.rs::no_such_test"]}
]}
```

`formora parity check --root .` exits with 2:

```json
{"ok": true, "operation": "parity.check", "result": {"passed": false, "capabilities": 1, "done": 1, "partial": 0, "missing": 0, "problems": [
  {"code": "parity.missing_operation", "id": "mesh.bevel", "detail": "a done row needs an operation"},
  {"code": "parity.missing_test", "id": "mesh.bevel", "detail": "crates/formora/tests/mesh.rs::no_such_test does not exist"}
]}, "warnings": []}
```

The `detail` text is for a person and can change. The codes are stable.

`formora parity list --domain mesh --status partial` answers
`{"ok": true, "operation": "parity.list", "result": {"total": N, "capabilities": [ROW, ...]}, "warnings": []}`.
