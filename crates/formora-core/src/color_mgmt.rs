//! Scene color-management view settings and validation.
//! See `docs/color-management.md` for transforms, limits, and error codes.
use crate::error::{Code, Error};
use crate::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Minimum allowed exposure offset in EV stops.
pub const MIN_EXPOSURE_EV: f64 = -32.0;
/// Maximum allowed exposure offset in EV stops.
pub const MAX_EXPOSURE_EV: f64 = 32.0;
/// Default white balance correlated color temperature (D65).
pub const DEFAULT_WHITE_BALANCE_KELVIN: f64 = 6500.0;
/// Minimum allowed white balance color temperature in Kelvin.
pub const MIN_WHITE_BALANCE_KELVIN: f64 = 1000.0;
/// Maximum allowed white balance color temperature in Kelvin.
pub const MAX_WHITE_BALANCE_KELVIN: f64 = 40000.0;

fn default_white_balance() -> f64 {
    DEFAULT_WHITE_BALANCE_KELVIN
}

/// View transform applied when converting scene-linear Rec.709 RGB to display PNG.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewTransform {
    /// IEC 61966-2-1 sRGB transfer function with clamping to `[0, 1]`.
    #[default]
    Standard,
    /// Troy Sobotka's AgX log + polynomial contrast sigmoid view transform (MIT license).
    Agx,
    /// Raw clamped linear values quantized directly via `round(clamp(linear, 0, 1) * 255)`.
    Raw,
}

impl ViewTransform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Agx => "agx",
            Self::Raw => "raw",
        }
    }
}

/// Color management view settings stored on `Scene::color_view`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColorViewSettings {
    /// View transform applied for display outputs (`.png`).
    #[serde(default)]
    pub transform: ViewTransform,
    /// Exposure offset in EV stops (`-32.0..=32.0`, finite).
    #[serde(default)]
    pub exposure: f64,
    /// White balance correlated color temperature in Kelvin (`1000.0..=40000.0`, default `6500.0`).
    #[serde(default = "default_white_balance")]
    pub white_balance_kelvin: f64,
}

impl Default for ColorViewSettings {
    fn default() -> Self {
        Self {
            transform: ViewTransform::Standard,
            exposure: 0.0,
            white_balance_kelvin: DEFAULT_WHITE_BALANCE_KELVIN,
        }
    }
}

impl ColorViewSettings {
    /// Returns `true` if this matches the exact default identity view configuration.
    pub fn is_default_standard(&self) -> bool {
        self.transform == ViewTransform::Standard
            && self.exposure == 0.0
            && self.white_balance_kelvin == DEFAULT_WHITE_BALANCE_KELVIN
    }
}

/// Validate exposure and white balance parameters, returning `render.invalid_setting` on error.
pub fn validate_color_view(settings: &ColorViewSettings) -> Result<()> {
    if !settings.exposure.is_finite()
        || !(MIN_EXPOSURE_EV..=MAX_EXPOSURE_EV).contains(&settings.exposure)
    {
        return Err(Error::new(
            Code::RenderInvalidSetting,
            "/exposure",
            format!(
                "exposure must be finite and in {MIN_EXPOSURE_EV}..={MAX_EXPOSURE_EV}, got {}",
                settings.exposure
            ),
        ));
    }
    if !settings.white_balance_kelvin.is_finite()
        || !(MIN_WHITE_BALANCE_KELVIN..=MAX_WHITE_BALANCE_KELVIN)
            .contains(&settings.white_balance_kelvin)
    {
        return Err(Error::new(
            Code::RenderInvalidSetting,
            "/white_balance_kelvin",
            format!(
                "white_balance_kelvin must be finite and in {MIN_WHITE_BALANCE_KELVIN}..={MAX_WHITE_BALANCE_KELVIN}, got {}",
                settings.white_balance_kelvin
            ),
        ));
    }
    Ok(())
}
