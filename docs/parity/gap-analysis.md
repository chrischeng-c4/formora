# How far Formora is from Blender plus Unreal Engine

State of the `1.0` candidate on 2026-12-27, compared with Blender 5.2.3 and Unreal Engine 5.8.4.

**The short answer: all 190 planned required capabilities with operations are done, 5 rows remain partial, and 40 rows are explicitly out of scope (`missing` and not planned).** Across twelve workspace crates and 352 registered operations, Formora covers headless authoring, modeling, materials and rendering (real-time and path traced), animation and rigging, physics and simulation, fixed-tick games and multiplayer, worlds and terrain, image and video production, asset libraries, interchange, diff/merge, cooking/packaging, profiling, read-only preview windows, and agent guides.

Zero required rows remain `missing`. Three required rows remain `partial`: `core.modular` (all 12 crates exist and are DAG-checked, but no operation reports the module list), `modifier.reduce` (QEM decimation and Surface Nets remesh exist, without LOD chain management), and `stream.culling` (frustum and segment occlusion exist in Rust without distance culling or per-cell statistics). Two optional (`required: false`) rows remain `partial`: `scene.units` (fixed metres, right-handed, Z up) and `stream.navmesh` (planar pathfinding only). Forty rows remain `missing` because they are not planned for this version.

The data is in [capabilities.json](capabilities.json); [parity-check.md](parity-check.md) explains it.
A row is a capability that a user would name, not one manual page, so the counts show direction, not effort.
The rows are a chosen list: they do not prove that nothing else is missing.
Parity checks and automated tests confirm registered operations and documented contracts; they do not imply full feature-for-feature equivalence with every corner of Blender or Unreal Engine.

## Summary

`done` needs an operation and a test that the check can find. `partial` means that some of it exists.
`Not planned` rows are part of the other counts; the version named does not plan them.
A test keeps this table equal to the data.

| Area | Done | Partial | Missing | Total | Not planned |
|---|---|---|---|---|---|
| 0.1 Operation core | 19 | 2 | 2 | 23 | 3 |
| 0.2 Modeling | 28 | 1 | 1 | 30 | 1 |
| 0.3 Materials and rendering | 23 | 0 | 5 | 28 | 5 |
| 0.4 Animation and characters | 20 | 0 | 6 | 26 | 6 |
| 0.5 Physics and effects | 22 | 0 | 5 | 27 | 5 |
| 0.6 Games and multiplayer | 23 | 0 | 5 | 28 | 5 |
| 0.7 Worlds and scene generation | 17 | 2 | 3 | 22 | 4 |
| 0.8 Image and video production | 20 | 0 | 8 | 28 | 8 |
| 0.9 Production pipeline and delivery | 18 | 0 | 5 | 23 | 5 |
| All | 190 | 5 | 40 | 235 | 42 |

## What works today

Every capability listed below is `done` (with registered operations and tests executed in the audit) unless marked as `partial`.

