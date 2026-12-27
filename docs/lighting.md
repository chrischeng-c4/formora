# Physical lights, HDRI environment IBL, and shadows

Formora models authored lights and environment lighting using physical radiometric units, right-handed **Z up** coordinates, metres, and **linear** RGB colors. Physical lights, SH environment IBL, and shadow maps execute on the deterministic CPU rasterizer and `render_linear_hdr`, with matching WGSL building-block helpers in `crates/formora-render/src/core/unified.wgsl`, and the environment importance-sampling CDF is shared with the path tracer (`0.3-06`).

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `light.add` | `edit` | Add a physical light (`directional`, `point`, `spot`, or `area`) to the scene |
| `light.set` | `edit` | Update parameters of an existing physical light |
| `environment.set` | `edit` | Set the scene environment to an HDRI texture or solid linear color with rotation and strength |

### CLI examples

```sh
formora light add --project scene.formora --id key --input '{"type":"spot","power":100,"spot_angle_degrees":45}'
formora light set --project scene.formora --id key --input '{"power":200}'
formora environment set --project scene.formora --texture studio --rotation-degrees 90 --strength 1.0
```

## Light types and radiometric units

All light colors are **linear RGB** (each component `>= 0`, finite). All directions use Formora world axes (metres, right-handed, **Z up**).

| Type | Primary unit | Geometry / shape | Attenuation |
|---|---|---|---|
| `directional` | `irradiance` (`W/m²`) | Parallel rays along `direction` (default `[0, 0, -1]`) | None (infinite distance) |
| `point` | `power` (`W`) | Isotropic emitter at `position` | `I = P / (4π)`, `E = I * cos(θ) / d²` |
| `spot` | `power` (`W`) | Cone along `direction` with `spot_angle_degrees` (`1..=179`) | Same as point, multiplied by smooth cone falloff |
| `area` | `power` (`W`) | `rect` (`width × height`) or `disk` (diameter `width`) facing `direction` | One-sided emitter (`L_e = P / (π A)`), sampled deterministically across the shape |

### Exact formulas

- **Lambertian BRDF**: `f_r = albedo / π`.
- **Directional light**: `direction` is the unit vector the rays **travel along** (so the vector *toward* the light is `L = -normalize(direction)`).
  - Irradiance at a surface with normal `N`: `E = irradiance * color * max(dot(N, L), 0)`.
  - Reflected linear radiance: `L_o = (albedo / π) * E * shadow`.
  - Check: `irradiance = π`, `albedo = 0.5` gives `L_o = 0.5` at `0°` incidence and `L_o = 0.25` at `60°` incidence.
- **Point light**: radiant intensity `I = (power / (4π)) * color` (`W/sr`).
  - At distance `d = max(|P_light - P|, 1e-6)`:
    `E = I * max(dot(N, L), 0) * window(d, range) / d²`.
  - Optional range window: when `range` (`m`, `> 0`) is set,
    `window(d, r) = clamp(1 - (d / r)⁴, 0, 1)²` for `d < r`, and `0` for `d >= r`.
  - Reflected linear radiance: `L_o = (albedo / π) * E * shadow`.
  - Check: `power = 100 W`, `d = 2 m` directly above an `albedo = 0.8` Lambertian plane gives `L_o = (100 / (16π)) * (0.8 / π) = 5 / π² ≈ 0.5066059`.
- **Spot light**: identical to `point`, multiplied by smooth angular attenuation:
  - `cos_outer = cos(radians(spot_angle_degrees / 2))`
  - `cos_inner = cos(radians(inner_angle_degrees / 2))` (default `inner_angle_degrees = 0.8 * spot_angle_degrees`)
  - `cone = smoothstep(cos_outer, cos_inner, dot(-L, normalize(direction)))`.
- **Area light** (`rect` or `disk`): diffuse one-sided emitter with total radiant power `P`, emitting into the hemisphere around `normalize(direction)`.
  - Emitted radiance `L_e = P / (π A)` where `A = width * height` (`rect`) or `A = π * (width / 2)²` (`disk`).
  - Evaluated via deterministic surface quadrature (4×4 grid on `rect`, 4×4 concentric stratified points on `disk`) so direct illumination is energy-conserving and reproducible.

## Legacy `EntityKind::Light` migration

