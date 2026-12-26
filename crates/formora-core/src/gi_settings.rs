//! Real-time global illumination, screen-space reflection, and volumetric fog settings (`0.3-05`).
//!
//! Stored inside `RenderSettings` on a scene. All three systems default to `enabled: false` and
//! are omitted from `project.json` when unset so existing projects and renders remain byte-identical.
use crate::error::{Code, Error};
use crate::operation;
use crate::scene::{self, fail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum total irradiance probes permitted across all axes (`nx * ny * nz`).
pub const MAX_GI_PROBES: u32 = 32_768;
/// Maximum rays traced per irradiance probe.
pub const MAX_RAYS_PER_PROBE: u32 = 16_384;
/// Maximum iterative multi-bounce propagation passes.
pub const MAX_BOUNCE_ITERATIONS: u32 = 8;
/// Maximum screen-space reflection raymarch steps.
pub const MAX_SSR_STEPS: u32 = 512;
/// Maximum total froxels permitted in the volumetric fog grid (`nx * ny * nz`).
pub const MAX_FROXELS: u64 = 262_144;
/// Minimum and maximum Henyey-Greenstein phase anisotropy `g`.
pub const MIN_FOG_ANISOTROPY: f64 = -0.9;
pub const MAX_FOG_ANISOTROPY: f64 = 0.9;

fn default_rays_per_probe() -> u32 {
    256
}
fn default_bounce_weight() -> f64 {
    1.0
}
fn default_bounce_iterations() -> u32 {
    4
}
fn default_ssr_steps() -> u32 {
    64
}
fn default_ssr_distance() -> f64 {
    50.0
}
fn default_ssr_thickness() -> f64 {
    0.15
}
fn default_max_roughness() -> f64 {
    0.8
}
fn default_fog_albedo() -> [f64; 3] {
    [0.5, 0.5, 0.5]
}
fn default_fog_max_distance() -> f64 {
    100.0
}
fn default_froxel_dims() -> [u32; 3] {
    [16, 16, 32]
}

fn invalid_setting(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::RenderInvalidSetting, path, message)
}

/// Real-time irradiance probe grid global illumination settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GiSettings {
    /// Enable irradiance probe grid indirect lighting (default `false`).
    #[serde(default)]
    pub enabled: bool,
    /// Stratified rays traced per probe (`1..=16384`, default `256`).
    #[serde(default = "default_rays_per_probe")]
    pub rays_per_probe: u32,
    /// Probe grid dimensions `[nx, ny, nz]` (each `>= 1`, total `<= 32768`).
    /// When omitted, dimensions are derived automatically from scene bounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_dims: Option<[u32; 3]>,
    /// Multi-bounce indirect irradiance feedback factor (`0.0..=1.0`, default `1.0`).
    #[serde(default = "default_bounce_weight")]
    pub bounce_weight: f64,
    /// Number of iterative multi-bounce propagation passes (`1..=8`, default `4`).
    #[serde(default = "default_bounce_iterations")]
    pub bounce_iterations: u32,
    /// Explicit deterministic seed for probe ray directions (default `0`).
    #[serde(default)]
    pub seed: u64,
    /// Optional explicit world-space minimum corner `[x, y, z]` of the probe grid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds_min: Option<[f64; 3]>,
    /// Optional explicit world-space maximum corner `[x, y, z]` of the probe grid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds_max: Option<[f64; 3]>,
}

impl Default for GiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            rays_per_probe: default_rays_per_probe(),
            grid_dims: None,
            bounce_weight: default_bounce_weight(),
            bounce_iterations: default_bounce_iterations(),
            seed: 0,
            bounds_min: None,
            bounds_max: None,
        }
    }
}

