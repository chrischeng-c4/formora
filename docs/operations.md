# Operations

An operation is one capability of Formora, for example `scene.create`. It is registered once, in Rust.
The command line, the JSON Schemas, the MCP tools and [the reference](reference/operations.md) come from that registration.

This page has two parts: how to [use](#use) operations, and how to [write](#write-an-operation) one.
Lengths are metres, Z is up, and the axes are right-handed. A quaternion is x, y, z, w.
A field with degrees has a name that ends in `_degrees`.

## Use

```sh
formora ops list [--domain scene] [--search "parent"] [--limit 20]
formora ops describe scene.create
formora ops run scene.create --project room.formora --input '{"id":"floor","kind":"cube","size":[4,3,0.1]}'
formora scene create --project room.formora --id floor --kind cube --size 4,3,0.1     # the same operation
formora scene delete --project room.formora --id floor --dry-run                      # only report the changes
formora batch --project room.formora --input batch.json                               # many operations, all or none
formora scene create --help
formora scene --help
```

`--project` is the folder of [a project](project.md). Make one with `formora project init --project room.formora`,
or from an old scene file with `formora project migrate --file room.json --project room.formora`.

### Input

| Form | Meaning |
|---|---|
| `--input '{...}'` | A text that starts with `{` is the JSON object itself |
| `--input -` | JSON from standard input |
| `--input file.json` or `--input @file.json` | JSON from a file |
| `--a-b VALUE` | The field `a_b`. It replaces the same field of `--input`. |

`ops run` accepts only `--input`, `--project`, `--dry-run` and `--expect-revision`. Without `--input` the input is `{}`.
`ops describe` takes the name as an argument, or as the field `name`.

The type of the field decides how a value is read:

| Field | Value |
|---|---|
| Text | As it is |
| Number | `0.5`, `-2`, `1e-3` |
| Boolean | `true` or `false`. The flag alone means `true`. |
| List of numbers or of texts | `4,3,0.1` or `wall,floor`, or a JSON array |
| Object, or a list of lists or of objects | JSON |

A value cannot start with `--`, and a flag cannot give `null` or the same field twice. Use `--input` for such a value.
An input document has at most 16 MiB (16777216 bytes), and a key can stand only once in an object.

### Output

Standard output is one JSON document. Logs and the reason of a wrong command line go to standard error.
A success has these fields:

```json
{"ok": true, "operation": "scene.create", "revision": 1, "changes": {"entities": {"added": ["floor"]}}, "result": {"id": "floor"}, "warnings": []}
```

| Field | Meaning |
|---|---|
| `operation` | The name of the operation, also when an alias was used |
| `revision` | The revision of the project after the call. Only for an operation with a project. |
| `changes` | [What the call changed](#changes), `{}` if nothing. Only for an operation with a project. |
| `dry_run` | `true` after a [dry run](#dry-run-and-expected-revision), otherwise absent |
| `result` | The result of the operation |
| `warnings` | Each has `code`, `message` and `path`, a JSON Pointer into the scene document |

A failure has `error` in place of the other fields:

```json
{"ok": false, "operation": "scene.creat", "error": {"code": "op.not_found", "message": "there is no operation scene.creat", "path": "/operation", "hint": "did you mean scene.create?"}}
```

`error` always has `code`, `message`, `path` and `hint`; the last two can be empty.
Some errors also have `details`, an object with values that a program can read: see [model packages](#packages-and-material-projects).

| Exit code | Meaning |
|---|---|
| 0 | Success |
| 1 | The operation failed. The project did not change. |
| 2 | A check ran and found problems: `ok` is `true` and `result.passed` is `false` |
| 64 | The command line is wrong. The document has `error.code` `cli.usage`. |

`cli.usage` covers an unknown command or option, an option twice or without its value, `--project` missing where the
operation needs one or given where it takes none, the same for `--expect-revision` without a project,
and a value of `--expect-revision` that is not a whole number from 0. Its `path` is empty.
A command line without a command, and an argument that is not UTF-8, are wrong in the same way.
`operation` is the name of the operation, or `null` if the command line does not say one.
[Old commands](#old-commands) and the commands that are not operations keep their output: a wrong one writes only to standard error.

`--help` writes text, not JSON, and exits with 0.

### Changes

`changes` compares the scene document before and after the call. It has an entry for each part that differs:

```json
{"entities": {"added": ["a"], "changed": ["floor"], "removed": ["b"]}, "annotations": {"added": [0]}, "fields": {"changed": ["active_camera", "time_seconds"]}}
```

| Part of the document | Entry |
|---|---|
| A collection by ID, such as `entities`, `materials`, `mesh_assets` or `doors` | The name of the field, with the IDs |
| A list, such as `annotations` | The name of the field, with indices from 0. An item is `changed` if another value stands at its index, so a removal from the middle shows the items behind it as changed and the last index as removed. |
| Any other field, such as `active_camera` or `time_seconds` | Its name under `fields.changed` |

`added`, `changed` and `removed` are sorted, IDs as text and indices as numbers. An empty one is left out, and so is an entry without any.
A field that is absent equals an empty collection or `null`. `revision` is not listed.
The comparison does not know the names of the fields, so a later collection appears by itself.
An object is compared by its keys, also `authoring_context` and `object_context`.

### Dry run and expected revision

`--dry-run` runs the operation completely and then saves nothing. The answer has `dry_run: true`, the `changes`, `result`
and `warnings` of the real call, and the `revision` that the project still has.
It writes no file and takes no lock, so it works while another process writes.
An error is the same as without it. An `external` operation writes files by its nature: it fails with `input.unsupported`.
A query accepts `--dry-run` and changes nothing either way. `--dry-run false` is a normal call.

`--expect-revision N` makes the call fail with `revision.conflict` if the project does not have the revision `N`.
The message has the current revision. It works for every operation with a project, also a query or a dry run.
The check and the save happen under one lock.

Both are options of the call and not fields of the input: a Rust caller gives them to `Registry::call`.
There, an operation without a project refuses `expect_revision` with `input.unsupported`.

### Batch

`batch.run`, on the command line also `formora batch`, runs a list of operations on one project: all of them or none.

| Field | Default | Meaning |
|---|---|---|
| `operations` | required | 1 to 1000 steps |
| `operations[].operation` | required | A `query` or `edit` operation other than `batch.run`, `history.undo`, `history.redo`, `project.init` and `project.migrate` |
| `operations[].input` | `{}` | The input of that operation. It can have [references](#references). |

The steps run in order. Each one gets the scene that the step before left, and is checked like a single call:
its input against its schema, and the scene after an edit against the rules of the format.
So a batch cannot pass through a broken state that a later step would repair.
The project has to be valid before the first step, also for a batch of `scene.diagnose`; call that one by itself on a broken scene.
A mesh asset that a step left alone is not copied, checked or saved again.
A batch with at least one edit raises `revision` by exactly 1 and is one step of undo; a query after the first edit
already sees the new number. A batch of queries saves nothing.

`result.results` has the `result` of each step in order. `changes` compares the scene before the first step with the scene
after the last, so an entity that is made and deleted in the batch is not listed. `warnings` has those of all steps.
The exit code is 0 also when a check in a step has `passed: false`: read its result.

This `batch.json` for a new project:

<!-- batch example -->
```json
{"operations": [
  {"operation": "scene.create", "input": {"id": "floor", "kind": "cube", "size": [4, 3, 0.1], "translation": [0, 0, -0.05]}},
  {"operation": "material.set", "input": {"id": "paint", "base_color": [0.5, 0.5, 0.5, 1], "roughness": 0.8, "metallic": 0}},
  {"operation": "annotation.add", "input": {"text": "check the floor", "entity": {"$ref": "/results/0/id"}}}
]}
```

gives with `formora batch --project room.formora --input batch.json`:

<!-- batch answer -->
```json
{"ok": true, "operation": "batch.run", "revision": 1,
 "changes": {"annotations": {"added": [0]}, "entities": {"added": ["floor"]}, "materials": {"added": ["paint"]}},
 "result": {"results": [{"id": "floor"}, {"id": "paint"}, {"index": 0}]},
 "warnings": []}
```

#### References

An object with the single key `$ref` anywhere in the `input` of a step, also as the whole `input`, is replaced by a value
of an earlier result before the schema check. So a value of the input itself cannot be such an object.
An object with more keys than `$ref` is an ordinary object.
The text is a JSON Pointer that starts with `/results/N/`, or is `/results/N`, where `N` is the number of an earlier step
from 0. Anything else, and a pointer that leads to no value, fails with `input.bad_reference`.
The path of that error is the place of the `$ref` object, for example `/operations/1/input/parent`.

#### Errors and limits

A batch that fails changes nothing. The error has the `code`, `message`, `hint` and `details` of the step, and its `path`
starts with `/operations/N`, where `N` counts from 0:

| `path` | Cause |
|---|---|
| `/operations/N/input/...` | A field of the input of step `N` is wrong. The rest of the path is the path of the single call. |
| `/operations/N` | The single call would have an empty path, for example `scene.invalid` |
| `/assets/...` | An asset of the project is damaged. This path is the same in every call. |
| `/operations/N/operation` | `op.not_found`, or `input.unsupported` for an operation that a batch does not run |
| `/operations` | No step (`input.invalid`), or more than 1000 (`limit.exceeded`) |

| Limit | Value | Error |
|---|---|---|
| Steps | 1000 | `limit.exceeded` at `/operations` |
| The batch document | 16 MiB, like every input | `limit.exceeded` |
| The inputs of all steps together, after references are replaced, as compact JSON | 16 MiB (16777216 bytes) | `limit.exceeded` at `/operations/N/input`, checked while replacing |
| The results of all steps together, as compact JSON | 16 MiB | `limit.exceeded` at `/operations/N` |
| The warnings of all steps together, as compact JSON | 16 MiB | `limit.exceeded` at `/operations/N` |

A step that changes a mesh warns again about every polygon of the asset without a clean triangulation.
A batch of many such steps on such an asset can reach the limit on warnings: repair the polygons first, or use fewer steps.

### Aliases

An alias is a shorter command for an operation: one word of lowercase letters and `_`, other than `ops`.
It is declared in the registry and works only if its target is registered.
The reference lists those that work.

| Alias | Operation | Comes with |
|---|---|---|
| `batch` | `batch.run` | now |
| `undo`, `redo` | `history.undo`, `history.redo` | now |
| `query` | `scene.query` | now |
| `validate` | `validate.run` | #129 |
| `serve` | `serve.run` | now ([serve](serve.md)) |
| `play` | `play.window` | now ([game](game.md)) |

`formora batch --project ...` is the same as `formora batch run --project ...`, with the same options and help.
A word is read as an alias only if an option or nothing follows it, so that a domain can have the same name.
`ops run` takes the names of operations, not aliases. `mcp` is a command of the frontend and not an operation.

### Errors

An operation that fails changes nothing. `path` is a JSON Pointer into the input, for example `/transform/scale`.
These codes can come from every operation. [The reference](reference/operations.md) lists all codes.
A panic is a bug.

| Code | `path` | Cause |
|---|---|---|
| `cli.usage` | empty | The command line is wrong (exit code 64) |
| `op.not_found` | `/operation`, or `/name` from `ops.describe` | No operation has this name. `hint` has up to three close names. |
| `input.invalid` | the field, or empty | Not JSON, a repeated key, a wrong type or range, a missing required field, or an input file that cannot be read |
| `input.unknown_field` | the field | The operation has no such field, at any depth. `hint` has the closest name. |
| `input.unsupported` | empty, or the step | `--dry-run` on an `external` operation, or an operation that a batch does not run |
| `input.bad_reference` | the reference | A `$ref` in a batch leads to no earlier result |
| `limit.exceeded` | empty, or the step | A limit of the input, the batch or its results |
| `project.required` | empty | A Rust caller gave no project. The command line answers `cli.usage` instead. |
| `project.not_found` | empty | There is no project folder at `--project` |
| `project.corrupt` | empty, or [a place in the project](project.md#errors) | `project.json` is not a scene document, or an asset is damaged |
| `schema.unsupported_version` | empty | The project has another `schema_version` |
| `project.locked` | empty | Another process is writing. Only an edit can get this error: reading takes no lock. |
| `project.io` | empty | The file system refused the read or the save |
| `revision.conflict` | empty | The project does not have the revision of `--expect-revision` |
| `scene.invalid` | empty | The saved scene breaks a rule, or the edit would break one. `message` names the element. |

### ops.list

| Field | Default | Meaning |
|---|---|---|
| `domain` | all | Only this domain, exactly. An unknown domain gives an empty list. |
| `search` | none | Words that must all occur |
| `limit` | 20 with `search`, otherwise all | The most entries, 1 to 1000 |

The result is `{"total": N, "operations": [{"name", "summary", "effect"}]}`. `total` counts the matches before `limit`.

Without `search` the order is the name. The search ignores case and reads `-`, `_` and `.` as spaces.
Each word scores 4 if it occurs in the name, otherwise 2 in the summary, otherwise 1 in the name of an input field.
A word that occurs nowhere excludes the operation. The highest sum is first, and equal sums are in the order of the name.

### ops.describe

The result has `name`, `summary`, `effect` (`query`, `edit` or `external`), `project` (`required`, `unchecked`, `new` or `none`),
`input` and `output` (JSON Schemas with units and defaults), and `examples`.
An example has an `input`, and in `after` the operations that a new project needs first.
File names in examples are relative to `tests/fixtures` of the repository.

`ops run` is a command and not an operation: its effect is that of the operation it runs, and its field would have the reserved name `input`.

## Notes on some operations

[The reference](reference/operations.md) lists all operations with every field. This section says what the schemas cannot say.
[Projects and undo](project.md), [scene diagnose](scene-diagnose.md) and [USD export](usd-export.md) have their own pages.

`material.*` other than `material.set`, `model.*`, `ops.*` and `render.glb` work without a project and refuse `--project`.
An edit raises `revision` by exactly 1, also when the new value equals the old one.

An edit answers with the ID that it made or changed: `{"id": "floor"}`, or `{"mesh": "seat"}` for `mesh.*`.
`annotation.add` answers with `{"index": N}` and `scene.advance` with `{"time_seconds": T}`.
`mesh.set_asset` and `mesh.set_vertices` succeed with a warning for each polygon without a clean triangulation
(`mesh.self_intersecting_polygon`, `mesh.degenerate_polygon` or `mesh.collapsed_polygon_corners`), with the path of the polygon.

`scene.inspect` takes `id` with `world`, or `mesh` with `tessellate`, or nothing for the whole scene.
`scene.set_active_camera` without `id`, or with `null`, leaves no camera active.
The result of `scene.inspect` and `scene.diagnose` is the document that the [old commands](#old-commands) print.

### scene.create and scene.set_transform

| Field | Default | Meaning |
|---|---|---|
| `id` | required | 1 to 128 of `A-Z a-z 0-9 _ -` |
| `kind` | required | `empty`, `cube`, `plane`, `mesh`, `camera`, `light` or `instance` |
| `name` | the ID | Text for people |
| `parent` | none | An entity ID. The placement is relative to it. |
| `size` | 1 for each side | `cube`: x, y, z. `plane`: x, y. Metres, above 0. |
| `mesh` | required for `mesh` | A mesh asset ID |
| `collection` | required for `instance` | The [collection](scene.md#collections-and-instances) that the instance shows |
| `material` | none | A material ID, for `cube`, `plane` and `mesh` |
| `vertical_fov_degrees`, `near`, `far` | 60, 0.1, 1000 | For `camera`: degrees above 0 and below 180, and metres |
| `color`, `intensity` | 1,1,1 and 100 | For `light`: linear RGB from 0, and the strength from 0 |
| `translation` | 0,0,0 | Metres |
| `rotation` | 0,0,0,1 | Unit quaternion |
| `rotation_euler_degrees` | none | Turns about the fixed X, then Y, then Z axis of the parent |
| `scale` | 1,1,1 | Factors |
| `transform` | none | The complete stored placement of [a scene](scene.md), with its precision, delta and rotation channels |

A field that the kind does not use fails with `input.invalid`. So do `rotation` together with `rotation_euler_degrees`,
and `transform` together with any other placement field.
`scene.set_transform` has the last five fields. A field that is left out keeps its value; `transform` replaces everything.
A new `rotation` replaces every stored rotation channel, and is stored as a quaternion.

`entity.exists` and `entity.not_found` have the path of the field, for example `/id` or `/parent`.
So does `material.not_found` with `/material`. A `rotation` that is not a unit quaternion and a `far` that is not above `near`
give `input.invalid` with the path of the field. So do the two rotations of `door.create`.
`scene.delete`, the other structure operations, `collection.*` and `scene.query` are described in [the scene page](scene.md#structure-operations).

### Images

`render.image` draws one view and one pass (`color`, `depth`, `normal`, `object_id` or `wireframe`) to a PNG file, and
`render.contact_sheet` draws up to 16 views into a grid PNG. Both work with or without a GPU via the CPU rasterizer;
see [Headless rendering](render.md) for views, framing, passes, engines and limits. `width` and `height` are 16 to 4096 pixels,
by default 1024, and `render.image` and `render.contact_sheet` draw at most 2000000 triangles across all visible elements
and annotations, counted before any vertex is made; more gives `limit.exceeded`.
`render.glb` draws a GLB file. Its sides are 1 to 8192 pixels, by default 1920 and 1080. Every number below is from -1e6 to 1e6.

| Field of `render.glb` | Default | Meaning |
|---|---|---|
| `azimuth_degrees` | -132 | Camera direction: 0 is +X, 90 is +Y |
| `elevation_degrees` | 32 | Camera height above the horizon |
| `distance_scale` | 1 | Factor on the distance that fits the model |
| `focal_mm` | 42 | Focal length for a sensor 36 mm wide |
| `sun_azimuth_degrees` | 135 | Compass direction of the sun: 0 is +Y, 90 is +X |
| `sun_elevation_degrees` | 24 | Sun height above the horizon |
| `sun_intensity`, `sky_strength` | 1 | Factors |
| `exposure` | -0.25 | Stops |
| `ocean_horizon`, `focus_core` | `false` | A water plane, and a fit that ignores very large meshes |
| `ssao` | `true` | Ambient occlusion |
| `backdrop` | `sky` | `sky` or `studio` |

An output inside the project folder, or that is the GLB file itself, gives `input.invalid`, also with `overwrite`.
Both operations are in every build, so that the reference does not depend on it.

| Code | Cause |
|---|---|
| `render.unavailable` | The binary was built without the feature `preview` (for `render.glb`) |
| `render.no_adapter` | There is no GPU adapter (when `engine` is `gpu`, or for `render.glb`) |
| `render.empty_scene` | The scene has no visible geometry to render |
| `render.pass_unsupported` | More than one pass was requested in `passes` |
| `render.size_limit` | A side is outside the range of the operation. Checked before anything else, also without a GPU. |
| `render.output_exists` | The output exists and `overwrite` is not `true` |
| `render.input_invalid` | The GLB file is absent, damaged or not supported |
| `render.failed` | Drawing or saving failed. `render.image` and `render.contact_sheet` need an existing folder for `output`, and `render.glb` makes it. |

### Packages and material projects

`model.*` and the `material.*` operations for files keep the checks, limits and result fields of
[model packages](cli-modeling-swift-import.md) and [material projects](material-project.md). `result` is the receipt of a success.
A failure has the code of the receipt with the domain before it, for example `model.hash_mismatch`,
and `message` has the stage and the digest that was observed.
A failure of `model.import` also has them in `details`: `stage`, and `observed_manifest_sha256` and
`observed_scene_sha256` if the files were read.
The field `project` of the material requests is `file` here, because `project` is reserved.

## Old commands

Old commands call the same code as the operations. A command line with `--scene`, `--request` or `--glb` is an old one,
and its output is unchanged. So `formora scene inspect --scene room.json` and `formora scene inspect --project room.formora` both work.
The old ones take a scene file, and `--project` takes only a folder.

| Old | Now |
|---|---|
| `scene inspect --scene` (`--entity`, `--mesh-asset`) | `scene.inspect` (`id`, `mesh`) |
| `scene diagnose --scene` | `scene.diagnose` |
| `scene apply --scene`, by command: | |
| `create_entity`, `set_transform`, `delete_entity` | `scene.create`, `scene.set_transform`, `scene.delete` |
| `set_active_camera`, `advance` | `scene.set_active_camera`, `scene.advance` |
| `set_material` | `material.set` |
| `set_mesh_asset`, `set_mesh_vertices`, `delete_mesh_asset` | `mesh.set_asset`, `mesh.set_vertices`, `mesh.delete_asset` |
| `create_door`, `set_door_duration`, `trigger_door` | `door.create`, `door.set_duration`, `door.trigger` |
| `annotate` | `annotation.add` |
| several commands in one `scene apply` | `batch.run` |
| `scene schema` | `ops.list` and `ops.describe`. The old command prints the 6 fixed MCP tools. |
| `scene init` | `project.init`. There is no demo room: use `project.migrate` on the file of `scene init --demo-room`. |
| `scene serve`, MCP `scene_undo` | `serve.run` (#131), `history.undo` |
| `usd export --scene` | `usd.export` |
| `material inspect`, `sample`, `import` with `--request` | `material.inspect`, `material.sample`, `material.import` |
| `render --scene` | `render.image`. The old command keeps its default of 1280 by 800 and always overwrites. |
| `render-glb --glb` | `render.glb`. The old command always overwrites. |

**Changed:** `model import`, `model schema` and `material schema` have the same flags as before, so there is only one form.
Their output is now the document above. After a success the old document is in `result`.

This breaks a caller that reads the failure receipt of `model import`. There is no receipt after a failure, only `error`:

| Before | Now |
|---|---|
| `error.code`, for example `hash_mismatch` | `error.code` with the domain, `model.hash_mismatch` |
| `error.stage` | `error.details.stage` |
| `observed_manifest_sha256`, `observed_scene_sha256` | The same names in `error.details` |
| `receipt_schema_version` | Not there |

The MCP tool `model_import` still answers with the receipt.

`mcp`, `preview` and `preview-glb` start a program and are not operations. `baseline check`, `parity check` and `parity list`
examine this repository, not a project, and keep their own commands.

## Write an operation

Each crate has a function `operations::register(&mut Registry)`, and `formora::operations::registry` calls all of them by name.
Nothing registers itself at link time. This is a complete operation with its test:

```rust
use formora::error::{Code, Error, quoted};
use formora::operation::{EditContext, Operation, Project, RegistrationError, Registry, Result};
use formora::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Raise {
    /// The entity to move.
    id: String,
    /// Distance along the Z axis of its parent, in metres. Negative values move it down.
    #[serde(default = "one")]
    height: f64,
}

fn one() -> f64 {
    1.0
}

#[derive(Serialize, JsonSchema)]
struct Raised {
    /// The new translation in metres.
    translation: [f64; 3],
}

fn raise(cx: &mut EditContext, input: Raise) -> Result<Raised> {
    let Some(entity) = cx.scene_mut().entities.get_mut(&input.id) else {
        let message = format!("entity {} does not exist", quoted(&input.id));
        return Err(Error::new(Code::EntityNotFound, "/id", message));
    };
    entity.transform.translation[2] += input.height;
    let translation = entity.transform.translation;
    Ok(Raised { translation })
}

fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = json!({"id": "box", "kind": "cube"});
    registry.add(
        Operation::edit("scene.raise", "Move an entity up or down", raise).example_after(
            [("scene.create", cube)],
            json!({"id": "box", "height": 0.5}),
        ),
    )
}

#[test]
fn raise_moves_along_z() {
    let mut registry = formora::operations::registry().unwrap();
    register(&mut registry).unwrap();
    let mut scene = Scene::default();
    for (name, input) in [
        ("scene.create", json!({"id": "box", "kind": "cube"})),
        ("scene.raise", json!({"id": "box", "height": 0.5})),
    ] {
        scene = registry
            .run(name, input, Some(Project::of(&scene)))
            .unwrap()
            .scene
            .unwrap();
    }
    assert_eq!(scene.entities["box"].transform.translation, [0.0, 0.0, 0.5]);
    assert_eq!(scene.revision, 2);
}
```

Put the operation in the `register` function of its crate. Then run these two commands.
The first writes the reference, the second checks everything:

```sh
cargo run --locked -- ops reference > docs/reference/operations.md
cargo test --locked --test operations
```

There is no other list to change. If two branches conflict in the reference, do not merge it by hand: write it again.

### The parts

| Part | Rule |
|---|---|
| Name | `domain.verb`, each part of lowercase words joined by `_`. It matches `^[a-z]+(_[a-z]+)*\.[a-z]+(_[a-z]+)*$`, so digits are not permitted. Stable after a release. |
| Summary | One line of at most 120 characters, without a full stop. Use the words that somebody would search for. |
| Input type | A struct with `Deserialize`, `JsonSchema` and `#[serde(deny_unknown_fields)]`. Each field has a comment that states its unit and limits. Give a default with `#[serde(default = "...")]`. |
| Output type | `Serialize` and `JsonSchema` |
| Examples | At least one. A test runs each one through the binary in a new project. |

| Constructor | The function receives | It can |
|---|---|---|
| `Operation::query` | `&mut QueryContext` | read the scene |
| `Operation::edit` | `&mut EditContext` | change a copy of the scene, and add assets |
| `Operation::external` | `&mut ExternalContext` | read the scene, and write files or use the GPU |
| `Operation::create` | `&mut QueryContext` without a project | return the scene of a new project |

`batch.run`, `history.undo` and `history.redo` have constructors that only `formora-core` can use.
Every context reads [assets](project.md#large-data-in-an-operation) with `asset`.

A query cannot get a `&mut Scene`, so a query that changes the project does not compile.
`QueryContext` also does not tell where the project is saved. Do not write files in a query: the compiler cannot see that.

`.without_project()` is for a query or external operation that needs no project.
`.unchecked()` is for a query that reports broken scenes; every other operation gets only valid ones.

### Field names

| Name | Use |
|---|---|
| `input`, `project`, `help`, `dry_run`, `expect_revision` | Reserved in every domain, because the command line reads these flags itself. `audit` reports them. |
| `glb`, `request`, `scene` | Reserved too: their flags mark an [old command](#old-commands) |
| `file`, `dir` | An external file or folder to read |
| `output` | A file or folder to write. An existing file needs `overwrite`. |
| `id` | The target in `scene`, and the thing itself in its own domain |
| `entity`, `ids` | One entity in another domain, and several |
| `mesh` | A mesh asset |
| `seed` | Required for a random result. There is no hidden seed. |
| `max_frames`, `max_ticks`, `time_budget_seconds` | The bound of a long operation |

### The handler

- Return `Err(Error::new(code, path, message))` and never panic. `path` names the input field. Add `.hint(...)` if the caller can do something.
  A failed edit needs no cleanup, because the copy is dropped.
- Show a name from the input with `quoted`, which cuts a long one. Input is untrusted, and a message must not grow with it.
- Codes are in one list, `crates/formora-core/src/error.rs`. A new code is one line there. Use an existing one if its meaning fits.
- Do not change or read `revision` for control, and do not call `validate`: the registry does both after the handler.
- Do not report what changed. `Registry::call` compares the scene before and after.
- Use `cx.warn` for something that succeeded but surprises, for example data that a format cannot hold.
- A function that needs no context takes plain values, so that the runtime and other operations can call it. The handler only translates.

### What the registry checks

`Registry::add` runs at each start, so it checks only what is cheap: the name, its uniqueness, the summary, the number of examples,
and that an edit is not `without_project` or `unchecked`.
`Registry::audit` generates every schema. A test requires that it finds nothing:

- The input is an object that refuses unknown fields.
- The fields of the input itself have a description and a snake case name that is not reserved. Nested types are not held to this,
  because a stored document such as a mesh keeps its names.
- The schemas use only the keywords that `schema::check` knows.
- Every example is accepted by the input schema, and the operations in `after` exist and are edits.

`schema::check` knows `type`, `properties`, `required`, `additionalProperties`, `items`, `prefixItems`, `minItems`, `maxItems`,
`uniqueItems`, `minLength`, `maxLength`, `pattern`, `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `enum`, `const`,
`oneOf`, `anyOf`, `allOf`, `$ref` to `$defs`, and ignores `title`, `description`, `default`, `examples`, `$schema` and `$defs`.
Of `format` it knows the integer types of Rust, for example `uint32`, and refuses a number outside their range.
`pattern` is not enforced by the check: the handler does that.
In `oneOf` and `anyOf` it follows the variant whose `const` fields match, so that an error names the field inside the variant.

### How a call runs

`Registry::run` takes a name, a JSON input and a borrowed project, and returns the new scene, the result and the warnings.
It finds the operation, checks the input against the schema, decodes it, and calls the function with a copy of the scene.
After an edit it checks the scene and raises `revision`. It does not open or save a project.

A frontend calls `formora_core::project::call` with the path of the project. It opens the folder, saves the change, and
holds the lock between them. Inside it, `Registry::call` puts around `run` what every call can have: the expected revision,
the dry run and the changes. `batch.run` needs what no other operation gets, to run operations. It has its own
constructor, whose context runs only queries and edits on the scene of the batch, so a query still cannot change a project.

That is the room for the next issues:

| Issue | What it adds, without a change to a registered operation |
|---|---|
| #128 | The contexts offer the evaluated scene |
| #130, #131 | Queries run at the same time on one borrowed scene |
| Long operations | The bounds are input fields; the contexts offer the place for saved progress |
| Plugins | A constructor that takes two schemas and one function on JSON values. The check above already works without a Rust type. |

The types of the input and output appear only in the constructor. Behind it an operation is a function on JSON values,
so hundreds of operations do not make hundreds of copies of the dispatch code.
