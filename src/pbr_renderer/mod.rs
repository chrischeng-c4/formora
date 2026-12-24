//! Native Metal/WebGPU photorealistic PBR glTF 2.0 (`.glb`) renderer and interactive viewer.
//!
//! Renders glTF 2.0 binary `.glb` scenes directly using `wgpu` (`#\[forbid(unsafe_code)\]`),
//! combining:
//! - Full glTF 2.0 PBR metallic-roughness + tangent-space normal maps + `COLOR_0` + mipmaps
//! - Exact 8-corner NDC auto-framing camera + Reversed-Z `Depth32Float`
//! - `4096x4096` directional sun shadow map with 16-tap rotated Poisson PCF
//! - Screen-space ambient occlusion (SSAO) with edge-preserving bilateral blur
//! - 4x MSAA `Rgba16Float` HDR pipeline + physical Rayleigh/Mie sky + analytic GGX reflections
//! - Blender-grade AgX filmic tone mapping -> sRGB output

pub mod camera;
pub mod glb;
pub mod gpu;
pub mod window_glb;

#[cfg(test)]
mod glb_tests;
#[cfg(test)]
mod test_dir;
#[cfg(test)]
mod tests;

use std::path::Path;

use serde::{Deserialize, Serialize};

pub use gpu::render_glb_png;
pub use window_glb::preview_glb;

/// Background backdrop mode for camera rays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackdropMode {
    /// Physical Rayleigh/Mie atmospheric sky above horizon blending smoothly into ocean haze below.
    #[default]
    Sky,
    /// Clean dark slate-navy architectural studio backdrop with full sky IBL on 3D geometry.
    Studio,
}

impl BackdropMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "sky" => Ok(Self::Sky),
            "studio" => Ok(Self::Studio),
            other => Err(format!(
                "invalid --backdrop '{other}': expected 'sky' or 'studio'"
            )),
        }
    }
}

/// Configuration options for [`render_glb_png`] and [`preview_glb`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderGlbOptions {
    pub width: u32,
    pub height: u32,
    /// Camera azimuth angle in degrees (`0` = +X East, `90` = +Y North).
    pub azimuth_deg: f32,
    /// Camera elevation above horizon in degrees.
    pub elevation_deg: f32,
    /// Multiplier on exact 8-corner `<= 0.88` NDC framing distance (`1.0` = tight hero fit).
    pub dist_scale: f32,
    /// 35mm-equivalent focal length in millimetres (36mm sensor width, default `42.0`).
    pub lens_mm: f32,
    /// Sun azimuth in degrees matching Blender's `ShaderNodeTexSky` (`135.0` = SE key light).
    pub sun_azim_deg: f32,
    /// Sun elevation above horizon in degrees (`24.0` = crisp architectural relief).
    pub sun_elev_deg: f32,
    /// Physical sun key irradiance multiplier (`1.0` default).
    pub sun_intensity: f32,
    /// Ambient sky/ground IBL multiplier (`1.0` default).
    pub sky_strength: f32,
    /// Exposure adjustment in EV stops before AgX tone mapping (`-0.25` default).
    pub exposure: f32,
    /// Render an expansive deep-strait water horizon plane at `z = -0.08`.
    pub ocean_horizon: bool,
    /// Ignore giant ocean/backdrop meshes when fitting camera bounds.
    pub focus_core: bool,
    /// Enable Screen-Space Ambient Occlusion (SSAO).
    pub ssao: bool,
    /// Backdrop mode (`sky` or `studio`).
    pub backdrop: BackdropMode,
    /// Multi-sample anti-aliasing count (`1` or `4`, default `4`).
    pub msaa_samples: u32,
}

impl Default for RenderGlbOptions {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            azimuth_deg: -132.0,
            elevation_deg: 32.0,
            dist_scale: 1.0,
            lens_mm: 42.0,
            sun_azim_deg: 135.0,
            sun_elev_deg: 24.0,
            sun_intensity: 1.0,
            sky_strength: 1.0,
            exposure: -0.25,
            ocean_horizon: false,
            focus_core: false,
            ssao: true,
            backdrop: BackdropMode::Sky,
            msaa_samples: 4,
        }
    }
}

/// Metrics returned by [`render_glb_png`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderGlbReport {
    pub output: String,
    pub width: u32,
    pub height: u32,
    pub gpu: String,
    pub meshes: usize,
    pub primitives: usize,
    pub triangles: usize,
    pub textures: usize,
    pub total_ms: f64,
    pub gpu_render_ms: f64,
    pub camera_distance: f32,
    pub max_ndc_fill: f32,
}

/// Render a `.glb` file to PNG using the provided options, verifying paths first.
pub fn validate_render_paths(glb_path: &Path, out_path: &Path) -> Result<(), String> {
    if !glb_path.is_file() {
        return Err(format!("Input GLB not found: {}", glb_path.display()));
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                format!("Failed creating output directory {}: {e}", parent.display())
            })?;
        }
    }
    Ok(())
}
