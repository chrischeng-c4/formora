# Getting Started

Formora is a headless 3D creation and runtime suite operated through CLI commands or MCP. Every capability is a single-registered operation.

## Conventions

- Units: metres, right-handed, Z up, radians in files (`_degrees` suffixes where authored in degrees), `f64` authoring data.
- Output: every command prints one JSON envelope (`ok`, `operation`, `revision`, `changes`, `result`, `warnings` or `error`) to stdout.
- Exit codes: `0` success, `1` failure (project unchanged), `2` check found issues, `64` bad command line.

## Discovery

Discover operations by keyword, then inspect their JSON Schema before mutating a project:

```bash
formora ops list --search "camera" --limit 10
formora ops describe scene.create
```

Key operations for day-one work:

- `project.init`, `ops.list`, `ops.describe`, `batch.run`
- `scene.create`, `scene.set_transform`, `scene.set_active_camera`, `scene.query`, `scene.inspect`
- `measure.bounds`, `validate.run`, `render.image`, `history.undo`

## Build, Validate, Render, and Undo

Run a complete loop from project creation through offscreen CPU rendering and undo:

```bash
formora project init --project demo.formora
formora batch --project demo.formora --input '{"operations":[{"operation":"scene.create","input":{"id":"floor","kind":"plane","size":[6,6]}},{"operation":"scene.create","input":{"id":"box","kind":"cube","size":[1,1,1],"translation":[0,0,0.5]}},{"operation":"scene.create","input":{"id":"sun","kind":"light","light_kind":"directional","intensity":2.0,"rotation_euler_degrees":[-45,0,30]}},{"operation":"scene.create","input":{"id":"cam","kind":"camera","translation":[3,-3,2.5],"rotation_euler_degrees":[65,0,45]}},{"operation":"scene.set_active_camera","input":{"id":"cam"}}]}'
formora scene query --project demo.formora --kind entity
formora measure bounds --project demo.formora --ids box
formora validate --project demo.formora
formora render image --project demo.formora --view iso --width 256 --height 256 --engine cpu --output preview.png
formora ops run scene.set_transform --project demo.formora --input '{"id":"box","translation":[1,0,0.5]}'
formora history undo --project demo.formora
```

## Notes

- Use `--dry-run` on edits to preview `changes` without saving, and `--expect-revision N` to guard against concurrent edits.
- Next step: see [packaging.md](packaging.md) to cook and run the project without the authoring folder.
