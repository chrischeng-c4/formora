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
| 0.4 Animation and characters | 16 | 1 | 9 | 26 | 6 |
| 0.5 Physics and effects | 9 | 1 | 17 | 27 | 5 |
| 0.6 Games and multiplayer | 10 | 2 | 16 | 28 | 5 |
| 0.7 Worlds and scene generation | 0 | 4 | 18 | 22 | 4 |
| 0.8 Image and video production | 0 | 2 | 26 | 28 | 8 |
| 0.9 Production pipeline and delivery | 0 | 3 | 20 | 23 | 5 |
| All | 105 | 16 | 114 | 235 | 42 |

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
- **Materials and rendering.** Material node graphs compile deterministically to WGSL and evaluate on CPU with reusable functions and parameter instances (`material.node-graph`, `material.reuse`), and a clean-room layered PBR BRDF supports energy-conserving GGX multi-scattering, clearcoat, sheen, and transmission (`material.layered-pbr`). Content-addressed texture assets support PNG (8/16-bit), baseline DCT JPEG, Radiance HDR, and uncompressed OpenEXR with header prechecks, linear-space mip chains, normal renormalization, UDIM tiles, and deterministic seeded procedural textures (`noise`, `fbm`, `voronoi`, `checker`, `gradient`) in both texture.generate and material graphs (`texture.assets`, `texture.procedural`). Physical lights (`directional`, `point`, `spot`, `area` rect/disk) support inverse-square attenuation, range windowing, legacy v1 migration (`light.types`), HDRI/solid environment IBL with SH irradiance, prefiltered GGX mips, and 2D luminance CDF (`light.environment`), and shadows with directional CSM, spot maps, point cubemaps, slope/normal bias, and PCF/PCSS filtering (`light.shadows`). `render-glb` draws a GLB file to PNG with metallic-roughness PBR,
  embedded PNG textures, ambient occlusion, a sky backdrop and AgX tone mapping (`color.management`). One three-layer
  rendering core in `formora-render` unifies preview, material, and headless passes with an internal `Rgba16Float`
  HDR format, adapter info, real-time render settings, the `unlit` pass, and an 8192 px limit (`render.unified-core`).
  Image comparison and render regression suite compare PNG and linear EXR images with numerical metrics (`rmse`, `mean_rel`, `max_abs`, `ssim`) and run regression manifests (`quality.image-regression`).
  Content-addressed `FORLOD` cluster LOD DAGs support deterministic boundary/seam-locked QEM simplification, CPU
  view-dependent cut selection, welded manifold checks, and in-memory CPU raster comparison (`geometry.cluster-lod`).
  Cluster LOD GPU culling and rendering (`geometry.gpu-cluster-culling`) extends headless image rendering with WGSL compute
  frustum culling, two-phase conservative Hi-Z occlusion culling, exact CPU-cut error selection, deterministic
  indirect draw, a `1,000,000` visible cluster limit, and automatic CPU fallback.
  Post-processing supports stateless Halton (2, 3) TAA accumulation (`realtime.anti-aliasing`), bright-pass bloom, thin-lens depth of field, motion blur from `EvaluatedScene` previous transforms, and camera lens parameters (`realtime.lens-effects`).
  A deterministic CPU path tracer with SAH BVH, NEE, Power Heuristic MIS, VNDF GGX sampling, and Russian roulette runs via the path engine of render image (`offline.path-tracer`), paired with a non-neural feature-guided edge-avoiding à-trous wavelet denoiser (`offline.denoise`).
  Real-time rendering adds individually toggleable irradiance probe grid GI over the SAH BVH with SH multi-bounce propagation, SSR reflections with environment and probe fallback (`realtime.gi-reflections`), and exponential height plus froxel volumetric fog with Henyey-Greenstein phase anisotropy (`realtime.volumetric-fog`).
  Multi-layer 32-bit float OpenEXR output with Rec.709 primaries and preserved layer order (`output.exr`), AOV render passes (color, unlit, depth, normal, albedo, object_id, position, direct, indirect, emission, wireframe) (`output.passes`), and explicit color management (standard IEC 61966-2-1 sRGB, agx, raw, EV exposure, and Kelvin white balance) (`color.management`) are available through render image, color set-view, image convert, and image info.
  Texture and lightmap baking generate tangent-space normal, ray-traced AO, discrete mean curvature, world-space position maps (`bake.maps`), and linear HDR OpenEXR lightmaps read back by real-time rendering (`bake.lightmap`).
- **Animation.** Actions, keyframe curves (`constant`, `linear`, `bezier`, `hold`/`cycle`/`cycle_offset`), safe expression drivers with cycle detection, relative shape keys with sparse binary delta storage (`Stage::ShapeKey`), skeletal rigging with LBS/DQS skinning (`Stage::Skinning`), Baran & Popović (2007) heat-diffusion auto-weights, weight smooth/mirror editing, and FK posing (`rig.skeleton`, `rig.skinning`, `rig.auto_weights`, `rig.weight_edit`, `rig.pose_fk`), analytical 2-bone IK, FABRIK multi-bone IK, all 8 bone/entity constraints (`Stage::Constraint`), and IK/FK pose matching (`rig.ik`, `rig.constraints`), plus NLA tracks/strips (`replace`/`additive`, fades, bone masks), animation state machines with crossfades, 1D/2D Delaunay blend spaces with phase synchronization, named action events, contact-interval `foot_lock` IK, baking, and horizontal foot-slide checking (`anim.blend`, `anim.nla`, `anim.state_machine`, `anim.blend_space`, `anim.events`) are available through the animation, rig, and constraint operations (`anim.keyframes`, `anim.curves`, `anim.drivers`, `anim.shape_keys`). From Rust only: a procedural gait (`anim.gait`).
- **Physics and effects.** The crate `formora-physics` and the eight physics operations author and simulate rigid bodies with gravity and force fields
  in fixed substeps (`physics.rigid_body`, `physics.force_fields`, `physics.substep`), colliders with layers and
  materials (`physics.colliders`), joints without motors (`physics.joints`), ray, sweep and overlap queries
  (`physics.queries`) and contacts and states to read (`physics.debug_record`). From Rust only, the runtime also has a door hinge
  and disc sliding on a plane (`character.controller`). Skin matrices exist but there is no ragdoll physics (`character.ragdoll`). Emitter profiles exist but there is
  no particle simulation (`particle.emitter`).
