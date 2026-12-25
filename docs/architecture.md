# Architecture

Status: adopted on 2026-12-24. The parts marked with an issue in the roadmap are not built yet.
`docs/parity/capabilities.json` records what exists.

## Who uses it

The user of Formora is an agent with a shell or an MCP client. That decides the design:

- An agent cannot see a viewport. It needs queries, measurements, validation and rendered images on demand.
- An agent pays for each word that it reads. Discovery is a search, not a list of 300 tools.
- An agent retries. Each edit is atomic, names the revision that it changed, and can be undone.
- An agent writes text. Node graphs, state machines, timelines and materials are JSON documents.

## Operations

An operation is the only way to change or query a project. [Operations](operations.md) says how to use one and how to write one.
It is registered once, with:

| Part | Meaning |
|---|---|
| `name` | `domain.verb` in snake case, for example `mesh.loop_cut`. Stable after a release. The CLI alias uses hyphens: `formora mesh loop-cut`. |
| `summary` | One sentence for search results |
| `effect` | `query`, `edit` or `external` (writes files outside the project, or uses the GPU) |
| input and output | Rust types. Their JSON Schema is generated, with units and defaults in field descriptions. |
| `examples` | Complete inputs. A test runs each one. |

The frontends are generated from this registration:

```sh
formora ops list [--domain mesh] [--search "round edges"]
formora ops describe mesh.bevel
formora ops run mesh.bevel --project chair.formora --input '{"mesh":"seat","width":0.01}'
formora mesh bevel --project chair.formora --mesh seat --width 0.01    # the same operation
formora batch --project chair.formora --input -                        # many operations, all or nothing
```

MCP has a small fixed set of tools: `ops_search`, `ops_describe`, `ops_run`, `ops_batch`, `project_query` and `render`.
`render` returns the image itself, so that the agent can look at it.

### Result

Standard output has exactly one JSON document. Logs go to standard error.

```json
{"ok": true, "operation": "mesh.bevel", "revision": 12, "changes": {"mesh_assets": {"changed": ["seat"]}}, "result": {}, "warnings": []}
{"ok": false, "operation": "mesh.bevel", "error": {"code": "mesh.not_found", "message": "mesh \"seet\" does not exist", "path": "/mesh", "hint": "did you mean \"seat\"?"}}
```

| Exit code | Meaning |
|---|---|
| 0 | The operation succeeded |
| 1 | The operation failed. The project did not change. |
| 2 | A check ran and found problems (`validate`, `diff`, `parity check`). `ok` is `true` and `result.passed` is `false`. |
| 64 | The command line is wrong |

An operation that can run long takes a bound (`max_frames`, `max_ticks` or `time_budget_seconds`), saves its progress, and continues when it is called again.
An MCP client never waits without a limit.

Common options: `--dry-run` (report the changes, save nothing), `--expect-revision N` (fail if someone else changed the project), and `seed` in each random operation.

## Project

A project is a folder, for example `chair.formora/`:

- `project.json`: the scene document with `schema_version` and `revision`. It is sorted and formatted for version control.
- `assets/<sha256>`: large immutable data (mesh buffers, images, sound, simulation caches), stored by content.
- `history/`: the journal for undo and redo. It survives a restart. It has a size limit and can be deleted.

A save writes new files, syncs them, and then replaces `project.json`. A crash leaves the old or the new state, never a mixture.
One process writes at a time, and it holds the lock only during a write. Reading takes no lock.
[Project](project.md) has the exact layout, the limits and the reasons.
`formora serve` keeps a project in memory and accepts requests on standard input or a local socket that only the user can open. It opens no network port. `project.migrate` turns the old scene file into a folder, and each migration has a test with a real old file.

Conventions: metres, right-handed, Z up, radians in files with explicit `_degrees` fields where a person writes them, f64 for authoring data and f32 on the GPU.

Reproducibility: a saved result is the same on every platform. It uses `libm` for sine, power and similar functions, because the system versions differ.
GPU images are compared with a tolerance. The CPU rasterizer and the path tracer repeat exactly on one platform.

## Crates