/// Partial update patch for [`GiSettings`].
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GiSettingsPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub rays_per_probe: Option<u32>,
    #[serde(default)]
    pub grid_dims: Option<[u32; 3]>,
    #[serde(default)]
    pub bounce_weight: Option<f64>,
    #[serde(default)]
    pub bounce_iterations: Option<u32>,
    #[serde(default)]
    pub seed: Option<u64>,
    #[serde(default)]
    pub bounds_min: Option<[f64; 3]>,
    #[serde(default)]
    pub bounds_max: Option<[f64; 3]>,
}

impl GiSettings {
    /// Merge a partial patch into a copy of `self`.
    pub fn apply_patch(&mut self, patch: &GiSettingsPatch) {
        if let Some(v) = patch.enabled {
            self.enabled = v;
        }
        if let Some(v) = patch.rays_per_probe {
            self.rays_per_probe = v;
        }
        if let Some(v) = patch.grid_dims {
            self.grid_dims = Some(v);
        }
        if let Some(v) = patch.bounce_weight {
            self.bounce_weight = v;
        }
        if let Some(v) = patch.bounce_iterations {
            self.bounce_iterations = v;
        }
        if let Some(v) = patch.seed {
            self.seed = v;
        }
        if let Some(v) = patch.bounds_min {
            self.bounds_min = Some(v);
        }
        if let Some(v) = patch.bounds_max {
            self.bounds_max = Some(v);
        }
    }

