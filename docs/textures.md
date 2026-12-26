# Texture assets and procedural textures

Formora stores imported and procedurally generated textures as content-addressed assets in `assets/<sha256>`, generates linear-space mip chains, supports UDIM tile sets, and evaluates procedural textures identically on the CPU and in generated WGSL material shaders.

Conventions:
- **UV origin**: bottom-left `(0.0, 0.0)`; `+u` right, `+v` up. Image row `0` (top row of PNG/JPEG/HDR/EXR) maps to `v = 1.0`, bottom row maps to `v = 0.0`.
- **Color spaces**:
  - `srgb` (default for `texture.import`): RGB decoded via IEC 61966-2-1 sRGB-to-linear before mip filtering; alpha stays linear.
  - `linear`: all channels stored and filtered linearly.
  - `normal`: tangent-space RGB encoded as `[0, 1]` mapping to `[-1, 1]`; each mip level averages linear vectors and renormalizes to unit length.
- **Limits**:
  - Maximum single side: `16384` pixels.
  - Maximum decoded buffer size: `1 GiB` (`1_073_741_824` bytes, computed as `width * height * 4 * bytes_per_channel` for float/RGBA).
  - Format headers are inspected **before** any pixel allocation; exceeding either limit immediately returns `texture.size_limit`.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `texture.import` | `edit` | Import PNG (8/16-bit), JPEG, Radiance HDR, or OpenEXR (or `{udim}` tile pattern) into `assets/<sha256>` |
| `texture.generate` | `edit` | Generate a deterministic procedural texture (`noise`, `fbm`, `voronoi`, `checker`, `gradient`) |
| `texture.info` | `query` | Report dimensions, mip count, format, color space, sampler, tile count, and content SHA-256 |
| `texture.sample` | `query` | Sample a texture at UV `[u, v]` and mip level (or optional `lod` for trilinear filtering) |

### CLI examples

```sh
formora texture import --project scene.formora --id wood --file wood.png --color-space srgb
formora texture generate --project scene.formora --id n1 --input '{"type":"noise","size":[512,512],"scale":8,"seed":42}'
formora texture info --project scene.formora --id wood
formora texture sample --project scene.formora --id wood --uv 0.25,0.75 --mip 0
```

## Supported formats

Pure safe Rust (`unsafe_code = "forbid"`), zero extra external crates beyond the existing workspace dependencies:

| Format | Extensions | Decoder |
|---|---|---|
| PNG | `.png` | `png` crate (8-bit and 16-bit, RGB/RGBA/Gray/GrayAlpha/Indexed) |
| JPEG | `.jpg`, `.jpeg` | Clean-room baseline DCT decoder (`SOF0`, `DQT`, `DHT`, `SOS`, Huffman + IDCT + YCbCr to RGB) |
| Radiance HDR | `.hdr`, `.pic` | Clean-room `#?RADIANCE` RGBE decoder (uncompressed and RLE scanlines -> linear float RGB) |
| OpenEXR | `.exr` | Clean-room scanline decoder (uncompressed float/half RGB/RGBA) |

Content deduplication: raw imported or generated blobs are stored by SHA-256 in `assets/<sha256>`. Importing the same image file under two different texture IDs writes only **one** file in `assets/`.

## Mipmaps and sampling

- Mip chain: `floor(log2(max(width, height))) + 1` levels down to `1x1`, computed in **linear** space using a 2x2 box filter.
- `srgb` textures decode to linear before averaging and encode back to sRGB bytes via IEC 61966-2-1. For example, a 2x2 black-and-white `srgb` checkerboard has mip 1 equal to linear `0.5` (`srgb` byte `188 ± 1`).
- `normal` textures decode each texel from `[0, 1]` to `[-1, 1]`, average in vector space, renormalize to unit length, and encode back to `[0, 1]`.
- Filters: `nearest`, `linear` (bilinear, default), `trilinear` (bilinear on `floor(lod)` and `ceil(lod)` blended by `fract(lod)`).
- Wrap modes: `repeat` (default), `clamp`, `mirror`.

## UDIM tile sets

Passing a path containing `{udim}` to `texture.import` discovers matching tiles starting at `1001`:
- Tile `1001` corresponds to `u ∈ [0, 1), v ∈ [0, 1)`.
- Tile `1002` corresponds to `u ∈ [1, 2), v ∈ [0, 1)`.
- General rule: `tile = 1001 + floor(v) * 10 + floor(u)` for `floor(u) ∈ 0..10`, `floor(v) >= 0`.
- Missing tile `1001` or any gap in the horizontal/vertical sequence returns `texture.udim_missing`.

## Procedural textures

Supported types (for both `texture.generate` and material graph nodes):

| Type | Key parameters | Default `seed` |
|---|---|---|
| `noise` | `scale` (default `4.0`), `seed` | `0` |
| `fbm` | `scale` (`4.0`), `octaves` (`4`, `1..=16`), `lacunarity` (`2.0`), `gain` (`0.5`), `seed` | `0` |
| `voronoi` | `scale` (`4.0`), `seed` | `0` |
| `checker` | `scale` (`4.0`), `color_a` (`[0,0,0,1]`), `color_b` (`[1,1,1,1]`) | `0` |
| `gradient` | `scale` (`1.0`), `color_a`, `color_b` | `0` |

Determinism:
- Identical inputs and `seed` produce byte-identical assets and identical SHA-256 hashes across runs and platforms (all math uses `libm` and deterministic integer hashing).
- Changing `seed` for seeded types (`noise`, `fbm`, `voronoi`) yields a different SHA-256.
- `checker` with `scale = 4` on `512x512` divides `[0, 1) x [0, 1)` into a `4x4` grid of `128x128` cells, producing exactly `131072` white pixels and `131072` black pixels.

## Material graph integration

The material graph supports these additional node types:

| Node type | Inputs | Params | Output |
|---|---|---|---|
| `texture` | optional `uv` (`vec2`, defaults to mesh UV) | `texture`: string ID | `vec4` |
| `noise` | optional `uv` (`vec2`) | optional `scale` (`4.0`), `seed` (`0`) | `float` |
| `fbm` | optional `uv` (`vec2`) | optional `scale` (`4.0`), `octaves` (`4`), `lacunarity` (`2.0`), `gain` (`0.5`), `seed` (`0`) | `float` |
| `voronoi` | optional `uv` (`vec2`) | optional `scale` (`4.0`), `seed` (`0`) | `float` |
| `checker` | optional `uv` (`vec2`) | optional `scale` (`4.0`), `color_a`, `color_b` | `vec4` |
| `gradient` | optional `uv` (`vec2`) | optional `scale` (`1.0`), `color_a`, `color_b` | `vec4` |

CPU evaluation (`eval.rs`) and generated WGSL (`wgsl.rs`) share identical deterministic hash and noise formulas (validated by `naga` and agreeing within `<= 2/255` across 256 random UVs).

## Errors

| Condition | Error code |
|---|---|
| Dimensions > `16384` or decoded size > `1 GiB` (checked from header before allocating) | `texture.size_limit` |
| Corrupt, truncated, or invalid image bytes | `texture.decode_failed` |
| Missing tile `1001` or gap in `{udim}` tile sequence | `texture.udim_missing` |
| Unsupported image format | `texture.unsupported_format` |
| Texture ID already exists | `texture.exists` |
| Texture ID does not exist | `texture.not_found` |
| Invalid parameter, sampler option, UV, mip level, or procedural spec | `texture.invalid_value` |