- **Operation core.** An agent can discover, describe, and call every registered operation from the CLI or API (`core.cli-automation`, `core.scripting-api`), and MCP exposes six fixed tools generated from the same registry (`core.mcp`). Batches apply atomically with dry-run previews (`core.batch`). Projects are version-control-friendly folders with sorted JSON and content-addressed assets (`project.storage`), migration from legacy scene files (`project.migration`), persistent undo/redo (`project.undo`), crash-safe atomic saves (`project.recovery`), and file locking with expected-revision checks (`project.concurrency`). Scene authoring supports entity hierarchies (`scene.hierarchy`), reference-safe single and batch renaming (`scene.rename`), duplication and instancing (`scene.duplicate`), collections (`scene.collections`), filtered and dependency queries (`scene.query`), geometry measurements (`measure.geometry`), validation (`validate.data`), multi-view headless rendering (`render.views`), auxiliary passes (`render.aux-passes`), and revision or image diffs (`diff.revisions`). Partial: `core.modular` (all twelve crates—`formora-core`, `formora-mesh`, `formora-io`, `formora-anim`, `formora-render`, `formora-physics`, `formora-game`, `formora-world`, `formora-audio`, `formora-media`, `formora-plugin`, and `formora`—exist with DAG checks in tools/tests/test_workspace.py, but no operation reports the module list) and `scene.units` (not planned; fixed metres, right-handed, Z up).
- **Modeling.** Polygon meshes with stable IDs and up to 1024 corners (`mesh.topology`), attribute layers (`mesh.attributes`), primitives (`mesh.primitives`), conditional and named selection (`mesh.selection`), element/object transforms with spaces and pivots (`mesh.transform`), proportional editing (`mesh.proportional`), snapping (`mesh.snap`), extrude and inset (`mesh.extrude-inset`), bevel (`mesh.bevel`), loop cut/subdivide/knife/bridge/fill (`mesh.cut`), cleanup (`mesh.cleanup`), symmetrize (`mesh.symmetrize`), normal recalculation and sharp edges (`mesh.normals`), and exact CSG booleans (`mesh.boolean`). Non-destructive modifier stack (`modifier.stack`), Catmull-Clark subdivision and creases (`modifier.subdivision`), procedural node graphs (`procedural.graph`), curve/text/implicit-volume meshing (`curve.mesh`, `text.mesh`, `volume.mesh`), sculpting with dynamic topology (`sculpt.stroke`), multiresolution (`sculpt.multires`), UV seams/unwrap/projection (`uv.unwrap`), UV packing and checks (`uv.pack-check`), vertex colors and weights (`paint.vertex-weight`), texture painting (`paint.texture`), glTF/OBJ/STL/PLY interchange (`io.interchange`), and static model package import for both main triangle and legacy d25 profiles (`io.d25-package`). Partial: `modifier.reduce` (QEM decimation and narrow-band voxel Surface Nets remesh exist, without LOD chain management).
- **Materials and rendering.** Unified three-layer HDR rendering core (`render.unified-core`), deterministic material node graphs (`material.node-graph`), layered PBR shading (`material.layered-pbr`), material functions and instances (`material.reuse`), texture import/sampling/color spaces (`texture.assets`), procedural textures (`texture.procedural`), sun/point/spot/area lights (`light.types`), HDRI environment lighting (`light.environment`), real-time shadows (`light.shadows`), real-time GI and reflections (`realtime.gi-reflections`), volumetric fog (`realtime.volumetric-fog`), temporal anti-aliasing (`realtime.anti-aliasing`), lens effects (`realtime.lens-effects`), offline path tracer (`offline.path-tracer`), denoising (`offline.denoise`), normal/AO/curvature baking (`bake.maps`), lightmap baking (`bake.lightmap`), render passes and AOVs (`output.passes`), EXR output (`output.exr`), color management and view transforms (`color.management`), cluster LOD (`geometry.cluster-lod`), GPU cluster culling (`geometry.gpu-cluster-culling`), and image comparison/regression suites (`quality.image-regression`).
- **Animation and characters.** Keyframe actions (`anim.keyframes`), interpolation curves and extrapolation (`anim.curves`), expression drivers with cycle detection (`anim.drivers`), skeletal rigs (`rig.skeleton`), LBS/DQS skinning (`rig.skinning`), heat-diffusion auto-weights (`rig.auto_weights`), weight editing (`rig.weight_edit`), FK posing (`rig.pose_fk`), analytical 2-bone and FABRIK IK (`rig.ik`), bone/entity constraints (`rig.constraints`), sparse relative shape keys (`anim.shape_keys`), pose blending (`anim.blend`), NLA action tracks (`anim.nla`), animation state machines (`anim.state_machine`), blend spaces (`anim.blend_space`), animation events (`anim.events`), retargeting (`anim.retarget`), root motion (`anim.root_motion`), glTF animation export/import (`io.gltf_animation`), and procedural gait (`anim.gait`).
- **Physics and effects.** Rigid bodies (`physics.rigid_body`), layered colliders (`physics.colliders`), joints (`physics.joints`), ray/sweep/overlap queries (`physics.queries`), force fields (`physics.force_fields`), fixed substeps (`physics.substep`), contact/state recording (`physics.debug_record`), kinematic capsule character controller (`character.controller`), articulated capsule ragdolls (`character.ragdoll`), cloth simulation with pressure and wind (`cloth.simulation`, `cloth.pressure_wind`), soft-body simulation (`softbody.simulation`), particle emitters, graphs, collision events, and GPU simulation (`particle.emitter`, `particle.graph`, `particle.collision_events`, `particle.gpu`), gas/smoke/fire simulation (`gas.smoke_fire`), FLIP liquids (`liquid.flip`), Voronoi fracture and damage (`fracture.voronoi`, `fracture.damage`), and simulation caches and export (`sim.cache`, `sim.export`).
- **Games and multiplayer.** Deterministic fixed-tick runtime (`game.fixed-tick`), game rules (`game.rules`), input replay with checkpoints (`game.replay`), FIFO events and timers (`game.events`), declarative state machines (`game.state-machine`), sandboxed WASM/WAT scripts (`script.sandbox`), action/axis input mapping (`input.mapping`), follow and first-person cameras (`camera.follow`), collision/door/trigger queries (`game.collision-trigger`), melee arc detection (`game.melee`), navmesh building and pathfinding (`nav.navmesh`), avoidance (`nav.avoidance`), behavior trees (`ai.behavior-tree`), perception queries (`ai.perception`), spatial audio, mixing, events, and WAV mixdown (`audio.spatial`, `audio.mixing`, `audio.events`, `audio.mixdown`), declarative game UI (`ui.declarative`), deterministic save files (`save.game`), authoritative replication (`net.authority-replication`), client prediction/interpolation (`net.prediction`), and latency/loss diagnostics (`net.diagnostics`).
- **Worlds and scene generation.** Tiled heightfield terrain (`terrain.heightfield`), layers and weights (`terrain.layers`), hydraulic and thermal erosion (`terrain.erosion`), procedural content graphs (`pcg.graph`), scattering (`pcg.scatter`), large-scale instancing (`pcg.instancing`), world partition and streaming (`stream.partition`), hierarchical LOD proxies (`stream.hlod`), physical atmosphere sky (`sky.atmosphere`), time-of-day sun positioning (`sky.time-of-day`), volumetric clouds (`sky.clouds`), weather states and transitions (`sky.weather`), height fog (`sky.fog`), water bodies (`water.body`), spline roads (`world.road`), procedural buildings (`world.building`), and f64 large world coordinates (`world.large-coordinates`). Partial: `stream.culling` (crates/formora/src/runtime/visibility.rs has frustum culling of triangle batches and crates/formora/src/runtime/occluders.rs has segment occlusion, without distance culling or per-cell statistics) and `stream.navmesh` (not planned; crates/formora/src/runtime/planar.rs provides planar pathfinding only).
- **Image and video production.** Timeline, frame rate, and ranges (`sequence.timeline`), shot clips and subsequences (`sequence.shots`), camera cuts and markers (`sequence.camera-cut`), lens/sensor/focus controls (`camera.lens`), camera paths, look-at targets, and shake (`camera.motion`), resumable render queues (`render.queue`), temporal motion blur (`render.motion-blur`), multichannel image output (`render.image-output`), video muxing with audio (`video.encode`), compositing node graphs (`composite.graph`), blend/grade/filter nodes (`composite.color`), chroma keying (`composite.keying`), edit strips and trimming (`edit.strips`), transitions and speed changes (`edit.transitions`), audio tracks and volume curves (`audio.mix`), 2D strokes and fills (`stroke.drawing`), frame-by-frame stroke animation (`stroke.animation`), feature point tracking (`tracking.points`), camera motion solving (`tracking.solve`), and animated spline masks (`mask.spline`).
- **Production pipeline and delivery.** Asset libraries and search (`asset.library`), linking/appending/overrides (`asset.link-append`), dependency queries (`asset.dependencies`), asset validation (`asset.validation`), USD import and export (`io.usd`), FBX import and export (`io.fbx`), Alembic cache exchange (`io.alembic`), sandboxed WASM plugins (`plugin.extend`), semantic diff and three-way merge (`collab.diff-merge`), deterministic content cooking (`build.cook`), packaging and headless execution (`build.package`), profiling stats (`profile.stats`), budget checks (`profile.budget`), timeline traces (`profile.trace`), headless CI verification (`ci.headless`), read-only viewport window and snapshots (`view.viewport`), display modes and overlays (`view.overlays`), and built-in agent guides and skill metadata (`agent.guide`).

