# Evaluated scene

The evaluated scene is what the renderer, the exporters and measurements read: the authored [scene](scene.md) with
[instances](scene.md#collections-and-instances) expanded and every evaluator applied.
It is made in memory and never saved, so it does not change `project.json`.
Lengths are metres, Z is up, the axes are right-handed, matrices act on column vectors and are written as four rows.

The Rust types are in `formora_core::evaluated`. `Registry::evaluate` makes one from a scene, at its `time_seconds`.
A scene that breaks a rule of the format gives `scene.invalid`.
`render.image`, `usd.export`, the geometry of `scene.diagnose` and the bounds of `scene.query` read it, with every
registered evaluator applied.

## Content

| Field | Content |
|---|---|
| `elements` | Each authored entity under its ID, and each copy of an instance under `INSTANCE/ENTITY` |
| `meshes` | Each mesh asset of the scene under its ID. Copies and, without an evaluator, the document share the data. |
| `materials`, `active_camera`, `annotations` | As authored |
| `volumes`, `particles`, `strokes` | Empty until an evaluator fills them |

An element:

| Field | Content |
|---|---|
| `entity` | The authored entity that it shows |
| `name` | Its name |
| `parent` | The ID of an element: the authored parent, or the instance for a copy. `null` for a root. |
| `local` | Placement below `parent`. For a copy: the world matrix of the member. |
| `world` | World placement |
| `previous_world` | World placement at the time before, or `null` |
| `visible` | [Whether it is drawn](scene.md#visibility) |
| `content` | As the content of an entity. A mesh asset ID is a key of `meshes`. |

A volume can also hold its placement, and a mesh, a set of particles and a stroke their positions, at the time before.
A renderer uses them for motion vectors.
Without an evaluator there is no time before.

## Evaluators

A crate adds behavior with `Registry::add_evaluator`. An evaluator has a stage, a name and a function that changes the
evaluated scene. It gets the authored scene to read.

The order is the stage and then the bytes of the name, never the order of registration:

1. `modifier`
2. `shape_key`
3. `skinning`
4. `simulation_cache`
5. `streaming`

Two evaluators with the same stage and name are an error at registration. The error of an evaluator fails the call.
The same scene and the same evaluators give the same bytes.

## Limits

Instances make at most 100000 elements together (copies, not authored entities), and nest at most 32 deep.
The copies are counted before any of them is made, so a scene that describes billions of them fails at once with `limit.exceeded`,
also if the number does not fit 64 bits.
Edits do not expand instances and stay possible, so that the scene can be repaired.

`render.image`, `usd.export` and a `scene.query` that needs bounds give `limit.exceeded`.
`scene.diagnose` with `geometry` reports it as `diagnose.geometry_limit`.

Drawing (`render.image` and `scene.diagnose` with `geometry`) also limits the total to 4000000 triangles across all visible
elements and annotations, counted before any vertex is made. More gives `limit.exceeded` in `render.image` and
`diagnose.geometry_limit` in `scene.diagnose`.

## Example

The instance `copy` of the [scene example](scene.md#example) gives these elements (matrices left out):

```json
{"elements": {
  "chair": {"entity": "chair", "parent": null, "visible": true},
  "copy": {"entity": "copy", "parent": null, "visible": true},
  "copy/chair": {"entity": "chair", "parent": "copy", "visible": true}}}
```
