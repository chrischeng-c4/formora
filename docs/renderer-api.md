# Rust host API

A Rust program can draw Formora scenes itself. It owns the window, the event loop and the
scene. It needs no session, and it does not have to change `Scene.revision`.

The agent form of the same geometry code is [`scene diagnose`](scene-diagnose.md).

## Features

| Path | Feature | Content |
|---|---|---|
| `formora::geometry` | none | Preview vertices, camera, picking, `GeometryCache` |
| `formora::scene_store` | none | `SceneStore` |
| `formora::headless` | none | CPU diagnostics |
| `formora::preview::Renderer` | `preview` | GPU drawing and PNG capture |

`formora::preview::math` is another name for `formora::geometry`.
A host that passes a window must use the same `winit` version as Formora (0.30).

## Units and axes

Lengths are metres in a right-handed space with Z up. `Camera::view_projection` maps to
clip space with depth from 0 to 1. Sizes of a renderer are physical pixels.
A vertex is 48 bytes: position, normal, linear RGBA color and `[roughness, metallic]`, all `f32`.
Without an active camera the eye is at `[8, -10, 7]`, looks at `[0, 0, 1]`, and has a
vertical field of view of 60 degrees.

## Renderer

| Method | Behavior |
|---|---|
| `Renderer::new(window, width, height)` | `None` renders offscreen. Fails for a size of 0, for a side above the GPU limit (8192) and without an adapter. Uses the unified core shader and centralized pipeline creation. |
| `resize(width, height)` | Fails for the same sizes and keeps the old size. |
| `draw(&scene)` | Needs a window. A lost or busy surface skips the frame without an error. |
| `capture(&scene, path)` | Draws offscreen and writes a PNG. An invalid scene leaves the file as it was. |

## Prepared snapshots and layers

A host with much static geometry prepares it once. `prepare`, `prepare_store`, `draw` and
`capture` start from the data of the call before, so a repeated scene is not built or uploaded
again. The renderer keeps that data until the next call replaces it, also when the host drops
the snapshot. When any vertex changes, the whole vertex stream is uploaded again.

| Method | Behavior |
|---|---|
| `prepare(&scene)` | Validates the whole scene and returns an immutable `PreparedScene`. Reuses the unchanged data of the call before. |
| `prepare_from(&previous, &scene)` | The same, and reuses the unchanged data of `previous`. Other calls of `prepare` cannot evict that data. |
| `prepare_store(&store)`, `prepare_store_from(&previous, &store)` | The same for a `SceneStore`. |
| `prepare_lighting(&scene)` | Validates only the lights and their ancestors. Broken mesh data does not matter. |
| `draw_layers(&layers, &camera, &lighting)` | Draws the snapshots to the window. |
| `capture_layers(&layers, &camera, &lighting, path)` | Draws the snapshots offscreen and writes a PNG. |

- Each layer is a complete valid scene: it holds the parents and materials that it uses.
  Equal material IDs in two layers do not affect each other.
- Meshes are drawn in entity ID order across all layers, so the picture is the same as for
  one scene with all entities. Annotations follow all meshes, in layer order.
- Lights inside a layer are not used. Only `lighting` counts.
- An empty layer list draws the background.
- A snapshot never changes. Prepare a layer again after its geometry, materials, parents or
  annotations changed.
- `prepare_from` and the cache compare the content of the data. They do not use the revision.

`PreparedScene::vertex_count` counts the vertices, `vertex_buffer_count` the GPU buffers.

## Vertex buffers

A vertex stream that is larger than one device buffer is split between triangles. No vertex
is dropped. `set_vertex_buffer_chunk_limit(Some(bytes))` sets a smaller buffer size for
debugging; `None` restores the device limit, which `vertex_buffer_chunk_limit` returns.
A value below 144 bytes (one triangle) or above the device limit is an error and keeps the old value.
Snapshots that exist keep their buffers; the next preparation uses the new size.

## Geometry cache

