# Audio: spatial sound, bus mixing, events, and offline rendering

Formora handles sound buffers, WAV I/O, spatialization, bus mixing, and measurement in
`crates/formora-audio` (depending only on `formora-core`). Headless simulation-driven offline
rendering (`audio.render`) is registered by `crates/formora-game` and delegates mixing and
WAV encoding to `crates/formora-audio`.

## Conventions and limits

- **Units**: metres (distance/position), seconds (time/duration), decibels (`gain_db`),
  decibels relative to full scale (`dBFS`), Hertz (`sample_rate`, `dominant_hz`).
- **Axes**: right-handed Z-up (`+X` forward, `-Y` right, `+Z` up at identity quaternion), matching
  `docs/game.md`.
- **Silence floor**: `dBFS` values clamp silence (`<= 1e-6` linear) to `-120.0` dBFS so JSON
  outputs remain finite (no `-Infinity`).
- **Reproducibility**: all trigonometry, roots, logarithms, and powers use `libm`. Buses, sounds,
  and events are stored in sorted `BTreeMap`s. Voices are ordered deterministically by
  `(start_frame, seq)`. WAV headers carry no timestamps or random metadata, so repeated runs with
  the same input produce byte-identical WAV SHA-256 digests.
- **No unsafe code**: `crates/formora-audio` inherits `[lints] workspace = true`
  (`unsafe_code = "forbid"`) and uses a pure safe-Rust RIFF/WAVE reader and writer with no new
  third-party crates.
- **Scope**: offline rendering and measurement only. Live speaker playback, reverb/filter effects,
  compressed codecs (MP3/Ogg), Doppler/HRTF/occlusion, and procedural sound graphs are out of scope.

| Parameter | Default | Limit | Error |
|---|---|---|---|
| Input WAV file size | - | `<= 256 MiB` (268,435,456 bytes) | `audio.too_large` |
| Input WAV format | - | PCM16, PCM24, IEEE float32 (incl. extensible) | `audio.unsupported_format` |
| Input WAV channels | - | `1` (mono) or `2` (stereo) | `audio.unsupported_format` |
| Input WAV sample rate | - | `1..=384_000` Hz | `audio.unsupported_format` |
| Output WAV format | `pcm16` | `pcm16` or `float32`, stereo `48000` Hz | `input.invalid` |
| Output WAV size | - | `<= 256 MiB` (checked before allocation) | `audio.too_large` |
| Sound assets per project | - | `<= 1_024` | `limit.exceeded` |
| Mixing buses per project | - | `<= 256` (`master` root) | `limit.exceeded` |
| Bus / event gain (`gain_db`) | `0.0` dB | `-120.0..=24.0` dB | `input.invalid` |
| Event bindings per project | - | `<= 1_024` | `limit.exceeded` |
| `ref_distance` | `1.0` m | finite `> 0` | `input.invalid` |
| `max_distance` | `100.0` m | finite `> 0` | `input.invalid` |
| `max_voices` | `8` | `1..=256` | `input.invalid` |

## Operations

| Operation | Effect | CLI alias | Crate | Purpose |
|---|---|---|---|---|
| `audio.import` | `edit` | `formora audio import` | `formora-audio` | Validate and import a WAV file as a content-addressed asset |
| `audio.set_bus` | `edit` | `formora audio set-bus` | `formora-audio` | Configure a bus parent and gain in dB (rejects cycles) |
| `audio.set_event` | `edit` | `formora audio set-event` | `formora-audio` | Bind a game event name to a sound asset, bus, attenuation, and voice limit |
| `audio.measure` | `query` | `formora audio measure` | `formora-audio` | Measure per-channel peak dBFS, RMS dBFS, and dominant Hz over a WAV window |
| `audio.render` | `external` | `formora audio render` | `formora-game` | Run headless play and mix triggered events into a 48 kHz stereo WAV |

Examples:

```sh
formora audio import --project course.formora --id beep --file beep.wav
formora audio set-bus --project course.formora --id sfx --parent master --gain-db -6
formora audio set-event --project course.formora --on door.opened --sound beep --bus sfx --attenuation inverse --max-voices 8
formora audio render --project course.formora --ticks 600 --seed 7 --output mix.wav
formora audio measure --file mix.wav --start 0 --duration 1
```

