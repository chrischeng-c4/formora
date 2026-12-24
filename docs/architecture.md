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

An operation is the only way to change or query a project. It is registered once, with:

| Part | Meaning |
|---|---|
| `name` | `domain.verb`, for example `mesh.bevel`. Stable after a release. |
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
{"ok": true, "operation": "mesh.bevel", "revision": 12, "changes": {"meshes": {"changed": ["seat"]}}, "result": {}, "warnings": []}
{"ok": false, "operation": "mesh.bevel", "error": {"code": "mesh.not_found", "message": "mesh \"seet\" does not exist", "path": "/mesh", "hint": "did you mean \"seat\"?"}}
```

| Exit code | Meaning |
|---|---|
| 0 | The operation succeeded |
| 1 | The operation failed. The project did not change. |
| 2 | A check ran and found problems (`validate`, `diff`, `parity check`) |
| 64 | The command line is wrong |

Common options: `--dry-run` (report the changes, save nothing), `--expect-revision N` (fail if someone else changed the project), and `seed` in each random operation.

## Project

A project is a folder, for example `chair.formora/`:

- `project.json`: the scene document with `schema_version` and `revision`. It is sorted and formatted for version control.
- `assets/<sha256>`: large immutable data (mesh buffers, images, sound, simulation caches), stored by content.
- `history/`: the journal for undo and redo. It survives a restart. It has a size limit and can be deleted.

A save writes new files, syncs them, and then replaces `project.json`. A crash leaves the old or the new state, never a mixture.
One process writes at a time. Reading takes no lock. Old schema versions migrate on load, and each migration has a test with a real old file.

Conventions: metres, right-handed, Z up, radians in files with explicit `_degrees` fields where a person writes them, f64 for authoring data and f32 on the GPU.

## Crates

| Crate | Owns | Depends on |
|---|---|---|
| `formora-core` | Operations, project, scene, transforms, validation, history, queries | – |
| `formora-mesh` | Topology, editing, modifiers, curves, sculpting, UV, procedural geometry | core |
| `formora-render` | Materials, textures, real-time renderer, path tracer, baking, image comparison | core, mesh |
| `formora-anim` | Curves, skeletons, constraints, blending, retargeting | core, mesh |
| `formora-physics` | Rigid bodies, cloth, particles, fluids, fracture, caches | core, mesh |
| `formora-world` | Terrain, scattering, streaming, sky, water | core, mesh, physics |
| `formora-game` | Fixed-tick runtime, scripting, AI, audio, game UI, networking | core, anim, physics, world |
| `formora-media` | Timeline, frame queue, compositing, video and sound editing | core, render, anim |
| `formora-io` | glTF, USD, FBX, OBJ, STL, PLY, Alembic | core, mesh, anim |
| `formora` (CLI) | Binary, MCP server, preview window | all |

A crate registers its own operations. No crate below the CLI parses command lines or opens a window.
Crates may use permissively licensed libraries (MIT, Apache-2.0, BSD, ISC, Zlib) for GPU access, physics, codecs and file formats.

## Checking a result

An agent, a test and `scripts/accept.sh` use the same tools:

- `query` returns selected facts with filters and paging. It does not dump the project.
- `measure` returns bounds, distances, areas, volumes, angles and counts.
- `validate` reports broken references, non-manifold geometry, inverted normals, overlapping UVs and exceeded budgets.
- `render` writes offscreen images: color, depth, normals, object IDs, wireframe, and a contact sheet of several views.
- `diff` compares two revisions or two images with a stated tolerance.

Acceptance compares measurable results with fixed tolerances. It does not require output that is bit-identical to another product.