## Biggest gaps

Zero required rows remain missing in any version from 0.1 through 0.9. The remaining non-planned items are listed under Out of scope below. The only remaining partial gaps on required rows are noted here by area.

### 0.1 Operation core

No required capability is missing. One required row (core modularization) remains partial because no registered operation reports the crate/module list, even though all twelve workspace crates exist with enforced dependency boundaries.

### 0.2 Modeling

No required capability is missing. One required row (modifier reduction) remains partial because QEM decimation and narrow-band voxel Surface Nets remesh are implemented without LOD chain management.

### 0.3 Materials and rendering

No required capability is missing. All 23 planned required rows are done.

### 0.4 Animation and characters

No required capability is missing. All 20 planned required rows are done.

### 0.5 Physics and effects

No required capability is missing. All 22 planned required rows are done.

### 0.6 Games and multiplayer

No required capability is missing. All 23 planned required rows are done.

### 0.7 Worlds and scene generation

No required capability is missing. One required row (stream culling) remains partial: frustum culling and segment occlusion exist in Rust, without distance culling or per-cell statistics.

### 0.8 Image and video production

No required capability is missing. All 20 planned required rows are done.

### 0.9 Production pipeline and delivery

No required capability is missing. All 18 planned required rows are done.

## Out of scope

Deliberately left out of the whole project: a GUI editor, reading native Blender or Unreal project files, running their scripts and plugins, mobile, XR and consoles.

These 42 rows are in the table with required set to false (40 missing and 2 partial: `scene.units` and `stream.navmesh`). Some can come later.

- 0.1: `scene.units`, `scene.custom-properties`, `project.linked-libraries`
- 0.2: `io.usd-fbx`
- 0.3: `material.subsurface-hair`, `texture.virtual`, `light.linking`, `offline.gpu-tracing`, `render.npr-lines`
- 0.4: `anim.pose_library`, `rig.bendy_bones`, `rig.full_body_ik`, `anim.sequencer`, `anim.motion_paths`, `rig.deformer_graph`
- 0.5: `hair.dynamics` (waits for a decision of the owner), `vehicle.physics`, `particle.boids`, `paint.dynamic`, `water.ocean`
- 0.6: `audio.procedural`, `ai.environment-query`, `game.ability-system`, `ai.mass-crowd`, `ui.localization`
- 0.7: `stream.data-layers`, `stream.navmesh`, `stream.textures`, `pcg.gpu`
- 0.8: `video.delivery-codecs`, `composite.color-management`, `audio.effects`, `edit.titles`, `edit.edl`, `stroke.modifiers`, `media.live-production`, `sequence.take-record`
- 0.9: `io.usd-composition`, `plugin.repository`, `collab.multi-user`, `build.mobile-console`, `view.gizmo-editing`
