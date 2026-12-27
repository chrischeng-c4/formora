# formora

A Rust 3D creation suite combining modeling, animation, real-time and offline rendering, physics, games, worlds, media production, and delivery pipelines.

External agents operate Formora through MCP and a CLI. Humans review and play the results. There is no GUI editor.

## Status (1.0 parity table)

Compared against Blender 5.2.3 and Unreal Engine 5.8.4 in [`docs/parity/capabilities.json`](docs/parity/capabilities.json) (235 tracked rows, 352 registered operations across 12 workspace crates):

- **190 `done` rows**: every row has registered operations and tests audited through the binary (`core.cli-automation` through `agent.guide`).
- **5 `partial` rows**:
  - Required (3): `core.modular` (all 12 crates exist with DAG checks, but no operation reports the module list), `modifier.reduce` (QEM decimation and Surface Nets remesh exist, without LOD chain management), `stream.culling` (frustum culling and segment occlusion exist in Rust without distance culling or per-cell statistics).
  - Not planned (2): `scene.units` (fixed metres, right-handed, Z up), `stream.navmesh` (planar pathfinding only).
- **40 `missing` rows**: all 40 are out of scope (`required: false`). Zero required rows are `missing`.

Out of scope for the whole project: a GUI editor, reading native Blender or Unreal project files, running their scripts and plugins, mobile, XR, and consoles. See [the gap analysis](docs/parity/gap-analysis.md) and the [GitHub milestones](https://github.com/chrischeng-c4/formora/milestones) for details.

## Capabilities

Every capability is registered once and exposed via both the CLI (`formora <domain> <verb>` / `formora ops run`) and MCP (`ops_search`, `ops_describe`, `ops_run`, `ops_batch`, `project_query`, `render`). See [Operations](docs/operations.md) and the [generated reference](docs/reference/operations.md).

- **Operation core & projects**: CLI, API, MCP, atomic batches and dry runs, version-control-friendly project folders, legacy scene migration, persistent undo/redo, crash recovery, locking/revision checks, scene hierarchy/rename/duplicate/collections/queries, geometry measurements, validation, headless views and auxiliary passes, and revision/image diffs.
- **Modeling & geometry**: polygon mesh topology and attributes, primitives, selection, transforms, proportional editing, snapping, extrude/inset/bevel/cut/cleanup/symmetrize/normals, exact CSG booleans, non-destructive modifiers (including subdivision, QEM decimation, and Surface Nets remesh), procedural node graphs, curve/text/volume meshing, sculpting with dynamic topology and multiresolution, UV unwrap/pack/check, vertex color/weight and texture painting, glTF/OBJ/STL/PLY interchange, and static model package import (main triangle and legacy d25 profiles).
- **Materials & rendering**: unified HDR rendering core, material node graphs, layered PBR shading, material functions and instances, texture assets and procedural textures, sun/point/spot/area lights, HDRI environment light, shadows, real-time GI/reflections, volumetric fog, TAA, lens effects, offline path tracer, denoising, normal/AO/curvature and lightmap baking, render passes and EXR output, color management, cluster LOD, GPU cluster culling, and image regression suites.
- **Animation & characters**: keyframes, curves, drivers, skeletons, LBS/DQS skinning, auto-weights, weight editing, FK/IK posing, constraints, shape keys, pose blending, NLA tracks, state machines, blend spaces, events, retargeting, root motion, glTF animation, and procedural gait.
- **Physics & effects**: rigid bodies, colliders, joints, queries, force fields, substeps, contact recording, character controller, ragdolls, cloth with pressure/wind, soft bodies, CPU/GPU particle graphs and collisions, gas/smoke/fire, FLIP liquids, Voronoi fracture and damage, and simulation caches/export.
- **Games & multiplayer**: fixed-tick runtime, rules, deterministic replay, events/timers, state machines, sandboxed WASM/WAT scripts, input mapping, follow/first-person cameras, collision/door/trigger and melee queries, navmesh and avoidance, behavior trees, perception, spatial audio and WAV mixdown, declarative game UI, save files, authoritative replication, client prediction/interpolation, and network diagnostics.
- **Worlds & scene generation**: tiled heightfield terrain, layers, hydraulic/thermal erosion, PCG graphs, scattering and instancing, world partition/streaming, HLOD proxies, physical atmosphere sky, time of day, volumetric clouds, weather states, height fog, water bodies, spline roads, procedural buildings, and f64 large world coordinates.
- **Image & video production**: timeline, shots, camera cuts, lens and camera motion, resumable render queues, motion blur, multichannel output, video encoding with audio, compositing graphs/color/keying, edit strips/transitions, audio mixing, 2D strokes and animation, feature point tracking, camera solve, and animated spline masks.
- **Production pipeline & delivery**: asset libraries, link/append/override, dependency queries, asset validation, USD/FBX/Alembic interchange, sandboxed WASM plugins, semantic diff and three-way merge, deterministic content cooking, packaging and headless execution, profiling stats/budgets/traces, headless CI, read-only preview windows and snapshots with overlays/annotations, and built-in agent guides (`guide.list`, `guide.show`).

## Static model packages and Swift integration boundary

- `formora model schema` prints the manifest, request, and receipt contracts (in `result`).
- `formora model import --manifest PATH --expected-manifest-sha256 HASH --output NEW_DIRECTORY` imports a static model package into a new directory without modifying any game save (use the exact SHA-256 of the manifest bytes for `HASH`). Both the main triangle profile and the legacy d25 profile are supported.
- The [CPU material project slice](docs/material-project.md) provides the separate bb025 static polygon profile with project-relative RGB8 PNG resources and UV sampling (`formora material schema`).
- The [Rust material renderer](docs/material-renderer.md) exposes an optional renderer for a caller's existing GPU pass.
- See the [CLI modeling and Swift import contract](docs/cli-modeling-swift-import.md) for the boundary with external Swift hosts.

## Quick start

Discover operations and read the built-in guides:

- `formora ops list`
- `formora guide list`
- `formora guide show --topic getting-started`
- See [`skills/formora/SKILL.md`](skills/formora/SKILL.md) and [`docs/guide/getting-started.md`](docs/guide/getting-started.md) for end-to-end headless agent workflows.

## Verification

```sh
cargo test --locked
cargo run --locked -- parity check --root .
cargo run --locked -- baseline check --root . --strict
```

`baseline check --root . --strict` exits `2` until the Blender/Unreal reference baseline is complete. Contract checks do not prove full product parity.
