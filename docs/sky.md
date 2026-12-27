# Sky, Atmosphere, Clouds, Time, and Weather

Physical sky model with NOAA solar positioning, spherical-shell single-scattering atmosphere (Rayleigh, Mie, ozone), single-altitude 3D noise clouds, exponential/uniform fog, weather presets with linear interpolation, and HDR OpenEXR equirectangular baking.

Implementation is split across three crates according to [architecture.md](architecture.md):

- `crates/formora-core/src/sky.rs`: scene document types (`SkyData`, `AtmosphereParams`, `CloudParams`, `FogParams`, `SkyTime`, `WeatherState`, `WeatherPreset`, `WeatherValues`), constants, UTC parsing, validation, and deterministic `libm`-only math (NOAA solar position, atmosphere optical depth & single scattering, fog transmittance, 3D cloud transmittance, weather interpolation).
- `crates/formora-world/src/sky.rs`: operation registration for `sky.set`, `sky.time`, `sky.weather`, and `sky.sample`, plus environment parameter preparation for world/scene evaluation. `formora-world` has no GPU or `formora-render` dependency.
- `crates/formora-render/src/sky/`: WGSL single-scattering + cloud shader (`sky.wgsl`), headless GPU and matching CPU equirectangular baker, clean-room uncompressed OpenEXR (`.exr`) writer/reader, and `sky.bake` operation registration.

## Units, axes, and coordinate frame

- Units are **meters** (`m`), **seconds** (`s`), **degrees** (`°`), and inverse meters (`/m`) for scattering/extinction coefficients.
- Coordinate system is **right-handed Z-up**:
  - **North**: `+Y` (`azimuth_degrees = 0°`)
  - **East**: `+X` (`azimuth_degrees = 90°`)
  - **South**: `-Y` (`azimuth_degrees = 180°`)
  - **West**: `-X` (`azimuth_degrees = 270°`)
  - **Zenith**: `+Z` (`elevation_degrees = +90°`)
  - **Nadir**: `-Z` (`elevation_degrees = -90°`)
- Solar azimuth increases clockwise from North (`0°..360°`).
- Solar elevation spans `-90°..=+90°`.
- Direction vector from `(azimuth, elevation)`:
  `[cos(el) * sin(az), cos(el) * cos(az), sin(el)]`.
- Equirectangular `.exr` layout (`width × height`, default `height = width / 2`):
  - Column `x` maps azimuth `az = (x + 0.5) / width * 2π` clockwise from North (`+Y`).
  - Row `y` maps polar angle from zenith `theta = (y + 0.5) / height * π` (`y = 0` is zenith `+Z`, `y = height - 1` is nadir `-Z`).
  - Stored as linear RGB `FLOAT` (32-bit IEEE 754) uncompressed OpenEXR v2 scanline image with channels `B`, `G`, `R`.

## Solar position (`sky.time`)

Solar position is computed deterministically using `libm` from the public NOAA / Astronomical Almanac equations (Meeus):

- `latitude_degrees`: `[-90, 90]` (default `0.0`). Out of range or non-finite returns `sky.invalid_parameter` at `/latitude_degrees`.
- `longitude_degrees`: `[-180, 180]` (default `0.0`). Out of range or non-finite returns `sky.invalid_parameter` at `/longitude_degrees`.
- `utc`: ISO-8601 UTC timestamp `YYYY-MM-DDTHH:MM:SSZ` (default `"2026-06-21T12:00:00Z"`). Year must be in `1900..=2100`, with valid calendar month/day (including Gregorian leap years) and clock time (`00..=23`, `00..=59`, `00..=59`). Invalid values return `sky.invalid_parameter` at `/utc`.

Reference check: at `latitude = 51.4778°`, `longitude = 0°`, `2026-06-21T12:01:45Z` (solar transit), solar elevation is `61.96° ± 0.1°`.

## Atmosphere, fog, and clouds

### Atmosphere (Hillaire 2020 / Bruneton 2008 single scattering)

- Earth radius: `earth_radius_m = 6_360_000.0` m.
- Atmosphere top radius: `atmosphere_radius_m = 6_460_000.0` m.
- Default Rayleigh scattering: `[5.802e-6, 13.558e-6, 33.1e-6]` `/m`.
- Default Rayleigh scale height: `8000.0` m.
  - Pure Rayleigh zenith optical depth at sea level is approximately `[0.0464, 0.1085, 0.2648]`, giving transmittance `(0.955, 0.897, 0.767) ± 0.003`.
