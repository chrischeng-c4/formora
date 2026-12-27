# Modeling

Formora provides deterministic mesh editing, UV layout, non-destructive modifiers, procedural node graphs, curves, 3D text extrusion, and implicit volume meshing.

## Core Operations

- **Primitives & editing**: `mesh.primitive_cube`, `mesh.primitive_cylinder`, `mesh.bevel`, `mesh.extrude`, `mesh.boolean`, `mesh.query`, `mesh.validate`
- **UVs**: `uv.project`, `uv.mark_seam`, `uv.unwrap`, `uv.pack`, `uv.check`
- **Modifiers**: `modifier.add`, `modifier.set`, `modifier.evaluate`, `modifier.apply`, `modifier.remove`
- **Procedural graphs**: `procedural.nodes`, `procedural.set_graph`, `procedural.bind`, `procedural.evaluate`, `procedural.realize`
- **Curves, text & volumes**: `curve.create`, `curve.to_mesh`, `text.to_mesh`, `volume.to_mesh`

## Example: Mesh, Bevel, UV, Modifier, Curve, and Volume

```bash
formora project init --project model.formora
formora ops run mesh.primitive_cube --project model.formora --input '{"mesh":"seat","size":[0.5,0.5,0.08]}'
formora ops run mesh.bevel --project model.formora --input '{"mesh":"seat","segments":1,"select":{"all":[]},"width":0.01}'
formora ops run uv.project --project model.formora --input '{"mesh":"seat","method":"smart"}'
formora ops run uv.check --project model.formora --input '{"layer":"uv","mesh":"seat"}'
formora ops run mesh.validate --project model.formora --input '{"mesh":"seat"}'
formora ops run modifier.add --project model.formora --input '{"entity":"seat","id":"subdiv","params":{"levels":1},"type":"subdivision"}'
formora ops run modifier.evaluate --project model.formora --input '{"entity":"seat"}'
formora ops run curve.create --project model.formora --input '{"curve":"rail","kind":"poly","points":[{"position":[0,0,0]},{"position":[0,0,1]}]}'
formora ops run curve.to_mesh --project model.formora --input '{"bevel_radius":0.02,"curve":"rail","mesh":"rail_mesh","segments":8}'
formora ops run volume.to_mesh --project model.formora --input '{"mesh":"blob","shape":{"center":[0,0,0],"radius":0.4,"type":"sphere"},"voxel_size":0.1}'
formora ops run procedural.nodes --input '{"search":"scatter"}'
```

## Notes

- All mesh edits are atomic per operation or `batch.run` and checked with `mesh.validate`.
- Keep modifier stacks non-destructive while iterating; run `modifier.apply` only when baking down.
- See [materials-rendering.md](materials-rendering.md) to shade and inspect the result.
