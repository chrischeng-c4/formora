# Offline path tracer and denoising

Formora includes a deterministic CPU path tracer (`render.image --engine path`) and a non-neural feature-guided denoiser (`image.denoise`) as the reference-quality baseline for real-time rendering comparisons (`image.compare`).

Conventions: metres, right-handed axes, **Z up**, **linear** RGB radiance for `.exr` output, and sRGB-encoded output for `.png`. All transcendental functions use `libm` so results are reproducible across platforms.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `render.image` (`--engine path`) | `external` | Render one view with the deterministic CPU path tracer (`.exr` linear HDR or `.png` sRGB) |
| `image.denoise` | `external` | Denoise a noisy linear `.exr` or `.png` image using a non-neural edge-avoiding à-trous wavelet filter guided by albedo and normal AOVs |

### `render.image --engine path`

```sh
formora render image --project scene.formora --view camera:main --engine path --spp 512 --seed 1 --max-bounces 8 --denoise --output out.exr
```

Additional fields supported when `engine` is `"path"` (validated before rendering or writing output):

| Field | Default | Range | Meaning |
|---|---|---|---|
| `spp` | `128` | `1..=65536` | Samples per pixel |
| `max_bounces` | `8` | `0..=64` | Maximum indirect bounce vertices (`0` = direct lighting only) |
| `seed` | `0` | `u64` | Explicit deterministic RNG seed |
| `threads` | CPU count (`1..=64`) | `1..=256` | Worker thread count; does not affect output pixels |
| `denoise` | `false` | boolean | Run the feature-guided denoiser with rendered albedo and normal AOVs before writing output |
| `clamp_indirect` | disabled | finite `>= 0.0` | Optional indirect luminance clamp to suppress fireflies |
| `time_limit` | disabled | finite `> 0.0` | Optional wall-clock budget in seconds; aborts cleanly with `render.time_limit` without writing a partial output file |

Optional result fields added when `engine` is `"path"` (omitted for `cpu`/`gpu`/`auto`):

- `spp`: configured sample count
- `max_bounces`: configured indirect bounce limit
- `seed`: seed used
- `denoised`: whether denoising ran
- `discarded_samples`: count of non-finite (`NaN` or `Inf`) path samples discarded (when `> 0`, a `render.non_finite_sample` warning is also emitted)

### `image.denoise`

```sh
formora image denoise --file noisy.exr --output clean.exr
formora image denoise --file noisy.exr --albedo albedo.exr --normal normal.exr --output clean.exr
```

| Field | Default | Meaning |
|---|---|---|
| `file` | required | Noisy input image (`.exr` or `.png`) |
| `output` | required | Clean output path (`.exr` or `.png`) |
| `albedo` | none | Optional explicit albedo guide image (`.exr` or `.png`) |
| `normal` | none | Optional explicit world-normal guide image (`.exr` or `.png`) |
| `overwrite` | `false` | Replace an existing output file |
| `iterations` | `5` | À-trous wavelet filter passes (`1..=8`) |
| `sigma_color` | auto | Positive finite color/luminance edge-stopping scale (estimated from local noise when omitted) |
| `sigma_normal` | `0.25` | Positive finite normal edge-stopping scale |
| `sigma_albedo` | `0.15` | Positive finite albedo edge-stopping scale |

When `albedo` or `normal` is omitted and `file` is an `.exr` written by `render.image --engine path`, embedded `albedo.{R,G,B}` and `normal.{X,Y,Z}` AOV channels are extracted and used automatically. Standalone `.exr` and `.png` files without guides fall back to self-guided edge-avoiding à-trous filtering.

Result fields:

- `output`, `width`, `height`
- `used_albedo_guide`, `used_normal_guide`
- `iterations`
- `mean_luminance_before`, `mean_luminance_after`, `luminance_change_rel`

## Rendering algorithm

- **Acceleration structure** (`pathtracer/bvh.rs`): deterministic iterative top-down SAH BVH (12 bins along the longest centroid axis) with `f64` AABBs and Möller–Trumbore ray–triangle intersection. Traversal matches brute-force intersection within `<= 1e-6` m on scenes up to 1,000,000+ triangles.
- **Materials**:
  - Materials with an explicit node graph (`material.set_graph` / `material.instance`) evaluate on the CPU via `material_graph::evaluate_material` and shade with the clean-room `LayeredBrdf` (Kulla–Conty energy compensation, GGX VNDF importance sampling, cosine Lambert, clearcoat, sheen, emission). When `ior == 1.0` with no metallic, coat, or sheen term, the zero-interface dielectric reduces to exact Lambertian `base_color / π`.
  - Legacy `Material` entries without a graph match `lighting::render_linear_hdr`: `metallic == 0.0` shades as Lambertian `base_color / π`, and `metallic > 0.0` uses `LayeredBrdf`.
- **Lights & environment**:
  - Evaluates `0.3-04` physical lights (`directional`, `point`, `spot`, `area` rect/disk) via Next Event Estimation (NEE).
  - Evaluates `EnvironmentMap` / `EnvironmentCdf` using Power Heuristic Multiple Importance Sampling (MIS, `β = 2`) combined with BSDF importance sampling.
  - When `max_bounces == 0`, no indirect bounce rays are traced; direct lighting from physical lights and environment NEE (weight `1.0`) is evaluated so surfaces receiving zero direct light output `0.0`.
- **Russian roulette**: applied starting at bounce depth `3`, with survival probability clamped to `[0.05, 0.95]`.
- **Non-finite sample rejection**: any path sample containing `NaN` or `Inf` is discarded, counted in `discarded_samples`, and reported via warning `render.non_finite_sample`.
- **Determinism**: per-sample RNG is a stateless counter-based hash derived strictly from `(seed, x, y, sample_idx, dimension)`. Row scheduling uses scoped threads writing disjoint rows with deterministic `sample_idx = 0..spp` accumulation order, so `--threads 1` and `--threads 8` with the same `seed` produce **bit-identical** `.exr` and `.png` files.

## Limits and errors

| Condition | Error code | Path |
|---|---|---|
| `spp` outside `1..=65536`, `max_bounces` outside `0..=64`, `threads` outside `1..=256`, `iterations` outside `1..=8`, negative/non-finite `clamp_indirect`, or non-positive/non-finite `time_limit` / `sigma_*` | `render.invalid_setting` | `/<field>` |
| Wall-clock `time_limit` expired before completion (no partial output written) | `render.time_limit` | `""` |
| One or more `NaN`/`Inf` samples discarded (warning, call succeeds) | `render.non_finite_sample` | `""` |
| Input image corrupt or unreadable | `image.invalid` | `/file`, `/albedo`, or `/normal` |
| Explicit guide image dimensions do not match `file` | `image.size_mismatch` | `""` |
| Output exists and `overwrite` is `false` | `render.output_exists` | `/output` |
| Output parent folder missing or write fails | `render.failed` | `/output` |

## Non-goals (out of scope for 0.3-06)

- GPU or hardware ray tracing
- Volumetric and subsurface path tracing
- Photon mapping and bidirectional path tracing
- Neural network denoisers
