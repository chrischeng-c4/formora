//! Physical sky, atmosphere, cloud, fog, solar position, and weather data types,
//! validation, and deterministic `libm`-based evaluation. See `docs/sky.md`.
use crate::error::{Code, Error};
use crate::operation;
use crate::scene::{Result, Scene};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};

/// Default Earth radius in meters (Bruneton 2008 / Hillaire 2020).
pub const DEFAULT_EARTH_RADIUS_M: f64 = 6_360_000.0;
/// Default atmosphere outer boundary radius in meters (100 km thick shell).
pub const DEFAULT_ATMOSPHERE_RADIUS_M: f64 = 6_460_000.0;
/// Default Rayleigh scattering coefficients at sea level (`/m`, RGB).
pub const DEFAULT_RAYLEIGH_SCATTERING: [f64; 3] = [5.802e-6, 13.558e-6, 33.1e-6];
/// Default Rayleigh scale height in meters.
pub const DEFAULT_RAYLEIGH_SCALE_HEIGHT_M: f64 = 8_000.0;
/// Default Mie scattering coefficient at sea level (`/m`).
pub const DEFAULT_MIE_SCATTERING: f64 = 3.996e-6;
/// Default Mie absorption coefficient at sea level (`/m`).
pub const DEFAULT_MIE_ABSORPTION: f64 = 4.4e-6;
/// Default Mie scale height in meters.
pub const DEFAULT_MIE_SCALE_HEIGHT_M: f64 = 1_200.0;
/// Default Henyey-Greenstein Mie phase anisotropy factor.
pub const DEFAULT_MIE_G: f64 = 0.8;
/// Default ozone absorption coefficients (`/m`, RGB).
pub const DEFAULT_OZONE_ABSORPTION: [f64; 3] = [0.650e-6, 1.881e-6, 0.085e-6];
/// Default sun intensity scale (linear irradiance).
pub const DEFAULT_SUN_INTENSITY: f64 = 20.0;
/// Default UTC timestamp (summer solstice noon).
pub const DEFAULT_UTC: &str = "2026-06-21T12:00:00Z";
/// Minimum supported calendar year for solar position calculation.
pub const MIN_YEAR: i32 = 1900;
/// Maximum supported calendar year for solar position calculation.
pub const MAX_YEAR: i32 = 2100;

/// Single-scattering atmosphere parameters (Rayleigh, Mie, ozone).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AtmosphereParams {
    /// Rayleigh scattering coefficients at sea level in `/m` (linear RGB, each `>= 0`).
    pub rayleigh_scattering: [f64; 3],
    /// Rayleigh exponential scale height in meters (`> 0`).
    pub rayleigh_scale_height_m: f64,
    /// Mie scattering coefficient at sea level in `/m` (`>= 0`).
    pub mie_scattering: f64,
    /// Mie absorption coefficient at sea level in `/m` (`>= 0`).
    pub mie_absorption: f64,
    /// Mie exponential scale height in meters (`> 0`).
    pub mie_scale_height_m: f64,
    /// Henyey-Greenstein Mie phase anisotropy `g` in `(-1, 1)`.
    pub mie_g: f64,
    /// Ozone absorption coefficients in `/m` (linear RGB, each `>= 0`).
    pub ozone_absorption: [f64; 3],
    /// Planetary radius in meters (`> 0`).
    pub earth_radius_m: f64,
    /// Outer atmosphere radius in meters (`> earth_radius_m`).
    pub atmosphere_radius_m: f64,
    /// Linear sun irradiance multiplier (`>= 0`).
    pub sun_intensity: f64,
    /// Mie density turbidity multiplier (`>= 0`).
    pub turbidity: f64,
}

impl Default for AtmosphereParams {
    fn default() -> Self {
        Self {
            rayleigh_scattering: DEFAULT_RAYLEIGH_SCATTERING,
            rayleigh_scale_height_m: DEFAULT_RAYLEIGH_SCALE_HEIGHT_M,
            mie_scattering: DEFAULT_MIE_SCATTERING,
            mie_absorption: DEFAULT_MIE_ABSORPTION,
            mie_scale_height_m: DEFAULT_MIE_SCALE_HEIGHT_M,
            mie_g: DEFAULT_MIE_G,
            ozone_absorption: DEFAULT_OZONE_ABSORPTION,
            earth_radius_m: DEFAULT_EARTH_RADIUS_M,
            atmosphere_radius_m: DEFAULT_ATMOSPHERE_RADIUS_M,
            sun_intensity: DEFAULT_SUN_INTENSITY,
            turbidity: 1.0,
        }
    }
}

/// Single-altitude 3D noise cloud layer parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloudParams {
    /// Fraction of sky covered by clouds in `[0, 1]`.
    pub coverage: f64,
    /// Deterministic PRNG/hash seed for cloud noise.
    pub seed: u64,
    /// Cloud base altitude above sea level in meters (`> 0`).
    pub altitude_m: f64,
    /// Cloud layer thickness in meters (`> 0`).
    pub thickness_m: f64,
    /// Wind direction azimuth in degrees clockwise from North (`+Y`).
    pub wind_degrees: f64,
    /// Wind speed in meters per second (`>= 0`).
    pub wind_speed_mps: f64,
    /// Cloud extinction density multiplier (`>= 0`).
    pub density: f64,
}

impl Default for CloudParams {
    fn default() -> Self {
        Self {
            coverage: 0.35,
            seed: 0,
            altitude_m: 2_000.0,
            thickness_m: 1_000.0,
            wind_degrees: 0.0,
            wind_speed_mps: 5.0,
            density: 1.8,
        }
    }
}

