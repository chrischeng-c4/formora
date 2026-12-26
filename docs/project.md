# Project

A project is a folder. `--project` names it, and every operation with a project works on it.
The name can be anything; these pages use the ending `.formora`.

Lengths are metres, Z is up, the axes are right-handed, and stored angles are radians, as in [operations](operations.md).
Sizes on this page are bytes: 1 MiB is 1048576 bytes, and 1 GiB is 1073741824 bytes.

## Example

```sh
formora project init --project room.formora
formora scene create --project room.formora --id floor --kind cube --size 4,3,0.1
formora scene set-transform --project room.formora --id floor --translation 0,0,-0.05
formora undo --project room.formora                    # the floor is back at 0,0,0
formora redo --project room.formora                    # and down again
formora history list --project room.formora --limit 20
formora project info --project room.formora
```

<!-- history example -->
The answer of `history list` after these commands:

```json
{"ok": true, "operation": "history.list", "revision": 4, "changes": {},
 "result": {"undo_steps": 2, "redo_steps": 0, "steps": [
   {"revision": 2, "operation": "scene.set_transform", "changes": {"entities": {"changed": ["floor"]}}, "undone": false},
   {"revision": 1, "operation": "scene.create", "changes": {"entities": {"added": ["floor"]}}, "undone": false}]},
 "warnings": []}
```

## Operations

