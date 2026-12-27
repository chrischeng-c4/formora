# Render Queue, Resume, Motion Blur, and Video Encoding

This document specifies the offline frame render queue, crash-safe resume and verification, linear-light multi-subframe motion blur, and RIFF `AVI ` video encoding/probing/extraction implemented in `formora-media`.

Implementation lives in:

- `crates/formora-media/src/jpeg.rs` — clean-room safe-Rust Baseline DCT JPEG encoder and decoder (`MJPG`).
- `crates/formora-media/src/avi.rs` — clean-room safe-Rust RIFF `AVI ` muxer and demuxer (`MJPG` / `MPNG` video, PCM `s16le` audio).
- `crates/formora-media/src/render_queue.rs` — project snapshotting, atomic frame rendering, SHA-256 tracking, verification, and linear-light multi-subframe motion blur.
- `crates/formora-media/src/operations.rs` — registered CLI/MCP operations.

## Units, Axes, and Conventions

- **Space:** metres, right-handed, Z up (matching `docs/sequence.md` and `formora-render`).
- **Time:** zero-based integer frame index with rational frame rate `fps_num / fps_den`.
- **Frame range:** half-open `[start, end)` (defaults to `[0, sequence.frames)`).
- **Frame naming:** zero-padded 6-digit filenames inside `<job>/frames/` (`000000.exr`, `000000.png`, ...).
- **Video frame extraction:** writes `000000.png`, ... (and `audio.wav` when an audio stream is present).
- **Color space:**
  - `exr` stores linear 32-bit float OpenEXR 2.0 layers (`color`, `depth`, `normal`, `albedo`, `object_id`, `position`, `unlit`, `wireframe`, etc.) in requested order.
  - `png` stores display-referred RGBA8 with the project's `color_view` transform applied (`standard`, `agx`, or `raw`, exposure, white balance). Only the `color` pass is permitted for `png`.
- **Motion blur:** offline multi-subframe accumulation averages `samples_per_frame` linear-light subframes across the shutter interval `[t_frame, t_frame + (shutter_degrees / 360.0) * frame_dt]`. Real-time motion-vector postfx blur (`0.3-11`) is explicitly disabled during subframe accumulation.

## Job Folder Layout

`render_queue.create` creates a self-contained job folder:

- `job.json` — immutable job configuration, source revision, FPS, range, passes, format, sampling, and engine.
- `snapshot/project.json` — snapshot of the source project's document at creation time.
- `snapshot/assets/` — copy of the source project's immutable `assets/` files so subsequent edits to the source project never affect this job.
- `state.json` — per-frame SHA-256 checksums (`frames`) and failure messages (`failed`), updated atomically after each frame.
- `frames/` — rendered frame files written via sibling temp file, `sync_all()`, and atomic `rename()`.

## Video Container and Codecs

- **Container:** RIFF `AVI ` with `hdrl` (`avih`, video `strl`/`strh`/`strf`, optional audio `strl`/`strh`/`strf`), `movi` (`00dc` video chunks, `01wb` PCM `s16le` audio chunks), and `idx1` index.
- **Video codecs:**
  - `mjpeg` (FourCC `MJPG`): Baseline DCT JPEG (YCbCr 4:4:4 `SOF0`, Annex K quantization scaled by `quality: 1..=100`, Annex K Huffman tables).
  - `png` (FourCC `MPNG`): lossless PNG payload per frame (0 per-pixel round-trip difference).
- **Audio codec:** uncompressed PCM `s16le` (`wFormatTag = 0x0001`), muxed from WAV files read by `formora-audio`.

## Limits

| Rule | Limit |
|---|---|
| Frame `width`, `height` | `1..=8192` pixels |
| `samples_per_frame` | `1..=64` |
| `shutter_degrees` | Finite, `0.0..=360.0` (default `180.0`) |
| `quality` (MJPEG) | `1..=100` (default `90`) |
| `fps_num`, `fps_den` | `>= 1`, `fps_num <= 1000 * fps_den` |
| AVI file size | `< 2 GiB` (`2_147_483_648` bytes) |
| Frame format vs passes | `png` accepts only `["color"]`; use `exr` for any additional passes |

## Operations

| Operation | Effect | Project | Purpose |
|---|---|---|---|
| `render_queue.create` | external | required | Snapshot project revision and create job folder (`job.json`, `snapshot/`, `state.json`). |
| `render_queue.run` | external | none | Render pending or hash-mismatched frames, optionally bounded by `max_frames`. |
| `render_queue.status` | query | none | Report `done`, `pending`, and `failed` counts and frame indices. |
| `render_queue.verify` | query | none | Verify every frame exists and matches its recorded SHA-256 (`result.passed: false`, exit 2 on mismatch). |
| `video.encode` | external | none | Encode a frame directory and optional WAV into an `AVI ` file (`mjpeg` or `png`). |
| `video.probe` | query | none | Inspect an `AVI ` file's container, codec, dimensions, frame count, FPS, duration, and audio metadata. |
| `video.extract_frames` | external | none | Decode an `AVI ` file into `000000.png`.. frames and `audio.wav` (when audio exists). |

## Error Codes

| Code | Meaning |
|---|---|
| `render_queue.invalid_setting` | A render queue dimension, frame range, sample count, shutter angle, or engine setting is invalid or out of range. |
| `render_queue.not_found` | No render queue job exists at the provided path. |
| `render_queue.unsupported_pass_format` | A non-`color` pass was requested with the `png` frame format. |
| `render.no_adapter` | `--engine gpu` was requested when no GPU adapter is available. |
| `video.corrupt` | The AVI file or compressed frame stream is missing, truncated, or malformed. |
| `video.too_large` | The AVI output would exceed the 2 GiB size limit. |
| `video.unsupported_codec` | A video codec other than `mjpeg` or `png` was requested or encountered. |