/// Uniform or exponential height fog parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FogParams {
    /// Fog extinction density at `base_altitude_m` in `/m` (`>= 0`).
    pub density: f64,
    /// Exponential vertical falloff rate in `/m` (`>= 0`; `0.0` is uniform fog).
    pub height_falloff: f64,
    /// Reference base altitude in meters.
    pub base_altitude_m: f64,
    /// Linear RGB fog scattering tint (each `>= 0`).
    pub color: [f64; 3],
}

impl Default for FogParams {
    fn default() -> Self {
        Self {
            density: 0.0,
            height_falloff: 0.0,
            base_altitude_m: 0.0,
            color: [0.75, 0.80, 0.88],
        }
    }
}

/// Geographic location and UTC timestamp for solar position calculation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkyTime {
    /// Observer latitude in degrees (`-90..=90`, North positive).
    pub latitude_degrees: f64,
    /// Observer longitude in degrees (`-180..=180`, East positive).
    pub longitude_degrees: f64,
    /// ISO-8601 UTC timestamp `YYYY-MM-DDTHH:MM:SSZ` (year `1900..=2100`).
    pub utc: String,
}

impl Default for SkyTime {
    fn default() -> Self {
        Self {
            latitude_degrees: 0.0,
            longitude_degrees: 0.0,
            utc: DEFAULT_UTC.to_owned(),
        }
    }
}

/// Supported weather presets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WeatherPreset {
    #[default]
    Clear,
    Overcast,
    Rain,
    Fog,
}

impl WeatherPreset {
    /// Canonical numeric weather values for this preset.
    pub fn values(self) -> WeatherValues {
        match self {
            Self::Clear => WeatherValues {
                cloud_coverage: 0.1,
                fog_density: 0.0001,
                precipitation: 0.0,
                wetness: 0.0,
                sun_visibility: 1.0,
                wind_speed_mps: 3.0,
            },
            Self::Overcast => WeatherValues {
                cloud_coverage: 0.9,
                fog_density: 0.0005,
                precipitation: 0.0,
                wetness: 0.1,
                sun_visibility: 0.25,
                wind_speed_mps: 6.0,
            },
            Self::Rain => WeatherValues {
                cloud_coverage: 0.95,
                fog_density: 0.002,
                precipitation: 0.8,
                wetness: 1.0,
                sun_visibility: 0.15,
                wind_speed_mps: 12.0,
            },
            Self::Fog => WeatherValues {
                cloud_coverage: 0.6,
                fog_density: 0.01,
                precipitation: 0.0,
                wetness: 0.35,
                sun_visibility: 0.2,
                wind_speed_mps: 1.5,
            },
        }
    }
}

/// Interpolated numeric weather parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WeatherValues {
    /// Cloud coverage fraction in `[0, 1]`.
    pub cloud_coverage: f64,
    /// Fog extinction density in `/m` (`>= 0`).
    pub fog_density: f64,
    /// Precipitation intensity in `[0, 1]`.
    pub precipitation: f64,
    /// Surface wetness factor in `[0, 1]`.
    pub wetness: f64,
    /// Direct sun visibility multiplier in `[0, 1]`.
    pub sun_visibility: f64,
    /// Wind speed in meters per second (`>= 0`).
    pub wind_speed_mps: f64,
}

impl Default for WeatherValues {
    fn default() -> Self {
        WeatherPreset::Clear.values()
    }
}

impl WeatherValues {
    /// Linearly interpolate between `self` and `other` at `t` clamped to `[0, 1]`.
    pub fn lerp(self, other: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let l = |a: f64, b: f64| a + (b - a) * t;
        Self {
            cloud_coverage: l(self.cloud_coverage, other.cloud_coverage),
            fog_density: l(self.fog_density, other.fog_density),
            precipitation: l(self.precipitation, other.precipitation),
            wetness: l(self.wetness, other.wetness),
            sun_visibility: l(self.sun_visibility, other.sun_visibility),
            wind_speed_mps: l(self.wind_speed_mps, other.wind_speed_mps),
        }
    }
}

/// Weather state and active linear transition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WeatherState {
    /// Target weather preset name.
    pub preset: WeatherPreset,
    /// Starting weather parameters at `at_s = 0`.
    pub from: WeatherValues,
    /// Target weather parameters at `at_s >= transition_s`.
    pub to: WeatherValues,
    /// Transition duration in seconds (`>= 0`).
    pub transition_s: f64,
    /// Whether `sky.weather` overrides cloud coverage, fog density, and wind speed.
    #[serde(default)]
    pub active: bool,
}

impl Default for WeatherState {
    fn default() -> Self {
        let values = WeatherPreset::Clear.values();
        Self {
            preset: WeatherPreset::Clear,
            from: values,
            to: values,
            transition_s: 0.0,
            active: false,
        }
    }
}

impl WeatherState {
    /// Evaluate weather parameters at `at_s` seconds into the transition.
    pub fn values_at(&self, at_s: f64) -> WeatherValues {
        if self.transition_s <= 0.0 {
            self.to
        } else {
            self.from.lerp(self.to, at_s / self.transition_s)
        }
    }
}

/// Complete scene sky configuration stored in `Scene::sky`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkyData {
    #[serde(default)]
    pub atmosphere: AtmosphereParams,
    #[serde(default)]
    pub cloud: CloudParams,
    #[serde(default)]
    pub fog: FogParams,
    #[serde(default)]
    pub time: SkyTime,
    #[serde(default)]
    pub weather: WeatherState,
}

