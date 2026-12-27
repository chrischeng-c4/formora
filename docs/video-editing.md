# Video Editing and Audio Mixing

This document specifies the multi-track non-linear video editing timeline, media import, transitions, audio mixdown, and AVI rendering implemented in `formora-core` and `formora-media`.

Implementation lives in:

- `crates/formora-core/src/edit_timeline.rs` — scene storage types (`MediaAssetDoc`, `EditTimelineDoc`, `EditClipDoc`, `EditTransitionDoc`), constants, and validation.
- `crates/formora-media/src/edit/mixer.rs` — deterministic `f32` audio mixer (linear-interpolation resampling, gain dB, unity-center equal-power panning, fades, audio crossfade, clipping detection).
- `crates/formora-media/src/edit/compositor.rs` — linear-light video compositor (PNG/EXR/AVI frame decoding, nearest-frame speed mapping, alpha-over layering, `cross` and `wipe` transitions).
- `crates/formora-media/src/edit/operations.rs` — 8 registered CLI/MCP operations.

## Units, Axes, and Conventions

- **Time:** zero-based integer frame index with rational frame rate `fps_num / fps_den` (default `24 / 1`).
- **Frame-to-sample mapping (exact rational integer arithmetic):**
  `sample_index = (frame * sample_rate * fps_den) / fps_num` (using `u128`).
  For example, `96` frames at `24/1` fps and `48000` Hz produces exactly `192,000` stereo sample frames; frame `48` starts at exact sample index `96,000`.
- **Dimensions:** `width x height` pixels (`1..=8192`, default `640 x 360`).
- **Track naming and ordering:**
  - Video tracks begin with `v` or `V` (e.g. `v1`, `v2`). Sorted deterministically by prefix and trailing numeric suffix (`v1` < `v2` < `v10`). Higher tracks composite over lower tracks using linear-light Porter-Duff alpha-over.
  - Audio tracks begin with `a` or `A` (e.g. `a1`, `a2`). All audio tracks sum in `f32` at `edit.sample_rate`.
  - Gaps render opaque black (`[0, 0, 0, 1]`) for video and silence (`0.0`) for audio.
- **Color space:**
  - PNG inputs are decoded from IEC 61966-2-1 sRGB to linear light (`formora_core::image::srgb_u8_to_linear_rgba`).
  - OpenEXR inputs are already linear `f32`.
  - Compositing, alpha-over, and `cross`/`wipe` transitions operate in linear light.
  - Output frames are encoded to sRGB `RGB8` (`formora_core::image::linear_to_srgb`) before muxing into RIFF `AVI ` (`MPNG` lossless PNG or `MJPG` Baseline DCT JPEG).
- **Audio mixing:**
  - Source audio is read from `scene.audio.sounds` (imported via `audio.import`, decoded by `formora-audio::wav`) or embedded PCM audio of an imported AVI (`scene.media_clips`).
  - Mixing runs in `f32` at `edit.sample_rate` (default `48000` Hz), stereo (2 channels).
  - Gain: `amp = libm::pow(10.0, gain_db / 20.0)` with `gain_db` in `-96.0..=24.0` (default `0.0`).
  - Equal-power panning (`pan` in `-1.0..=1.0`, default `0.0`):
    `angle = (pan + 1.0) * PI / 4.0`, `gain_l = sqrt(2) * cos(angle)`, `gain_r = sqrt(2) * sin(angle)`.
    At center (`pan = 0.0`), `gain_l = gain_r = 1.0` (unity center gain preserving mono amplitude and stereo balance); constant power holds across `[-1.0, 1.0]` (`gain_l^2 + gain_r^2 = 2.0`).
  - Speed (`0.1..=10.0`, default `1.0`): video selects nearest source frame (`source_start + floor((f - at) * speed)`); audio uses linear-interpolation resampling (`src_pos = (source_start_samples + rel_sample * speed) * src_rate / edit_rate`), changing pitch proportionally.
  - Fades: linear ramp over `fade_in_frames` at clip start and `fade_out_frames` at clip end.
  - Clipping: samples with `|s| > 1.0` (`> 0 dBFS`) are clamped to `[-1.0, 1.0]`, counted in `clipped`, and reported with warning `audio.clipped`. Output WAV is canonical PCM16 stereo via `formora_audio::wav::encode_wav_stereo`.
