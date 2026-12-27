# How far Formora is from Blender plus Unreal Engine

State of `main` on 2026-12-25, compared with Blender 5.2.3 and Unreal Engine 5.8.4.

**The short answer: very far.** Formora has a small scene core, a CPU mesh format with polygons, a PBR renderer
for GLB files, two simple GPU pipelines for its own data and some runtime functions that only Rust code can call.
Nineteen rows are done: every function can be operated from the command line (`core.cli-automation`),
programs can discover and call the operations (`core.scripting-api`), MCP clients get six fixed tools generated from the registry (`core.mcp`),
and callers can run many operations as one change or only see what they would change (`core.batch`).
A project is a folder that suits version control (`project.storage`),
made from an old file if there is one (`project.migration`), with undo on disk (`project.undo`), safe against a crash (`project.recovery`),
and served with parallel reads and serialized writes (`project.concurrency`).
Entities can be parented and moved (`scene.hierarchy`), duplicated and instanced (`scene.duplicate`), collected (`scene.collections`),
renamed individually or in batches across entities, meshes, materials and collections (`scene.rename`), queried by filters and referrers (`scene.query`),
measured (`measure.geometry`), validated (`validate.data`), rendered headlessly across views and passes (`render.views`, `render.aux-passes`),
and compared across revisions or images (`diff.revisions`).

The data is in [capabilities.json](capabilities.json); [parity-check.md](parity-check.md) explains it.
A row is a capability that a user would name, not one manual page, so the counts show direction, not effort.
The rows are a chosen list: they do not prove that nothing else is missing.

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

Everything here is partial, except the rows that are done. Much of the runtime code has no command, so an agent cannot use it yet.

- **Operation core.** An agent can find, read and run every operation on the command line, and each is registered once
  (`core.cli-automation`, `core.scripting-api`), and the MCP server exposes six fixed tools generated from the same registry
  (`core.mcp`). A batch changes many things at once and `--dry-run` previews it
  (`core.batch`). A project is a folder with a sorted document and content-addressed assets (`project.storage`), and an old scene file becomes one
  (`project.migration`). Each edit is saved safely against a crash (`project.recovery`) and can be undone in a later process (`project.undo`).
  A lock and a revision check protect against stale edits (`project.concurrency`). Entities form a hierarchy in
  metres with Z up (`scene.hierarchy`, `scene.units`). They are renamed with every reference (`scene.rename`),
  copied or instanced (`scene.duplicate`), put into collections (`scene.collections`), found by filters
  (`scene.query`), measured (`measure.geometry`), validated (`validate.data`) and compared across revisions
  or PNG images (`diff.revisions`). Headless rendering draws multiple views, contact sheets,
  and auxiliary passes (`color`, `depth`, `normal`, `object_id`, `wireframe`) on GPU or CPU (`render.views`, `render.aux-passes`).
  The code is in eight crates (`formora-core`, `formora-mesh`, `formora-io`, `formora-anim`, `formora-render`, `formora-physics`, `formora-game`, and `formora`) with checked dependencies (`core.modular`); the remaining domain crates described in [docs/architecture.md](../architecture.md) arrive in versions 0.2–0.9.
- **Modeling.** Mesh assets with polygons of up to 1024 corners, stored triangles, loose edges and stable IDs
  (`mesh.topology`), UV layers, corner colors and integer attributes (`mesh.attributes`), cleanup, symmetry, and angle-weighted normal recalculation (`mesh.cleanup`, `mesh.symmetrize`, `mesh.normals`), UV seams, unwrapping, projection, island transforms, packing and quality
  checks (`uv.unwrap`, `uv.pack-check`), generative curves, text extrusion and implicit volumes (`curve.mesh`, `text.mesh`, `volume.mesh`), vertex color, vertex weight, normalization, and texture painting backed by content-addressed PNG assets
  (`paint.vertex-weight`, `paint.texture`), sculpting, dynamic topology, voxel remeshing, masking, and multiresolution (`sculpt.stroke`, `sculpt.multires`), cubes and planes (`mesh.primitives`), hard-surface modeling (`mesh.extrude-inset`, `mesh.bevel`, `mesh.cut`), element and object transforms with spaces, pivots, proportional editing and snapping (`mesh.transform`, `mesh.proportional`, `mesh.snap`), conditional selection with combinators and named selections (`mesh.selection`), exact CSG booleans and self-union on closed orientable meshes (`mesh.boolean`), a non-destructive modifier stack with Catmull-Clark subdivision, QEM decimation, voxel Surface Nets remesh, mirror, array, solidify, shrinkwrap, displace, boolean, triangulate, and weld (`modifier.stack`, `modifier.subdivision`, `modifier.reduce`), JSON procedural node graphs with 37 deterministic nodes, fields, instancing and realization (`procedural.graph`), glTF 2.0, OBJ+MTL, STL and PLY import, export and inspection (`io.interchange`), and static model package import for both `formora-static-triangles-main-v1` and `formora-static-d25-v1` (`io.d25-package`).