impl SkyData {
    /// Effective cloud coverage at `at_s`, respecting active weather transitions.
    pub fn effective_cloud_coverage(&self, at_s: f64) -> f64 {
        if self.weather.active {
            self.weather.values_at(at_s).cloud_coverage
        } else {
            self.cloud.coverage
        }
    }

    /// Effective fog density (`/m`) at `at_s`, respecting active weather transitions.
    pub fn effective_fog_density(&self, at_s: f64) -> f64 {
        if self.weather.active {
            self.weather.values_at(at_s).fog_density
        } else {
            self.fog.density
        }
    }

    /// Effective wind speed (`m/s`) at `at_s`, respecting active weather transitions.
    pub fn effective_wind_speed_mps(&self, at_s: f64) -> f64 {
        if self.weather.active {
            self.weather.values_at(at_s).wind_speed_mps
        } else {
            self.cloud.wind_speed_mps
        }
    }

    /// Effective direct sun visibility in `[0, 1]` at `at_s`.
    pub fn effective_sun_visibility(&self, at_s: f64) -> f64 {
        if self.weather.active {
            self.weather.values_at(at_s).sun_visibility
        } else {
            1.0
        }
    }

    /// Effective surface wetness in `[0, 1]` at `at_s`.
    pub fn effective_wetness(&self, at_s: f64) -> f64 {
        if self.weather.active {
            self.weather.values_at(at_s).wetness
        } else {
            0.0
        }
    }
}

/// Parsed UTC calendar timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcDateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Parse a strict ISO-8601 UTC timestamp `YYYY-MM-DDTHH:MM:SSZ` with year in `1900..=2100`.
pub fn parse_utc_timestamp(utc: &str, path: &str) -> operation::Result<UtcDateTime> {
    let invalid = |msg: &str| {
        Error::new(Code::SkyInvalidParameter, path, msg)
            .hint("use YYYY-MM-DDTHH:MM:SSZ with year in 1900..=2100")
    };
    let b = utc.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return Err(invalid(&format!("invalid UTC timestamp format: {utc:?}")));
    }
    let parse_u = |start: usize, end: usize| -> operation::Result<u32> {
        let s = &utc[start..end];
        if !s.bytes().all(|c| c.is_ascii_digit()) {
            return Err(invalid(&format!("invalid UTC timestamp digits: {utc:?}")));
        }
        s.parse::<u32>()
            .map_err(|_| invalid(&format!("invalid UTC timestamp digits: {utc:?}")))
    };
    let year = parse_u(0, 4)? as i32;
    let month = parse_u(5, 7)?;
    let day = parse_u(8, 10)?;
    let hour = parse_u(11, 13)?;
    let minute = parse_u(14, 16)?;
    let second = parse_u(17, 19)?;
    if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
        return Err(invalid(&format!(
            "UTC year {year} is outside {MIN_YEAR}..={MAX_YEAR}"
        )));
    }
    let max_day = days_in_month(year, month);
    if !(1..=12).contains(&month) || day < 1 || day > max_day {
        return Err(invalid(&format!("invalid calendar date in {utc:?}")));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(invalid(&format!("invalid clock time in {utc:?}")));
    }
    Ok(UtcDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

/// Solar position in right-handed Z-up local horizontal frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SolarPosition {
    /// Solar azimuth in degrees clockwise from North (`+Y`), in `[0, 360)`.
    pub azimuth_degrees: f64,
    /// Solar elevation above the horizon in degrees, in `[-90, 90]`.
    pub elevation_degrees: f64,
    /// Unit vector pointing toward the sun (`+X` East, `+Y` North, `+Z` Zenith).
    pub direction: [f64; 3],
}