- Default Mie scattering: `3.996e-6` `/m`, Mie absorption: `4.4e-6` `/m`, scale height: `1200.0` m, Henyey-Greenstein anisotropy `mie_g = 0.8` (valid `(-1, 1)`).
- Default ozone absorption: `[0.650e-6, 1.881e-6, 0.085e-6]` `/m` with tent profile centered at `25_000.0` m (half-width `15_000.0` m).
- Turbidity: multiplier for Mie density (`>= 0.0`, default `1.0`).
- Sun intensity: linear irradiance scale (`>= 0.0`, default `20.0`).

### Fog

- `fog_density`: extinction coefficient in `/m` (`>= 0.0`, default `0.0`).
- `fog_height_falloff`: exponential decay rate in `/m` (`>= 0.0`, default `0.0`).
  - When `0.0` (uniform fog), transmittance over segment length `distance_m` is `exp(-fog_density * distance_m)`.
  - For `fog_density = 0.002 /m` and `distance_m = 500 m`, transmittance is `exp(-1) = 0.3679 ± 1e-4`.
  - When `> 0.0`, optical depth is integrated analytically along the ray segment relative to `fog_base_altitude_m`.

### Clouds

- Single-altitude layer spanning `[cloud_altitude_m, cloud_altitude_m + cloud_thickness_m]` (`altitude_m > 0`, `thickness_m > 0`).
- Evaluated with deterministic 3D gradient/value fBm noise keyed by `seed: u64` (integer hashing, zero `HashMap`, zero platform-dependent RNG).
- Wind vector points along azimuth `cloud_wind_degrees` clockwise from North (`+Y`) at `cloud_wind_speed_mps >= 0`. At query time `at_s`, noise coordinates shift by `wind_dir * cloud_wind_speed_mps * at_s`.
- `cloud_coverage` in `[0.0, 1.0]`. When `0.0`, `cloud_transmittance == 1.0` for all directions. As `coverage` increases across `[0.0, 1.0]`, upper-hemisphere mean transmittance strictly decreases.

## Weather presets and interpolation (`sky.weather`)

Supported presets: `clear`, `overcast`, `rain`, `fog`.

| Preset | `cloud_coverage` | `fog_density` (`/m`) | `precipitation` | `wetness` | `sun_visibility` | `wind_speed_mps` |
|---|---|---|---|---|---|---|
| `clear` | `0.1` | `0.0001` | `0.0` | `0.0` | `1.0` | `3.0` |
| `overcast` | `0.9` | `0.0005` | `0.0` | `0.1` | `0.25` | `6.0` |
| `rain` | `0.95` | `0.002` | `0.8` | `1.0` | `0.15` | `12.0` |
| `fog` | `0.6` | `0.01` | `0.0` | `0.35` | `0.2` | `1.5` |

- `transition_s >= 0.0` (default `0.0`).
- At time offset `at_s >= 0.0`, `t = clamp(at_s / transition_s, 0.0, 1.0)` (or `1.0` if `transition_s == 0.0`).
- Every numeric weather field is linearly interpolated: `from + (to - from) * t`.
- `EvaluatedScene` exposes `sky` and weather `wetness` so material evaluation (such as `runtime::surface::Surface::weathered`) can consume rain wetness directly.

## Operations

- `sky.set` (`edit`): configure atmosphere, cloud, and fog parameters.
- `sky.time` (`edit`): set observer latitude, longitude, and UTC ISO-8601 timestamp.
- `sky.weather` (`edit`): transition to a weather preset (`clear`, `overcast`, `rain`, `fog`) over `transition_s`.
- `sky.sample` (`query`): compute solar azimuth/elevation/direction, atmosphere transmittance, fog transmittance, cloud transmittance, combined radiance, and interpolated weather values at optional `direction`, `distance_m`, and `at_s`.
- `sky.bake` (`external`): render an equirectangular HDR OpenEXR (`.exr`) environment map using the WGSL shader on GPU (`--engine gpu`), deterministic CPU evaluator (`--engine cpu`), or automatic selection (`--engine auto`, default).

## Limits and error codes

- `width` for `sky.bake`: even integer in `16..=8192` (default `1024`). `height` defaults to `width / 2` and must be in `8..=4096`.
- `output` for `sky.bake`: must end in `.exr` and lie outside the project folder. Existing files require `overwrite: true`.
- `sky.invalid_parameter`: returned whenever any sky, time, atmosphere, cloud, fog, weather, sample, or bake parameter is out of range, non-finite, malformed, or unsupported, with `path` pointing to the offending JSON Pointer field (for example `/latitude_degrees`, `/cloud_coverage`, `/fog_density`, `/utc`).
- `render.no_adapter`: returned by `sky.bake --engine gpu` when no GPU adapter is available (or the binary was built without GPU preview support). GPU tests skip with an explicit message when no adapter exists.

## Non-goals

- Exact multi-scattering atmosphere lookup tables
- Raindrop/snowflake particle systems and snow accumulation
- Lightning
- Starfield and lunar phases
