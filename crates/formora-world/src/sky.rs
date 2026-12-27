//! Sky, atmosphere, cloud, fog, time, and weather operations registered by `formora-world`.
//! Pure deterministic evaluation lives in `formora_core::sky`; GPU shading and EXR baking live
//! in `formora_render::sky`. See `docs/sky.md`.
use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::sky::{
    SkyData, SkySample, SolarPosition, WeatherPreset, WeatherValues, sample_sky, solar_position,
    validate_sky,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Registers `sky.set`, `sky.time`, `sky.weather`, and `sky.sample`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for op in [
        Operation::edit(
            "sky.set",
            "Configure physical atmosphere, cloud layer, and fog parameters",
            sky_set,
        )
        .example(json!({"cloud_coverage": 0.4, "fog_density": 0.002})),
        Operation::edit(
            "sky.time",
            "Set observer latitude, longitude, and UTC timestamp for solar position",
            sky_time,
        )
        .example(json!({
            "latitude_degrees": 25.03,
            "longitude_degrees": 121.56,
            "utc": "2026-06-21T04:00:00Z"
        })),
        Operation::edit(
            "sky.weather",
            "Apply a weather preset with optional linear transition duration in seconds",
            sky_weather,
        )
        .example(json!({"preset": "rain", "transition_s": 60.0})),
        Operation::query(
            "sky.sample",
            "Sample solar position, atmosphere/fog/cloud transmittance, radiance, and weather",
            sky_sample,
        )
        .example(json!({"direction": [0.0, 0.0, 1.0], "at_s": 30.0})),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkySetInput {
    /// Rayleigh scattering coefficients at sea level in `/m` (linear RGB, each `>= 0`).
    pub rayleigh: Option<[f64; 3]>,
    /// Rayleigh exponential scale height in meters (`> 0`).
    pub rayleigh_scale_height_m: Option<f64>,
    /// Mie scattering coefficient at sea level in `/m` (`>= 0`).
    pub mie: Option<f64>,
    /// Mie absorption coefficient at sea level in `/m` (`>= 0`).
    pub mie_absorption: Option<f64>,
    /// Mie exponential scale height in meters (`> 0`).
    pub mie_scale_height_m: Option<f64>,
    /// Henyey-Greenstein Mie phase anisotropy in `(-1, 1)`.
    pub mie_g: Option<f64>,
    /// Ozone absorption coefficients in `/m` (linear RGB, each `>= 0`).
    pub ozone: Option<[f64; 3]>,
    /// Mie density turbidity multiplier (`>= 0`).
    pub turbidity: Option<f64>,
    /// Linear sun irradiance multiplier (`>= 0`).
    pub sun_intensity: Option<f64>,
    /// Cloud coverage fraction in `[0, 1]`.
    pub cloud_coverage: Option<f64>,
    /// Deterministic cloud noise seed.
    pub cloud_seed: Option<u64>,
    /// Cloud base altitude above sea level in meters (`> 0`).
    pub cloud_altitude_m: Option<f64>,
    /// Cloud layer thickness in meters (`> 0`).
    pub cloud_thickness_m: Option<f64>,
    /// Wind direction azimuth in degrees clockwise from North (`+Y`).
    pub cloud_wind_degrees: Option<f64>,
    /// Wind speed in meters per second (`>= 0`).
    pub cloud_wind_speed_mps: Option<f64>,
    /// Cloud extinction density multiplier (`>= 0`).
    pub cloud_density: Option<f64>,
    /// Fog extinction density in `/m` (`>= 0`).
    pub fog_density: Option<f64>,
    /// Exponential fog height falloff in `/m` (`>= 0`; `0` is uniform fog).
    pub fog_height_falloff: Option<f64>,
    /// Reference base altitude for height fog in meters.
    pub fog_base_altitude_m: Option<f64>,
    /// Linear RGB fog scattering color (each `>= 0`).
    pub fog_color: Option<[f64; 3]>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SkyStateOutput {
    pub sky: SkyData,
    pub solar: SolarPosition,
}

fn sky_set(cx: &mut EditContext, input: SkySetInput) -> Result<SkyStateOutput> {
    let mut sky = cx.scene().sky.clone().unwrap_or_default();
    if let Some(v) = input.rayleigh {
        sky.atmosphere.rayleigh_scattering = v;
    }
    if let Some(v) = input.rayleigh_scale_height_m {
        sky.atmosphere.rayleigh_scale_height_m = v;
    }
    if let Some(v) = input.mie {
        sky.atmosphere.mie_scattering = v;
        if v == 0.0 && input.mie_absorption.is_none() {
            sky.atmosphere.mie_absorption = 0.0;
        }
    }
    if let Some(v) = input.mie_absorption {
        sky.atmosphere.mie_absorption = v;
    }
    if let Some(v) = input.mie_scale_height_m {
        sky.atmosphere.mie_scale_height_m = v;
    }
    if let Some(v) = input.mie_g {
        sky.atmosphere.mie_g = v;
    }
    if let Some(v) = input.ozone {
        sky.atmosphere.ozone_absorption = v;
    }
    if let Some(v) = input.turbidity {
        sky.atmosphere.turbidity = v;
    }
    if let Some(v) = input.sun_intensity {
        sky.atmosphere.sun_intensity = v;
    }
    if let Some(v) = input.cloud_coverage {
        sky.cloud.coverage = v;
        if sky.weather.active {
            sky.weather.from.cloud_coverage = v;
            sky.weather.to.cloud_coverage = v;
        }
    }
    if let Some(v) = input.cloud_seed {
        sky.cloud.seed = v;
    }
    if let Some(v) = input.cloud_altitude_m {
        sky.cloud.altitude_m = v;
    }
    if let Some(v) = input.cloud_thickness_m {
        sky.cloud.thickness_m = v;
    }
    if let Some(v) = input.cloud_wind_degrees {
        sky.cloud.wind_degrees = v;
    }
    if let Some(v) = input.cloud_wind_speed_mps {
        sky.cloud.wind_speed_mps = v;
        if sky.weather.active {
            sky.weather.from.wind_speed_mps = v;
            sky.weather.to.wind_speed_mps = v;
        }
    }
    if let Some(v) = input.cloud_density {
        sky.cloud.density = v;
    }
    if let Some(v) = input.fog_density {
        sky.fog.density = v;
        if sky.weather.active {
            sky.weather.from.fog_density = v;
            sky.weather.to.fog_density = v;
        }
    }
    if let Some(v) = input.fog_height_falloff {
        sky.fog.height_falloff = v;
    }
    if let Some(v) = input.fog_base_altitude_m {
        sky.fog.base_altitude_m = v;
    }
    if let Some(v) = input.fog_color {
        sky.fog.color = v;
    }
    validate_sky(&sky)?;
    let solar = solar_position(&sky.time)?;
    cx.scene_mut().sky = Some(sky.clone());
    Ok(SkyStateOutput { sky, solar })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkyTimeInput {
    /// Observer latitude in degrees (`-90..=90`, North positive).
    pub latitude_degrees: f64,
    /// Observer longitude in degrees (`-180..=180`, East positive).
    pub longitude_degrees: f64,
    /// ISO-8601 UTC timestamp `YYYY-MM-DDTHH:MM:SSZ` (year `1900..=2100`).
    pub utc: String,
}

fn sky_time(cx: &mut EditContext, input: SkyTimeInput) -> Result<SkyStateOutput> {
    let mut sky = cx.scene().sky.clone().unwrap_or_default();
    sky.time.latitude_degrees = input.latitude_degrees;
    sky.time.longitude_degrees = input.longitude_degrees;
    sky.time.utc = input.utc;
    let solar = solar_position(&sky.time)?;
    validate_sky(&sky)?;
    cx.scene_mut().sky = Some(sky.clone());
    Ok(SkyStateOutput { sky, solar })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkyWeatherInput {
    /// Weather preset: `clear`, `overcast`, `rain`, or `fog`.
    pub preset: WeatherPreset,
    /// Linear transition duration in seconds (`>= 0`, default `0`).
    #[serde(default)]
    pub transition_s: f64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SkyWeatherOutput {
    pub preset: WeatherPreset,
    pub transition_s: f64,
    pub from: WeatherValues,
    pub to: WeatherValues,
}

fn sky_weather(cx: &mut EditContext, input: SkyWeatherInput) -> Result<SkyWeatherOutput> {
    if !input.transition_s.is_finite() || input.transition_s < 0.0 {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/transition_s",
            format!(
                "transition_s must be finite and >= 0, got {}",
                input.transition_s
            ),
        ));
    }
    let mut sky = cx.scene().sky.clone().unwrap_or_default();
    let target = input.preset.values();
    let current = if sky.weather.active {
        sky.weather.to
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
    let from = if input.transition_s == 0.0 {
        target
    } else {
        current
    };
    sky.weather.preset = input.preset;
    sky.weather.from = from;
    sky.weather.to = target;
    sky.weather.transition_s = input.transition_s;
    sky.weather.active = true;
    sky.cloud.coverage = target.cloud_coverage;
    sky.fog.density = target.fog_density;
    sky.cloud.wind_speed_mps = target.wind_speed_mps;
    validate_sky(&sky)?;
    cx.scene_mut().sky = Some(sky);
    Ok(SkyWeatherOutput {
        preset: input.preset,
        transition_s: input.transition_s,
        from,
        to: target,
    })
}

fn default_zenith() -> [f64; 3] {
    [0.0, 0.0, 1.0]
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkySampleInput {
    /// Query direction `[x, y, z]` in right-handed Z-up frame (default `[0, 0, 1]`).
    #[serde(default = "default_zenith")]
    pub direction: [f64; 3],
    /// Segment distance in meters for fog transmittance (default `0`).
    #[serde(default)]
    pub distance_m: f64,
    /// Elapsed seconds into weather transition and cloud wind motion (default `0`).
    #[serde(default)]
    pub at_s: f64,
}

fn sky_sample(cx: &mut QueryContext, input: SkySampleInput) -> Result<SkySample> {
    let sky = cx.scene()?.sky.clone().unwrap_or_default();
    sample_sky(&sky, input.direction, input.distance_m, input.at_s)
}