    /// Validate with typed operation error codes (`render.probe_limit` / `render.invalid_setting`).
    pub fn validate_error(&self) -> operation::Result<()> {
        if !(1..=MAX_RAYS_PER_PROBE).contains(&self.rays_per_probe) {
            return Err(invalid_setting(
                "/gi/rays_per_probe",
                format!(
                    "gi.rays_per_probe must be in 1..={MAX_RAYS_PER_PROBE}, got {}",
                    self.rays_per_probe
                ),
            ));
        }
        if let Some([nx, ny, nz]) = self.grid_dims {
            if nx == 0 || ny == 0 || nz == 0 {
                return Err(invalid_setting(
                    "/gi/grid_dims",
                    format!("gi.grid_dims axes must each be >= 1, got [{nx}, {ny}, {nz}]"),
                ));
            }
            let total = u64::from(nx)
                .saturating_mul(u64::from(ny))
                .saturating_mul(u64::from(nz));
            if total > u64::from(MAX_GI_PROBES) {
                return Err(Error::new(
                    Code::RenderProbeLimit,
                    "/gi/grid_dims",
                    format!(
                        "gi probe count {nx}x{ny}x{nz} = {total} exceeds the limit of {MAX_GI_PROBES}"
                    ),
                )
                .hint("reduce gi.grid_dims so nx * ny * nz <= 32768"));
            }
        }
        if !self.bounce_weight.is_finite() || !(0.0..=1.0).contains(&self.bounce_weight) {
            return Err(invalid_setting(
                "/gi/bounce_weight",
                format!(
                    "gi.bounce_weight must be finite and in 0.0..=1.0, got {}",
                    self.bounce_weight
                ),
            ));
        }
        if !(1..=MAX_BOUNCE_ITERATIONS).contains(&self.bounce_iterations) {
            return Err(invalid_setting(
                "/gi/bounce_iterations",
                format!(
                    "gi.bounce_iterations must be in 1..={MAX_BOUNCE_ITERATIONS}, got {}",
                    self.bounce_iterations
                ),
            ));
        }
        if let Some(lo) = self.bounds_min {
            if !lo.iter().all(|v| v.is_finite()) {
                return Err(invalid_setting(
                    "/gi/bounds_min",
                    "gi.bounds_min components must be finite",
                ));
            }
        }
        if let Some(hi) = self.bounds_max {
            if !hi.iter().all(|v| v.is_finite()) {
                return Err(invalid_setting(
                    "/gi/bounds_max",
                    "gi.bounds_max components must be finite",
                ));
            }
        }
        if let (Some(lo), Some(hi)) = (self.bounds_min, self.bounds_max) {
            for axis in 0..3 {
                if hi[axis] <= lo[axis] {
                    return Err(invalid_setting(
                        "/gi/bounds_max",
                        format!(
                            "gi.bounds_max[{axis}] ({}) must be greater than gi.bounds_min[{axis}] ({})",
                            hi[axis], lo[axis]
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Validate for `Scene::validate`.
    pub fn validate(&self) -> scene::Result<()> {
        self.validate_error().or_else(|e| fail(e.message))
    }
}

/// Real-time screen-space reflection (SSR) settings with environment and probe fallback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReflectionSettings {
    /// Enable screen-space reflections (default `false`).
    #[serde(default)]
    pub enabled: bool,
    /// Maximum raymarch steps (`4..=512`, default `64`).
    #[serde(default = "default_ssr_steps")]
    pub max_steps: u32,
    /// Maximum reflection trace distance in metres (`> 0.0`, default `50.0`).
    #[serde(default = "default_ssr_distance")]
    pub max_distance: f64,
    /// Depth hit thickness threshold in metres (`> 0.0`, default `0.15`).
    #[serde(default = "default_ssr_thickness")]
    pub thickness: f64,
    /// Roughness cutoff above which reflections fall back to environment/probes (`0.0..=1.0`, default `0.8`).
    #[serde(default = "default_max_roughness")]
    pub max_roughness: f64,
}

impl Default for ReflectionSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_steps: default_ssr_steps(),
            max_distance: default_ssr_distance(),
            thickness: default_ssr_thickness(),
            max_roughness: default_max_roughness(),
        }
    }
}

/// Partial update patch for [`ReflectionSettings`].
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReflectionSettingsPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub max_distance: Option<f64>,
    #[serde(default)]
    pub thickness: Option<f64>,
    #[serde(default)]
    pub max_roughness: Option<f64>,
}

impl ReflectionSettings {
    /// Merge a partial patch into `self`.
    pub fn apply_patch(&mut self, patch: &ReflectionSettingsPatch) {
        if let Some(v) = patch.enabled {
            self.enabled = v;
        }
        if let Some(v) = patch.max_steps {
            self.max_steps = v;
        }
        if let Some(v) = patch.max_distance {
            self.max_distance = v;
        }
        if let Some(v) = patch.thickness {
            self.thickness = v;
        }
        if let Some(v) = patch.max_roughness {
            self.max_roughness = v;
        }
    }

    /// Validate with typed operation error codes (`render.invalid_setting`).
    pub fn validate_error(&self) -> operation::Result<()> {
        if !(4..=MAX_SSR_STEPS).contains(&self.max_steps) {
            return Err(invalid_setting(
                "/reflections/max_steps",
                format!(
                    "reflections.max_steps must be in 4..={MAX_SSR_STEPS}, got {}",
                    self.max_steps
                ),
            ));
        }
        if !self.max_distance.is_finite() || self.max_distance <= 0.0 {
            return Err(invalid_setting(
                "/reflections/max_distance",
                format!(
                    "reflections.max_distance must be finite and > 0, got {}",
                    self.max_distance
                ),
            ));
        }
        if !self.thickness.is_finite() || self.thickness <= 0.0 {
            return Err(invalid_setting(
                "/reflections/thickness",
                format!(
                    "reflections.thickness must be finite and > 0, got {}",
                    self.thickness
                ),
            ));
        }
        if !self.max_roughness.is_finite() || !(0.0..=1.0).contains(&self.max_roughness) {
            return Err(invalid_setting(
                "/reflections/max_roughness",
                format!(
                    "reflections.max_roughness must be finite and in 0.0..=1.0, got {}",
                    self.max_roughness
                ),
            ));
        }
        Ok(())
    }

    /// Validate for `Scene::validate`.
    pub fn validate(&self) -> scene::Result<()> {
        self.validate_error().or_else(|e| fail(e.message))
    }
}

/// Real-time exponential height fog and froxel volumetric fog settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FogSettings {
    /// Enable volumetric and height fog (default `false`).
    #[serde(default)]
    pub enabled: bool,
    /// Base extinction coefficient `σ₀` in `1/m` (`>= 0.0`, default `0.0`).
    #[serde(default)]
    pub density: f64,
    /// Exponential height falloff in `1/m` (`>= 0.0`; `0.0` = uniform fog).
    #[serde(default)]
    pub height_falloff: f64,
    /// Reference height `z₀` in metres for height fog (default `0.0`).
    #[serde(default)]
    pub base_height: f64,
    /// Single-scattering linear RGB albedo (each `0.0..=1.0`, default `[0.5, 0.5, 0.5]`).
    #[serde(default = "default_fog_albedo")]
    pub albedo: [f64; 3],
    /// Henyey-Greenstein phase anisotropy `g` (`-0.9..=0.9`, default `0.0`).
    #[serde(default)]
    pub anisotropy: f64,
    /// Maximum volumetric fog integration distance in metres (`> 0.0`, default `100.0`).
    #[serde(default = "default_fog_max_distance")]
    pub max_distance: f64,
    /// Froxel grid dimensions `[x, y, z]` (each `>= 1`, product `<= 262144`, default `[16, 16, 32]`).
    #[serde(default = "default_froxel_dims")]
    pub froxel_dims: [u32; 3],
}

impl Default for FogSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            density: 0.0,
            height_falloff: 0.0,
            base_height: 0.0,
            albedo: default_fog_albedo(),
            anisotropy: 0.0,
            max_distance: default_fog_max_distance(),
            froxel_dims: default_froxel_dims(),
        }
    }
}

