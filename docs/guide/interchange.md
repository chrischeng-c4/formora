# Interchange

Import, inspect, and export scenes using open standard formats: glTF, GLB, OBJ, STL, PLY, and USD ASCII (`.usda`).

## Core Operations

- `io.export`: export the scene or selected entities to `.gltf`, `.glb`, `.obj`, `.stl`, or `.ply`
- `io.inspect`: inspect a `.gltf`, `.glb`, `.obj`, `.stl`, or `.ply` file and report lossy features
- `io.import`: import meshes, materials, and hierarchy from `.gltf`, `.glb`, `.obj`, `.stl`, or `.ply`
- `usd.export`: export the scene or selected entities to USD ASCII (`.usda`)

## Example: Export, Inspect, Re-Import, and Write USDA

```bash
formora project init --project src.formora
formora ops run scene.create --project src.formora --input '{"id":"box","kind":"cube","size":[1,1,1]}'
formora ops run io.export --project src.formora --input '{"ids":["box"],"output":"box.glb"}'
formora ops run io.inspect --input '{"file":"box.glb"}'
formora project init --project dst.formora
formora ops run io.import --project dst.formora --input '{"file":"box.glb"}'
formora ops run usd.export --project src.formora --input '{"ids":["box"],"output":"box.usda"}'
```

## Notes

- Only formats listed above are supported in this build.
- Export paths must lie outside the source `--project` folder.
- See [io.md](../io.md) for format details and [getting-started.md](getting-started.md) for basic scene operations.