/// Compute solar position using the public NOAA / Meeus equations and `libm`.
pub fn solar_position(time: &SkyTime) -> operation::Result<SolarPosition> {
    if !time.latitude_degrees.is_finite() || !(-90.0..=90.0).contains(&time.latitude_degrees) {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/latitude_degrees",
            format!(
                "latitude_degrees must be finite and in -90..=90, got {}",
                time.latitude_degrees
            ),
        ));
    }
    if !time.longitude_degrees.is_finite() || !(-180.0..=180.0).contains(&time.longitude_degrees) {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/longitude_degrees",
            format!(
                "longitude_degrees must be finite and in -180..=180, got {}",
                time.longitude_degrees
            ),
        ));
    }
    let dt = parse_utc_timestamp(&time.utc, "/utc")?;

    let (y, m) = if dt.month <= 2 {
        (dt.year - 1, dt.month as i32 + 12)
    } else {
        (dt.year, dt.month as i32)
    };
    let a = y / 100;
    let b = 2 - a + a / 4;
    let utc_minutes = dt.hour as f64 * 60.0 + dt.minute as f64 + dt.second as f64 / 60.0;
    let frac_day = utc_minutes / 1440.0;
    let jd = libm::floor(365.25 * (y + 4716) as f64)
        + libm::floor(30.6001 * (m + 1) as f64)
        + dt.day as f64
        + frac_day
        + b as f64
        - 1524.5;
    let t = (jd - 2_451_545.0) / 36_525.0;

    let deg_to_rad = PI / 180.0;
    let rad_to_deg = 180.0 / PI;

    let l0_deg = (280.46646 + t * (36000.76983 + t * 0.0003032)).rem_euclid(360.0);
    let m_deg = 357.52911 + t * (35999.05029 - 0.0001537 * t);
    let e = 0.016708634 - t * (0.000042037 + 0.0000001267 * t);

    let l0_rad = l0_deg * deg_to_rad;
    let m_rad = m_deg * deg_to_rad;

    let c_deg = libm::sin(m_rad) * (1.914602 - t * (0.004817 + 0.000014 * t))
        + libm::sin(2.0 * m_rad) * (0.019993 - 0.000101 * t)
        + libm::sin(3.0 * m_rad) * 0.000289;
    let sun_true_long_deg = l0_deg + c_deg;
    let omega_deg = 125.04 - 1934.136 * t;
    let omega_rad = omega_deg * deg_to_rad;
    let lambda_deg = sun_true_long_deg - 0.00569 - 0.00478 * libm::sin(omega_rad);

    let eps0_deg =
        23.0 + (26.0 + (21.448 - t * (46.8150 + t * (0.00059 - t * 0.001813))) / 60.0) / 60.0;
    let eps_deg = eps0_deg + 0.00256 * libm::cos(omega_rad);
    let eps_rad = eps_deg * deg_to_rad;
    let lambda_rad = lambda_deg * deg_to_rad;

    let decl_rad = libm::asin((libm::sin(eps_rad) * libm::sin(lambda_rad)).clamp(-1.0, 1.0));

    let half_eps = libm::tan(eps_rad * 0.5);
    let var_y = half_eps * half_eps;
    let eot_minutes = 4.0
        * rad_to_deg
        * (var_y * libm::sin(2.0 * l0_rad) - 2.0 * e * libm::sin(m_rad)
            + 4.0 * e * var_y * libm::sin(m_rad) * libm::cos(2.0 * l0_rad)
            - 0.5 * var_y * var_y * libm::sin(4.0 * l0_rad)
            - 1.25 * e * e * libm::sin(2.0 * m_rad));

    let tst = (utc_minutes + eot_minutes + 4.0 * time.longitude_degrees).rem_euclid(1440.0);
    let ha_deg = if tst * 0.25 < 0.0 {
        tst * 0.25 + 180.0
    } else {
        tst * 0.25 - 180.0
    };
    let ha_rad = ha_deg * deg_to_rad;
    let lat_rad = time.latitude_degrees * deg_to_rad;

    let sin_lat = libm::sin(lat_rad);
    let cos_lat = libm::cos(lat_rad);
    let sin_decl = libm::sin(decl_rad);
    let cos_decl = libm::cos(decl_rad);

    let cos_zenith = (sin_lat * sin_decl + cos_lat * cos_decl * libm::cos(ha_rad)).clamp(-1.0, 1.0);
    let zenith_rad = libm::acos(cos_zenith);
    let elevation_degrees = 90.0 - zenith_rad * rad_to_deg;

    let sin_az = -cos_decl * libm::sin(ha_rad);
    let cos_az = sin_decl * cos_lat - cos_decl * sin_lat * libm::cos(ha_rad);
    let azimuth_degrees = (libm::atan2(sin_az, cos_az) * rad_to_deg).rem_euclid(360.0);

    let az_rad = azimuth_degrees * deg_to_rad;
    let el_rad = elevation_degrees * deg_to_rad;
    let cos_el = libm::cos(el_rad);
    let direction = [
        cos_el * libm::sin(az_rad),
        cos_el * libm::cos(az_rad),
        libm::sin(el_rad),
    ];

    Ok(SolarPosition {
        azimuth_degrees,
        elevation_degrees,
        direction,
    })
}

#[inline]
fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
        return None;
    }
    let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if len_sq <= 1e-18 {
        return None;
    }
    let inv = 1.0 / libm::sqrt(len_sq);
    Some([v[0] * inv, v[1] * inv, v[2] * inv])
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Ray-sphere intersection distances `(near, far)` for a sphere centered at origin.
/// Returns `None` if the ray misses the sphere.
#[inline]
fn ray_sphere(origin: [f64; 3], dir: [f64; 3], radius: f64) -> Option<(f64, f64)> {
    let b = dot3(origin, dir);
    let c = dot3(origin, origin) - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let s = libm::sqrt(disc);
    Some((-b - s, -b + s))
}

/// Atmosphere density factors `(rayleigh, mie, ozone)` at altitude `h_m` above sea level.
#[inline]
fn atmosphere_densities(atmo: &AtmosphereParams, h_m: f64) -> (f64, f64, f64) {
    let h = h_m.max(0.0);
    let d_r = libm::exp(-h / atmo.rayleigh_scale_height_m);
    let d_m = libm::exp(-h / atmo.mie_scale_height_m) * atmo.turbidity;
    let d_o = (1.0 - (h - 25_000.0).abs() / 15_000.0).max(0.0);
    (d_r, d_m, d_o)
}

/// Atmosphere optical depth RGB along ray from `origin` (planet-centered) along unit `dir` to `t_max`.
fn optical_depth(
    atmo: &AtmosphereParams,
    origin: [f64; 3],
    dir: [f64; 3],
    t_max: f64,
    steps: usize,
) -> [f64; 3] {
    if t_max <= 0.0 || steps == 0 {
        return [0.0; 3];
    }
    let dt = t_max / steps as f64;
    let mie_ext = atmo.mie_scattering + atmo.mie_absorption;
    let mut sum_r = 0.0;
    let mut sum_m = 0.0;
    let mut sum_o = 0.0;
    for i in 0..steps {
        let t = (i as f64 + 0.5) * dt;
        let px = origin[0] + dir[0] * t;
        let py = origin[1] + dir[1] * t;
        let pz = origin[2] + dir[2] * t;
        let r = libm::sqrt(px * px + py * py + pz * pz);
        let (dr, dm, do_) = atmosphere_densities(atmo, r - atmo.earth_radius_m);
        sum_r += dr;
        sum_m += dm;
        sum_o += do_;
    }
    let mut tau = [0.0; 3];
    for (c, slot) in tau.iter_mut().enumerate() {
        *slot = dt
            * (atmo.rayleigh_scattering[c] * sum_r
                + mie_ext * sum_m
                + atmo.ozone_absorption[c] * sum_o);
    }
    tau
}

