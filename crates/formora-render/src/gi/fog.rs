//! Exponential height fog and froxel volumetric fog (`0.3-05`).
//!
//! Computes extinction `σ_t(z) = density * exp(-height_falloff * max(z - base_height, 0))`,
//! Henyey-Greenstein scattering phase function `p(cos θ, g)`, and front-to-back froxel
//! integration. Uses `libm` for deterministic results across platforms.
use crate::cpu_raster::RenderCamera;
use crate::gi::probes::eval_light_irradiance_bvh;
use crate::lighting::direct::safe_normalize;
use crate::lighting::ibl::EnvironmentMap;
use crate::pathtracer::bvh::Bvh;
use formora_core::gi_settings::FogSettings;
use formora_core::lighting::{LightDef, LightKind};
use glam::{DVec3, DVec4};
use std::f64::consts::PI;

/// Henyey-Greenstein phase function `p(cos_theta, g)` normalized over the sphere (`∫ p dω = 1`).
#[inline]
pub fn henyey_greenstein(cos_theta: f64, g: f64) -> f64 {
    let g2 = g * g;
    let denom = (1.0 + g2 - 2.0 * g * cos_theta).max(1e-6);
    (1.0 - g2) / (4.0 * PI * denom * libm::sqrt(denom))
}

/// Local fog extinction coefficient `σ_t(z)` in `1/m`.
#[inline]
pub fn extinction_at_height(settings: &FogSettings, z: f64) -> f64 {
    if settings.density <= 0.0 {
        return 0.0;
    }
    if settings.height_falloff <= 0.0 {
        return settings.density;
    }
    let h = (z - settings.base_height).max(0.0);
    settings.density * libm::exp(-settings.height_falloff * h)
}

#[derive(Clone, Copy, Debug)]
struct FroxelCell {
    inscatter: [f32; 3],
    transmittance: f32,
}

/// Camera-aligned froxel volumetric fog grid storing cumulative `(inscatter, transmittance)`.
pub struct FroxelVolume {
    dims: [usize; 3],
    max_distance: f64,
    uniform_zero_scatter: bool,
    density: f64,
    cells: Vec<FroxelCell>,
}

