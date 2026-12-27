# Image comparison and render regression suite

Formora compares rendered images with numerical error metrics (`image.compare`) and runs deterministic regression suites from operation manifests (`render.suite`).

Conventions: metres, right-handed axes, **Z up**. Metrics are deterministic across platforms (computed in `f64` using `libm`).

## Operations

- `image.compare` (`formora image compare`): compare two PNG or linear OpenEXR images with `rmse`, `mean_rel`, `max_abs`, or `ssim`, and optionally write a difference PNG.
- `render.suite` (`formora render suite`): run a JSON manifest of scene-building operations, render each case, compare against its reference image (or update references with `--update-reference`), and output a JSON report.

## Exit codes

Follows [Architecture](architecture.md):

| Exit code | Meaning |
|---|---|
| 0 | Check passed (`ok: true`, `result.passed: true`), or `--update-reference` completed without error |
| 1 | Error (`ok: false`), for example `image.size_mismatch`, `image.invalid`, `render.size_limit`, or `limit.exceeded` |
| 2 | Check ran and exceeded threshold / failed at least one case (`ok: true`, `result.passed: false`) |
| 64 | Wrong command line |

## `image.compare`

```sh
formora image compare --a realtime.exr --b offline.exr --metric mean_rel --max 0.05 --diff diff.png
```

| Field | Default | Meaning |
|---|---|---|
| `a` | required | Path to the candidate image (`.png` or uncompressed scanline `.exr`) |
| `b` | required | Path to the reference image (`.png` or uncompressed scanline `.exr`) |
| `metric` | `"rmse"` | Metric used for pass/fail: `"rmse"`, `"mean_rel"`, `"max_abs"`, or `"ssim"` |
| `max` | none | Maximum allowed value for the selected metric (inclusive) |
| `min` | none | Minimum allowed value for the selected metric (inclusive) |
| `diff` | none | Optional path to write an RGBA8 PNG visualizing per-pixel absolute difference |

### Image formats and value space

- **PNG**: decoded without stripping 16-bit precision. 8-bit channels are normalized via `v / 255.0`; 16-bit channels via `v / 65535.0` into `0.0..=1.0`. Grayscale expands to RGB.
- **OpenEXR (`.exr`)**: pure-Rust reader/writer for uncompressed scanline OpenEXR 2.0 files (`HALF` and `FLOAT` channels, `R`/`G`/`B`, optional `A` defaulting to `1.0`). Values are compared directly in linear float space without gamma encoding or clamping.

File format is detected from the `.exr` extension or OpenEXR magic bytes (`76 2f 31 01`).

### Metrics

All metrics are computed in `f64` over the RGB channels (`R`, `G`, `B`) of every pixel:

| Metric | Formula | Identical images |
|---|---|---|
| `rmse` | `sqrt(mean((a - b)^2))` | `0.0` |
| `mean_rel` | `mean(|a - b|) / (mean(b) + 1e-3)` | `0.0` |
| `max_abs` | `max(|a - b|)` | `0.0` |
| `ssim` | Mean structural similarity over luminance (`0.2126 R + 0.7152 G + 0.0722 B`) with `C1 = 0.01^2`, `C2 = 0.03^2` on `8x8` windows (or full image if smaller than `8x8`) | `1.0` |

When neither `max` nor `min` is supplied, `image.compare` reports all metrics and sets `passed: true`.

### Result fields

- `passed`: boolean (`false` triggers CLI exit code `2`)
- `metric`: selected metric name
- `value`: measured value of the selected metric
- `max`, `min`: configured bounds when present
- `rmse`, `mean_rel`, `max_abs`, `ssim`: all four measured values
- `width`, `height`, `total_pixels`: image dimensions
- `format_a`, `format_b`: `"png"` or `"exr"`
- `diff`: path to written difference PNG when requested

## `render.suite`

```sh
formora render suite --manifest tests/render/suite.json --report report.json
```

| Field | Default | Meaning |
|---|---|---|
| `manifest` | required | Path to the JSON suite manifest |
| `report` | none | Optional path to write the JSON report |
| `update_reference` | `false` | Overwrite reference images with freshly rendered outputs instead of comparing |

### Manifest format

Relative `reference` paths resolve relative to the manifest's parent directory. Scenes are constructed dynamically from `operations` using an in-memory project (`batch.run`), so no bulk scene assets are checked into git.

```json
{
  "version": 1,
  "cases": [
    {
      "name": "single_cube",
      "operations": [
        {"operation": "scene.create", "input": {"id": "cube", "kind": "cube"}}
      ],
      "engine": "cpu",
      "width": 64,
      "height": 64,
      "view": "iso",
      "passes": ["color"],
      "seed": 0,
      "metric": "max_abs",
      "max": 0.0,
      "reference": "references/single_cube.png"
    }
  ]
}
```

### GPU skipping

When a case requests `"engine": "gpu"` and no GPU adapter is available (including when built without `preview` or when `FORMORA_DISABLE_GPU=1` is set), the case is recorded with `status: "skipped"` and increments `skipped`. Skipped cases are never counted in `passed` (`counts.passed`).

### Result fields

- `passed`: `true` when `failed == 0`
- `total`, `skipped`, `failed`: top-level case counts
- `counts`: `{ "total", "passed", "failed", "skipped", "updated" }`
- `reference_bytes`: total byte size of reference images referenced by the manifest
- `cases`: ordered list of per-case results containing `name`, `engine`, `status`, `width`, `height`, `seed`, `metric`, `value`, `metrics`, `reference`, and optional `max`/`min`/`reason`/`error`

## Limits and errors

| Condition | Error code | Path |
|---|---|---|
| Image dimensions differ | `image.size_mismatch` | `""` |
| Image or manifest cannot be read, is corrupt, or uses unsupported EXR compression/tiling | `image.invalid` | `/a`, `/b`, or `/manifest` |
| Case `width` or `height` outside `16..=256` | `render.size_limit` | `/cases/N/width` or `/cases/N/height` |
| Image exceeds 64 MiB or 64 megapixels, or total reference bytes exceed `5 MiB` | `limit.exceeded` | `/a`, `/b`, or `/manifest` |
| Diff or report write fails | `render.failed` | `/diff` or `/report` |