| Crate | Owns | Depends on |
|---|---|---|
| `formora-core` | Operations, project, scene, shared data types, transforms, history, queries | – |
| `formora-mesh` | Topology, editing, modifiers, curves, sculpting, UV, procedural geometry | core |
| `formora-render` | Real-time renderer, CPU rasterizer, path tracer, material compiler, baking, image comparison | core, mesh |
| `formora-anim` | Curves, skeletons, constraints, blending, retargeting | core, mesh |
| `formora-physics` | Rigid bodies, cloth, particles, fluids, fracture, caches | core, mesh |
| `formora-world` | Terrain, scattering, streaming, sky, water | core, mesh |
| `formora-audio` | Sound buffers, WAV files, mixing, spatial sound | core |
| `formora-game` | Fixed-tick runtime, scripting, AI, game UI, networking, ragdolls | core, mesh, anim, physics, world, audio |
| `formora-media` | Timeline, frame queue, compositing, video editing, strokes, tracking | core, render, anim, audio |
| `formora-io` | glTF, USD, FBX, OBJ, STL, PLY, Alembic | core, mesh, anim |
| `formora-plugin` | Sandboxed WASM operations that a project loads | core |
| `formora` (CLI) | Binary, MCP server, preview window, composition of all crates | all |

A crate registers its own operations in a function that `formora` calls by name. No crate below the CLI parses command lines or opens a window.
A crate exists only when it has code. Today these are core, mesh, [io](io.md), render, [physics](physics.md), [anim](animation.md), game and the CLI, each in `crates/<name>/`.
Crates may use permissively licensed libraries (MIT, Apache-2.0, BSD, ISC, Zlib) for GPU access, physics, codecs and file formats.

### Where the code is today

| Module | Crate | Why it is there |
|---|---|---|
| `operation`, `error`, `schema` | `formora-core` | The registry, the error codes and the check of an input. Every crate registers through them. |
| `operations` | each crate | The operations of that crate. The one in `formora` also calls the registration of each crate and generates the reference. |
| `project` | `formora-core` | The project folder: document, assets, history, lock and migration. The command line, MCP and `serve` use the same code. |
| `command_line` | `formora` | The commands made from the registry. Only a frontend parses arguments. |
| `files` | `formora-core` | Whether two paths are one file. Every writer of an output needs it. |
| `json`, `transforms`, `scene_store` | `formora-core` | Every crate reads scenes, places entities and refuses duplicate keys. `json` also holds `Flag`, a JSON boolean with one permitted value. |
| `evaluated` | `formora-core` | [The evaluated scene](evaluated-scene.md). Each crate registers its evaluators, and the renderer and the exporters read the result. |
| `scene` | `formora-core` | The document, its validation, commands and undo |
| `mesh`: `MeshAsset`, its parts, `mesh::editing`, validation | `formora-core` | A scene contains them. `mesh::editing` is stored selection data, not an algorithm. |
| `mesh::topology`: `Mesh`, its edits, layers, encoding and conversion | `formora-core` | [Scenes will contain it](mesh.md). An edit must keep the private links between elements correct. |
| `queries`, `check`: walks over a `Mesh` and its validation | `formora-mesh` | Algorithms that need only the public interface of `Mesh` |
| `mesh`: `Tessellate`, `Tessellation` and its parts | `formora-mesh` | Triangulation is an algorithm. Later editing goes here too. |
| `surfaces`: the triangles of any scene geometry | `formora-mesh` | Drawing and ray casts both start from them |
| `geometry`, `headless` | `formora-render` | CPU vertices, camera, picking and their diagnostics |
| `core`: `extract`, `gpu`, `unified.wgsl`, `unlit.wgsl` | `formora-render` | Unified 3-layer rendering core (CPU extraction, GPU resources & batch splitting, `Rgba16Float` HDR pass graph, centralized `create_render_pipeline`) |
| `glb` | `formora-render` | GLB binary import/conversion into scene data, kept outside the renderer core |
| `preview`: `Renderer`, prepared snapshots, `render_png` | `formora-render` | Offscreen drawing, or drawing to a window that the caller owns, using `core` shaders and pipelines |
| `pbr_renderer` without `window_glb` | `formora-render` | PBR drawing and camera utilities (re-exports `glb`) |
| `material_renderer` | `formora-render` | Drawing in the render pass of a caller, using `core/unlit.wgsl` and centralized pipeline creation |
| `material_project` with `render_data` | `formora-render` | `material_renderer` draws a checked project, so the check cannot be above it |
| `preview`: `Playback`, `run`; `pbr_renderer`: `window_glb`, `preview_glb` | `formora` | They serve the preview windows |
| `main`, `agent`, `parity`, `baseline` | `formora` | Command line, MCP and repository checks |
| `session` | `formora` | It answers `inspect` and `apply` with triangulation results, so it cannot be in core |
| `runtime` with `motion`, `occluders`, `planar`, `strike`, `surface`, `visibility`, `weather` | `formora` | Waits for `formora-game` and `formora-anim`. `PreparedScene` needs triangles, so it cannot be in core. |
| `usd`, `model_package` | `formora` | Wait for `formora-io` |