- **Transitions:**
  - `cross` and `wipe` apply to video tracks; `audio_crossfade` applies to audio tracks.
  - For two adjacent clips (`from.at + from.frames == to.at`), the transition window is centered on the cut (`start_frame = to.at - frames / 2`, `end_frame = start_frame + frames`). Source frames outside a clip's span clamp to its boundary frame during the centered blend.
  - For two clips already overlapping by exactly `frames`, the transition window is the overlap `[to.at, from.at + from.frames)`.
  - At transition offset `k` in `0..frames`, progress is `t = (k + 0.5) / frames`:
    - `cross`: linear blend `from * (1.0 - t) + to * t`.
    - `wipe`: horizontal left-to-right cut; pixels with `(x + 0.5) / width < t` take `to`, else `from`.
    - `audio_crossfade`: equal-power fade `from * cos(t * PI / 2) + to * sin(t * PI / 2)`.
- **Clip splitting:**
  - `edit.split_clip` splits a clip at timeline frame `frame` strictly inside `(clip.at, clip.at + clip.frames)`.
  - Left clip keeps `clip.id`, `at = clip.at`, `frames = frame - clip.at`, `source_start = clip.source_start`, `fade_in_frames = clip.fade_in_frames`, `fade_out_frames = 0`.
  - Right clip receives a new deterministic ID (`c1`, `c2`, ...), `at = frame`, `frames = clip.at + clip.frames - frame`, `source_start = clip.source_start + round((frame - clip.at) * clip.speed)`, `fade_in_frames = 0`, `fade_out_frames = clip.fade_out_frames`.
- **Reproducibility:** all math uses `libm`, collections use `BTreeMap`/`BTreeSet`, auto-generated clip IDs are sequential (`c1`, `c2`, ...), and repeated renders produce byte-identical output.

## Limits

| Rule | Limit |
|---|---|
| `width`, `height` | `1..=8192` pixels |
| `fps_num`, `fps_den` | `>= 1`, `fps_num <= 1000 * fps_den` |
| `sample_rate` | `1..=384_000` Hz (default `48000`) |
| `frames` per clip / edit | `1..=1_000_000` |
| `speed` | Finite, `0.1..=10.0` (default `1.0`) |
| `gain_db` | Finite, `-96.0..=24.0` dB (default `0.0`) |
| `pan` | Finite, `-1.0..=1.0` (default `0.0`) |
| `quality` (MJPEG) | `1..=100` (default `90`) |
| `media_clips` per project | `<= 1_024` |
| `edits` per project | `<= 256` |
| `clips` per edit | `<= 4_096` |
| `transitions` per edit | `<= 2_048` |
| AVI file size | `< 2 GiB` (`2_147_483_648` bytes) |

## Operations

| Operation | Effect | Project | Purpose |
|---|---|---|---|
| `edit.create` | `edit` | required | Create an edit timeline with FPS, resolution, and sample rate. |
| `media.import` | `edit` | required | Import an AVI (`MJPG`/`MPNG`) or ordered PNG/EXR frame folder into content-addressed `assets/`. |
| `edit.add_clip` | `edit` | required | Place a media or audio clip onto a track (rejects same-track overlap and out-of-range source). |
| `edit.split_clip` | `edit` | required | Split a clip into two contiguous clips at a timeline frame. |
| `edit.update_clip` | `edit` | required | Trim, move, or update speed, gain, pan, and fades on an existing clip. |
| `edit.add_transition` | `edit` | required | Add a `cross`, `wipe`, or `audio_crossfade` transition between two clips on the same track. |
| `audio.mixdown` | `external` | required | Mix all audio tracks to stereo PCM16 WAV and return `samples`, `peak`, `rms`, and `clipped`. |
| `edit.render` | `external` | required | Composite video tracks, mix audio tracks, and write RIFF `AVI ` (`png` or `mjpeg`). |

## Storage in `project.json`

- `media_clips`: map of media ID to `MediaAssetDoc` (omitted when empty).
- `edits`: map of edit ID to `EditTimelineDoc` (omitted when empty).
- Imported WAV assets continue to live in `audio.sounds` via `audio.import`.

## Error and Warning Codes

| Code | Kind | Meaning |
|---|---|---|
| `audio.clipped` | warning | Output samples exceeded `0 dBFS` (`|s| > 1.0`) and were clamped. |
| `edit.clip_not_found` | error | No clip with this ID exists in the edit timeline. |
| `edit.exists` | error | An edit timeline already has this ID. |
| `edit.invalid_parameter` | error | An edit timeline, clip, track, or transition parameter is invalid or out of range. |
| `edit.not_found` | error | No edit timeline has this ID. |
| `edit.overlap` | error | Two clips overlap on the same track without a transition (`revision` unchanged). |
| `edit.source_out_of_range` | error | The clip source range exceeds the length of its media or audio asset. |
| `media.exists` | error | A media clip already has this ID. |
| `media.not_found` | error | No media clip has this ID. |
| `media.unsupported_format` | error | The imported media format is not supported (use an AVI file or a PNG/EXR frame directory). |