`geometry::GeometryCache::vertices(&scene)` returns the same bytes as
`geometry::vertices(&scene)` and the same errors, and rebuilds only what changed.
While the content is the same, it returns the same `Arc`. A failed call changes nothing.
Mesh assets with a `recipe` or `vertex_weights` are validated on every call.
`vertices_store(&store)` does not compare the mesh data: it uses the stamps of the store.
A clone of a cache is an independent branch.

## SceneStore

`SceneStore` owns a valid scene and gives only read access to it (`scene()`).

- `new(scene)` and `replace_all(scene)` validate everything. A failed `replace_all` keeps the old scene.
- `apply(SceneUpdate)` changes the scene in one atomic step. `Some(value)` inserts or replaces,
  `None` removes. `transforms` apply after the entity changes. The result is `false` for an empty update.
- A failed update restores every value and stamp, and returns the same error as
  `Scene::validate` of the result. It does not copy the unchanged meshes.
- Removing an unknown ID is an error, and so is a transform for a missing entity.
- Removing an entity also removes its `object_context.states` entry.
- The revision is ordinary data. `apply` does not increase it.

`entity_stamp`, `mesh_stamp`, `material_stamp`, `settings_stamp` and `stamp` return a
`ValueStamp`. A stamp changes when its value is submitted, even if the value is equal.
`settings_stamp` covers every field that is not a map of entities, meshes or materials.
`stamp` changes with every accepted update. Stamps of two stores are never equal.
A host that splits a store into layers must also follow parents and shared materials:
a new parent transform does not change the stamp of the child.

`geometry::world_transforms_store(&store)` returns the same matrices as
`geometry::world_transforms(store.scene())` without reading the mesh data.

## Faces with corner normals

A triangle whose flat cross product is zero in `f64` is still drawn when all three corner
normals are valid after the transform. Such a face can have a visible area in `f32` or through
the camera. Without three valid normals it is left out.

## Errors

All calls return `SceneError`. The message names the problem:

| Message starts with | Cause |
|---|---|
| `no GPU adapter` | `new` found no adapter |
| `render size must be nonzero` | A side of 0 |
| `render size exceeds the GPU limit` | A side above the limit |
| `renderer has no window` | `draw` or `draw_layers` on an offscreen renderer |
| `prepared scene belongs to another renderer` | A snapshot of another renderer |
| `prepared lighting belongs to another renderer` | Lighting of another renderer |
| `duplicate prepared mesh entity` | One mesh entity ID in two layers |
| `camera exceeds preview range` | A camera that `f32` cannot hold |
| `geometry exceeds preview range` | A vertex that `f32` cannot hold |
| `light exceeds preview range` | A light that `f32` cannot hold |
| `vertex buffer` | An invalid chunk limit |

`draw_layers` checks the camera, the lighting and the layers before the window.

## Example

The host needs `formora` with the `preview` feature and `pollster`.

```rust
use formora::preview::Renderer;
use formora::{geometry, scene::room_demo, scene_store::{SceneStore, SceneUpdate}};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut store = SceneStore::new(room_demo()?)?;
    let renderer = pollster::block_on(Renderer::new(None, 640, 400))?;
    let first = renderer.prepare_store(&store)?;

    let mut floor = store.scene().entities["floor"].transform.clone();
    floor.translation[2] = -0.2;
    store.apply(SceneUpdate {
        transforms: [("floor".to_owned(), floor)].into(),
        ..Default::default()
    })?;

    let next = renderer.prepare_store_from(&first, &store)?;
    let camera = geometry::camera(store.scene(), 640, 400)?;
    let lighting = renderer.prepare_lighting(store.scene())?;
    renderer.capture_layers(&[&next], &camera, &lighting, "room.png".as_ref())?;
    Ok(())
}
```

## Limits

The preview is a basic renderer: no textures, shadows or animation. There is no performance
guarantee. Drawing to a host window is not covered by automated tests, because tests do not
open windows.
