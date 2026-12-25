# Static USD export

`usd.export` writes a scene, or some of its entities, as USD ASCII (`.usda`). The scene file stays
the editable source. The USD file is a static copy for other programs. Formora cannot import it yet.

## Operation

```sh
formora usd export --project FOLDER --output FILE.usda [--ids a,b] [--overwrite true]
```

`--scene PATH`, with a scene file, in place of `--project FOLDER` is the old form. This page describes its output. The warnings of the new form have
`code`, `message` and `path`, and the [errors of the project](project.md#errors) replace `scene.unreadable`.

The MCP tool is `usd_export`. It exports the scene of the `formora mcp --scene PATH` session.

| Input | CLI | Default | Meaning |
| --- | --- | --- | --- |
| scene | `--scene PATH` | required | The scene file. The MCP tool has no such field. |
| `output` | `--output FILE` | required | The file to write. It ends in `.usda`. A relative path starts at the working directory. |
| `ids` | `--ids a,b` | the whole scene | Entity IDs, separated by commas. Each entity is written with its descendants. |
| `overwrite` | `--overwrite true` | `false` | Replace an existing output. |

With `ids`, each named entity is placed in world space: its transform includes all its parents,
which are not written. Its descendants keep their local transforms. An ID that is repeated, or that
is a descendant of another named ID, is written once. An empty list is an error.

The export does not change the scene file or its revision, and takes no write lock of its own.

### Result

Standard output is one JSON document. The MCP tool returns the same document as `structuredContent`,
with `isError` set when `ok` is `false`.

```json
{"ok": true, "operation": "usd.export", "revision": 0, "changes": {},
 "result": {"output": "table.usda", "bytes": …, "sha256": "…", "entities": 2, "meshes": 1,
            "points": 8, "faces": 6, "materials": 1, "cameras": 0, "lights": 0},
 "warnings": []}
```

The counts describe the file. A mesh asset that two entities use counts twice.

| Exit code | Meaning |
| --- | --- |
| 0 | The file was written |
| 1 | The export failed. No file was written or changed. |
| 64 | The command line is wrong: a missing or unknown option, an empty item in `--ids`, or an `--overwrite` value that is not `true` or `false` |

### Errors

```json
{"ok": false, "operation": "usd.export",
 "error": {"code": "entity.not_found", "message": "entity \"tabel\" does not exist", "path": "/ids/0",
           "hint": "list the entities with scene inspect"}}
```

| Code | `path` | Cause |
| --- | --- | --- |
| `scene.unreadable` | `/scene` | The scene file cannot be read |
| `scene.invalid` | `/scene` | It is not a valid scene, or a world transform is not finite |
| `entity.not_found` | `/ids/N` | No entity has this ID |
| `usd.invalid_request` | `/ids` | The list of IDs is empty |
| `usd.unsupported_format` | `/output` | The output does not end in `.usda`. `.usdc` and `.usdz` are not written. |
| `usd.output_is_source` | `/output` | The output is the scene file: the same path, a link to it, or another spelling of its name. With `--project` it is every place inside the folder. `overwrite` does not change this. |
| `usd.output_exists` | `/output` | The output exists and `overwrite` is not `true` |
| `usd.write_failed` | `/output` | The file system refused the write, for example because the folder does not exist |
| `usd.value_out_of_range` | the element | A number is too large for a USD `float` |
| `limit.exceeded` | `/output` | The file would be larger than 256 MiB (268,435,456 bytes) |

The file is written next to the target and then moved into place. A failure leaves an existing
target as it was, and leaves no temporary file. Without `overwrite`, the file is put in place with a
hard link, so that a target made in the meantime is not replaced. On a file system without hard
links the export fails with `usd.write_failed`; with `overwrite` it works there.

## Instances and visibility

The export writes the [evaluated scene](evaluated-scene.md). An instance is written as plain geometry: below the `Xform` of the
instance is an `Xform` named `Instance`, which has one `Xform` for each copy, named after the member, with the placement of the member.
A nested instance has its own `Instance`. No USD instancing is used. The counts count each copy as an entity.
The `formora:id` of a copy is its ID in the evaluated scene, for example `copy/chair`, and its `formora:name` that of the member.
With `ids`, an instance is written with its copies, also if its collection has no selected entity, and with the
meshes and materials that they use.

A [hidden](scene.md#visibility) entity has `token visibility = "invisible"` on its `Geometry`, `Camera` or `Light` prim, and not on its
`Xform`, because USD would pass that on to the children. Collections themselves are not written: a scene with
collections gives the warning `usd.ignored` with the path `/collections`. Too many copies give `limit.exceeded`.

## Profile

Units are metres (`metersPerUnit = 1`), the up axis is Z (`upAxis = "Z"`), and the space is
right-handed. The export converts no coordinates.

The same scene and the same IDs give the same bytes. The children of each prim are sorted by prim
name, in byte order. Numbers have the shortest decimal form that reads back as the same value.
A number of 1e16 or more, or below 1e-7, is written with an exponent. Matrices are `double`. Points, normals, UVs, colors and the other values of type `float` are rounded
to `float`, as the USD schemas require.

### Prims

```
/Formora                      Xform, the default prim
/Formora/Materials            Scope, only if there is a material
/Formora/Materials/<material> Material with the shader child Surface
/Formora/<root>               Xform, one for each entity without an exported parent
/Formora/<root>/<child>       Xform
/Formora/…/<entity>/Geometry  Mesh
/Formora/…/<entity>/Camera    Camera
/Formora/…/<entity>/Light     SphereLight
```

A prim name is the ID itself if the ID is a valid USD identifier (a letter or `_`, then letters,
digits and `_`), does not start with `id_`, and is not `Materials`, `Geometry`, `Camera`, `Light` or `Instance`.
Otherwise the name is `id_` and then the bytes of the ID in lowercase hexadecimal: `a-b` becomes
`id_612d62`. Two IDs never give the same name.

Each entity is an `Xform` with `custom string formora:id` (the ID), `custom string formora:name`
(the display name) and one `xformOp:transform`. The matrix is in the USD row-vector order: the
translation is the fourth row. It contains scale, rotation, translation, the delta channels and
`object_context` `parent_inverse`.

### Meshes

Cubes and planes become meshes. Their points are the corners in the order of `builtin_v0…` in
`scene inspect`: bit 0 of the index selects +X, bit 1 +Y and bit 2 +Z. The faces of a cube are
-Z, +Z, -Y, +Y, -X, +X. A plane is one face with the normal +Z.

For a mesh asset:

- `points` are all vertices, sorted by vertex ID.
- Faces are the stored triangles, sorted by ID, and then the polygons, sorted by ID. Polygons stay
  polygons. `faceVertexCounts` and `faceVertexIndices` keep the authored corner order.
- `custom string formora:meshId` is the asset ID.
- `subdivisionScheme = "none"`, `orientation = "rightHanded"`, and `extent` is the bounds of the points.
- `normals` are `faceVarying`. A corner normal that is not zero is written as it is. Otherwise the
  authored face normal is used, and without one, or with a zero one, the normal of the face by
  Newell's method. A face without area gets `(0, 0, 0)`.
- Each UV layer that every face has is a `texCoord2f[]` primvar, `faceVarying`. The active layer of
  `uv_layout` (without one, the first layer by name) is also `primvars:st`. The primvar name follows
  the rule for prim names, and `st`, `normals`, `displayColor` and `displayOpacity` are encoded too.
  The active layer named `st` is written once.
- If a face has corner colors, `primvars:displayColor` is `faceVarying`. A face without them gets the
  base color of its material (without a material, the preview gray `0.65, 0.68, 0.72`).
  `primvars:displayOpacity` is added if an alpha is not 1.

### Materials

A material is a `UsdPreviewSurface` with `diffuseColor` and `opacity` (from `base_color`),
`metallic` and `roughness`, and `custom string formora:id`. An export of the whole scene writes all
materials. An export with `ids` writes the materials that its meshes bind.

The material of an entity replaces all material slots of its mesh, as in the preview. It is bound on
the `Mesh`. Each slot that a face uses is also a `GeomSubset` named `slot_N`, with the zero-based
slot index, bound to the effective material. A slot without a material has no binding. The family
`materialBind` is a `partition` if every face has a slot, and `nonOverlapping` otherwise.

### Cameras and lights

A camera is `perspective` with `verticalAperture = 24`, `horizontalAperture = 36`,
`focalLength = 12 / tan(vertical_fov / 2)` and `clippingRange = (near, far)`. It looks along its
local -Z axis with +Y up, as in Formora. The preview takes the aspect ratio from the image instead.

A light is a `SphereLight` with `treatAsPoint = 1`, `inputs:radius = 0`, `inputs:color` and
`inputs:intensity`. The intensity is the authored number. Formora and USD use different light units,
so another program can show a different brightness.

## Warnings

Data that the file cannot hold is named in `warnings`, so that nothing is lost silently:

```json
{"code": "usd.ignored", "id": "rock", "field": "vertex_groups", "message": "…"}
```

`id` is an entity ID or a mesh asset ID, or `null` for the scene. A mesh asset is reported once,
however many entities use it. Warnings are sorted by `id` and then `field`. With `ids`, only data of
the exported entities and their meshes is reported, and scene-wide data.

| `field` | `id` | Reported when |
| --- | --- | --- |
| `time_seconds` | `null` | It is not zero. The current pose is written. |
| `authoring_context` | `null` | It is present |
| `object_context` | `null` | It holds more than `states.<entity>.parent_inverse` |
| `active_camera` | the camera | The active camera is written. USD has no active camera in this profile. |
| `door` | the entity | A door controls it. The current rotation is written. |
| `annotations` | the entity or `null` | There are annotations. One warning for each entity, and one for those without an entity, which an export with `ids` leaves out. |
| `name` | the entity | The name holds a NUL character. It is in the file, but USD ends a string there. |
| `mesh_asset` | the asset | No entity uses it (export of the whole scene) |
| `recipe`, `editing`, `diagnostics`, `vertex_groups`, `vertex_weights`, `edge_seams`, `integer_attributes`, `smooth_triangles`, `active_material_index` | the asset | The asset has a value |
| `edges` | the asset | An edge is not the side of a face |
| `smooth` | the asset | A polygon is smooth and has no corner normals. It is written flat. |
| `uv_layers` | the asset | A layer is not on every face. It is not written. |
| `material_slots` | the asset | A slot has a material that no face uses, or that an entity material replaces with another. The slot material is not written. |

The code `usd.corner_colors_not_shaded`, with the field `corner_colors`, says that a mesh has corner
colors and a material. The colors are in `displayColor`, but the USD material does not read them.
In Formora they replace the base color.

The form of a rotation, `precision` and the delta channels are part of the matrix and are not
reported.

## Example

The scene `table.json` has an empty entity `table` at (1, 2, 3) and its child `top`, a cube of
2 × 4 × 6 metres with the material `red`:

```json
{"schema_version": 1, "revision": 0, "time_seconds": 0,
 "entities": {
  "table": {"name": "Table", "parent": null,
   "transform": {"translation": [1, 2, 3], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1]},
   "content": {"kind": "empty"}},
  "top": {"name": "Top", "parent": "table",
   "transform": {"translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1]},
   "content": {"kind": "mesh", "geometry": {"kind": "cube", "size": [2, 4, 6]}, "material": "red"}}},
 "materials": {"red": {"base_color": [1, 0, 0, 1], "roughness": 0.5, "metallic": 0}},
 "doors": {}, "active_camera": null, "annotations": []}
```

```sh
formora usd export --scene table.json --output table.usda
```

The output. Indentation, blank lines and the order of the attributes of one prim are not part of the
profile:

```usda
#usda 1.0
(
    defaultPrim = "Formora"
    metersPerUnit = 1
    upAxis = "Z"
)

def Xform "Formora"
{
    def Scope "Materials"
    {
        def Material "red"
        {
            custom string formora:id = "red"
            token outputs:surface.connect = </Formora/Materials/red/Surface.outputs:surface>
            def Shader "Surface"
            {
                uniform token info:id = "UsdPreviewSurface"
                color3f inputs:diffuseColor = (1, 0, 0)
                float inputs:metallic = 0
                float inputs:opacity = 1
                float inputs:roughness = 0.5
                token outputs:surface
            }
        }
    }
    def Xform "table"
    {
        custom string formora:id = "table"
        custom string formora:name = "Table"
        matrix4d xformOp:transform = ((1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (1, 2, 3, 1))
        uniform token[] xformOpOrder = ["xformOp:transform"]
        def Xform "top"
        {
            custom string formora:id = "top"
            custom string formora:name = "Top"
            matrix4d xformOp:transform = ((1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1))
            uniform token[] xformOpOrder = ["xformOp:transform"]
            def Mesh "Geometry" (
                prepend apiSchemas = ["MaterialBindingAPI"]
            )
            {
                uniform bool doubleSided = 0
                float3[] extent = [(-1, -2, -3), (1, 2, 3)]
                int[] faceVertexCounts = [4, 4, 4, 4, 4, 4]
                int[] faceVertexIndices = [0, 2, 3, 1, 4, 5, 7, 6, 0, 1, 5, 4, 2, 6, 7, 3, 0, 4, 6, 2, 1, 3, 7, 5]
                rel material:binding = </Formora/Materials/red>
                normal3f[] normals = [(0, 0, -1), (0, 0, -1), (0, 0, -1), (0, 0, -1), (0, 0, 1), (0, 0, 1), (0, 0, 1), (0, 0, 1), (0, -1, 0), (0, -1, 0), (0, -1, 0), (0, -1, 0), (0, 1, 0), (0, 1, 0), (0, 1, 0), (0, 1, 0), (-1, 0, 0), (-1, 0, 0), (-1, 0, 0), (-1, 0, 0), (1, 0, 0), (1, 0, 0), (1, 0, 0), (1, 0, 0)] (
                    interpolation = "faceVarying"
                )
                uniform token orientation = "rightHanded"
                point3f[] points = [(-1, -2, -3), (1, -2, -3), (-1, 2, -3), (1, 2, -3), (-1, -2, 3), (1, -2, 3), (-1, 2, 3), (1, 2, 3)]
                uniform token subdivisionScheme = "none"
            }
        }
    }
}
```

The library function is `formora::usd::document(scene, ids, max_bytes)`. It returns the text, the
counts and the warnings without writing a file.