| Operation | Fields | Result |
|---|---|---|
| `project.init` | none | `schema_version` |
| `project.migrate` | `file`: the old scene file | `schema_version`, `from_schema_version`, and the numbers of `entities`, `materials`, `mesh_assets`, `doors` and `annotations` |
| `project.info` | none | See [below](#projectinfo) |
| `history.undo`, `history.redo` | `steps`: 1 to 1000, by default 1 | `operations`: the names of the steps in the order in which they were undone or done again; `undo_steps` and `redo_steps`: how many are left |
| `history.list` | `limit`: 1 to 1000, by default 20 | `undo_steps`, `redo_steps`, and `steps`, the newest first |

`undo` and `redo` are aliases of `history.undo` and `history.redo`.

### project.init and project.migrate

Both make the folder that `--project` names. Nothing may exist there, not even an empty folder or a broken link: `project.exists`.
The folder above it has to exist (`project.io`). The new folder appears complete or not at all.

`project.init` makes a project without entities at revision 0.
`project.migrate` reads a scene file of schema version 1, the single JSON file of `formora scene init`, and never changes it.
Everything in it is kept exactly: IDs, numbers, contexts and `revision`. The history starts empty.

Both take `--dry-run`, which makes every check and no folder. There is no revision to expect yet, so they refuse `--expect-revision`.
`changes` compares with a scene without content, and `revision` is that of the new project, also in a dry run.

### project.info

| Field | Meaning |
|---|---|
| `schema_version`, `revision` | Of `project.json` |
| `document_bytes` | The size of `project.json` |
| `assets`, `asset_bytes` | The number of files in `assets/` and their sizes together, also of assets that only the history uses |
| `history_bytes` | The sizes of the files in `history/` together |
| `undo_steps`, `redo_steps` | How many steps `history.undo` and `history.redo` can go |

Files with other names, for example those that a crash left, are not counted. It does not read assets, and it also works if one is damaged
or if the scene breaks a rule.

### Undo and redo

Each edit is one step, and so is a whole batch. An edit that changes nothing is a step too, because it raised `revision`.

Undo restores the document exactly as it was before the step, except `revision`: that only grows. A call raises it by 1, whatever its `steps`.
Redo restores the document after the step. An edit after an undo removes the steps that were undone, so there is nothing to redo.

`steps` above the number that is left changes nothing and gives `history.empty` with the path `/steps`.
Undo and redo are edits: `--dry-run`, `--expect-revision`, `changes` and `project.locked` work as for every other one.
They do not run in a [batch](operations.md#batch) (`input.unsupported`), and `project.init` and `project.migrate` do not either.
`project.info` and `history.list` in a batch describe the saved project as it was before the batch.

In `history.list`, `revision` is the revision that the step made at first, `operation` is its name (`batch.run` for a batch), and `changes` is what its answer had.
Steps that were undone stand before the others and have `undone: true`. So the step that undo takes is the first one with `false`,
and the step that redo takes is the last one with `true`.

The history keeps 1000 steps and 256 MiB, counted as the files in `history/`. The oldest go first. A step that is larger than the limit
by itself is not kept, and nothing before it can be undone then; the edit still succeeds.

## The folder

| Path | Content |
|---|---|
| `project.json` | The document. This file alone makes a folder a project. |
| `assets/<sha256>` | Large data. The name is the SHA-256 of the bytes, 64 lowercase hexadecimal digits. |
| `history/step-<sha256>.json` | One step for undo and redo, with the SHA-256 of its own bytes in the name |
| `history/index-<sha256>.json` | Which steps can be undone and done again. The name has the SHA-256 of the `project.json` that it belongs to. |
| `.lock` | An empty file that a writer locks |

For version control, commit `project.json` and `assets/`, and leave out `history/` and `.lock`. A project works without them.

`history/` belongs to the exact bytes of `project.json`. If the file was changed in another way, for example by hand or by a checkout,
the history does not apply any more, and the next edit starts a new one. The same holds if `history/` was deleted or is damaged:
the project opens, and undo gives `history.empty`. If only one step is damaged, or has more than 256 MiB, the history ends there.
`undo_steps` and `redo_steps` count the steps whose files are there with the right size. Damage inside such a file is found when the step is used.
If something else has the name `history`, for example a file, reading works and an edit gives `project.io`.

Other files in the folder are ignored. A crash can leave some with a name that ends in `.tmp`; the next edit may remove them.
A crash of `project.init` or `project.migrate` can leave a folder `.NAME.<numbers>.tmp` beside the place of the project. It can be deleted.

### project.json

It is the [scene](scene.md) with `schema_version` 2. The one difference is `mesh_assets`: each ID has the name of its asset and not the mesh.

```json
{
  "active_camera": null,
  "annotations": [],
  "doors": {},
  "entities": {},
  "materials": {},
  "mesh_assets": {
    "seat": {
      "asset": "ba111f68d1d1e064c575d973d36bd0eb6be70575cce7cef87d0cc1fc7b4b0a31"
    }
  },
  "revision": 1,
  "schema_version": 2,
  "time_seconds": 0.0
}
```

Formora writes it in one form: keys sorted by their bytes, two spaces for each level, no space at the end of a line, `\n` as line end, one at the end.
A number is the shortest text that gives the same f64 again. There are no times, no paths of this machine and no history in it.
A file in another form is read too, if it is the same JSON.

So the same operations on two new projects give the same `project.json` and the same names in `assets/`, on every platform.
Sine and cosine of a saved value come from `libm`, because the versions of the system differ in the last digit: the quaternion of `rotation_euler_degrees`.
There is one exception: `formora scene init --demo-room`, an old command that writes a scene file, uses the functions of the system.

`scene.inspect` answers with the scene in the form that stands alone: with the meshes themselves, and `schema_version` 1.

### Assets

An asset is written once and never changed. Two meshes with the same content are one file. Formora never deletes an asset, because the history
or another branch in version control can need it.

An asset is read only when an operation needs its content, and it is checked against its name each time.

| Reads | Operations |
|---|---|
| No asset | Each edit of entities, materials, doors and notes, undo and redo, `scene.inspect` with `id` and without `world`, `project.info`, `history.list` |
| One | `mesh.set_vertices`, `scene.inspect` with `mesh`, or with `world` for an entity that has a mesh asset |
| Every one that the scene or the selection uses | `scene.inspect` for the whole scene, `scene.diagnose`, `usd.export`, `render.image` |

If the content does not fit the name, or the file is absent or not a regular file, the call fails with `project.corrupt` and the path `/assets/<sha256>`.
It has this path in a batch as well, because the mistake is not in the input. Restore the file, or replace the mesh with `mesh.set_asset`,
which also repairs a damaged file with the same content.

A mesh is stored as its JSON: the fields of a [mesh asset](mesh-assets.md) with sorted keys and without spaces or a line end.
One pair of functions, `formora_core::mesh::to_bytes` and `from_bytes`, decides that. The binary encoding of #133 takes its place before the tag 0.1,
so do not depend on the content of these files.

## Reading and writing at the same time

A writer locks `.lock` from its read to its save. If another process has it, an edit fails at once with `project.locked`, and it can be repeated.
Every command releases the lock at its end, and the system does if it crashes.

Reading takes no lock and writes no file. During a save it sees the project before or after it, never a part of each.
A dry run is a read. For a long-running server with parallel reads and serialized writes, see [serve](serve.md).

A save has this order:

1. New assets and the new history are written under temporary names, synced and renamed. Their folders are synced.
2. `project.json` is written beside the old one, synced, and renamed over it. This is the moment of the change.
3. The folder of the project is synced (Windows has no such step), and history files that nobody needs any more are removed.

A loss of power leaves the old project or the new one, each with the undo history that belongs to it.
An error of the disk up to step 2 gives `project.io`, and the project is the old one. After it the edit has succeeded,
so a file that cannot be removed then is not an error; the next edit removes it.

## Limits

| What | Limit | Error |
|---|---|---|
| `project.json`, read or to be written | 64 MiB | `limit.exceeded` |
| One asset, read or to be written | 1 GiB | `limit.exceeded`, with the path `/assets/<sha256>` when read |
| The `file` of `project.migrate` | 1 GiB | `limit.exceeded` at `/file` |
| History | 1000 steps and 256 MiB | none: the oldest steps go |

A size is checked before the content is read.

## Errors

| Code | `path` | Cause |
|---|---|---|
| `project.not_found` | empty, or `/file` | Nothing is at the path, or a folder without `project.json`, or a file. For a file, `hint` names `project.migrate`. |
| `project.exists` | empty | `project.init` or `project.migrate`, and something is at the path |
| `project.corrupt` | empty, `/file`, or a place | `project.json` (or `file`) is not JSON or not a scene document. `/mesh_assets/ID/asset`: the name of the asset is not a SHA-256. `/assets/<sha256>`: the asset does not fit. |
| `project.locked` | empty | Another process is writing |
| `project.io` | empty, or `/file` | The file system refused a read or a write |
| `schema.unsupported_version` | empty, or `/file` | `schema_version` is a whole number other than 2, or other than 1 in the `file` of `project.migrate` |
| `scene.invalid` | empty, or `/file` | The scene breaks a rule |
| `history.empty` | `/steps` | There are not that many steps to undo or redo |

The version is checked before the other fields, so a project of a later version gives `schema.unsupported_version` whatever is in it.

An operation that writes files outside the project refuses an output inside the folder, by any spelling or link, also with `overwrite`:
`usd.output_is_source` from `usd.export`, and `input.invalid` from `render.image`, both with the path `/output`.

## Decisions

### In memory

`Scene` holds each mesh asset behind a handle that is cheap to copy: the shared mesh, or the name of an asset that nobody has read yet.
A copy of the scene copies handles. The same handle means the same content, so an unchanged mesh is not compared, validated, hashed or written again,
and 1000 steps of a batch do not copy it 1000 times. Getting the mesh from a handle can fail with `project.corrupt`, so it returns a `Result`.
A mesh that is changed is copied first if somebody else holds it.

The rules inside a mesh, and those between it and the rest of the scene, such as its material slots, are checked when a mesh is stored and when it is read,
not on every call.

### Cost proportional to the change

A small edit in a large scene does not pay for unchanged items:

- **Direct loading**: `project.json` is deserialized directly into `Scene` with unread `MeshHandle::stored` handles in one pass, without building a full `serde_json::Value` tree. If deserialization fails, a fallback check inspects `schema_version` so that unsupported versions still report `schema.unsupported_version` before field errors.
- **Cached input schemas**: each registered `Operation` caches its generated draft-2020-12 input schema so a 1000-step `batch.run` does not rebuild the schema on every step.
- **Incremental edits and batches**: `Command`-based edits in `formora-core` mutate the working scene in place while recording the original values of only the touched fields and keys in a rollback journal and a delta set. A `batch.run` keeps one working scene across all steps instead of cloning the full scene per step, validates only the touched items and any affected referrers or parent chains after each step, and rolls back the entire batch on any error so `revision` and all files stay unchanged. Operations that take arbitrary `&mut Scene` access still clone and validate in full as a fallback.
- **Incremental `changes`, undo patches and canonical `project.json`**: `changes` and `history::Step` patches are built from only the touched fields and keys (preserving `-0.0` vs `0.0` bits in history patches and treating absent, `null` and empty collections identically in `changes`). When the previous `project.json` is already in canonical form, the save splices only the changed byte ranges and `revision`; otherwise it falls back to formatting the full document canonically. The resulting `project.json`, `assets/`, `history/step-*.json`, `history/index-*.json` and `changes` are byte-for-byte identical to full-document serialization, and the crash-safety write order above is unchanged.

### Large data in an operation

`EditContext::add_asset(bytes)` takes data and returns its `AssetId`, which the operation puts into the document. `asset(&id)` of every context
returns the bytes, also those that an earlier step of the batch added. The files are written when the edit is saved: not after a dry run or a failed edit.
Meshes, and later images, sound and caches, use this one way.

### Patches, not snapshots

A step stores the values of the document that it changed, before and after, with their paths. A path is at most one entry of a collection, for example
one entity, so a step is found by comparing two documents and does not depend on the operation. Measured with 10000 entities and 100 mesh assets:

| | Snapshot of the document | Patch for one moved entity |
|---|---|---|
| Size | 2.4 MB as compact JSON | 541 bytes |
| Steps in 256 MiB | 114 | the limit of 1000 is reached first |
| Write and full sync on an Apple laptop | 10.5 ms | 8.5 ms |

The time is nearly all the sync, so it does not decide. The size does: with snapshots a project of this size would keep a tenth of the steps.
Meshes are no part of either one, because the document has only their names.

`project.json` does not say where in the history it is, because undo has to restore it exactly. The history says to which `project.json` it belongs.
Its files of the next revision never replace those of the present one, so that a crash and a reader during a save both find what fits.

### Operations on the project itself

| Constructor | For | Why it is its own |
|---|---|---|
| `Operation::create` | `project.init`, `project.migrate` | It returns the first scene of a project that does not exist yet. `ops.describe` shows `project` as `new` and the effect `edit`. |
| one inside the crate | `history.undo`, `history.redo` | They replace the document by an earlier one, which an edit of a scene cannot |

`project.info` and `history.list` are queries.

`formora_core::project::call` does what surrounds [a call](operations.md#how-a-call-runs) in every frontend: it opens the project or makes sure that there is none,
takes the lock for an edit, calls `Registry::call`, and saves. So no frontend has a case for `project.init` or for undo.

### Testing a crash

The tests stop a save at each single write, sync, rename and removal, and at half of each write. The code for that is compiled only into the tests of
`formora-core` (`cfg(test)`). The binary has no flag, variable or feature for it.
