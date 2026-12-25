# 場景核心

本模組屬於 [0.1 的場景核心工作](https://github.com/chrischeng-c4/formora/issues/16)。
它不包含渲染或視窗。
MCP 與命令列使用[共用操作介面](agent-interface.md)。
它的資料測試不能代替 macOS 畫面與試玩驗收。

## 資料

`Scene` 是製作與執行共用的場景資料。
單一場景檔的格式版本是 1。[專案資料夾](project.md)的 `project.json` 是版本 2：網格改存成 asset，其他欄位相同。
物件、材質和門使用固定 ID。
ID 可使用英文字母、數字、底線和連字號，最長 128 個位元組。
顯示名稱和註記可使用中文。

座標使用公尺。Z 軸向上。座標系是右手座標系。
旋轉通常使用四元數，也就是用四個數字表示方向。
四個數字依序是 X、Y、Z、W，且平方和須接近 1。
預設旋轉是 `[0, 0, 0, 1]`。
旋轉也可使用角度，見下方的 [Transforms](#transforms)。
鏡頭沿本地的負 Z 軸觀看，本地 Y 軸向上。

物件可以是空物件、幾何、鏡頭或燈光。
幾何目前支援方塊、平面與[共用網格](mesh-assets.md)。
物件可指定父物件。父物件必須存在，且不能形成循環。
子物件的變換相對於父物件。
一個物件最多有 1024 層父物件。

材質包含底色、粗糙度及金屬度。
這些資料目前沒有渲染驗收。
門以旋轉控制一個物件。門板可以是鉸鏈物件的子物件。
房間範例使用此方式讓門繞邊緣打開。

## 操作與復原

`Editor::apply` 接收一批指令。
每個指令依序執行，執行後的場景都必須有效。
整批成功時，版本號只增加一次。
任一指令失敗時，場景和復原紀錄都不變。

呼叫者可提供預期版本號。
版本號不同時，操作會失敗，避免 agent 覆寫較新的修改。
`Editor::undo` 復原上一批成功操作。
復原後的版本號仍會增加。
`Editor` 的復原紀錄只留在目前程序中，不會隨場景檔儲存。專案資料夾會保存復原與重做，見 [Undo and redo](project.md#undo-and-redo)。

目前指令包含建立物件、設定變換、刪除物件、設定材質、
設定鏡頭、建立門、修改開門時間、觸發門、推進時間和新增註記。
刪除仍被引用的物件會失敗。
系統不會默默刪除子物件、門或註記。

## 門的播放

門的進度介於 0 與 1。
0 表示關閉，1 表示打開。
`TriggerDoor` 指定打開或關閉的目標。
`Advance` 依秒數推進進度。
開門時間是從進度 0 到 1 所需的秒數。
中途反轉方向時，會從目前進度繼續。

旋轉採最短方向的正規化線性插值。
這表示中途角速度不一定固定。
修改開門時間時，目前位置不會突然改變。
目前沒有碰撞、門鎖或音效模擬。

## 儲存

`Scene::save` 先驗證場景，再寫入同目錄的暫存檔。
檔案同步完成後，再替換目標檔案。
`Scene::load` 拒絕未知欄位、錯誤格式版本、重複 ID 及無效引用。
數字必須是有限值。
JSON 讀取使用精確的浮點數往返模式，避免重開時改變數值。

共用操作介面使用 `Session` 取得跨程序寫入鎖。
直接使用 `Scene::save` 的程式仍須自行遵守寫入鎖規則。

## 檢查

```sh
cargo test --locked --test scene
```

資料流程測試涵蓋房間、門、減慢速度、儲存重開、錯誤回復、
版本衝突、父子循環、重複 ID、無效數字及註記。
目前尚未完成 0.1 的畫面與實機驗收。

## Shared mesh assets

Schema 1 can also store an optional `mesh_assets` map. Existing files without it still load.
Mesh entities can use `{"kind":"asset","id":"asset_id"}` geometry.
See [the mesh asset contract](mesh-assets.md) for stable IDs, face-corner data, shared edits
and material bindings, and [polygon assets](polygon-assets.md) for polygons and edges.

## Structure operations

These rules belong to the operations `scene.*` and `collection.*`. [Operations](operations.md) says how to call one,
and [the reference](reference/operations.md) lists every field.
Lengths are metres, Z is up, the axes are right-handed, a quaternion is x, y, z, w, and a field with degrees ends in `_degrees`.

An ID is the only way to refer to something. It is 1 to 128 of `A-Z a-z 0-9 _ -`. Names can repeat.
Entities, collections, meshes, materials and doors each have their own IDs, so a collection and an entity can share one.

### Collections and instances

A collection is a set of entities. It is stored in `collections`:

```json
{"collections": {"chairs": {"entities": ["chair", "cushion"], "visible": true}}}
```

`entities` is written sorted by bytes, and `visible` is always written. `collections` is left out while there is no collection,
so a project without one has the same bytes as before. `schema_version` does not change.
An entity can be in any number of collections. A collection does not contain collections.
A collection in a file has both fields and no other; a repeated member is `project.corrupt`.
A scene file of version 1 can have collections and instances too, and `project.migrate` keeps them.
The old command `delete_entity` also takes the entity out of its collections.

A collection instance is an entity with the content `{"kind": "instance", "collection": "chairs"}`.
It shows a copy of each member of the collection:

- world matrix of a copy = world matrix of the instance x world matrix of the member.
  So the origin of the world is the origin of the collection.
- Only members are copied. A child of a member appears only if it is a member too. A member keeps the placement
  that its parents give it, also parents that are not members.
- A member that is itself an instance expands again. The copy of the member `cushion` of the instance `copy` has the ID
  `copy/cushion`, and one level deeper `house/copy/cushion`. `/` is not allowed in an ID, so no authored entity can have such an ID.

A collection must not contain an instance of itself, directly or through other instances: `scene.instance_cycle`.
Instances nest at most 32 deep: an instance of a collection without instances has depth 1. Deeper gives `limit.exceeded`.
The number of copies is limited when the scene is [evaluated](evaluated-scene.md#limits), not when it is edited.

### Visibility

`visible: false` hides authored entities. An entity is hidden if any collection that holds it is hidden.
It is not passed on to children.
An instance shows every member of its collection, whatever the flag of any collection says. So a hidden collection can hold
the originals of visible copies. The copies are hidden only if the instance itself is hidden, or an instance above it.

A hidden entity is not drawn by `render.image`, is not part of the geometry of `scene.diagnose`, and is
[invisible in USD](usd-export.md#instances-and-visibility). `scene.query` still returns it.

### Operations

| Operation | Fields (default) | Result |
|---|---|---|
| `scene.create` | `kind` can also be `instance`, with `collection` | `id` |
| `scene.set_transform` | `relative` (`false`) | `id` |
| `scene.rename` | `of` (`entities`); `id`; `new_id` and `name`, at least one (`name` is only for `entities`) | `id`, the new one |
| `scene.rename_many` | `of` (`entities`); `where`; `field` (`name` or `id`); `find` + `replace`, `prefix`, `suffix`, `number` (at least one) | `items` (`id`, `old`, `new`), `count` |
| `scene.reparent` | `id`; `parent` (none: the entity becomes a root); `keep_world` (`true`) | `id` |
| `scene.duplicate` | `id`; `new_id`, required; `linked` (`false`); `offset` (0, 0, 0 metres) | `id`; `entities`: each copied ID with the ID of its copy |
| `scene.delete` | `id`; `recursive` (`false`) | `id` |
| `collection.create` | `id`; `visible` (`true`) | `id` |
| `collection.link` | `id`; `add` and `remove`, lists of entity IDs with at least one ID between them | `id` |
| `collection.set_visible` | `id`; `visible` | `id` |
| `collection.delete` | `id`. Its members stay. | `id` |
| `scene.query` | [below](#scenequery) | |

`entity.not_found` of a `scene.*`, `collection.*`, `door.*` or `annotation.*` operation has a `hint` with the closest entity IDs,
if one is close.
An operation with several IDs changes all or nothing and names the bad one by its place, for example `/add/1`.
In `collection.link`, linking a member again or removing an entity that is no member changes nothing,
and an ID in both `add` and `remove` gives `input.invalid` at its place in `remove`.

#### Relative transforms

With `relative: true`, `scene.set_transform` changes the stored values in place of replacing them:
`translation` is added, the rotation is applied after the present one about the axes of the parent, and each factor of `scale`
is multiplied. The delta translation and delta scale stay. A given rotation takes in the delta rotation:
the stored quaternion is given x delta x stored, and the delta rotation is then none.
`transform` together with `relative` gives `input.invalid` at `/transform`.

#### Rename

`scene.rename` renames one item of `of` (`entities` by default, `meshes`, `materials`, or `collections`).

- For `entities`, `new_id` moves every reference: `parent` of children, members of collections, the entity of doors and annotations,
  `active_camera`, and `object_context.states`. `authoring_context` is opaque and stays.
  An entry of `object_context.states` that was left over under `new_id` is removed, so that it cannot move the entity.
  Without `new_id` and `name`: `input.invalid`.
- For `meshes`, `new_id` moves the mesh asset entry and updates every mesh entity that uses it.
- For `materials`, `new_id` moves the material entry and updates every entity `material` and every mesh asset's `material_slots`.
- For `collections`, `new_id` moves the collection entry and updates every `instance` entity that shows it.
- `meshes`, `materials`, and `collections` have no separate display `name`: passing `name` gives `input.invalid` at `/name`, and omitting `new_id` gives `input.invalid` at `/new_id`.

A `new_id` that another item of the same kind already has gives `entity.exists`, `mesh.exists`, `material.exists`, or `collection.exists` at `/new_id`. The own ID changes nothing.

#### Batch rename (`scene.rename_many`)

`scene.rename_many` renames `field` (`name` or `id`) on all items of `of` (`entities` by default, `meshes`, `materials`, or `collections`) that match `where`.
`where` follows the same rules as [`scene.query`](#scenequery), including rejecting filters inapplicable to `of` with `input.invalid`.
For `meshes`, `materials`, and `collections`, only `field: "id"` is permitted; `field: "name"` gives `input.invalid` at `/field`.

At least one transform must be given, applied in this order to each matched item (ordered by the bytes of its original ID):

1. `find` and `replace`: case-sensitive literal substring replacement of every occurrence. Regular expressions are not supported. `find` must be non-empty and given together with `replace`.
2. `prefix`: text prepended to the value.
3. `suffix`: text appended to the value.
4. `number`: appends `{separator}{N}` where `N` starts at `start` (default `1`), increments by `1` per matched item in sorted original-ID order, and is zero-padded to at least `digits` width (default `1`, 1 to 20). `separator` defaults to empty text.

At most 1000 matched items can be renamed in one call; matching more fails with `limit.exceeded` at `/where`.

When `field` is `id`, all renames in the batch happen simultaneously and order-independently (for example `a -> b` and `b -> c`, or `a -> b` and `b -> a` both succeed cleanly), updating every reference in the scene in the same step.
If any computed ID is invalid (`input.invalid`), duplicates an existing non-renamed ID, or collides with another target ID in the batch (`entity.exists`, `mesh.exists`, `material.exists`, or `collection.exists`), the entire batch fails atomically without changing the project and names the offending ID.

The result is `{"items": [{"id": ..., "old": ..., "new": ...}, ...], "count": N}`, listing every changed item in sorted original-ID order.
The whole batch is one revision and one undo step. `--dry-run` returns the same `result` and `changes` without modifying the project on disk.

#### Reparent

`parent` that is the entity or a descendant of it gives `scene.parent_cycle`. The present parent changes nothing,
not even the stored form of the transform.

With `keep_world: true` the world matrix stays. The new local placement is stored as `translation`, a quaternion and `scale`;
`delta` and other rotation channels are folded into them, and `precision` stays. A zero or negative scale is permitted.

A translation, rotation and scale cannot express shear, and a parent with a scale of 0 cannot be undone.
The call then fails with `scene.unrepresentable_transform` at `/parent`, also without a new parent, and changes nothing.
The test compares the new world matrix with the old one, in two parts:

- each element of the 3 x 3 part may differ by 1e-9 times the largest of 1 and the absolute values of that part;
- each element of the translation may differ by 1e-9 m times the largest of 1 and the absolute values of the translation.

So a large distance from the origin does not permit more shear.

With `keep_world: false` the stored transform stays, so the entity moves.
Both forms remove the `parent_inverse` of the entity, which belongs to the old parent. Its other object state stays.

A door sets the rotation of its entity. If `keep_world` would need another rotation, the call gives `scene.in_use` and names the door.

#### Duplicate

The entity and all its descendants are copied. The copy of the root gets `new_id`, and the copy of each descendant gets
`NEWID_OLDID`, for example `chair2_leg`. The root copy has the same parent, and `offset` is added to its translation.
The copies are members of the same collections. Doors, annotations and the active camera are not copied.
The object state of each entity, with `parent_inverse`, is copied, and replaces any entry that was left over under the new ID.
A copy of an instance shows the same collection: collections are not copied, also with `linked: false`.

With `linked: true` the copies use the same meshes and materials.
With `linked: false` each mesh asset and material that the copies use is copied once, as `NEWID_ID`, and the copied
meshes use the copied materials in their slots. Assets are stored by content, so an unchanged mesh needs no new file.

A new ID that is taken gives `entity.exists`, or `input.invalid` for a mesh or material, and one that is longer than 128
gives `input.invalid`, both at `/new_id`.

#### Delete

`scene.delete` of an entity with children and `recursive: false` gives `scene.has_children`; `details.children` lists them by ID.
This is checked first. With `recursive: true` the whole subtree goes.

A door, an annotation and the active camera block the deletion of the entity that they refer to, also inside a subtree:
`scene.in_use`, with `details.referenced_by`. Membership in a collection does not block; the entity leaves its collections.
`collection.delete` of a collection that has an instance gives `scene.in_use` too.

#### References

`details.referenced_by`, the field `referenced_by` of a query and the filter of that name write a referrer as:

| Referrer | Refers to |
|---|---|
| `entity/ID` | its parent, the mesh asset it uses, its own material, or the collection that it instances |
| `mesh/ID` | the materials in its `material_slots` |
| `collection/ID` | its members |
| `door/ID` | its entity |
| `annotation/N` | its entity; `N` is the position in `annotations` |
| `active_camera` | the camera |

The list is sorted by bytes.

#### Errors

| Code | `path` | Cause |
|---|---|---|
| `entity.not_found` | the field | No entity has this ID |
| `entity.exists` | `/id` or `/new_id` | The ID is taken |
| `collection.not_found` | `/id`, `/collection`, `/where/collection` or `/where/instance_of` | No collection has this ID |
| `collection.exists` | `/id` or `/new_id` | The ID is taken |
| `door.not_found` | `/where/referenced_by` | No door has this ID |
| `material.not_found` | `/id`, `/material` or `/where/material` | No material has this ID |
| `material.exists` | `/new_id` | The ID is taken |
| `mesh.not_found` | `/id`, `/mesh` or `/where/mesh` | No mesh asset has this ID |
| `mesh.exists` | `/new_id` | The ID is taken |
| `input.invalid` | the field, or empty | A value is wrong: see the operations above |
| `revision.conflict` | `/cursor` | The cursor is of another revision |
| `scene.parent_cycle` | `/parent` | The new parent is the entity or below it |
| `scene.instance_cycle` | `/add/N` | The collection would contain itself |
| `limit.exceeded` | `/add/N` or `/collection` | An instance would nest more than 32 deep |
| `scene.has_children` | `/id` | Children, and `recursive` is `false` |
| `scene.in_use` | `/id`, or `/parent` from `scene.reparent` | Something refers to it, or a door sets its rotation |
| `scene.unrepresentable_transform` | `/parent` | The world placement cannot be kept |

A project that already breaks one of these rules, for example after an edit by hand, gives `scene.invalid`.

### scene.query

A query returns selected fields of the authored items of `of` that pass every filter.

| Field | Default | Meaning |
|---|---|---|
| `of` | `entities` | What to query: `entities`, `meshes`, `materials` or `collections` |
| `where` | no filter | An object with the filters below |
| `fields` | per `of` (see below) | What each item has. `id` is always there. |
| `limit` | 100 | The most items, 1 to 1000 |
| `cursor` | none | `next_cursor` of the page before |

| Filter | Applies to | Keeps an item |
|---|---|---|
| `name` | all | whose whole `name` (for `entities`) or `id` (for `meshes`, `materials`, `collections`) matches. `*` is any text, also none, `?` is one character. Case counts. At most 256 characters. |
| `kind` | `entities` | `empty`, `mesh` (also cubes and planes), `camera`, `light` or `instance` |
| `collection` | `entities` | that is a member of this collection |
| `parent` | `entities` | that is a direct child of this entity, or a root if `null` |
| `material` | `entities`, `meshes` | an entity that has this material (or has none of its own and has it in a slot of its mesh), or a mesh that has this material in a slot |
| `mesh` | `entities` | that uses this mesh asset |
| `instance_of` | `entities` | that is a collection instance showing this collection (not a member of it) |
| `bounds` | `entities` | whose world bounds intersect the box `{"min": [x,y,z], "max": [x,y,z]}` in metres. Touching counts. |
| `referenced_by` | all | that this [referrer](#references) refers to |

Characters are Unicode code points, so `?` matches one Chinese character. The time of a match grows with the length of
the name times the length of the pattern at most.

Default `fields` by `of`:
- `entities`: `id`, `name`, `kind`, `parent`
- `meshes`: `id`, `referenced_by`
- `materials`: `id`, `referenced_by`
- `collections`: `id`, `visible`, `referenced_by`

| Item field | Applies to | Value |
|---|---|---|
| `id` | all | Text |
| `name` | `entities` | Text |
| `kind` | `entities` | As the filter |
| `parent` | `entities` | An entity ID or `null` |
| `collections` | `entities` | The IDs of its collections |
| `referenced_by` | all | Its referrers, sorted by bytes |
| `material` | `entities`, `materials` | `{"id", "base_color", "roughness", "metallic"}` of an entity's own material (or `null`), or of the material itself |
| `transform` | `entities` | The stored transform |
| `world_matrix` | `entities` | Four rows; metres |
| `world_bounds` | `entities` | `{"min", "max"}` of the vertices of its geometry in world space, of all copies for an instance, or `null` without geometry |
| `visible` | `collections` | Whether the collection is visible |
| `entities` | `collections` | The sorted IDs of its member entities |

A filter or item field that does not apply to the chosen `of` fails with `input.invalid` and names the field path (`/where/<filter>` or `/fields/N`).

The result is `{"items": [...], "total": N, "next_cursor": TEXT or null}`. `total` counts all matches.
Items are sorted by the bytes of their IDs, so `Z` comes before `a`, on every platform.

A cursor belongs to one revision. After an edit it gives `revision.conflict` at `/cursor`: start again without it.
A text that is not a cursor gives `input.invalid` at `/cursor`.

`world_bounds` and the filter `bounds` read the [evaluated scene](evaluated-scene.md), so they can give `limit.exceeded`.
Meshes are read only for them, for the filter `material`, and when querying `materials` with `referenced_by`.
An unknown filter gives `input.unknown_field` and an unknown item field `input.invalid`; the error names the known ones.
A filter that names a missing entity, collection, material, mesh or door gives its `not_found` code. A referrer in another form
than [these](#references), an annotation that does not exist and `min` above `max` give `input.invalid`.

### Example

Two chairs from one original:

```sh
formora project init --project room.formora
formora scene create --project room.formora --id chair --kind cube --size 0.5,0.5,0.9
formora collection create --project room.formora --id chairs
formora collection link --project room.formora --id chairs --add chair
formora scene create --project room.formora --id copy --kind instance --collection chairs --translation 2,0,0
formora scene query --project room.formora --where '{"kind":"instance"}' --fields id,world_bounds
```

```json
{"ok": true, "operation": "scene.query", "revision": 4, "changes": {},
 "result": {"items": [{"id": "copy", "world_bounds": {"min": [1.75, -0.25, -0.45], "max": [2.25, 0.25, 0.45]}}],
   "total": 1, "next_cursor": null},
 "warnings": []}
```

## Transforms

`crates/formora-core/src/transforms.rs` is the only implementation of entity placement. The runtime, the preview,
picking and `scene_inspect` with `world` use it. It calculates in double precision.

The `rotation` of a transform has one of these forms. A saved scene keeps the form.

| Form | Meaning |
| --- | --- |
| `[x, y, z, w]` | Unit quaternion. |
| `{"kind":"euler","angles":[x,y,z],"order":"xyz"}` | Radians about X, Y and Z. The first letter of `order` names the axis that turns first. All six orders are valid. The default is `xyz`. The axes do not turn with the object. |
| `{"kind":"axis_angle","axis":[x,y,z],"radians":r}` | Turn about an axis. The axis can have any length except zero. |
| `{"kind":"channels","channels":{...}}` | All stored channels: `mode`, `euler`, `quaternion_wxyz` and `axis_angle` (angle first). Only the channel that `mode` names has an effect. If it is all zero, there is no rotation. |

`delta` is optional. It is a second set of channels with `translation`, `euler`,
`quaternion_wxyz` and `scale`. Translations add and scales multiply. The delta rotation turns
the result of the normal rotation. It uses the same mode: `euler` with the same order, or
`quaternion_wxyz`. An axis-angle rotation has no delta rotation.

`precision` is optional, `f32` or `f64`. Formora keeps it, but it does not change the calculation.

A point goes through scale, rotation and translation, then through each parent up to the root.
A door replaces the rotation of its entity with a quaternion.

## Preserved context

`authoring_context` and `object_context` hold editor state from other programs.
Formora keeps them as they are. One value has an effect:
`object_context.states.<entity>.parent_inverse` is a matrix of four rows between the parent and
the child: world = parent × parent_inverse × local. Without a parent it has no effect.
Deleting an entity also deletes its entry in `states`.

## Headless Rust runtime

Use `formora` as a Rust library with `default-features = false`. The runtime
requires neither a graphics device nor a window. Load a validated scene, then
prepare it once. Reuse the snapshot for drawing and repeated spatial queries.

```rust
use formora::runtime::PreparedScene;
use std::path::Path;

let runtime = PreparedScene::load(Path::new("scene.json"))?;
for (entity_id, mesh) in runtime.meshes() {
    // Mesh positions and normals are already in world space.
    for triangle in &mesh.triangles {
        let _ = (entity_id, triangle.positions, triangle.material.base_color);
    }
}
let hit = runtime.raycast([0.0, 0.0, 3.0], [0.0, 0.0, -1.0], 4.0)?;
```

Every mesh retains its entity ID. Shared assets produce separate instances with
all parent transformations applied. Primitive cubes and planes use the same
triangles as the preview. Degenerate triangles have no surface and are skipped.
Each triangle contains world positions, unit normals, named corner UV layers
when supplied, corner colors when supplied, and the resolved material. Entity material overrides asset
material slots. `uvs` gives the first named layer in lexical order.
`transforms()` contains the world matrices of all scene entities in column-major
order. Do not apply these matrices again to the already transformed triangles.

`raycast` returns the closest double-sided surface hit with the entity ID,
world position and distance in metres. The direction must be finite and nonzero.
It is normalized internally. The maximum distance may be positive infinity.
`segment_hit` performs the same query on a finite nonzero segment. Both include
the range endpoints. The nearest geometry can block a farther object, even
when it is a different entity. Ties use stable entity order. The prepared mesh
bounds only reject meshes before exact triangle tests.

The snapshot is read-only and takes no editing lock. Loading a newly saved
scene creates a new snapshot. The old snapshot is unaffected, so replace it as
one unit after successful validation. Invalid input returns a scene error.

For large static sets of world triangles, use `runtime::Occluders` to prepare
an accelerated segment occlusion query. This uses a balanced bounding volume
hierarchy, which organizes triangles into spatial groups so each query can
skip unrelated geometry. Build it once and reuse it for repeated queries.

```rust
use formora::runtime::Occluders;

let wall = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
let blockers = Occluders::from_triangles([wall])?;
assert!(blockers.blocks([0.0, 0.0, 1.0], [0.0, 0.0, -1.0]));
```

The input uses `f32` world coordinates in metres. The tree computes exact
triangle tests in double precision. It rejects non-finite triangles and skips
zero-area triangles. A hit must be farther than one millimetre from both
endpoints to count as a blocker. This avoids a surface blocking a query that
starts or ends on that surface. Empty trees and invalid or too-short segments
return false. Both triangle sides can block the segment.

### Runtime poses, surface parameters and planar movement

The following modules accept `f32` arrays and require no scene snapshot or
rendering feature. All positions and distances use world metres.

- `runtime::motion` defines `LocalPose` and `Rig`. Local rotations use
  quaternions in x, y, z, w order. `LocalPose::try_interpolate` validates both
  poses and the unit-range blend factor before choosing the shortest rotation
  arc. `interpolate` expects validated inputs. Parent indices can appear in
  any order. `Rig::new` checks the hierarchy and finite, invertible affine
  inverse bind matrices. `skin` returns a fresh palette in joint input order
  with each column-major matrix equal to world pose times inverse bind.
  Characters can share one rig and supply independent local poses.
- `runtime::surface` validates linear RGB, roughness, metallic and wetness in
  the range 0 to 1. Apply `Surface::weathered` to the dry surface at the
  current wetness. The finish controls darkening and roughness reduction.
  `tangent_basis` returns one tangent per triangle corner. Its fourth
  component is the orientation sign for `cross(normal, tangent) * sign`.
  It rejects degenerate position, UV or normal data. Mirrored UVs retain the
  reversed orientation. These parameters are inputs to a renderer.
- `runtime::planar` defines `Barrier` and `Hinge` in the horizontal x/along
  plane. Barrier angles increase counterclockwise in radians. Half extents
  define an oriented rectangle, and height extends from zero. Door leaf
  thickness gives full width. `panel` maps the current openness to its
  collision barrier. The caller controls door motion and time.

`free` tests a disc. `clear` tests a swept disc (or a direct sight segment
when the radius is zero). Touching counts as blocked, including endpoints.
Barriers below the sample height do not block. `slide` sweeps a displacement
and follows contact tangents. It requires a free start and resolves up to eight
contacts per call. `clip` stops just before the first contact on a segment.
Invalid inputs block movement and keep the start position.

`path` returns waypoints after the start, with the goal as the last point.
Identical free endpoints produce an empty route. It checks visibility between
clearance points with a spatial bounds tree. A two-sided search reduces work
when a component is disconnected. A closed obstacle loop can rule out routes
across it. If the first graph fails and no separating loop is found, the
search adds points near rounded corners. Every returned segment must clear
its swept disc. The graph samples possible routes, so a sufficiently narrow
or complex gap can require more candidate points. It does not guarantee a
shortest route. Rebuild the route after moving barriers such as doors. Callers
can retain a valid route between updates and retry failed paths when geometry
changes.

For repeated queries, keep a `planar::RouteCache` and call its `path` method
with the current barriers and endpoints. It preserves the route search and
checks new segments as needed. The cache retains directed visibility results
between the goal and clearance points. It reuses a table only when the ordered
points and all barrier, radius and height bits match. It checks segments to and
from the start on each search. The cache holds at most 256 barrier records and
two visibility tables of at most 1024 × 1024 bytes each. Larger scenes or
graphs use the same search without saved checks.

### Cyclic foot contacts

`runtime::motion::Gait` samples one foot relative to its moving body. It
requires no assets, skeleton, rendering feature or frame history.
Give it the signed forward body travel in one full stride (`stride` in
metres), the grounded fraction (`stance`, strictly between zero and one),
the peak swing clearance (`lift`, nonnegative metres), the heel-strike and
toe-off pitch magnitudes (`heel_pitch` and `toe_pitch`, nonnegative radians
up to pi/2), and a constant `forward_offset` in metres.

```rust
use formora::runtime::motion::Gait;

let gait = Gait {
    stride: 0.8,
    stance: 0.6,
    lift: 0.08,
    heel_pitch: 0.12,
    toe_pitch: 0.17,
    forward_offset: 0.0,
};
let left = gait.sample(2.1, 0.5).unwrap();
let right = gait.sample(2.1, 0.0).unwrap();
let lateral_support = right.support - left.support;
```

One cycle starts at heel strike. Each foot has a phase offset in cycles.
The sample contains a forward contact anchor, upward clearance, pitch
(positive for toes up), a continuous support envelope in 0..=1, and a
`planted` flag. Stance includes heel strike and excludes toe-off. The
clearance is zero on the ground. The support rises from zero, stays at
one through mid-stance, and returns to zero at toe-off. It stays zero
during swing, so opposite feet can both support the body or both swing.

During stance, the forward anchor moves backward exactly at the rate of
the specified body travel. The caller can keep a world contact still by
advancing the body by that same travel per cycle. Swing reverses the
foot motion with a continuous position and first derivative. All numeric
channels are periodic and have continuous first derivatives at stance
boundaries. Each foot can use different stance, phase offset, clearance
and the constant forward offset. A negative stride reverses travel.
Zero stride permits an in-place step (use zero clearance and pitch for
a still foot). The caller controls the cycle during starts, stops and
turns, and maps contact anchors and pitch onto its rig's heel, toe and
ankle geometry. The sampler does not solve skeletal contacts or terrain.

Sampling reduces the cycle and phase offset separately, including
negative and large finite values. Invalid parameters, non-finite clocks
or forward positions outside the `f32` range return `None`.

### Planar melee contact and swing timing

`runtime::strike` defines a finite sector in the horizontal x/along plane.
`ArcStrike::first_hit` takes the current barriers and target discs. Set the
origin and reach in metres, forward to any finite nonzero direction, half
angle from zero to pi radians, and height in metres above the barrier base.
The strike tests a disc against the entire sector, including the radial
edge, arc edge and their corners. An origin within a disc counts as
contact. Both the nearest contact point and the target centre must have a
clear line from the origin. Current door panels and pillars obey the same
blocking rules as planar movement, including height and touching. This
also blocks discs protruding through a wall when their centre is hidden.
The result is the nearest unobstructed contact ID. Equal distances prefer
the centre nearest the forward direction in angle, then the lowest ID.
Invalid strikes, barriers or targets return no hit. The caller decides
which targets are eligible and applies damage or other game rules.

`Swing` uses absolute elapsed seconds from the beginning of an action.
Valid markers satisfy `0 < windup < impact < duration` and are finite.
`phase(elapsed)` gives linear progress through authored poses at start
(0), windup (0.35), impact (0.55) and duration (1). A finite elapsed time
after duration returns 1. Negative or non-finite elapsed time or invalid
markers return no phase. `crossed_impact(before, after)` is true when
`before < impact <= after` for finite, nonnegative elapsed times and
valid markers. A frame can skip over impact or even the rest of the action.
The caller maintains the previous elapsed time and resets it on each new
swing to apply each impact once.

### Static triangle visibility

`runtime::visibility::Clusters::build` groups a triangle-list index buffer into
consecutive batches and computes their world-space bounds. It checks the full
index list before reading the positions. The batch size is a nonzero triangle
count. Every triangle retains its original indices and draw order. Rebuild the
bounds after moving the vertices or changing the index list.

Call `visible` for each rendering pass with that pass's column-major
world-to-clip matrix. This uses the WebGPU clip volume with depth from zero to
w. For example, use the mirrored transform for a reflection pass. Reserve
space for `len()` ranges and reuse the vector. Each call clears it and writes
ordered, nonempty index ranges. Adjacent visible batches merge into one range.

A batch is rejected only when its entire bound is outside a clip plane. A
bound on a plane remains visible. Bounds that span the view remain visible
when all their vertices lie off-screen. Non-finite or subnormal positions and view matrix inputs, and possible
floating-point overflow, preserve the affected draws.
This conservative test can retain off-screen geometry. It does not change
triangle topology or depend on a renderer. Use it for static meshes or a
snapshot whose positions match the current rendering pass.

### Weathered surface fields and emitter profiles

`runtime::weather::patina_map(size, seed)` produces a repeatable, square,
packed RGBA8 texture. Sizes from 1 to 4096 are supported. Use linear sampling,
repeat addressing on both axes, and mipmaps to reduce aliasing.
Red contains broad deposits, green contains rust and chip variation, blue
contains grain and pits, and alpha contains vertical runoff streaks.
Treat all four channels as scalar material weights. Scale texture coordinates
in the consuming material to establish the size of each surface feature.

`runtime::weather::Emitter` supplies stable floating-point codes for point,
downward, aging downward, lantern, X/Z downward tubes, X/Z double-sided
vertical panels, and a shelf lamp extending along Z and facing down and +X.
`EMITTER_WGSL` provides `fm_power(kind, d, radius, clock)` for a shader.
`emitter_power` provides its CPU reference. Use light position minus surface
position in metres for `d`, positive radius in metres, and elapsed seconds for
`clock`. Each profile decays smoothly to zero at the radius. It returns a
finite near-field power for supported inputs. Aging modulation repeats
every 256 seconds, with each oscillation reduced to one turn. The caller still combines
incident direction, surface response, visibility, and light color.

### Skinned instance visibility

`runtime::visibility::SkinnedBounds::build` accepts bind-space positions,
four joint indices, and four nonnegative byte weights per vertex. It stores
each positively influenced vertex in its corresponding bone envelope.
Build once per immutable mesh. All four indices must be valid, including
zero-weight entries, because a shader can fetch them all. At least one
weight per vertex must be positive.

Call `posed` with that instance's complete column-major affine world-space
palette. It transforms the bone envelopes and takes their union. A normalized
positive-weight linear blend is inside that union. Expanded bounds account for
weight conversion, normalization, blended-matrix arithmetic and rounding
before cancellation. An additional clip tolerance accounts for the rounding
of the homogeneous coordinate after blending. No per-pose allocation is needed.

Reuse the result's `visible` with each pass's actual world-to-clip matrix,
including mirrors and shadows. Invalid palette length, unsupported projective
matrices, non-finite or subnormal transforms, or coordinate/transform
magnitudes above 1e15 preserve visibility. Empty envelopes also remain visible.