- **Games.** The crate `formora-game` and the game/play/input operations run a deterministic fixed-tick loop
  (`game.fixed-tick`), game variables and end conditions (`game.rules`), ordered input replay with 60-tick
  SHA-256 checkpoints (`game.replay`), FIFO events and tick timers (`game.events`), declarative state machines
  (`game.state-machine`), sandboxed WASM/WAT scripts (`script.sandbox`), action/axis input mapping (`input.mapping`),
  follow and first-person cameras with obstacle clipping (`camera.follow`), character collision, hinged doors,
  triggers, and sight queries (`game.collision-trigger`), and melee arc detection (`game.melee`). From Rust only:
  path finding on a plane (`nav.navmesh`, `stream.navmesh`) and line-of-sight primitives (`ai.perception`).
- **Worlds.** Triangle frustum culling (`stream.culling`), f64 transforms (`world.large-coordinates`) and wetness
  and weathering functions (`sky.weather`).
- **Production.** An active camera with a field of view (`sequence.camera-cut`, `camera.lens`), static USDA export
  of a scene (`io.usd`), checks on three platforms without a GPU (`ci.headless`) and preview windows for projects
  and GLB files (`view.viewport`).

## Biggest gaps

In the order of the roadmap. Each version builds on the ones before it.

### 0.1 Operation core

The base for every later version. All core operations, feedback tools, headless rendering, persistent serving, and the six fixed MCP tools are in place.

### 0.2 Modeling

All required 0.2 modeling capabilities are implemented (including sculpting, dynamic topology, voxel remeshing, masking, and multiresolution).

### 0.3 Materials and rendering

All planned 0.3 material and rendering capabilities are implemented (5 rows are not planned for 0.3).

### 0.4 Animation and characters

Actions, keyframe curves (`constant`, `linear`, `bezier`, `hold`/`cycle`/`cycle_offset`), safe expression drivers with cycle detection, relative shape keys, skeletal rigs, LBS/DQS skinning, heat-diffusion auto-weights, weight smoothing/mirroring, FK posing, analytical 2-bone IK, FABRIK multi-bone IK, all 8 bone/entity constraints (`ik`, `copy_location`, `copy_rotation`, `copy_transforms`, `limit_location`, `limit_rotation`, `aim`, `child_of`), IK/FK pose matching, NLA tracks/strips, animation state machines, 1D/2D blend spaces, action events, contact-interval `foot_lock` IK, baking, and horizontal foot-slide validation are implemented in `formora-anim`. Missing: retargeting, root motion or glTF animation (`anim.retarget`, `anim.root_motion`, `io.gltf_animation`).

### 0.5 Physics and effects

Rigid bodies, colliders, joints, force fields, spatial queries, a kinematic capsule character controller, and articulated capsule ragdolls are implemented in `formora-physics` and `formora-game`. Missing are cloth and soft bodies
(`cloth.simulation`, `cloth.pressure_wind`, `softbody.simulation`), particles (`particle.graph`,
`particle.collision_events`, `particle.gpu`), smoke, liquid or fracture (`gas.smoke_fire`, `liquid.flip`,
`fracture.voronoi`, `fracture.damage`), and caches (`sim.cache`, `sim.export`).

### 0.6 Games and multiplayer

There are still no saves (`save.game`), AI
(`ai.behavior-tree`, `nav.avoidance`), audio (`audio.spatial`, `audio.mixing`, `audio.events`, `audio.mixdown`),
game UI (`ui.declarative`) or networking (`net.authority-replication`, `net.prediction`, `net.diagnostics`).

### 0.7 Worlds and scene generation

No terrain (`terrain.heightfield`, `terrain.layers`, `terrain.erosion`), scattering (`pcg.graph`, `pcg.scatter`,
`pcg.instancing`), streaming (`stream.partition`, `stream.hlod`), sky (`sky.atmosphere`, `sky.time-of-day`,
`sky.clouds`, `sky.fog`) or water, roads and buildings (`water.body`, `world.road`, `world.building`).

### 0.8 Image and video production

No timeline or shots (`sequence.timeline`, `sequence.shots`, `camera.motion`), render queue or video output
(`render.queue`, `render.motion-blur`, `render.image-output`, `video.encode`), compositing (`composite.graph`,
`composite.color`, `composite.keying`), editing or mixing (`edit.strips`, `edit.transitions`, `audio.mix`),
2D animation (`stroke.drawing`, `stroke.animation`), tracking or masks (`tracking.points`, `tracking.solve`,
`mask.spline`).

### 0.9 Production pipeline and delivery

No asset library (`asset.library`, `asset.link-append`, `asset.dependencies`, `asset.validation`), FBX or Alembic
(`io.fbx`, `io.alembic`), plugins or merging (`plugin.extend`, `collab.diff-merge`), cooking and packaging
(`build.cook`, `build.package`), profiling (`profile.stats`, `profile.budget`, `profile.trace`), display overlays
(`view.overlays`) or agent guide (`agent.guide`).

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