/// Compute RGB atmosphere transmittance from `altitude_m` along unit `dir` to top of atmosphere.
pub fn atmosphere_transmittance(
    atmo: &AtmosphereParams,
    altitude_m: f64,
    dir: [f64; 3],
) -> [f64; 3] {
    let Some(d) = normalize3(dir) else {
        return [0.0; 3];
    };
    let origin = [0.0, 0.0, atmo.earth_radius_m + altitude_m.max(0.0)];
    let Some((_, t_top)) = ray_sphere(origin, d, atmo.atmosphere_radius_m) else {
        return [1.0; 3];
    };
    if t_top <= 0.0 {
        return [1.0; 3];
    }
    let tau = optical_depth(atmo, origin, d, t_top, 64);
    [libm::exp(-tau[0]), libm::exp(-tau[1]), libm::exp(-tau[2])]
}

/// Evaluate single-scattering sky radiance (linear RGB) along unit `dir`.
pub fn evaluate_atmosphere_radiance(
    atmo: &AtmosphereParams,
    sun_dir: [f64; 3],
    sun_visibility: f64,
    dir: [f64; 3],
) -> [f64; 3] {
    let Some(d) = normalize3(dir) else {
        return [0.0; 3];
    };
    let Some(s) = normalize3(sun_dir) else {
        return [0.0; 3];
    };
    let origin = [0.0, 0.0, atmo.earth_radius_m + 1.0];
    let Some((_, t_top)) = ray_sphere(origin, d, atmo.atmosphere_radius_m) else {
        return [0.0; 3];
    };
    if t_top <= 0.0 {
        return [0.0; 3];
    }
    let hits_ground = ray_sphere(origin, d, atmo.earth_radius_m)
        .filter(|(t0, _)| *t0 > 0.0)
        .map(|(t0, _)| t0);
    let t_max = hits_ground.unwrap_or(t_top);

    let cos_theta = dot3(d, s).clamp(-1.0, 1.0);
    let phase_r = 3.0 / (16.0 * PI) * (1.0 + cos_theta * cos_theta);
    let g = atmo.mie_g;
    let denom = (1.0 + g * g - 2.0 * g * cos_theta).max(1e-6);
    let phase_m = (1.0 - g * g) / (4.0 * PI * denom * libm::sqrt(denom));

    let mie_ext = atmo.mie_scattering + atmo.mie_absorption;
    let steps = 24usize;
    let dt = t_max / steps as f64;
    let mut t_view = [1.0_f64; 3];
    let mut accum = [0.0_f64; 3];

    for i in 0..steps {
        let t = (i as f64 + 0.5) * dt;
        let p = [
            origin[0] + d[0] * t,
            origin[1] + d[1] * t,
            origin[2] + d[2] * t,
        ];
        let r = libm::sqrt(dot3(p, p));
        let (dr, dm, do_) = atmosphere_densities(atmo, r - atmo.earth_radius_m);

        let sigma_t = [
            atmo.rayleigh_scattering[0] * dr + mie_ext * dm + atmo.ozone_absorption[0] * do_,
            atmo.rayleigh_scattering[1] * dr + mie_ext * dm + atmo.ozone_absorption[1] * do_,
            atmo.rayleigh_scattering[2] * dr + mie_ext * dm + atmo.ozone_absorption[2] * do_,
        ];
        let step_t = [
            libm::exp(-sigma_t[0] * dt),
            libm::exp(-sigma_t[1] * dt),
            libm::exp(-sigma_t[2] * dt),
        ];

        // Check Earth occlusion toward the sun.
        let sun_blocked = ray_sphere(p, s, atmo.earth_radius_m)
            .is_some_and(|(t0, t1)| t0 > 0.0 || t1 > 0.0 && dot3(p, s) < 0.0);
        if !sun_blocked {
            if let Some((_, t_sun_top)) = ray_sphere(p, s, atmo.atmosphere_radius_m) {
                let tau_sun = optical_depth(atmo, p, s, t_sun_top.max(0.0), 12);
                for c in 0..3 {
                    let t_sun = libm::exp(-tau_sun[c]);
                    let scatter = atmo.rayleigh_scattering[c] * dr * phase_r
                        + atmo.mie_scattering * dm * phase_m;
                    let s_in = scatter * t_sun * atmo.sun_intensity * sun_visibility;
                    // Energy-conserving analytical step integral (Hillaire 2020).
                    let integ = if sigma_t[c] > 1e-12 {
                        s_in * (1.0 - step_t[c]) / sigma_t[c]
                    } else {
                        s_in * dt
                    };
                    accum[c] += t_view[c] * integ;
                }
            }
        }
        t_view[0] *= step_t[0];
        t_view[1] *= step_t[1];
        t_view[2] *= step_t[2];
    }

    if hits_ground.is_some() {
        let ground_albedo = 0.08;
        let sun_up = s[2].max(0.0);
        for c in 0..3 {
            accum[c] +=
                t_view[c] * ground_albedo * sun_up * atmo.sun_intensity * sun_visibility / PI;
        }
    }

    accum
}

