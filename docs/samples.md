# End-to-End Sample Projects (1.0)

This document defines the five end-to-end sample projects in `acceptance/1.0/` required for issue `#205` (`1.0-01`) and Milestone `1.0` (`#11`). Each sample is built entirely through the `formora` CLI from an empty folder, uses only procedurally generated assets (zero external copyrighted files), and is verified numerically by `scripts/accept.sh 1.0`.

## Common Conventions

- **Units and axes**: metres, right-handed, Z up, radians in files (`_degrees` suffixes where authored in degrees), `f64` authoring data.
- **Rendering**: offscreen CPU rasterizer (`engine: "cpu"`) so verification is deterministic and runs without a GPU adapter.
- **Determinism**: every sample uses explicit seeds recorded in its `checklist.json`. `acceptance/1.0/case.py` rebuilds each sample twice into separate empty folders (`run_a/` and `run_b/`), asserts `diff.projects` reports `passed: true` (ignoring `revision`), and compares canonical SHA-256 hashes of `project.json` (excluding `revision`) plus every file under `assets/`.
- **Layout**: each sample lives under `acceptance/1.0/<sample>/` with:
  - `batch.json` — atomic `formora batch` script defining the sample project.
  - `checklist.json` — declared seeds, budgets, output targets, and numerical acceptance thresholds.
  - Additional declarative inputs where required (for example `world/flight.json`).

## Sample Matrix

| Sample | Folder | Seed | Primary Capabilities | Acceptance Criteria |
| --- | --- | --- | --- | --- |
| `prop` | `acceptance/1.0/prop/` | `1001` | Procedural mesh modeling, bevel, UV projection/packing, PBR material, procedural texture, glTF interchange, CPU render | Closed mesh (`closed: true`, `volume > 0`, `euler_characteristic == 2`), zero UV overlap (`overlap_area == 0.0`, `overlap_pairs == 0`, `out_of_bounds == 0`), glTF export and re-import match vertex count and world AABB within `1e-5` m, `validate.run` exit `0`, budget passes, reproducible project hash |
| `character` | `acceptance/1.0/character/` | `1002` | Biped rig template, procedural humanoid mesh, automatic skinning, cyclic gait generation (2-bone IK), shape key, CPU render | `rig.validate` passes, `anim.foot_slide` on `foot.L,foot.R` reports `max_slide < 0.005` m (5 mm) and exits `0`, `validate.run` exit `0`, budget passes, reproducible project hash |
| `game` | `acceptance/1.0/game/` | `1003` | `robot_course` game template, multiplayer replication config, deterministic fixed-tick simulation, headless bot completion, cooking and packaging | `play.run` with winning input log reaches `ended.outcome == "win"`, `net.simulate` with `2` clients for `1000` ticks reports identical state SHA-256 across server and both clients, `package.build` + `package.verify` + `package.run` pass, `validate.run` exit `0`, budget passes, reproducible project hash |
| `film` | `acceptance/1.0/film/` | `1004` | Multi-camera sequence with cuts, CPU frame rendering, procedural WAV synthesis, multi-track edit timeline, AVI mux/render, frame/audio probing | Video frame count and duration match timeline within `1` frame (`1/24` s), audio and video onset points match within `1` frame (`1/24` s), `audio.measure` detects the synthesized 440 Hz cue tone, `validate.run` exit `0`, budget passes, reproducible project hash |
| `world` | `acceptance/1.0/world/` | `1005` | Procedural fBm terrain, PCG scatter DAG, 2D cell grid partitioning, HLOD simplification, floating-point precision checks, memory-budgeted streaming traversal | `world.precision_check` passes, `world.traverse` crosses the full map and keeps `peak_resident_bytes <= budget_bytes` and `peak_heap_bytes <= peak_heap_limit_bytes` with `total_missing_cells == 0`, `validate.run` exit `0`, budget passes, reproducible project hash |

## Declared Budgets

Each sample stores a named `sample_1_0` budget via `budget.set` and verifies it via `budget.check` (exit `0`).

- **`prop`**: low-poly hero prop budget (`max_triangles: 5000`, `max_entities: 32`, `max_texture_bytes: 1048576`).
- **`character`**: rigged biped budget (`max_triangles: 20000`, `max_entities: 32`).
- **`game`**: `robot_course` budget (`max_triangles: 50000`, `max_entities: 128`).
- **`film`**: short-film stage budget (`max_triangles: 50000`, `max_entities: 64`).
- **`world`**: open-world authoring & streaming budgets:
  - Scene budget (`max_entities: 128`).
  - Streaming resident memory budget declared in `acceptance/1.0/world/checklist.json` (`budget_mib`, `load_radius_m`, `unload_radius_m`) and enforced by `world.traverse`.

## Audio/Video Sync Cue (`film`)

To test both early and late A/V drift without external media files, `film` constructs a 24 fps, 24-frame (1.0 s) timeline at 48,000 Hz stereo:

- **Frames `0..3`**: black lead-in frame sequence and digital silence (PCM amplitude `0`).
- **Frames `4..23`**: rendered scene frames from `cam_a` and `cam_b` paired with a procedurally synthesized 440 Hz sine wave tone starting exactly at sample `4 * (48000 / 24) = 8000` (with zero-clipping amplitude).

After `edit.render` writes `film.avi`, `acceptance/1.0/case.py` probes the container with `video.probe`, extracts frames and `audio.wav` with `video.extract_frames`, measures the cue audio with `audio.measure`, and verifies:

- `abs(probed_frames - timeline_frames) <= 1`
- `abs(probed_duration_s - timeline_duration_s) <= 1.0 / fps`
- `abs(audio_onset_s - video_onset_s) <= 1.0 / fps`

## Running Verification

```sh
ACCEPT_PYTHON=python3 FORMORA_BIN=/path/to/formora scripts/accept.sh 1.0
```

Every chain runs independently in its own temporary workspace under `case.work` and operates Formora strictly through the CLI binary. No step requires a GPU adapter.

## Limits and Errors

- Any missing batch script, checklist, or flight path file fails immediately during the chain's first step.
- Exit code `2` from `validate.run`, `rig.validate`, `anim.foot_slide`, `budget.check`, `world.precision_check`, or `package.verify` fails the corresponding step.
- Any difference in project content hash or `diff.projects` between the two fixed-seed rebuilds fails the determinism step.
- Rendering uses `engine: "cpu"` and small dimensions so the full suite runs fast and deterministically on macOS, Linux, and Windows CI.