/// Partial update patch for [`FogSettings`].
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FogSettingsPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub density: Option<f64>,
    #[serde(default)]
    pub height_falloff: Option<f64>,
    #[serde(default)]
    pub base_height: Option<f64>,
    #[serde(default)]
    pub albedo: Option<[f64; 3]>,
    #[serde(default)]
    pub anisotropy: Option<f64>,
    #[serde(default)]
    pub max_distance: Option<f64>,
    #[serde(default)]
    pub froxel_dims: Option<[u32; 3]>,
}

impl FogSettings {
    /// Merge a partial patch into `self`.
    pub fn apply_patch(&mut self, patch: &FogSettingsPatch) {
        if let Some(v) = patch.enabled {
            self.enabled = v;
        }
        if let Some(v) = patch.density {
            self.density = v;
        }
        if let Some(v) = patch.height_falloff {
            self.height_falloff = v;
        }
        if let Some(v) = patch.base_height {
            self.base_height = v;
        }
        if let Some(v) = patch.albedo {
            self.albedo = v;
        }
        if let Some(v) = patch.anisotropy {
            self.anisotropy = v;
        }
        if let Some(v) = patch.max_distance {
            self.max_distance = v;
        }
        if let Some(v) = patch.froxel_dims {
            self.froxel_dims = v;
        }
    }