- **Materials and rendering.** Material node graphs compile deterministically to WGSL and evaluate on CPU with reusable functions and parameter instances (`material.node-graph`, `material.reuse`), and a clean-room layered PBR BRDF supports energy-conserving GGX multi-scattering, clearcoat, sheen, and transmission (`material.layered-pbr`). Content-addressed texture assets support PNG (8/16-bit), baseline DCT JPEG, Radiance HDR, and uncompressed OpenEXR with mip chains and deterministic procedural textures (`texture.assets`, `texture.procedural`). Physical lights, shadows, and HDRI environments (`light.types`, `light.shadows`, `light.environment`), real-time GI, reflections, volumetric fog, anti-aliasing, and lens effects (`realtime.gi-reflections`, `realtime.volumetric-fog`, `realtime.anti-aliasing`, `realtime.lens-effects`), offline CPU path tracing and denoising (`offline.path-tracer`, `offline.denoise`), texture/lightmap baking (`bake.maps`, `bake.lightmap`), multi-layer OpenEXR and auxiliary passes (`output.passes`, `output.exr`), AgX color management (`color.management`), hierarchical cluster LOD and GPU cluster culling (`geometry.cluster-lod`, `geometry.gpu-cluster-culling`), unified three-layer rendering (`render.unified-core`), and four-pixel reference regression checks (`quality.image-regression`).
- **Animation.** Actions, keyframe curves (`constant`, `linear`, `bezier`, `hold`/`cycle`/`cycle_offset`), safe expression drivers with cycle detection, relative shape keys with sparse binary delta storage (`Stage::ShapeKey`), skeletal rigging with LBS/DQS skinning (`Stage::Skinning`), Baran & Popović (2007) heat-diffusion auto-weights, weight smooth/mirror editing, and FK posing (`rig.skeleton`, `rig.skinning`, `rig.auto_weights`, `rig.weight_edit`, `rig.pose_fk`), analytical 2-bone IK, FABRIK multi-bone IK, all 8 bone/entity constraints (`Stage::Constraint`), and IK/FK pose matching (`rig.ik`, `rig.constraints`) (`anim.keyframes`, `anim.curves`, `anim.drivers`, `anim.shape_keys`). Also NLA tracks, pose blending, state machines, blend spaces, retargeting, root motion, procedural gait, contact events, and glTF animation import/export (`anim.nla`, `anim.blend`, `anim.state_machine`, `anim.blend_space`, `anim.retarget`, `anim.root_motion`, `anim.gait`, `anim.events`, `io.gltf_animation`).
- **Physics and effects.** The crate `formora-physics` and its operations author and simulate rigid bodies with gravity and force fields in fixed substeps (`physics.rigid_body`, `physics.force_fields`, `physics.substep`), colliders with layers and materials (`physics.colliders`), joints (`physics.joints`), ray, sweep and overlap queries (`physics.queries`), contacts and states (`physics.debug_record`), character controllers and ragdolls (`character.controller`, `character.ragdoll`), cloth with pressure/wind and soft bodies (`cloth.simulation`, `cloth.pressure_wind`, `softbody.simulation`), particle graphs, emitters, collisions, and GPU particles (`particle.emitter`, `particle.graph`, `particle.collision_events`, `particle.gpu`), gas/smoke/fire and FLIP liquids (`gas.smoke_fire`, `liquid.flip`), Voronoi fracture and damage (`fracture.voronoi`, `fracture.damage`), plus content-addressed simulation caching, baking, resume, invalidation, and export (`sim.cache`, `sim.export`).
- **Games.** The crate `formora-game` and `formora-audio` run a deterministic fixed-tick loop (`game.fixed-tick`), game variables and end conditions (`game.rules`), ordered input replay with 60-tick SHA-256 checkpoints (`game.replay`), FIFO events and tick timers (`game.events`), declarative state machines (`game.state-machine`), sandboxed WASM/WAT scripts (`script.sandbox`), action/axis input mapping (`input.mapping`), follow and first-person cameras with obstacle clipping (`camera.follow`), character collision, hinged doors, triggers, and sight queries (`game.collision-trigger`), melee arc detection (`game.melee`), navigation meshes, avoidance, behavior trees, and perception (`nav.navmesh`, `nav.avoidance`, `stream.navmesh`, `ai.behavior-tree`, `ai.perception`), spatial audio, mixing, events, and mixdown (`audio.spatial`, `audio.mixing`, `audio.events`, `audio.mixdown`), declarative game UI (`ui.declarative`), deterministic game saves (`save.game`), and multiplayer authority/replication, prediction, and diagnostics (`net.authority-replication`, `net.prediction`, `net.diagnostics`).
- **Worlds.** The crate `formora-world` creates tiled heightfields (`terrain.heightfield`), sculptable additive layers (`terrain.layers`), and closed-boundary thermal and hydraulic erosion (`terrain.erosion`); PCG DAG graphs (`pcg.graph`), deterministic scattering (`pcg.scatter`), and chunk instancing (`pcg.instancing`); world partition and QEM HLOD (`stream.partition`, `stream.hlod`); frustum culling (`stream.culling`); large world coordinates (`world.large-coordinates`); physical sky, atmosphere, clouds, fog, time of day, and weather (`sky.atmosphere`, `sky.clouds`, `sky.fog`, `sky.time-of-day`, `sky.weather`); and water bodies, spline roads, and procedural buildings (`water.body`, `world.road`, `world.building`).
- **Image and video production.** The crate `formora-media` provides timeline sequences, camera cuts, sub-sequence shots, and camera motion rigs (`sequence.timeline`, `sequence.camera-cut`, `sequence.shots`, `camera.motion`), offline render queue, motion blur, and image/video encoding (`render.queue`, `render.motion-blur`, `render.image-output`, `video.encode`), compositor node graphs, color grading, and keying (`composite.graph`, `composite.color`, `composite.keying`), video editing strips, transitions, and audio mixing (`edit.strips`, `edit.transitions`, `audio.mix`), 2D vector stroke drawing and animation (`stroke.drawing`, `stroke.animation`), camera tracking and solving (`tracking.points`, `tracking.solve`), and spline masks (`mask.spline`).
- **Production.** Static and animated USD/USDA/USDZ (`io.usd`), binary FBX (`io.fbx`), and Ogawa Alembic (`io.alembic`) interchange, sandboxed WASM plugins (`plugin.extend`), asset libraries with read-only links, deep-copy append, dependency tracking and checks (`asset.library`, `asset.link-append`, `asset.dependencies`, `asset.validation`), semantic scene diff and three-way merge (`collab.diff-merge`), deterministic content cooking and standalone packaging (`build.cook`, `build.package`), profiling, budgets, Chrome traces, and report comparison (`profile.stats`, `profile.budget`, `profile.trace`), checks on three platforms without a GPU (`ci.headless`), agent guide and skill (`agent.guide`), and viewport/preview windows with overlays (`view.viewport`, `view.overlays`), plus `camera.lens`.