/// Fog transmittance along a segment of length `distance_m` starting at `start_z_m` along `dir`.
pub fn fog_transmittance(
    fog: &FogParams,
    density_override: f64,
    start_z_m: f64,
    dir: [f64; 3],
    distance_m: f64,
) -> f64 {
    if density_override <= 0.0 || distance_m <= 0.0 {
        return 1.0;
    }
    let Some(d) = normalize3(dir) else {
        return 1.0;
    };
    let k = fog.height_falloff;
    let tau = if k <= 0.0 {
        density_override * distance_m
    } else {
        let h0 = (start_z_m - fog.base_altitude_m).max(-1000.0);
        let base = density_override * libm::exp(-k * h0);
        let kd = k * d[2];
        if kd.abs() < 1e-6 {
            base * distance_m
        } else {
            (base * (1.0 - libm::exp(-kd * distance_m)) / kd).max(0.0)
        }
    };
    libm::exp(-tau.max(0.0)).clamp(0.0, 1.0)
}

/// Deterministic integer hash (SplitMix64 finalizer).
#[inline]
fn hash3(ix: i64, iy: i64, iz: i64, seed: u64) -> f64 {
    let mut x = seed
        ^ (ix as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (iy as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (iz as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    // Map upper 53 bits uniformly into [0, 1).
    ((x >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

#[inline]
fn smoothstep01(t: f64) -> f64 {
    let c = t.clamp(0.0, 1.0);
    c * c * (3.0 - 2.0 * c)
}

/// Smooth 3D value noise in `[0, 1]`.
fn value_noise_3d(x: f64, y: f64, z: f64, seed: u64) -> f64 {
    let fx = libm::floor(x);
    let fy = libm::floor(y);
    let fz = libm::floor(z);
    let ix = fx as i64;
    let iy = fy as i64;
    let iz = fz as i64;
    let ux = smoothstep01(x - fx);
    let uy = smoothstep01(y - fy);
    let uz = smoothstep01(z - fz);

    let lerp = |a: f64, b: f64, t: f64| a + (b - a) * t;
    let c000 = hash3(ix, iy, iz, seed);
    let c100 = hash3(ix + 1, iy, iz, seed);
    let c010 = hash3(ix, iy + 1, iz, seed);
    let c110 = hash3(ix + 1, iy + 1, iz, seed);
    let c001 = hash3(ix, iy, iz + 1, seed);
    let c101 = hash3(ix + 1, iy, iz + 1, seed);
    let c011 = hash3(ix, iy + 1, iz + 1, seed);
    let c111 = hash3(ix + 1, iy + 1, iz + 1, seed);

    let x00 = lerp(c000, c100, ux);
    let x10 = lerp(c010, c110, ux);
    let x01 = lerp(c001, c101, ux);
    let x11 = lerp(c011, c111, ux);
    let y0 = lerp(x00, x10, uy);
    let y1 = lerp(x01, x11, uy);
    lerp(y0, y1, uz)
}

/// 4-octave deterministic 3D fBm noise mapped to `[0, 1]`.
pub fn cloud_fbm_3d(x: f64, y: f64, z: f64, seed: u64) -> f64 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut freq = 1.0;
    let mut norm = 0.0;
    for octave in 0..4u64 {
        let s = seed.wrapping_add(octave.wrapping_mul(0x517C_C1B7_2722_0A95));
        sum += amp * value_noise_3d(x * freq, y * freq, z * freq, s);
        norm += amp;
        freq *= 2.02;
        amp *= 0.5;
    }
    (sum / norm).clamp(0.0, 1.0)
}

/// Cloud layer transmittance in `[0, 1]` along unit `dir` at elapsed wind time `at_s`.
pub fn cloud_transmittance(
    cloud: &CloudParams,
    coverage_override: f64,
    wind_speed_override: f64,
    dir: [f64; 3],
    at_s: f64,
) -> f64 {
    let cov = coverage_override.clamp(0.0, 1.0);
    if cov <= 0.0 {
        return 1.0;
    }
    let Some(d) = normalize3(dir) else {
        return 1.0;
    };
    if d[2] <= 0.0 {
        return 1.0;
    }
    let t_hit = cloud.altitude_m / d[2].max(0.02);
    let wind_rad = cloud.wind_degrees * (PI / 180.0);
    let wind_offset_x = libm::sin(wind_rad) * wind_speed_override * at_s;
    let wind_offset_y = libm::cos(wind_rad) * wind_speed_override * at_s;

    let inv_scale = 1.0 / 2_500.0;
    let sx = (d[0] * t_hit - wind_offset_x) * inv_scale;
    let sy = (d[1] * t_hit - wind_offset_y) * inv_scale;
    let sz = (cloud.altitude_m + cloud.thickness_m * 0.5) * inv_scale;
    let n = cloud_fbm_3d(sx, sy, sz, cloud.seed);

    // Remap noise against coverage threshold and boost contrast gently for crisp cloud edges.
    let shaped = ((n - 0.25) / 0.5).clamp(0.0, 1.0);
    let threshold = 1.0 - cov;
    let raw = ((shaped - threshold) / (1.0 - threshold).max(1e-4)).clamp(0.0, 1.0);
    let density_factor = smoothstep01(raw) * cov;
    let path_factor = (1.0 / d[2].max(0.15)).min(4.0);
    let tau = cloud.density * density_factor * path_factor;
    libm::exp(-tau.max(0.0)).clamp(0.0, 1.0)
}

/// Complete sample result returned by `sky.sample`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SkySample {
    pub solar: SolarPosition,
    /// Linear RGB atmosphere transmittance toward `direction`.
    pub atmosphere_transmittance: [f64; 3],
    /// Scalar fog transmittance along `distance_m` toward `direction`.
    pub fog_transmittance: f64,
    /// Scalar cloud transmittance toward `direction` at `at_s`.
    pub cloud_transmittance: f64,
    /// Combined sky linear RGB radiance toward `direction`.
    pub radiance: [f64; 3],
    /// Interpolated weather values at `at_s`.
    pub weather: WeatherValues,
    /// Active weather preset name.
    pub preset: WeatherPreset,
}

/// Evaluate all sky quantities for `sky` toward `direction` over `distance_m` at time `at_s`.
pub fn sample_sky(
    sky: &SkyData,
    direction: [f64; 3],
    distance_m: f64,
    at_s: f64,
) -> operation::Result<SkySample> {
    let Some(dir) = normalize3(direction) else {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/direction",
            "direction must be finite and non-zero",
        ));
    };
    if !distance_m.is_finite() || distance_m < 0.0 {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/distance_m",
            format!("distance_m must be finite and >= 0, got {distance_m}"),
        ));
    }
    if !at_s.is_finite() || at_s < 0.0 {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/at_s",
            format!("at_s must be finite and >= 0, got {at_s}"),
        ));
    }
    let solar = solar_position(&sky.time)?;
    let weather = if sky.weather.active {
        sky.weather.values_at(at_s)
    } else {
        WeatherValues {
            cloud_coverage: sky.cloud.coverage,
            fog_density: sky.fog.density,
            precipitation: 0.0,
            wetness: 0.0,
            sun_visibility: 1.0,
            wind_speed_mps: sky.cloud.wind_speed_mps,
        }
    };
    let atmo_t = atmosphere_transmittance(&sky.atmosphere, 0.0, dir);
    let fog_t = fog_transmittance(&sky.fog, weather.fog_density, 0.0, dir, distance_m);
    let cloud_t = cloud_transmittance(
        &sky.cloud,
        weather.cloud_coverage,
        weather.wind_speed_mps,
        dir,
        at_s,
    );
    let mut radiance = evaluate_atmosphere_radiance(
        &sky.atmosphere,
        solar.direction,
        weather.sun_visibility,
        dir,
    );
    if cloud_t < 1.0 && dir[2] > 0.0 {
        let sun_lift = solar.direction[2].max(0.0);
        let cloud_radiance = (0.15 + 0.85 * sun_lift)
            * sky.atmosphere.sun_intensity
            * 0.12
            * (0.4 + 0.6 * weather.sun_visibility);
        for c in &mut radiance {
            *c = *c * cloud_t + cloud_radiance * (1.0 - cloud_t);
        }
    }
    let sky_fog_t = fog_transmittance(&sky.fog, weather.fog_density, 0.0, dir, distance_m);
    if sky_fog_t < 1.0 && distance_m > 0.0 {
        let sun_lift = solar.direction[2].max(0.0);
        for (c, rad) in radiance.iter_mut().enumerate() {
            let fog_col =
                sky.fog.color[c] * (0.1 + 0.9 * sun_lift) * sky.atmosphere.sun_intensity * 0.05;
            *rad = *rad * sky_fog_t + fog_col * (1.0 - sky_fog_t);
        }
    }
    Ok(SkySample {
        solar,
        atmosphere_transmittance: atmo_t,
        fog_transmittance: fog_t,
        cloud_transmittance: cloud_t,
        radiance,
        weather,
        preset: sky.weather.preset,
    })
}

