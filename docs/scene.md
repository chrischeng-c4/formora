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