## Biggest gaps

In the order of the roadmap. Each version builds on the ones before it.

### 0.1 Operation core

The base for every later version. All core operations, feedback tools, headless rendering, persistent serving, and the six fixed MCP tools are in place. The crate-boundary capability remains partial because no registered operation reports the crate graph.

### 0.2 Modeling

All planned 0.2 capabilities are implemented; the reduce modifier remains partial because LOD chain management is deferred outside QEM decimate and voxel remesh.

### 0.3 Materials and rendering

All required 0.3 capabilities are implemented; remaining items are marked out of scope below.

### 0.4 Animation and characters

All required 0.4 capabilities are implemented; remaining items are marked out of scope below.

### 0.5 Physics and effects

All required 0.5 capabilities are implemented; remaining items are marked out of scope below.

### 0.6 Games and multiplayer

All required 0.6 capabilities are implemented; remaining items are marked out of scope below.

### 0.7 Worlds and scene generation

All required 0.7 capabilities except culling (partial: no distance culling or per-cell statistics) are implemented.

### 0.8 Image and video production

All required 0.8 capabilities are implemented; remaining items are marked out of scope below.

### 0.9 Production pipeline and delivery

All required 0.9 capabilities are implemented; remaining items are marked out of scope below.

## Out of scope

Deliberately left out of the whole project: a GUI editor, reading native Blender or Unreal project files, running
their scripts and plugins, mobile, XR and consoles.

These rows are in the table but the version named does not plan them. Some can come later.

- 0.1: `scene.units`, `scene.custom-properties`, `project.linked-libraries`
- 0.2: `io.usd-fbx`
- 0.3: `material.subsurface-hair`, `texture.virtual`, `light.linking`, `offline.gpu-tracing`, `render.npr-lines`
- 0.4: `anim.pose_library`, `rig.bendy_bones`, `rig.full_body_ik`, `anim.sequencer`, `anim.motion_paths`,
  `rig.deformer_graph`
- 0.5: `hair.dynamics` (waits for a decision of the owner), `vehicle.physics`, `particle.boids`, `paint.dynamic`,
  `water.ocean`
- 0.6: `audio.procedural`, `ai.environment-query`, `game.ability-system`, `ai.mass-crowd`, `ui.localization`
- 0.7: `stream.data-layers`, `stream.navmesh`, `stream.textures`, `pcg.gpu`
- 0.8: `video.delivery-codecs`, `composite.color-management`, `audio.effects`, `edit.titles`, `edit.edl`,
  `stroke.modifiers`, `media.live-production`, `sequence.take-record`
- 0.9: `io.usd-composition`, `plugin.repository`, `collab.multi-user`, `build.mobile-console`, `view.gizmo-editing`
