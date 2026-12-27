//! Post-processing render settings and physical camera lens parameters.
//!
//! All post-processing effects default to disabled so existing scenes and renders
//! remain byte-identical. See `docs/postfx.md`.
use crate::error::{Code, Error};
use crate::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Minimum and maximum sample count for Temporal Anti-Aliasing.
pub const MIN_TAA_SAMPLES: u32 = 1;
pub const MAX_TAA_SAMPLES: u32 = 256;

/// Default horizontal camera sensor width in millimetres (35 mm full frame).
pub const DEFAULT_SENSOR_WIDTH_MM: f64 = 36.0;

fn default_taa_samples() -> u32 {
    16
}

fn default_bloom_threshold() -> f64 {
    1.0
}

fn default_focal_mm() -> f64 {
    50.0
}

fn default_f_stop() -> f64 {
    8.0
}

fn default_focus_m() -> f64 {
    10.0
}

fn default_shutter_degrees() -> f64 {
    180.0
}

fn default_sensor_width_mm() -> f64 {
    DEFAULT_SENSOR_WIDTH_MM
}

/// Settings for stateless Halton (2, 3) Temporal Anti-Aliasing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaaSettings {
    /// Enable TAA sub-pixel jitter accumulation.
    #[serde(default)]
    pub enabled: bool,
    /// Number of sub-pixel jittered samples to accumulate (1..=256).
    #[serde(default = "default_taa_samples")]
    pub samples: u32,
}

impl Default for TaaSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            samples: default_taa_samples(),
        }
    }
}

impl TaaSettings {
    /// Validate TAA sample bounds (`1..=256`).
    pub fn validate(&self) -> Result<()> {
        if !(MIN_TAA_SAMPLES..=MAX_TAA_SAMPLES).contains(&self.samples) {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/taa/samples",
                format!(
                    "taa.samples must be between {MIN_TAA_SAMPLES} and {MAX_TAA_SAMPLES}, not {}",
                    self.samples
                ),
            )
            .hint("use a sample count between 1 and 256"));
        }
        Ok(())
    }
}

/// Settings for bright-pass bloom.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BloomSettings {
    /// Enable bright-pass bloom.
    #[serde(default)]
    pub enabled: bool,
    /// Bloom additive intensity (finite, >= 0.0). Zero is a byte-identical no-op.
    #[serde(default)]
    pub intensity: f64,
    /// Linear HDR luminance threshold above which pixels contribute to bloom (finite, >= 0.0).
    #[serde(default = "default_bloom_threshold")]
    pub threshold: f64,
}

impl Default for BloomSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 0.0,
            threshold: default_bloom_threshold(),
        }
    }
}

impl BloomSettings {
    /// Validate bloom intensity and threshold (finite and non-negative).
    pub fn validate(&self) -> Result<()> {
        if !self.intensity.is_finite() || self.intensity < 0.0 {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/bloom/intensity",
                format!(
                    "bloom.intensity must be finite and non-negative, not {}",
                    self.intensity
                ),
            )
            .hint("use a finite value >= 0.0"));
        }
        if !self.threshold.is_finite() || self.threshold < 0.0 {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/bloom/threshold",
                format!(
                    "bloom.threshold must be finite and non-negative, not {}",
                    self.threshold
                ),
            )
            .hint("use a finite value >= 0.0"));
        }
        Ok(())
    }
}

/// Settings for thin-lens Depth of Field.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DofSettings {
    /// Enable physical thin-lens Depth of Field.
    #[serde(default)]
    pub enabled: bool,
}

/// Settings for velocity-based screen-space Motion Blur.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MotionBlurSettings {
    /// Enable real-time motion blur derived from `EvaluatedScene` previous positions.
    #[serde(default)]
    pub enabled: bool,
}

/// Physical thin-lens and shutter parameters for a camera entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraLens {
    /// Lens focal length in millimetres (finite, > 0.0).
    #[serde(default = "default_focal_mm")]
    pub focal_mm: f64,
    /// Relative aperture f-number (finite, > 0.0).
    #[serde(default = "default_f_stop")]
    pub f_stop: f64,
    /// Focus distance in metres (finite, > focal_mm / 1000.0).
    #[serde(default = "default_focus_m")]
    pub focus_m: f64,
    /// Shutter angle in degrees (finite, 0.0..=360.0).
    #[serde(default = "default_shutter_degrees")]
    pub shutter_degrees: f64,
    /// Horizontal sensor width in millimetres (finite, > 0.0). Defaults to 36.0 mm.
    #[serde(default = "default_sensor_width_mm")]
    pub sensor_width_mm: f64,
}

impl Default for CameraLens {
    fn default() -> Self {
        Self {
            focal_mm: default_focal_mm(),
            f_stop: default_f_stop(),
            focus_m: default_focus_m(),
            shutter_degrees: default_shutter_degrees(),
            sensor_width_mm: default_sensor_width_mm(),
        }
    }
}

impl CameraLens {
    /// Validate physical lens and shutter parameters.
    pub fn validate(&self) -> Result<()> {
        if !self.focal_mm.is_finite() || self.focal_mm <= 0.0 {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/focal_mm",
                format!(
                    "focal_mm must be finite and greater than 0, not {}",
                    self.focal_mm
                ),
            )
            .hint("use a positive focal length in millimetres, e.g. 50.0"));
        }
        if !self.f_stop.is_finite() || self.f_stop <= 0.0 {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/f_stop",
                format!(
                    "f_stop must be finite and greater than 0, not {}",
                    self.f_stop
                ),
            )
            .hint("use a positive aperture f-number, e.g. 2.0 or 8.0"));
        }
        if !self.sensor_width_mm.is_finite() || self.sensor_width_mm <= 0.0 {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/sensor_width_mm",
                format!(
                    "sensor_width_mm must be finite and greater than 0, not {}",
                    self.sensor_width_mm
                ),
            )
            .hint("use a positive sensor width in millimetres, e.g. 36.0"));
        }
        let focal_m = self.focal_mm / 1000.0;
        if !self.focus_m.is_finite() || self.focus_m <= focal_m {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/focus_m",
                format!(
                    "focus_m must be finite and greater than focal length ({focal_m} m), not {}",
                    self.focus_m
                ),
            )
            .hint("set focus_m strictly greater than focal_mm / 1000.0"));
        }
        if !self.shutter_degrees.is_finite() || !(0.0..=360.0).contains(&self.shutter_degrees) {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/shutter_degrees",
                format!(
                    "shutter_degrees must be finite and between 0 and 360, not {}",
                    self.shutter_degrees
                ),
            )
            .hint("use a shutter angle between 0.0 and 360.0 degrees"));
        }
        Ok(())
    }
}
