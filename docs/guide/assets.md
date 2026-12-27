# Asset Libraries

Share reusable entities, meshes, materials, and collections across `.formora` projects without modifying source libraries.

## Core Operations

- `asset.add_library`: register another `.formora` folder as a read-only named library
- `asset.search`: search the current project or a library by name, kind, and tag
- `asset.link`: create a hash-locked link with optional `transform`, `material`, or `visible` overrides
- `asset.append`: deep-copy an asset and its transitive dependencies as local items
- `asset.deps`: traverse forward or reverse dependencies across linked projects
- `asset.check`: check libraries, links, hashes, cycles, unused assets, and naming rules
- `asset.relink`: update a library path, retarget a link ID, or accept upstream source changes

## Example: Register, Search, Link, Append, Deps, Check, and Relink

```bash
formora project init --project props.formora
formora ops run scene.create --project props.formora --input '{"id":"chair","kind":"cube","size":[0.5,0.5,0.8]}'
formora project init --project room.formora
formora ops run asset.add_library --project room.formora --input '{"name":"props","path":"../props.formora"}'
formora ops run asset.search --project room.formora --input '{"kind":"entity","library":"props"}'
formora ops run asset.link --project room.formora --input '{"as":"chair_link","id":"chair","library":"props"}'
formora ops run asset.append --project room.formora --input '{"as":"chair_copy","id":"chair","library":"props"}'
formora ops run asset.deps --project room.formora --input '{"direction":"forward","id":"chair_link"}'
formora ops run asset.check --project room.formora --input '{}'
formora ops run asset.relink --project room.formora --input '{"accept_changes":true,"library":"props"}'
```

## Notes

- Source libraries are strictly read-only; no lock or metadata file is ever written inside them.
- `asset.check` exits with `2` when any issue is found (`ok: true`, `result.passed: false`).
- See [asset-library.md](../asset-library.md) for the full contract and [packaging.md](packaging.md) for stripping links during cook.