## Signal model

### Resampling and event timing

- Input audio is resampled to `48000` Hz using linear interpolation.
- An event emitted at zero-based tick `k` starts at sample frame
  `round(k * 48000 / tick_rate)`. At `60` Hz, tick `60` starts at sample frame `48000`.
- `audio.render` always writes the full requested `ticks / tick_rate` duration, even if a game
  end condition triggers earlier.

### Spatialization and attenuation

- The listener defaults to `scene.active_camera` (or the origin facing `+X` if unset). An explicit
  `listener` entity ID overrides the default.
- Distance `d = ||source - listener||`:
  - `inverse`: `ref_distance / max(d, ref_distance)` (`ref_distance` defaults to `1.0` m; doubling
    from `1.0` m to `2.0` m lowers RMS by `6.0206` dB).
  - `linear`: `1.0` for `d <= ref_distance`, `0.0` for `d >= max_distance`, linear ramp in between.
  - `none`: constant `1.0` (stereo input preserves original left/right channels).
- Spatialized sources (`inverse` or `linear`) are mixed to mono before equal-power stereo panning:
  - `pan = clamp(dot(normalize(source - listener), listener_right), -1.0, 1.0)`
  - `angle = (pan + 1.0) * PI / 4.0`
  - `gain_left = cos(angle)`, `gain_right = sin(angle)`
  - Straight ahead (`pan = 0`): `-3.0103` dBFS on both channels.
  - Due right (`pan = +1`): left channel is silent (`< -60` dBFS).

### Bus hierarchy and voice limits

- `"master"` is the implicit root bus (`gain_db = 0.0`, no parent). Assigning a parent to
  `"master"` or creating any cycle fails with `audio.bus_cycle`.
- Linear bus gain is `10^(gain_db / 20)` multiplied up the parent chain to `"master"`.
- Each event binding enforces `max_voices`. When a new trigger would exceed `max_voices`, the
  oldest active voice is stopped at the new trigger's `start_frame`.

### Output clipping and measurement

- When writing `pcm16`, samples outside `[-1.0, 1.0]` (`> 0` dBFS) are clamped, counted in
  `clipped_samples`, and reported via warning `audio.clipped`.
- `audio.measure` computes per-channel `peak_dbfs`, `rms_dbfs`, and `dominant_hz` using a
  Hann-windowed radix-2 FFT (zero-padded for resolution, capped at 65,536 samples) with parabolic
  peak interpolation on log magnitudes.

## Storage in `project.json`

Audio authoring data lives in the optional top-level `audio` section of `project.json`:

- `audio.sounds`: map of sound ID to `{ asset, size_bytes, sample_rate, channels, frames, duration_seconds }`.
- `audio.buses`: map of bus ID to `{ parent?, gain_db }`.
- `audio.events`: map of event name to `{ sound, bus, attenuation, ref_distance, max_distance, gain_db, max_voices }`.

The section is omitted when empty so projects without audio remain byte-identical.

## Errors and warnings

| Code | Kind | Meaning |
|---|---|---|
| `audio.unsupported_format` | error (exit 1) | Unsupported WAV format, bit depth, channel count, or sample rate. |
| `audio.truncated` | error (exit 1) | WAV header, chunk, or data payload is truncated or incomplete. |
| `audio.too_large` | error (exit 1) | Input or output WAV exceeds the 256 MiB limit. |
| `audio.unknown_sound` | error (exit 1) | Event binding references a sound ID that is not imported. |
| `audio.bus_cycle` | error (exit 1) | Bus parent relationships form a cycle or attempt to reparent `master`. |
| `audio.clipped` | warning | Output samples exceeded 0 dBFS and were clamped when writing `pcm16`. |

## Implementation files

- `crates/formora-core/src/audio.rs`
- `crates/formora-audio/src/lib.rs`
- `crates/formora-audio/src/wav.rs`
- `crates/formora-audio/src/dsp.rs`
- `crates/formora-audio/src/mixer.rs`
- `crates/formora-audio/src/operations.rs`
- `crates/formora-game/src/operations.rs`
- `crates/formora-game/src/template.rs`
