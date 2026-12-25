# scene diagnose

`scene diagnose` prepares a scene on the CPU as the preview does, and reports what it found.
It needs no GPU and no window. It does not write any file and takes no writer lock.

```sh
formora scene diagnose --project FOLDER [--geometry] [--world] [--width N] [--height N]    # the operation
formora scene diagnose --scene PATH [--geometry] [--world] [--width N] [--height N]      # the report alone
```

The MCP tool is `scene_diagnose`. It reads the open scene. The Rust function is
`formora::headless::diagnose(&Scene, &DiagnoseRequest)`.

## Input

| Field | CLI | Default | Meaning |
|---|---|---|---|
| `geometry` | `--geometry` | `false` | Build the `f32` preview vertices |
| `world` | `--world` | `false` | Add the world matrices |
| `width` | `--width N` | 1280 | Image width in pixels, for the camera |
| `height` | `--height N` | 800 | Image height in pixels |

The CLI also reads a scene that is not valid, so that you can find out why. A damaged asset is not a finding:
the operation fails with [`project.corrupt`](project.md#errors).

`geometry` is built from the [evaluated scene](evaluated-scene.md): the copies of instances are included, and
[hidden](scene.md#visibility) entities are not. `counts`, `world_sha256` and `world_matrices` are about authored entities.

## Report

The same input gives the same bytes. There are no times in the report.

| Field | Content |
|---|---|
| `schema_version` | 1 |
| `passed` | `true` when no requested check failed |
| `revision` | Scene revision |
| `counts` | `entities`, `mesh_assets`, `materials`, `annotations` |
| `checks` | Always `request`, `validation`, `transforms`, `camera`, `geometry`, in this order |
| `world_sha256` | Digest of all world matrices, or `null` |
| `world_matrices` | With `world`: entity ID to four rows, in metres, Z up. Otherwise `null`. |
| `camera` | `position` (metres) and `view_projection` (four rows), or `null` |
| `geometry` | With `geometry`: `precision` (`f32_preview`), `vertices`, `triangles`, `bounds` (`min`, `max` in metres, `null` when empty) and `sha256` |

A check has a `name` and a `status`: `passed`, `failed`, `skipped` (an earlier check failed) or
`not_requested` (only `geometry` without `--geometry`, also after a failure).
A failed check also has `error` with `code` and `message`. The message names the element.

| Code | Check | Cause | What to do |
|---|---|---|---|
| `diagnose.invalid_size` | `request` | Width or height is 0 | Give a size of at least 1 |
| `diagnose.invalid_scene` | `validation` | The scene breaks a rule | Correct the named element |
| `diagnose.transform_range` | `transforms` | A composed matrix is not finite | Reduce the named scale or translation |
| `diagnose.camera_range` | `camera` | The active camera cannot be inverted or does not fit `f32` | Correct the camera or its parents |
| `diagnose.invalid_surface` | `geometry` | A polygon crosses itself and has no triangles | Correct the outline of the named polygon |
| `diagnose.geometry_limit` | `geometry` | More than 4000000 triangles, counted for each element, with 12 for each annotation, or [more copies](evaluated-scene.md#limits) than instances may make | Diagnose fewer entities, fewer instances or a simpler mesh |
| `diagnose.geometry_range` | `geometry` | A vertex does not fit `f32`, or the [evaluation](evaluated-scene.md) failed, for example because the placement of a copy is not finite | Move the geometry closer to the origin, or correct what the message names |

`world_sha256` is SHA-256 over every entity in ID order: the ID, one zero byte, then the 16
matrix values row by row as little-endian `f64`.
`geometry.sha256` is SHA-256 over the vertices in draw order: position, normal, color and
surface of each vertex as little-endian `f32`, 48 bytes in all.

## Exit status

| Code | Meaning |
|---|---|
| 0 | The report has `passed: true` |
| 2 | The report has `passed: false` |
| 1 | The file cannot be read or is not scene JSON. The output is `{"error": "..."}`. |
| 64 | The command line is wrong, for example `--width x` |

An MCP call with a failed check is not a tool error. Read `passed`.

## Example

A cube with sides of 2 m at the origin:

```sh
formora scene init --scene cube.scene.json
echo '{"expected_revision":0,"commands":[{"operation":"create_entity","id":"box","entity":{"name":"Box","parent":null,"transform":{"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},"content":{"kind":"mesh","geometry":{"kind":"cube","size":[2,2,2]},"material":null}}}]}' |
  formora scene apply --scene cube.scene.json --request -
formora scene diagnose --scene cube.scene.json --geometry
```

The report, with the digests and the camera matrix shortened:

```json
{"schema_version":1,"passed":true,"revision":1,
 "counts":{"entities":1,"mesh_assets":0,"materials":0,"annotations":0},
 "checks":[{"name":"request","status":"passed"},{"name":"validation","status":"passed"},
   {"name":"transforms","status":"passed"},{"name":"camera","status":"passed"},
   {"name":"geometry","status":"passed"}],
 "world_sha256":"…","world_matrices":null,
 "camera":{"position":[8.0,-10.0,7.0],"view_projection":["…"]},
 "geometry":{"precision":"f32_preview","vertices":36,"triangles":12,
   "bounds":{"min":[-1.0,-1.0,-1.0],"max":[1.0,1.0,1.0]},"sha256":"…"}}
```

A passed report says that the CPU data is complete. It does not show how the picture looks.