    /// Validate with typed operation error codes (`render.invalid_setting`).
    pub fn validate_error(&self) -> operation::Result<()> {
        if !self.density.is_finite() || self.density < 0.0 {
            return Err(invalid_setting(
                "/fog/density",
                format!("fog.density must be finite and >= 0, got {}", self.density),
            ));
        }
        if !self.height_falloff.is_finite() || self.height_falloff < 0.0 {
            return Err(invalid_setting(
                "/fog/height_falloff",
                format!(
                    "fog.height_falloff must be finite and >= 0, got {}",
                    self.height_falloff
                ),
            ));
        }
        if !self.base_height.is_finite() {
            return Err(invalid_setting(
                "/fog/base_height",
                format!("fog.base_height must be finite, got {}", self.base_height),
            ));
        }
        for (c, &val) in self.albedo.iter().enumerate() {
            if !val.is_finite() || !(0.0..=1.0).contains(&val) {
                return Err(invalid_setting(
                    "/fog/albedo",
                    format!("fog.albedo[{c}] must be finite and in 0.0..=1.0, got {val}"),
                ));
            }
        }
        if !self.anisotropy.is_finite()
            || !(MIN_FOG_ANISOTROPY..=MAX_FOG_ANISOTROPY).contains(&self.anisotropy)
        {
            return Err(invalid_setting(
                "/fog/anisotropy",
                format!(
                    "fog.anisotropy must be finite and in {MIN_FOG_ANISOTROPY}..={MAX_FOG_ANISOTROPY}, got {}",
                    self.anisotropy
                ),
            ));
        }
        if !self.max_distance.is_finite() || self.max_distance <= 0.0 {
            return Err(invalid_setting(
                "/fog/max_distance",
                format!(
                    "fog.max_distance must be finite and > 0, got {}",
                    self.max_distance
                ),
            ));
        }
        let [fx, fy, fz] = self.froxel_dims;
        if fx == 0 || fy == 0 || fz == 0 {
            return Err(invalid_setting(
                "/fog/froxel_dims",
                format!("fog.froxel_dims axes must each be >= 1, got [{fx}, {fy}, {fz}]"),
            ));
        }
        let total = u64::from(fx)
            .saturating_mul(u64::from(fy))
            .saturating_mul(u64::from(fz));
        if total > MAX_FROXELS {
            return Err(invalid_setting(
                "/fog/froxel_dims",
                format!("fog.froxel_dims product {total} exceeds limit {MAX_FROXELS}"),
            ));
        }
        Ok(())
    }

    /// Validate for `Scene::validate`.
    pub fn validate(&self) -> scene::Result<()> {
        self.validate_error().or_else(|e| fail(e.message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_limit_checked_without_overflow() {
        let mut g = GiSettings {
            enabled: true,
            grid_dims: Some([32, 32, 32]),
            ..GiSettings::default()
        };
        assert!(g.validate_error().is_ok());

        g.grid_dims = Some([33, 32, 32]);
        assert_eq!(g.validate_error().unwrap_err().code, Code::RenderProbeLimit);

        g.grid_dims = Some([100_000, 100_000, 1]);
        assert_eq!(g.validate_error().unwrap_err().code, Code::RenderProbeLimit);

        g.grid_dims = Some([0, 4, 4]);
        assert_eq!(
            g.validate_error().unwrap_err().code,
            Code::RenderInvalidSetting
        );
    }

    #[test]
    fn fog_validation_checks_bounds_and_finiteness() {
        let f = FogSettings::default();
        assert!(f.validate_error().is_ok());

        for bad in [
            FogSettings {
                density: -0.01,
                ..FogSettings::default()
            },
            FogSettings {
                density: f64::NAN,
                ..FogSettings::default()
            },
            FogSettings {
                anisotropy: 0.91,
                ..FogSettings::default()
            },
            FogSettings {
                anisotropy: -0.91,
                ..FogSettings::default()
            },
            FogSettings {
                albedo: [1.1, 0.0, 0.0],
                ..FogSettings::default()
            },
            FogSettings {
                max_distance: 0.0,
                ..FogSettings::default()
            },
            FogSettings {
                froxel_dims: [128, 128, 128],
                ..FogSettings::default()
            },
        ] {
            assert_eq!(
                bad.validate_error().unwrap_err().code,
                Code::RenderInvalidSetting
            );
        }
    }

    #[test]
    fn reflection_validation_checks_bounds() {
        assert!(ReflectionSettings::default().validate_error().is_ok());
        assert_eq!(
            ReflectionSettings {
                max_steps: 2,
                ..ReflectionSettings::default()
            }
            .validate_error()
            .unwrap_err()
            .code,
            Code::RenderInvalidSetting
        );
        assert_eq!(
            ReflectionSettings {
                thickness: 0.0,
                ..ReflectionSettings::default()
            }
            .validate_error()
            .unwrap_err()
            .code,
            Code::RenderInvalidSetting
        );
    }
}