/// Convert equirectangular pixel center `(x, y)` inside `(width, height)` to unit direction (Z up).
/// Column `x` maps azimuth clockwise from North (`+Y`), row `y = 0` is zenith (`+Z`).
pub fn equirect_pixel_dir(x: usize, y: usize, width: usize, height: usize) -> [f64; 3] {
    let az = (x as f64 + 0.5) / width as f64 * TAU;
    let theta = (y as f64 + 0.5) / height as f64 * PI;
    let sin_t = libm::sin(theta);
    [
        sin_t * libm::sin(az),
        sin_t * libm::cos(az),
        libm::cos(theta),
    ]
}

fn check_non_neg_finite(val: f64, path: &str, name: &str) -> operation::Result<()> {
    if !val.is_finite() || val < 0.0 {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            path,
            format!("{name} must be finite and >= 0, got {val}"),
        ));
    }
    Ok(())
}

fn check_pos_finite(val: f64, path: &str, name: &str) -> operation::Result<()> {
    if !val.is_finite() || val <= 0.0 {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            path,
            format!("{name} must be finite and > 0, got {val}"),
        ));
    }
    Ok(())
}

fn check_unit(val: f64, path: &str, name: &str) -> operation::Result<()> {
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            path,
            format!("{name} must be finite and in 0..=1, got {val}"),
        ));
    }
    Ok(())
}

