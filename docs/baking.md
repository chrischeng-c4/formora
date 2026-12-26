# Texture and lightmap baking

Formora bakes high-poly detail and static lighting into content-addressed texture assets (`Scene.textures`) for real-time rendering.

Conventions:
- **Units and axes**: metres, right-handed, **Z up**, radians in internal math.
- **UV origin**: bottom-left `(0.0, 0.0)`; `+u` right, `+v` up. Image row `0` maps to `v = 1.0`.
- **Tangent-space normals**: `+Y` up (OpenGL convention). A flat unperturbed normal `(0, 0, 1)` encodes to `(128, 128, 255) ± 1`. Per-corner tangents, bitangents, and handedness follow Morten Mikkelsen's MikkTSpace convention (2008 public thesis), implemented in clean-room safe Rust.
- **Reproducibility**: all trigonometric and square-root functions use `libm`, ordering uses `BTreeMap`/sorted indices, and random sampling uses the stateless counter-based `PathRng` keyed by `(seed, x, y, sample_idx)`. Baking twice with the same `seed` produces byte-identical assets and identical SHA-256 hashes.

## Operations

| Operation | CLI | Effect | Purpose |
|---|---|---|---|
| `bake.run` | `formora bake run` | `edit` | Bake `normal`, `ao`, `curvature`, or `position` onto a target entity's UV layout into a texture asset |
| `bake.lightmap` | `formora bake lightmap` | `edit` | Bake incident direct + indirect irradiance into linear HDR OpenEXR lightmap texture assets and bind them on static entities |

### `bake.run`

```sh
formora bake run --project scene.formora --target low --source high --type normal --size 1024 --cage 0.02 --output-texture low_n
```

| Field | Default | Range | Meaning |
|---|---|---|---|
| `target` | required | entity ID | Target (low-poly) entity whose UV layout receives the bake |
| `source` | none | entity ID | Optional high-poly source entity for ray-cast baking (`normal`, `position`) |
| `type` | required | `normal` \| `ao` \| `curvature` \| `position` | Map type to bake |
| `size` | required | `16..=8192` | Output square texture resolution in pixels |
| `cage` | `0.0` | finite `>= 0.0` (m) | Ray origin offset outward along the target normal when casting onto `source` |
| `max_distance` | `1.0` | finite `> 0.0` (m) | Maximum ray cast distance in metres (`normal`, `ao`, `position`) |
| `margin` | `8` | `0..=512` (px) | Edge dilation radius in pixels outside UV islands |
| `output_texture` | required | texture ID | Destination ID in `Scene.textures` |
| `uv_layer` | `"uv"` | layer name | Corner `Vec2` UV layer name on the target mesh |
| `samples` | `128` | `1..=65536` | Hemisphere ray samples per texel for `ao` |
| `seed` | `0` | `u64` | Deterministic RNG seed for `ao` |

Output formats:
- `normal`: 8-bit PNG (`color_space: "normal"`). Flat tangent-space normal `(0, 0, 1)` encodes to `(128, 128, 255)`.
- `ao`: 8-bit PNG (`color_space: "linear"`). Cosine-weighted hemisphere ray-traced ambient occlusion against the scene SAH BVH (`unoccluded plane = 1.00 ± 0.01`, base of `>= 100 m` wall at 90° = `0.50 ± 0.03`).
- `curvature`: linear float OpenEXR (`color_space: "linear"`). Discrete mean curvature `H = (k1 + k2) / 2` in `1/m` computed from the cotangent Laplacian mean-curvature normal operator (`r = 2 m` sphere has `H = 0.5 1/m` within `<= 5%`).
- `position`: linear float OpenEXR (`color_space: "linear"`). World-space `(x, y, z)` coordinates in metres.

Result fields: `output_texture`, `format`, `sha256`, `size`, `covered_texels`, `missed_texels`, `warnings`.

When one or more source rays miss, the missed texel count is recorded in `missed_texels` and reported in `warnings`.

### `bake.lightmap`

```sh
formora bake lightmap --project scene.formora --ids floor,wall --size 512 --spp 256 --seed 1
```

| Field | Default | Range | Meaning |
|---|---|---|---|
| `ids` | required | non-empty list of entity IDs | Static mesh entities to bake |
| `size` | required | `16..=8192` | Output square lightmap resolution per entity in pixels |
| `spp` | `256` | `1..=65536` | Cosine-weighted hemisphere indirect GI samples per texel |
| `seed` | `0` | `u64` | Deterministic RNG seed |
| `uv_layer` | `"lightmap"` | layer name | Secondary corner `Vec2` UV layer name on each target mesh |
| `margin` | `8` | `0..=512` (px) | Edge dilation radius in pixels outside UV islands |
| `max_bounces` | `4` | `0..=64` | Maximum indirect bounce depth |

Reuses the `0.3-06` SAH BVH and direct+indirect lighting integrator to bake incident irradiance (W/m²) into linear HDR OpenEXR (`color_space: "linear"`) texture assets stored in `Scene.textures` and bound on `Scene.lightmaps[<entity_id>]`. Real-time scene extraction (`core::extract::ExtractedScene`) exposes bound lightmaps so real-time rendering reads them in place of dynamic GI.

For a perpendicular directional sun with irradiance `π` (`3.14159265 W/m²`), the baked lightmap irradiance is `3.1416` within `<= 2%`.

## Validation and Errors

| Condition | Error code | Exit code |
|---|---|---|
| Target entity or mesh asset not found | `bake.target_not_found` | `1` |
| Target mesh lacks the required UV layer (`"uv"` for `bake.run`, `"lightmap"` for `bake.lightmap`) | `bake.missing_uv` | `1` |
| Target UV layer contains overlapping triangles (error message lists offending face IDs) | `bake.overlapping_uv` | `1` |
| Invalid `size` (outside `16..=8192`), `type`, `cage`, `max_distance`, `margin`, `spp`, `samples`, or empty `ids` | `bake.invalid_value` | `1` |

## Limits and Non-Goals

- Output resolution: `16..=8192` pixels per side.
- Margin dilation: `0..=512` pixels.
- Does not perform automatic UV unwrapping (use `uv.unwrap` / `uv.project` first).
- Does not bake thickness, displacement, vertex colors, probe volumes, or volumetric lightmaps.
