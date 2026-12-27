# Real-time global illumination, reflections, and volumetric fog

Formora adds individually toggleable real-time indirect illumination (irradiance probe grid), screen-space reflections (SSR with environment and probe fallback), and exponential height plus froxel volumetric fog to `render.image`.

Conventions: metres, right-handed axes, **Z up**, **linear** RGB radiance for `.exr` output, and sRGB-encoded output for `.png`. All transcendental functions use `libm` and all maps use `BTreeMap` so CPU renders are deterministic across runs on the same platform.

## Operations

### `render.settings`

```sh
formora render settings --project scene.formora --input '{"gi":{"enabled":true,"rays_per_probe":256},"reflections":{"enabled":true}}'
formora render settings --project scene.formora --input '{"fog":{"enabled":true,"density":0.1,"height_falloff":0.0,"albedo":[0.0,0.0,0.0],"anisotropy":0.0}}'
```

Extends `Scene.render_settings` with three optional, independently toggleable sub-objects (omitted from `project.json` when unset, and disabled by default):

#### `gi` (irradiance probe grid)

| Field | Default | Range | Meaning |
|---|---|---|---|
| `enabled` | `false` | boolean | Enable irradiance probe grid indirect lighting |
| `rays_per_probe` | `256` | `1..=16384` | Stratified Fibonacci-sphere rays traced per probe |
| `grid_dims` | auto | each `>= 1`, product `<= 32768` | Probe grid resolution `[nx, ny, nz]`; derived from scene bounds when omitted |
| `bounce_weight` | `1.0` | `0.0..=1.0`, finite | Multi-bounce indirect irradiance feedback factor |
| `bounce_iterations` | `4` | `1..=8` | Number of iterative multi-bounce propagation passes |
| `seed` | `0` | `u64` | Explicit deterministic seed for probe ray rotations |
| `bounds_min` | auto | finite `[x, y, z]` | Optional world-space minimum corner of the probe grid |
| `bounds_max` | auto | finite `[x, y, z]` | Optional world-space maximum corner (`> bounds_min` per axis) |

#### `reflections` (SSR with environment + probe fallback)

| Field | Default | Range | Meaning |
|---|---|---|---|
| `enabled` | `false` | boolean | Enable screen-space reflections with environment and probe fallback |
| `max_steps` | `64` | `4..=512` | Maximum raymarch steps along the reflection ray |
| `max_distance` | `50.0` | `> 0.0`, finite | Maximum trace distance in metres |
| `thickness` | `0.15` | `> 0.0`, finite | Depth hit thickness threshold in metres |
| `max_roughness` | `0.8` | `0.0..=1.0`, finite | Roughness cutoff above which reflections fall back to environment and probes |

#### `fog` (exponential height + froxel volumetric fog)

| Field | Default | Range | Meaning |
|---|---|---|---|
| `enabled` | `false` | boolean | Enable exponential height fog and froxel volumetric fog |
| `density` | `0.0` | `>= 0.0`, finite | Base extinction coefficient `σ₀` in `1/m` |
| `height_falloff` | `0.0` | `>= 0.0`, finite | Exponential height falloff in `1/m` (`0.0` = uniform fog) |
| `base_height` | `0.0` | finite | Reference height `z₀` in metres |
| `albedo` | `[0.5, 0.5, 0.5]` | each `0.0..=1.0`, finite | Single-scattering linear RGB albedo (`[0,0,0]` = pure absorption) |
| `anisotropy` | `0.0` | `-0.9..=0.9`, finite | Henyey–Greenstein phase anisotropy `g` |
| `max_distance` | `100.0` | `> 0.0`, finite | Maximum froxel volumetric fog distance in metres |
| `froxel_dims` | `[16, 16, 32]` | each `>= 1`, product `<= 262144` | Froxel grid dimensions `[x, y, z]` |

Passing a partial object in `render.settings` merges into the existing sub-object so toggling one setting (`{"gi":{"enabled":false}}`) does not overwrite other fields.

## Algorithms

### Irradiance probe grid GI (`crates/formora-render/src/gi/probes.rs`)