impl FroxelVolume {
    /// Build and front-to-back integrate the froxel volumetric fog grid for `camera`.
    pub fn build(
        settings: &FogSettings,
        camera: &RenderCamera,
        lights: &[(String, LightDef)],
        bvh: &Bvh,
        triangles: &[[DVec3; 3]],
        env_map: Option<&EnvironmentMap>,
    ) -> Self {
        let dims = [
            settings.froxel_dims[0].max(1) as usize,
            settings.froxel_dims[1].max(1) as usize,
            settings.froxel_dims[2].max(1) as usize,
        ];
        let uniform_zero_scatter = settings.height_falloff <= 0.0
            && settings.albedo[0] <= 0.0
            && settings.albedo[1] <= 0.0
            && settings.albedo[2] <= 0.0;

        if uniform_zero_scatter {
            return Self {
                dims,
                max_distance: settings.max_distance,
                uniform_zero_scatter: true,
                density: settings.density.max(0.0),
                cells: Vec::new(),
            };
        }

        let inv_vp = camera.view_projection.inverse();
        let cam_world = camera.view.inverse();
        let cam_forward =
            safe_normalize(cam_world.transform_vector3(-DVec3::Z)).unwrap_or(DVec3::Y);
        let max_dist = settings.max_distance.max(1e-3);
        let dz = max_dist / (dims[2] as f64);
        let g = settings.anisotropy.clamp(-0.9, 0.9);
        let env_ambient = env_map
            .map(|e| e.sample_direction(DVec3::Z))
            .unwrap_or([0.0; 3]);

        let mut cells = vec![
            FroxelCell {
                inscatter: [0.0; 3],
                transmittance: 1.0,
            };
            dims[0] * dims[1] * dims[2]
        ];

        for iy in 0..dims[1] {
            let ndc_y = 1.0 - 2.0 * ((iy as f64 + 0.5) / (dims[1] as f64));
            for ix in 0..dims[0] {
                let ndc_x = 2.0 * ((ix as f64 + 0.5) / (dims[0] as f64)) - 1.0;
                let far_h = inv_vp * DVec4::new(ndc_x, ndc_y, 0.5, 1.0);
                let ray_dir = if far_h.w.abs() > 1e-12 {
                    let far_p = far_h.truncate() / far_h.w;
                    safe_normalize(far_p - camera.position).unwrap_or(cam_forward)
                } else {
                    cam_forward
                };

                let mut accum_inscatter = [0.0_f64; 3];
                let mut accum_t = 1.0_f64;

                for iz in 0..dims[2] {
                    let s_mid = (iz as f64 + 0.5) * dz;
                    let p = camera.position + ray_dir * s_mid;
                    let sigma_t = extinction_at_height(settings, p.z);
                    let tau = sigma_t * dz;
                    let slice_t = libm::exp(-tau);

                    if sigma_t > 0.0 {
                        let mut rad_s = [
                            env_ambient[0] * 0.25,
                            env_ambient[1] * 0.25,
                            env_ambient[2] * 0.25,
                        ];
                        for (_, light) in lights {
                            let to_l = match &light.kind {
                                LightKind::Directional { direction, .. } => {
                                    safe_normalize(-DVec3::from_array(*direction))
                                        .unwrap_or(DVec3::Z)
                                }
                                _ => safe_normalize(DVec3::from_array(light.position) - p)
                                    .unwrap_or(DVec3::Z),
                            };
                            let cos_theta = (-ray_dir).dot(to_l);
                            let phase = henyey_greenstein(cos_theta, g);
                            let e = eval_light_irradiance_bvh(light, p, to_l, bvh, triangles);
                            rad_s[0] += e[0] * phase;
                            rad_s[1] += e[1] * phase;
                            rad_s[2] += e[2] * phase;
                        }
                        let weight = accum_t * (1.0 - slice_t);
                        for c in 0..3 {
                            accum_inscatter[c] += weight * settings.albedo[c] * rad_s[c];
                        }
                    }
                    accum_t *= slice_t;

                    let idx = (iz * dims[1] + iy) * dims[0] + ix;
                    cells[idx] = FroxelCell {
                        inscatter: [
                            accum_inscatter[0] as f32,
                            accum_inscatter[1] as f32,
                            accum_inscatter[2] as f32,
                        ],
                        transmittance: accum_t as f32,
                    };
                }
            }
        }

        Self {
            dims,
            max_distance: max_dist,
            uniform_zero_scatter: false,
            density: settings.density.max(0.0),
            cells,
        }
    }

    /// Apply volumetric fog transmittance and in-scattering to a linear HDR color at pixel `(px, py)`
    /// and Euclidean camera-to-surface distance `dist_m` (in metres).
    pub fn apply(
        &self,
        color: [f32; 3],
        px: u32,
        py: u32,
        width: u32,
        height: u32,
        dist_m: f64,
    ) -> [f32; 3] {
        let d = dist_m.clamp(0.0, self.max_distance);
        if self.uniform_zero_scatter {
            let t = libm::exp(-self.density * d) as f32;
            return [color[0] * t, color[1] * t, color[2] * t];
        }
        let u = ((px as f64 + 0.5) / (width.max(1) as f64)).clamp(0.0, 1.0);
        let v = ((py as f64 + 0.5) / (height.max(1) as f64)).clamp(0.0, 1.0);
        let w = (d / self.max_distance).clamp(0.0, 1.0);

        let ix = ((u * (self.dims[0] as f64)) as usize).min(self.dims[0] - 1);
        let iy = ((v * (self.dims[1] as f64)) as usize).min(self.dims[1] - 1);
        let gz = w * (self.dims[2] as f64) - 0.5;
        let iz0 = (libm::floor(gz.max(0.0)) as usize).min(self.dims[2] - 1);
        let iz1 = (iz0 + 1).min(self.dims[2] - 1);
        let fz = (gz - iz0 as f64).clamp(0.0, 1.0) as f32;

        let c0 = self.cells[(iz0 * self.dims[1] + iy) * self.dims[0] + ix];
        let c1 = self.cells[(iz1 * self.dims[1] + iy) * self.dims[0] + ix];

        let t = c0.transmittance + (c1.transmittance - c0.transmittance) * fz;
        [
            color[0] * t + (c0.inscatter[0] + (c1.inscatter[0] - c0.inscatter[0]) * fz),
            color[1] * t + (c0.inscatter[1] + (c1.inscatter[1] - c0.inscatter[1]) * fz),
            color[2] * t + (c0.inscatter[2] + (c1.inscatter[2] - c0.inscatter[2]) * fz),
        ]
    }
}
