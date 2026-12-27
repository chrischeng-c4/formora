# Diff and Three-Way Merge

Compare projects semantically by ID and RFC 6901 JSON Pointer, perform deterministic three-way merges, and resolve recorded conflicts explicitly.

## Core Operations

- `diff.projects`: compare two `.formora` project folders (exits `0` when identical, `2` when differences exist)
- `merge.run`: three-way merge of project folders (or single `project.json` files with `--file true`)
- `merge.resolve`: resolve one recorded conflict by choosing `base`, `ours`, `theirs`, or an explicit JSON `value`

## Example: Clean Merge, Conflict, and Resolution

```bash
formora project init --project base.formora
formora ops run scene.create --project base.formora --input '{"id":"box","kind":"cube","size":[1,1,1]}'
cp -r base.formora ours.formora
cp -r base.formora theirs.formora
formora ops run scene.set_transform --project ours.formora --input '{"id":"box","translation":[1,0,0]}'
formora ops run scene.set_transform --project theirs.formora --input '{"id":"box","translation":[2,0,0]}'
formora ops run diff.projects --input '{"left":"ours.formora","right":"theirs.formora"}' # exit: 2
formora ops run merge.run --input '{"base":"base.formora","ours":"ours.formora","output":"merged.formora","theirs":"theirs.formora"}' # exit: 2
formora ops run merge.resolve --project merged.formora --input '{"conflict":"/entities/box/transform/translation","take":"theirs"}'
formora validate --project merged.formora
```

## Notes

- `diff.projects` and conflicted `merge.run` exit with `2` while keeping `ok: true` and `result.passed: false`.
- `cook.build` fails with `merge.unresolved` until every conflict is resolved via `merge.resolve`.
- See [merge.md](../merge.md) for conflict kinds and Git merge driver setup.