1. Builds a deterministic SAH BVH (`pathtracer::bvh::Bvh`) over the prepared scene triangles.
2. Places `nx × ny × nz` probes at cell centers inside the world-space grid bounds (with checked `u64` product validation against `MAX_GI_PROBES = 32,768`).
3. Traces `rays_per_probe` uniformly distributed Fibonacci-sphere directions per probe (rotated deterministically using `seed` and probe index).
4. Tracks backface hits per probe; probes with `> 25%` backface hits are marked invalid so probes trapped inside solid walls do not darken valid interior regions.
5. Iterates `bounce_iterations` passes:
   - Hit shading evaluates surface emission, exact BVH-occluded direct radiance from physical lights, and (for passes `>= 1`) Lambertian indirect bounce `(albedo / π) * prev_grid.sample_irradiance(hit_pos, hit_normal) * bounce_weight`.
   - Miss rays sample the scene environment radiance.
   - Projects incoming radiance into 9-band spherical harmonics (`lighting::ibl::Sh9`) with Ramamoorthi–Hanrahan irradiance convolution constants (`A₀ = π`, `A₁ = 2π/3`, `A₂ = π/4`).
6. Queries at shaded pixels use normal-biased trilinear interpolation weighted by probe validity and visibility checks against the scene BVH.

### Screen-space reflections (`crates/formora-render/src/gi/ssr.rs`)

1. Computes reflected direction `R = reflect(-V, N)` for surfaces with `roughness <= max_roughness`.
2. Marches along `R` in world space up to `max_distance`, projecting samples to screen pixels and comparing ray camera depth against the rendered G-buffer depth within `thickness`, followed by binary search refinement for sub-pixel centroid accuracy.
3. On SSR miss (or high roughness), falls back to the scene environment radiance and GI irradiance probe.
4. Blends with Schlick Fresnel `F0 = mix(0.04, base_color, metallic)` and energy-conserving diffuse weight `(1.0 - metallic)`.

### Exponential height and froxel volumetric fog (`crates/formora-render/src/gi/fog.rs`)

1. Local extinction at world height `z`:
   `σ_t(z) = density * exp(-height_falloff * max(z - base_height, 0.0))`.
2. Scattering coefficient: `σ_s = σ_t * albedo`.
3. Henyey–Greenstein phase function:
   `p(cos θ, g) = (1 - g²) / (4π * (1 + g² - 2g cos θ)^(3/2))`.
4. Builds a camera-frustum froxel grid integrating in-scattered radiance and optical depth front-to-back.
5. For uniform zero-scattering fog (`height_falloff == 0`, `albedo == [0, 0, 0]`), optical depth from camera eye to distance `d` is `τ = density * d`, yielding exact transmittance `T = exp(-density * d)` with zero in-scattering.

## Byte-identical toggle-off guarantee

When `gi`, `reflections`, and `fog` are each either absent (`None`) or have `enabled: false`, `render.image` takes the exact default code path without building probes, G-buffers, SSR buffers, or froxel grids. Turning any combination of features on and then disabling them produces byte-identical `.png` and `.exr` files compared to a project where they were never enabled.

## `.exr` output for real-time rendering

`render.image --engine cpu` (and `auto` on CPU) writes 32-bit float scene-linear OpenEXR when `--output` ends in `.exr` and `--passes` is `color`. `.png` output continues to apply sRGB encoding.

## Limits and errors

| Condition | Error code | Path |
|---|---|---|
| Total GI probes `nx * ny * nz > 32,768` | `render.probe_limit` | `/gi/grid_dims` |
| `rays_per_probe` outside `1..=16384`, `bounce_weight` outside `0..=1`, `bounce_iterations` outside `1..=8`, `grid_dims` axis `< 1`, `bounds_min >= bounds_max`, non-finite float | `render.invalid_setting` | `/gi/...` |
| `max_steps` outside `4..=512`, `max_distance <= 0`, `thickness <= 0`, `max_roughness` outside `0..=1`, non-finite float | `render.invalid_setting` | `/reflections/...` |
| `density < 0`, `height_falloff < 0`, `albedo` component outside `0..=1`, `anisotropy` outside `-0.9..=0.9`, `max_distance <= 0`, `froxel_dims` axis `< 1` or product `> 262,144`, non-finite float | `render.invalid_setting` | `/fog/...` |
| `.exr` output requested with `engine != "path"` for a pass other than `color` | `render.pass_unsupported` | `/passes` |

All failing calls exit with code `1` and leave the project revision unchanged.

## Non-goals (out of scope for 0.3-05)

- TAA, bloom, depth of field, and motion blur (`0.3-11`)
- Hardware ray tracing
- Caustics
- Real-time many-light emissive surface sampling
- Multi-layer translucency sorting