Schema v1 scenes store lights as entity content `EntityKind::Light { color, intensity }`. Formora keeps reading and writing `EntityKind::Light` unchanged in `project.migrate` for `0.1`/`0.2` document compatibility, and migrates legacy lights to physical `point` lights via `lighting::migrate_legacy_lights_in_scene` / `lighting::migrate_legacy_light`:

- **Conversion factor**: `LEGACY_INTENSITY_TO_WATTS = 1.0 W` per legacy intensity unit (`power = intensity * 1.0`).
- Linear RGB `color` is preserved unchanged.
- `position` is taken from the entity's world translation.
- `range` is `None`, `cast_shadows` is `true`.

A legacy light with `intensity = 100.0` (such as in `tests/fixtures/v1/demo-room.scene.json`) migrates directly to a `100 W` point light.

## Environment lighting (IBL) and importance sampling CDF

`environment.set` configures either an equirectangular HDR/image texture reference (`texture`) or a solid linear RGB color (`color`), plus:

- `rotation_degrees`: azimuthal rotation around `+Z` in degrees (default `0.0`).
- `strength`: linear radiance multiplier (`>= 0`, default `1.0`).

When an environment is active, Formora builds (deterministically with `libm`):

1. **Diffuse irradiance** via 9-band spherical harmonics (`Sh9`) with Ramamoorthi & Hanrahan irradiance convolution constants, plus an optional 6-face **irradiance cubemap**.
   - Check: a uniform white environment with radiance `1.0` (`strength = 1.0`) yields irradiance `π`, so an `albedo = 0.5` Lambertian sphere has surface radiance `0.5`.
2. **Prefiltered GGX specular cubemap mip chain** using deterministic Hammersley + GGX importance sampling across roughness levels `[0, 1]`.
3. **2D luminance CDF** (`EnvironmentCdf`): solid-angle weighted (`L(θ, φ) * sin θ`) marginal CDF over elevation rows and conditional CDF per row over azimuth, exposing `sample(u1, u2)` and `pdf(dir)` for the path tracer (`0.3-06`).

## Shadow mapping

Each light can enable or disable shadows independently via `cast_shadows` (default `true`).

| Light type | Shadow map representation |
|---|---|
| `directional` | Cascaded shadow map (CSM), up to **4** orthographic cascades |
| `spot` | Single perspective shadow map matching `spot_angle_degrees` |
| `point` | Omnidirectional 6-face shadow cubemap (`90°` FOV per face) |
| `area` | Softened directional/center shadow map when enabled |

- **Biasing**: slope-scaled depth bias (`shadow_bias`, default `0.002`) combined with normal-offset bias (`normal_bias`, default `0.015`) suppresses self-shadowing (shadow acne) on unoccluded lit surfaces so shadows ON vs OFF differ by `<= 0.002` mean absolute linear radiance.
- **Filtering**: 3×3 PCF by default (`soft_shadows: false`), or blocker-search PCSS-style variable-penumbra filtering (`soft_shadows: true`). Softness is controlled by `shadow_softness` (default `1.5`).

## Limits and errors

| Limit | Value | Error code |
|---|---|---|
| Total lights per scene | `256` | `light.limit_exceeded` |
| Shadow-casting lights per scene | `16` | `light.limit_exceeded` |

| Condition | Error code | Path |
|---|---|---|
| Negative `power`, `irradiance`, `strength`, `shadow_bias`, `normal_bias`, or `shadow_softness`; non-finite value; `range <= 0`; `width <= 0` or `height <= 0`; `spot_angle_degrees` outside `1..=179`; `inner_angle_degrees` outside `0..=spot_angle_degrees`; zero `direction`; negative color component | `light.invalid_value` | `/<field>` |
| Adding or enabling a light would exceed 256 total lights or 16 shadow-casting lights | `light.limit_exceeded` | `/id` or `/cast_shadows` |
| `light.set` names a light ID that does not exist | `light.not_found` | `/id` |
| `light.add` names a light ID that already exists | `input.invalid` | `/id` |
| `environment.set` references an unknown texture ID | `input.invalid` | `/texture` |

All failing calls exit with code `1` and leave the project revision unchanged.

## Determinism

- All light collections use `BTreeMap` ordered by ID.
- All trigonometric, power, and square-root functions use `libm` so CPU renders, SH projections, prefiltered mips, and CDFs are bit-identical across runs on the same platform.

## Non-goals (out of scope for 0.3-04)

- IES photometric profiles
- Light linking and light groups
- Virtual shadow maps
- Parametric physical sky atmosphere extensions