/// Validate all fields of [`SkyData`], returning `sky.invalid_parameter` with exact JSON Pointer path.
pub fn validate_sky(sky: &SkyData) -> operation::Result<()> {
    let a = &sky.atmosphere;
    for (i, &v) in a.rayleigh_scattering.iter().enumerate() {
        check_non_neg_finite(v, &format!("/rayleigh/{i}"), "rayleigh")?;
    }
    check_pos_finite(
        a.rayleigh_scale_height_m,
        "/rayleigh_scale_height_m",
        "rayleigh_scale_height_m",
    )?;
    check_non_neg_finite(a.mie_scattering, "/mie", "mie_scattering")?;
    check_non_neg_finite(a.mie_absorption, "/mie_absorption", "mie_absorption")?;
    check_pos_finite(
        a.mie_scale_height_m,
        "/mie_scale_height_m",
        "mie_scale_height_m",
    )?;
    if !a.mie_g.is_finite() || a.mie_g <= -1.0 || a.mie_g >= 1.0 {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/mie_g",
            format!("mie_g must be finite and in (-1, 1), got {}", a.mie_g),
        ));
    }
    for (i, &v) in a.ozone_absorption.iter().enumerate() {
        check_non_neg_finite(v, &format!("/ozone/{i}"), "ozone")?;
    }
    check_pos_finite(a.earth_radius_m, "/earth_radius_m", "earth_radius_m")?;
    if !a.atmosphere_radius_m.is_finite() || a.atmosphere_radius_m <= a.earth_radius_m {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/atmosphere_radius_m",
            "atmosphere_radius_m must be finite and > earth_radius_m",
        ));
    }
    check_non_neg_finite(a.sun_intensity, "/sun_intensity", "sun_intensity")?;
    check_non_neg_finite(a.turbidity, "/turbidity", "turbidity")?;

    let c = &sky.cloud;
    check_unit(c.coverage, "/cloud_coverage", "cloud_coverage")?;
    check_pos_finite(c.altitude_m, "/cloud_altitude_m", "cloud_altitude_m")?;
    check_pos_finite(c.thickness_m, "/cloud_thickness_m", "cloud_thickness_m")?;
    if !c.wind_degrees.is_finite() {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/cloud_wind_degrees",
            "cloud_wind_degrees must be finite",
        ));
    }
    check_non_neg_finite(
        c.wind_speed_mps,
        "/cloud_wind_speed_mps",
        "cloud_wind_speed_mps",
    )?;
    check_non_neg_finite(c.density, "/cloud_density", "cloud_density")?;

    let f = &sky.fog;
    check_non_neg_finite(f.density, "/fog_density", "fog_density")?;
    check_non_neg_finite(
        f.height_falloff,
        "/fog_height_falloff",
        "fog_height_falloff",
    )?;
    if !f.base_altitude_m.is_finite() {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/fog_base_altitude_m",
            "fog_base_altitude_m must be finite",
        ));
    }
    for (i, &v) in f.color.iter().enumerate() {
        check_non_neg_finite(v, &format!("/fog_color/{i}"), "fog_color")?;
    }

    let _ = solar_position(&sky.time)?;

    let w = &sky.weather;
    check_non_neg_finite(w.transition_s, "/transition_s", "transition_s")?;
    for (label, vals) in [("from", &w.from), ("to", &w.to)] {
        check_unit(
            vals.cloud_coverage,
            &format!("/weather/{label}/cloud_coverage"),
            "cloud_coverage",
        )?;
        check_non_neg_finite(
            vals.fog_density,
            &format!("/weather/{label}/fog_density"),
            "fog_density",
        )?;
        check_unit(
            vals.precipitation,
            &format!("/weather/{label}/precipitation"),
            "precipitation",
        )?;
        check_unit(
            vals.wetness,
            &format!("/weather/{label}/wetness"),
            "wetness",
        )?;
        check_unit(
            vals.sun_visibility,
            &format!("/weather/{label}/sun_visibility"),
            "sun_visibility",
        )?;
        check_non_neg_finite(
            vals.wind_speed_mps,
            &format!("/weather/{label}/wind_speed_mps"),
            "wind_speed_mps",
        )?;
    }
    Ok(())
}

/// Validate `scene.sky` when present.
pub fn validate(scene: &Scene) -> Result<()> {
    if let Some(sky) = &scene.sky {
        validate_sky(sky).map_err(|e| crate::scene::SceneError(e.message))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leap_year_validation() {
        assert!(parse_utc_timestamp("2024-02-29T12:00:00Z", "/utc").is_ok());
        assert!(parse_utc_timestamp("2026-02-29T12:00:00Z", "/utc").is_err());
        assert!(parse_utc_timestamp("1900-02-29T12:00:00Z", "/utc").is_err());
        assert!(parse_utc_timestamp("2000-02-29T12:00:00Z", "/utc").is_ok());
    }

    #[test]
    fn ac1_and_ac2_and_ac3_math_precision() {
        let time = SkyTime {
            latitude_degrees: 51.4778,
            longitude_degrees: 0.0,
            utc: "2026-06-21T12:01:45Z".to_owned(),
        };
        let sun = solar_position(&time).unwrap();
        assert!(
            (sun.elevation_degrees - 61.96).abs() < 0.05,
            "elev={}",
            sun.elevation_degrees
        );

        let atmo = AtmosphereParams {
            mie_scattering: 0.0,
            mie_absorption: 0.0,
            ozone_absorption: [0.0; 3],
            ..Default::default()
        };
        let t = atmosphere_transmittance(&atmo, 0.0, [0.0, 0.0, 1.0]);
        assert!((t[0] - 0.955).abs() < 0.001, "R={}", t[0]);
        assert!((t[1] - 0.897).abs() < 0.001, "G={}", t[1]);
        assert!((t[2] - 0.767).abs() < 0.001, "B={}", t[2]);

        let ft = fog_transmittance(&FogParams::default(), 0.002, 0.0, [1.0, 0.0, 0.0], 500.0);
        assert!((ft - (-1.0_f64).exp()).abs() < 1e-12);
    }

    #[test]
    fn fail_validation_on_invalid_sky_fields() {
        let mut sky = SkyData::default();
        sky.atmosphere.mie_g = 1.0;
        assert_eq!(validate_sky(&sky).unwrap_err().path, "/mie_g");
        sky = SkyData::default();
        sky.fog.density = -1.0;
        assert_eq!(validate_sky(&sky).unwrap_err().path, "/fog_density");
        assert!(validate(&Scene::default()).is_ok());
    }
}
