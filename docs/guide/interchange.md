# Interchange

Import, inspect, and export scenes using open standard formats: glTF, GLB, OBJ, STL, PLY, USD (`.usda`/`.usdz`), binary FBX (`.fbx`), and Ogawa Alembic (`.abc`).

## Core Operations

- `io.export`: export the scene or selected entities to `.gltf`, `.glb`, `.obj`, `.stl`, or `.ply`
- `io.inspect`: inspect a `.gltf`, `.glb`, `.obj`, `.stl`, or `.ply` file and report lossy features
- `io.import`: import meshes, materials, and hierarchy from `.gltf`, `.glb`, `.obj`, `.stl`, or `.ply`
- `usd.export`: export the scene or selected entities to USD ASCII (`.usda`) or USDZ (`.usdz`)
- `usd.inspect`: inspect a `.usda` or uncompressed `.usdz` file without modifying a project
- `usd.import`: import a `.usda` or uncompressed `.usdz` stage into a project
- `fbx.export`: export entities, rigs, skin weights, and animation to binary FBX 7.4
- `fbx.import`: import binary FBX 7.4/7.5 meshes, materials, rigs, skin weights, and TRS keyframes
- `alembic.export`: evaluate a frame range and export an Ogawa Alembic (`.abc`) geometry cache
- `alembic.import`: import Ogawa Alembic Xform and PolyMesh geometry caches

## Example: Export, Inspect, and Re-Import GLB, USD, FBX, and Alembic

```bash
formora project init --project src.formora
formora ops run scene.create --project src.formora --input '{"id":"box","kind":"cube","size":[1,1,1]}'
formora ops run io.export --project src.formora --input '{"ids":["box"],"output":"box.glb"}'
formora ops run io.inspect --input '{"file":"box.glb"}'
formora project init --project dst.formora
formora ops run io.import --project dst.formora --input '{"file":"box.glb"}'
formora ops run usd.export --project src.formora --input '{"ids":["box"],"output":"box.usda"}'
formora ops run usd.inspect --input '{"file":"box.usda"}'
formora ops run usd.import --project dst.formora --input '{"file":"box.usda"}'
formora ops run fbx.export --project src.formora --input '{"output":"box.fbx"}'
formora ops run fbx.import --project dst.formora --input '{"file":"box.fbx"}'
formora ops run alembic.export --project src.formora --input '{"start":1,"end":2,"fps":24,"output":"box.abc"}'
formora ops run alembic.import --project dst.formora --input '{"file":"box.abc"}'
```

## Notes

- Static model packages (main triangle and legacy d25 profiles) are handled separately by `formora model import`.
- Export paths must lie outside the source `--project` folder.
- See [io.md](../io.md) for format details and [getting-started.md](getting-started.md) for basic scene operations.
