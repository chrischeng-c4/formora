//! Deterministic CPU post-processing pipeline: TAA, bloom, depth of field, and motion blur.
//!
//! All effects default to disabled so existing renders remain byte-identical.
pub mod bloom;
pub mod dof;
pub mod motion_blur;
pub mod taa;

use formora_core::postfx::{
    BloomSettings, CameraLens, DofSettings, MotionBlurSettings, TaaSettings,
};
use formora_core::scene::RenderSettings;

/// Linear HDR frame with accompanying linear camera-space depth and screen-space velocity.
#[derive(Debug, Clone)]
pub struct HdrFrame {
    pub width: u32,
    pub height: u32,
    /// Linear HDR RGBA pixels in row-major order.
    pub color: Vec<[f32; 4]>,
    /// Linear camera-space depth in metres (`f32::INFINITY` for background).
    pub depth: Vec<f32>,
    /// Screen-space motion vector in pixels per full frame (`(dx, dy)`).
    pub velocity: Vec<[f32; 2]>,
}

/// Resolved post-processing configuration for a single rendered frame.
#[derive(Debug, Clone, Default)]
pub struct PostFxConfig {
    pub taa: TaaSettings,
    pub bloom: BloomSettings,
    pub dof: DofSettings,
    pub motion_blur: MotionBlurSettings,
    pub lens: CameraLens,
    /// When `true` (offline subframe accumulation), real-time motion blur is disabled.
    pub subframe_accumulation: bool,
}

impl PostFxConfig {
    /// Build a resolved configuration from optional scene render settings and camera lens.
    pub fn from_settings(
        settings: Option<&RenderSettings>,
        lens: Option<&CameraLens>,
        subframe_accumulation: bool,
    ) -> Self {
        let mut cfg = Self {
            lens: lens.cloned().unwrap_or_default(),
            subframe_accumulation,
            ..Self::default()
        };
        if let Some(s) = settings {
            if let Some(taa) = &s.taa {
                cfg.taa = taa.clone();
            }
            if let Some(bloom) = &s.bloom {
                cfg.bloom = bloom.clone();
            }
            if let Some(dof) = &s.dof {
                cfg.dof = dof.clone();
            }
            if let Some(mb) = &s.motion_blur {
                cfg.motion_blur = mb.clone();
            }
        }
        cfg
    }

    /// Returns `true` when every post-processing pass is disabled.
    pub fn is_all_disabled(&self) -> bool {
        !self.taa.enabled && !self.bloom.enabled && !self.dof.enabled && !self.motion_blur.enabled
    }

    /// Returns `true` when at least one pixel-stage post-processing pass is active.
    pub fn has_pixel_postfx(&self) -> bool {
        self.dof.enabled
            || (self.motion_blur.enabled && !self.subframe_accumulation)
            || (self.bloom.enabled && self.bloom.intensity > 0.0)
    }
}

/// Apply enabled pixel-stage post-processing passes (DoF -> Motion Blur -> Bloom)
/// to a linear HDR frame. Returns `None` if no pass modified the frame so callers
/// can preserve the exact original buffer bytes.
pub fn apply_pixel_postfx(frame: &HdrFrame, config: &PostFxConfig) -> Option<Vec<[f32; 4]>> {
    let mut current: Option<Vec<[f32; 4]>> = None;

    if config.dof.enabled {
        let src = current.as_deref().unwrap_or(&frame.color);
        current = Some(dof::apply_dof(
            src,
            &frame.depth,
            frame.width,
            frame.height,
            &config.lens,
        ));
    }

    if config.motion_blur.enabled && !config.subframe_accumulation {
        let src = current.as_deref().unwrap_or(&frame.color);
        let has_motion = frame.velocity.iter().any(|v| v[0] != 0.0 || v[1] != 0.0);
        if has_motion && config.lens.shutter_degrees > 0.0 {
            current = Some(motion_blur::apply_motion_blur(
                src,
                &frame.velocity,
                frame.width,
                frame.height,
                config.lens.shutter_degrees,
                config.subframe_accumulation,
            ));
        }
    }

    if config.bloom.enabled {
        let src = current.as_deref().unwrap_or(&frame.color);
        if let Some(bloomed) = bloom::apply_bloom(src, frame.width, frame.height, &config.bloom) {
            current = Some(bloomed);
        }
    }

    current
}

/// Encode linear HDR RGBA values to 8-bit sRGB RGBA bytes.
pub fn encode_srgb_rgba8(hdr: &[[f32; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hdr.len() * 4);
    for px in hdr {
        out.push(linear_to_srgb_u8(px[0]));
        out.push(linear_to_srgb_u8(px[1]));
        out.push(linear_to_srgb_u8(px[2]));
        out.push((px[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
    }
    out
}

fn linear_to_srgb_u8(c: f32) -> u8 {
    let clamped = f64::from(c.clamp(0.0, 1.0));
    let srgb = if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * libm::pow(clamped, 1.0 / 2.4) - 0.055
    };
    (srgb * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}
