# Operations

An operation is one capability of Formora, for example `scene.create`. It is registered once, in Rust.
The command line, the JSON Schemas and [the reference](reference/operations.md) come from that registration.
The new MCP tools (#130) will use it too.

This page has two parts: how to [use](#use) operations, and how to [write](#write-an-operation) one.
Lengths are metres, Z is up, and the axes are right-handed. A quaternion is x, y, z, w.
A field with degrees has a name that ends in `_degrees`.

## Use

```sh
formora ops list [--domain scene] [--search "parent"] [--limit 20]
formora ops describe scene.create
formora ops run scene.create --project room.json --input '{"id":"floor","kind":"cube","size":[4,3,0.1]}'
formora scene create --project room.json --id floor --kind cube --size 4,3,0.1     # the same operation
formora scene create --help
formora scene --help
```

`--project` is the scene file, because the project folder does not exist before #127. Make one with
`formora scene init --scene room.json`. Where #125 speaks of `project.json`, this file is meant.

### Input

| Form | Meaning |
|---|---|
| `--input '{...}'` | A text that starts with `{` is the JSON object itself |
| `--input -` | JSON from standard input |
| `--input file.json` or `--input @file.json` | JSON from a file |
| `--a-b VALUE` | The field `a_b`. It replaces the same field of `--input`. |

`ops run` accepts only `--input` and `--project`. Without `--input` the input is `{}`.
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

Standard output is one JSON document. `revision` is there only for an operation that has a project.

```json
{"ok": true, "operation": "scene.create", "revision": 1, "result": {"id": "floor"}, "warnings": []}
{"ok": false, "operation": "scene.creat", "error": {"code": "op.not_found", "message": "there is no operation scene.creat", "path": "/operation", "hint": "did you mean scene.create?"}}
```

A warning has `code`, `message` and `path`, a JSON Pointer into the scene document.

| Exit code | Meaning |
|---|---|
| 0 | Success |
| 1 | The operation failed. The project file did not change. |
| 2 | A check ran and found problems: `ok` is `true` and `result.passed` is `false` |
| 64 | The command line is wrong: an unknown command or flag, a flag twice or without its value, or no `--project` where the operation needs one, or one where it takes none. The reason is on standard error and standard output is empty. |

`--help` writes text, not JSON, and exits with 0. #126 adds `changes`, `--dry-run`, `--expect-revision` and JSON for exit code 64.

### Errors

An operation that fails changes nothing. `path` is a JSON Pointer into the input, for example `/transform/scale`.
These codes can come from every operation. [The reference](reference/operations.md) lists all codes.

| Code | `path` | Cause |
|---|---|---|
| `op.not_found` | `/operation`, or `/name` from `ops.describe` | No operation has this name. `hint` has up to three close names. |
| `input.invalid` | the field, or empty | Not JSON, a repeated key, a wrong type or range, a missing required field, or an input file that cannot be read |
| `input.unknown_field` | the field | The operation has no such field, at any depth. `hint` has the closest name. |
| `limit.exceeded` | empty | The input is over 16 MiB |
| `project.required` | empty | A Rust caller gave no project. The command line exits with 64 instead. |
| `project.not_found` | empty | There is no file at `--project` |
| `project.corrupt` | empty | The file is not JSON, or not a scene document |
| `project.locked` | empty | Another process is writing. Only an edit can get this error: reading takes no lock. |
| `project.io` | empty | The file system refused the read or the save |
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

The result has `name`, `summary`, `effect` (`query`, `edit` or `external`), `project` (`required`, `unchecked` or `none`),
`input` and `output` (JSON Schemas with units and defaults), and `examples`.
An example has an `input`, and in `after` the operations that a new project needs first.
File names in examples are relative to `tests/fixtures` of the repository.

`ops run` is a command and not an operation: its effect is that of the operation it runs, and its field would have the reserved name `input`.

## The operations of today

[The reference](reference/operations.md) has every field. This section says what the schemas cannot say.

| Operation | Effect | Input |
|---|---|---|
| `annotation.add` | edit | `text`, `position` (world, metres, default 0,0,0), `entity` |
| `door.create` | edit | `id`, `entity`, `closed_rotation`, `open_rotation` (quaternions), `duration_seconds` |
| `door.set_duration` | edit | `id`, `duration_seconds` |
| `door.trigger` | edit | `id`, `open` |
| `material.import` | external | `file`, `expected_project_sha256`, `output` |
| `material.inspect` | query | `file`, `expected_project_sha256` |
| `material.sample` | query | `file`, `expected_project_sha256`, `samples` |
| `material.schema` | query | – |
| `material.set` | edit | `id`, `base_color` (linear RGBA, 0 to 1), `roughness`, `metallic` (0 to 1) |
| `mesh.delete_asset` | edit | `mesh` |
| `mesh.set_asset` | edit | `mesh`, `asset` |
| `mesh.set_vertices` | edit | `mesh`, `positions` (vertex ID to x, y, z in metres) |
| `model.import` | external | `manifest`, `expected_manifest_sha256`, `output` |
| `model.schema` | query | – |
| `ops.describe`, `ops.list` | query | above |
| `render.glb` | external | `file`, `output`, `overwrite`, and the view below |
| `render.image` | external | `output`, `overwrite`, `width`, `height` |
| `scene.advance` | edit | `seconds` |
| `scene.create` | edit | below |
| `scene.delete` | edit | `id` |
| `scene.diagnose` | query | `geometry`, `world`, `width`, `height`; see [scene diagnose](scene-diagnose.md) |
| `scene.inspect` | query | `id` with `world`, or `mesh` with `tessellate`, or nothing for the whole scene |
| `scene.set_active_camera` | edit | `id`; without it, or with `null`, no camera is active |
| `scene.set_transform` | edit | `id` and the placement below |
| `usd.export` | external | `output`, `ids`, `overwrite`; see [USD export](usd-export.md) |

`material.*` other than `material.set`, `model.*`, `ops.*` and `render.glb` work without a project and refuse `--project`.
An edit raises `revision` by exactly 1, also when the new value equals the old one.

An edit answers with the ID that it made or changed: `{"id": "floor"}`, or `{"mesh": "seat"}` for `mesh.*`.
`annotation.add` answers with `{"index": N}` and `scene.advance` with `{"time_seconds": T}`.
`mesh.set_asset` and `mesh.set_vertices` succeed with a warning for each polygon without a clean triangulation
(`mesh.self_intersecting_polygon`, `mesh.degenerate_polygon` or `mesh.collapsed_polygon_corners`), with the path of the polygon.

The result of `scene.inspect` and `scene.diagnose` is the document that the [old commands](#old-commands) print.

### scene.create and scene.set_transform

| Field | Default | Meaning |
|---|---|---|
| `id` | required | 1 to 128 of `A-Z a-z 0-9 _ -` |
| `kind` | required | `empty`, `cube`, `plane`, `mesh`, `camera` or `light` |
| `name` | the ID | Text for people |
| `parent` | none | An entity ID. The placement is relative to it. |
| `size` | 1 for each side | `cube`: x, y, z. `plane`: x, y. Metres, above 0. |
| `mesh` | required for `mesh` | A mesh asset ID |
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
A wrong `material` gives `scene.invalid`. Deleting an entity that has children or that something refers to gives `scene.invalid`; #128 adds more exact codes.

### Images

`render.image` draws the scene from its active camera. `width` and `height` are 16 to 4096 pixels, by default 1024.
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

An output that is the project, or the GLB file itself, gives `input.invalid`, also with `overwrite`.
Both operations are in every build, so that the reference does not depend on it.

| Code | Cause |
|---|---|
| `render.unavailable` | The binary was built without the feature `preview` |
| `render.no_adapter` | There is no GPU adapter |
| `render.size_limit` | A side is outside the range of the operation. Checked before anything else, also without a GPU. |
| `render.output_exists` | The output exists and `overwrite` is not `true` |
| `render.input_invalid` | The GLB file is absent, damaged or not supported |
| `render.failed` | Drawing or saving failed |

### Packages and material projects

`model.*` and the `material.*` operations for files keep the checks, limits and result fields of
[model packages](cli-modeling-swift-import.md) and [material projects](material-project.md). `result` is the receipt of a success.
A failure has the code of the receipt with the domain before it, for example `model.hash_mismatch`,
and `message` has the stage and the digest that was observed.
The field `project` of the material requests is `file` here, because `project` is reserved.

## Old commands

Old commands call the same code as the operations. A command line with `--scene`, `--request` or `--glb` is an old one,
and its output is unchanged. So `formora scene inspect --scene room.json` and `formora scene inspect --project room.json` both work.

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
| several commands in one `scene apply` | `batch.run` (#126) |
| `scene schema` | `ops.list` and `ops.describe`. The old command prints the old MCP tools until #130. |
| `scene init` | `project.init` (#127) |
| `scene serve`, MCP `scene_undo` | `serve.run` (#131), `history.undo` (#127) |
| `usd export --scene` | `usd.export` |
| `material inspect`, `sample`, `import` with `--request` | `material.inspect`, `material.sample`, `material.import` |
| `render --scene` | `render.image`. The old command keeps its default of 1280 by 800 and always overwrites. |
| `render-glb --glb` | `render.glb`. The old command always overwrites. |

**Changed:** `model import`, `model schema` and `material schema` have the same flags as before, so there is only one form.
Their output is now the document above, and the old one is in `result`.

`mcp`, `preview` and `preview-glb` start a program and are not operations. `baseline check`, `parity check` and `parity list`
examine this repository, not a project, and keep their own commands.

## Write an operation

Each crate has a function `operations::register(&mut Registry)`, and `formora::operations::registry` calls all of them by name.
Nothing registers itself at link time. This is a complete operation with its test:

```rust
use formora::error::{Code, Error};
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
        let message = format!("entity {:?} does not exist", input.id);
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
        let project = Project {
            scene: &scene,
            path: None,
        };
        scene = registry
            .run(name, input, Some(project))
            .unwrap()
            .scene
            .unwrap();
    }
    assert_eq!(scene.entities["box"].transform.translation, [0.0, 0.0, 0.5]);
    assert_eq!(scene.revision, 2);
}
```

Then run these two commands. The first writes the reference, the second checks everything:

```sh
cargo run --locked -- ops reference > docs/reference/operations.md
cargo test --locked --test operations
```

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
| `Operation::edit` | `&mut EditContext` | change a copy of the scene |
| `Operation::external` | `&mut ExternalContext` | read the scene, and write files or use the GPU |

A query cannot get a `&mut Scene`, so a query that changes the project does not compile.
`QueryContext` also does not tell where the project is saved. Do not write files in a query: the compiler cannot see that.

`.without_project()` is for a query or external operation that needs no project.
`.unchecked()` is for a query that reports broken scenes; every other operation gets only valid ones.

### Field names

| Name | Use |
|---|---|
| `input`, `project` | Reserved. Registering them is a mistake that `audit` reports. |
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
- Codes are in one list, `crates/formora-core/src/error.rs`. A new code is one line there. Use an existing one if its meaning fits.
- Do not change or read `revision` for control, and do not call `validate`: the registry does both after the handler.
- Do not report what changed. #126 compares the scene before and after.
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
After an edit it checks the scene and raises `revision`. It does not read or save a file; the frontend does.

That is the room for the next issues:

| Issue | What it adds, without a change to a registered operation |
|---|---|
| #126 | A dry run does not save the outcome. A batch gives each step the scene of the step before, and saves once. `changes` is a comparison of two scenes. |
| #127 | `Project` gets assets, and the access layer in the frontend opens a folder. Operations on the folder itself, for example `history.undo`, get a fourth constructor. |
| #128 | The contexts offer the evaluated scene |
| #130, #131 | Queries run at the same time on one borrowed scene |
| Long operations | The bounds are input fields; the contexts offer the place for saved progress |
| Plugins | A constructor that takes two schemas and one function on JSON values. The check above already works without a Rust type. |

The types of the input and output appear only in the constructor. Behind it an operation is a function on JSON values,
so hundreds of operations do not make hundreds of copies of the dispatch code.