Rules that `tools/tests/test_workspace.py` checks:

- Formora crates depend on each other only as the table of crates above permits. This includes dependencies of tests.
- `formora-core`, `formora-mesh`, `formora-anim` and `formora-physics` do not reach `wgpu`, `winit`, `pollster` or `arboard`.
- A crate does not include source files of a crate above it with `include_str!` or `include_bytes!`.
  Otherwise each edit of the command line builds the renderer again.
- The root `Cargo.toml` is only a workspace. It states each version once in `[workspace.dependencies]`,
  and the lints that all crates share forbid unsafe code.

Features `render` and `preview` of `formora` turn on the features of the same name in `formora-render`. Both are off by default.

| Feature | `formora-render` adds | `formora` adds |
|---|---|---|
| none | CPU geometry and material projects | – |
| `render` | `wgpu`, `material_renderer` | – |
| `preview` (includes `render`) | `preview`, `pbr_renderer`, `pollster`, and `winit` for the type of the window that a caller passes | `winit`, `pollster` and `arboard` for its own windows |

#### Paths for Rust programs

A Rust program depends on `formora` and uses `formora::scene`, `formora::geometry`, `formora::preview` and so on.
`formora` exports the public modules of the lower crates again under these names, so a move between crates does not change a path.
The test `public_paths` fixes them. The names of the lower crates, and their `json` and `surfaces` modules, are not a stable interface.

One call needs an import, because Rust does not permit an inherent method on a type of another crate:

```rust
use formora::mesh::{MeshAsset, Tessellate};

fn triangle_count(asset: &MeshAsset) -> formora::scene::Result<usize> {
    Ok(asset.tessellate()?.triangles.len())
}
```

`tessellate` validates the asset first and returns the error of the validation.

#### Tests and fixtures

Tests of the binary and of the public paths are in `crates/formora/tests`. Unit tests stay beside their code.
`tests/fixtures` stays at the root of the repository, because several crates, the consumer and the Python tools read it.
`tests/fixtures/cli` has the recorded output of `scene init`, `inspect`, `apply` and `schema`.
After an intended change, record it again and review the difference:

```sh
FORMORA_RECORD_GOLDEN=1 cargo test --locked --test cli_golden
```

### How the crates work together

`formora-core` owns the data that several crates share: mesh buffers, materials, textures, lights, sky and water parameters, and cache channels.
The other crates own the behavior. `validate` and `measure` in core call checks that the other crates register.

A renderer must not know about skeletons or simulations. For a point in time, each crate can register an evaluator, for example skinning, a cloth cache or terrain streaming.
Core runs them in a fixed order and produces an `EvaluatedScene`: final meshes, instances, volumes, particles and strokes, with the previous positions for motion vectors.
The renderer, the exporters and `measure` read only the evaluated scene.

Large collections, for example a million plant instances or a streaming index, are stored in `assets/`, not in `project.json`.

## Checking a result

An agent, a test and `scripts/accept.sh` use the same tools:

- `query` returns selected facts with filters and paging. It does not dump the project.
- `measure` returns bounds, distances, areas, volumes, angles and counts.
- `validate` reports broken references, non-manifold geometry, inverted normals, overlapping UVs and exceeded budgets.
- `render` writes offscreen images: color, depth, normals, object IDs, wireframe, and a contact sheet of several views.
  Without a GPU it uses the CPU rasterizer, so that every machine and CI can check a picture.
- `diff` compares two revisions or two images with a stated tolerance.

Acceptance compares measurable results with fixed tolerances. It does not require output that is bit-identical to another product.
