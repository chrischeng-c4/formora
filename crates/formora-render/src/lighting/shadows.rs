//! Deterministic CPU shadow mapping:
//! - Directional cascaded shadow maps (CSM, up to 4 cascades)
//! - Spot single perspective shadow map
//! - Point omnidirectional 6-face shadow cubemap
//! - Slope-scaled depth bias + normal offset bias + PCF / PCSS soft shadow filtering
use super::direct::safe_normalize;
use crate::cpu_raster::{RenderTriangle, ortho_rh_dx};
use formora_core::lighting::{LightDef, LightKind, MAX_SHADOW_LIGHTS};
use glam::{DMat4, DVec3, DVec4};

/// Default shadow map side in pixels for directional/spot/area maps.
pub const DEFAULT_SHADOW_MAP_SIZE: u32 = 512;

/// Default shadow cubemap face side in pixels for point lights.
pub const DEFAULT_POINT_SHADOW_SIZE: u32 = 256;

/// Maximum cascades for a directional light.
pub const MAX_CASCADES: usize = 4;

/// A single depth buffer rendered from a light's viewpoint.
#[derive(Clone, Debug)]
pub struct ShadowDepthMap {
    pub size: u32,
    pub view_proj: DMat4,
    pub light_dir: DVec3,
    pub depths: Vec<f32>,
    pub near: f64,
    pub far: f64,
}

impl ShadowDepthMap {
    fn new(size: u32, view_proj: DMat4, light_dir: DVec3, near: f64, far: f64) -> Self {
        Self {
            size,
            view_proj,
            light_dir,
            depths: vec![1.0_f32; (size as usize) * (size as usize)],
            near,
            far,
        }
    }

    /// Rasterize scene triangles into this depth buffer using top-left edge rules.
    fn rasterize(&mut self, triangles: &[RenderTriangle]) {
        let s = self.size as f64;
        for tri in triangles {
            let clips = tri
                .positions
                .map(|p| self.view_proj * DVec4::new(p.x, p.y, p.z, 1.0));
            if clips.iter().any(|c| c.w <= 1e-6) {
                continue;
            }
            let ndc = clips.map(|c| c.truncate() / c.w);
            let sx = ndc.map(|n| (n.x * 0.5 + 0.5) * s);
            let sy = ndc.map(|n| (0.5 - n.y * 0.5) * s);
            let area = (sx[2] - sx[0]) * (sy[1] - sy[0]) - (sy[2] - sy[0]) * (sx[1] - sx[0]);
            if area.abs() < 1e-9 {
                continue;
            }
            let (ax, ay, az, bx, by, bz, cx, cy, cz, inv_area) = if area > 0.0 {
                (
                    sx[0],
                    sy[0],
                    ndc[0].z,
                    sx[1],
                    sy[1],
                    ndc[1].z,
                    sx[2],
                    sy[2],
                    ndc[2].z,
                    1.0 / area,
                )
            } else {
                (
                    sx[0],
                    sy[0],
                    ndc[0].z,
                    sx[2],
                    sy[2],
                    ndc[2].z,
                    sx[1],
                    sy[1],
                    ndc[1].z,
                    -1.0 / area,
                )
            };
            let min_x = libm::floor(ax.min(bx).min(cx)).max(0.0) as i64;
            let max_x = libm::ceil(ax.max(bx).max(cx)).min(s - 1.0) as i64;
            let min_y = libm::floor(ay.min(by).min(cy)).max(0.0) as i64;
            let max_y = libm::ceil(ay.max(by).max(cy)).min(s - 1.0) as i64;
            if min_x > max_x || min_y > max_y {
                continue;
            }
            let w = self.size as usize;
            for py_i in min_y..=max_y {
                let py = py_i as f64 + 0.5;
                let row = (py_i as usize) * w;
                for px_i in min_x..=max_x {
                    let px = px_i as f64 + 0.5;
                    let e0 = (px - bx) * (cy - by) - (py - by) * (cx - bx);
                    let e1 = (px - cx) * (ay - cy) - (py - cy) * (ax - cx);
                    let e2 = (px - ax) * (by - ay) - (py - ay) * (bx - ax);
                    if e0 < 0.0 || e1 < 0.0 || e2 < 0.0 {
                        continue;
                    }
                    let z = (e0 * az + e1 * bz + e2 * cz) * inv_area;
                    if (0.0..=1.0).contains(&z) {
                        let zf = z as f32;
                        let idx = row + px_i as usize;
                        if zf < self.depths[idx] {
                            self.depths[idx] = zf;
                        }
                    }
                }
            }
        }
    }

    /// Sample visibility in `[0, 1]` using slope-scaled depth bias + normal offset + PCF/PCSS.
    #[allow(clippy::too_many_arguments)]
    fn sample_visibility(
        &self,
        world_pos: DVec3,
        normal: DVec3,
        light_pos: Option<DVec3>,
        shadow_bias: f64,
        normal_bias: f64,
        softness: f64,
        soft_shadows: bool,
    ) -> f64 {
        let offset_pos = world_pos + normal * normal_bias;
        let clip = self.view_proj * DVec4::new(offset_pos.x, offset_pos.y, offset_pos.z, 1.0);
        if clip.w <= 1e-6 {
            return 1.0;
        }
        let ndc = clip.truncate() / clip.w;
        if ndc.x < -1.0 || ndc.x > 1.0 || ndc.y < -1.0 || ndc.y > 1.0 || ndc.z < 0.0 || ndc.z > 1.0
        {
            return 1.0;
        }
        let to_light = match light_pos {
            Some(lp) => safe_normalize(lp - world_pos).unwrap_or(-self.light_dir),
            None => -self.light_dir,
        };
        let ndotl = normal.dot(to_light).clamp(0.0, 1.0);
        let slope = libm::sqrt((1.0 - ndotl * ndotl).max(0.0)) / ndotl.max(0.15);
        let bias = shadow_bias * (1.0 + slope.min(4.0));
        let ref_depth = (ndc.z - bias) as f32;

        let u = (ndc.x * 0.5 + 0.5) * self.size as f64;
        let v = (0.5 - ndc.y * 0.5) * self.size as f64;

        let filter_radius = if softness <= 0.0 {
            return self.tap_compare(u, v, ref_depth);
        } else if soft_shadows {
            // Blocker search (PCSS-like variable penumbra).
            let mut blocker_sum = 0.0_f64;
            let mut blocker_count = 0usize;
            for oy in -2..=2 {
                for ox in -2..=2 {
                    let d = self.tap_depth(u + ox as f64 * softness, v + oy as f64 * softness);
                    if d < ref_depth {
                        blocker_sum += d as f64;
                        blocker_count += 1;
                    }
                }
            }
            if blocker_count == 0 {
                return 1.0;
            }
            let avg_blocker = blocker_sum / blocker_count as f64;
            let penumbra =
                ((ref_depth as f64 - avg_blocker) / avg_blocker.max(1e-3)).clamp(0.5, 4.0);
            softness * penumbra
        } else {
            softness
        };

        let mut lit = 0.0_f64;
        for oy in -1..=1 {
            for ox in -1..=1 {
                lit += self.tap_compare(
                    u + ox as f64 * filter_radius,
                    v + oy as f64 * filter_radius,
                    ref_depth,
                );
            }
        }
        lit / 9.0
    }

    #[inline]
    fn tap_depth(&self, u: f64, v: f64) -> f32 {
        let max_i = self.size.saturating_sub(1) as i64;
        let x = (libm::floor(u) as i64).clamp(0, max_i) as usize;
        let y = (libm::floor(v) as i64).clamp(0, max_i) as usize;
        self.depths[y * self.size as usize + x]
    }

    #[inline]
    fn tap_compare(&self, u: f64, v: f64, ref_depth: f32) -> f64 {
        if ref_depth <= self.tap_depth(u, v) {
            1.0
        } else {
            0.0
        }
    }
}

/// Prepared shadow data for one shadow-casting light.
#[derive(Clone, Debug)]
pub enum PreparedShadow {
    Directional {
        cascades: Vec<ShadowDepthMap>,
    },
    Spot {
        map: ShadowDepthMap,
    },
    Point {
        position: DVec3,
        faces: Box<[ShadowDepthMap; 6]>,
    },
}

impl PreparedShadow {
    /// Evaluate shadow visibility in `[0, 1]` (`1.0` = fully lit, `0.0` = fully occluded).
    pub fn visibility(&self, light: &LightDef, world_pos: DVec3, normal: DVec3) -> f64 {
        match self {
            Self::Directional { cascades } => {
                // Pick the tightest cascade whose frustum contains the point.
                for map in cascades {
                    let clip =
                        map.view_proj * DVec4::new(world_pos.x, world_pos.y, world_pos.z, 1.0);
                    if clip.w > 1e-6 {
                        let ndc = clip.truncate() / clip.w;
                        if ndc.x.abs() <= 0.99
                            && ndc.y.abs() <= 0.99
                            && (0.0..=1.0).contains(&ndc.z)
                        {
                            return map.sample_visibility(
                                world_pos,
                                normal,
                                None,
                                light.shadow_bias,
                                light.normal_bias,
                                light.shadow_softness,
                                light.soft_shadows,
                            );
                        }
                    }
                }
                1.0
            }
            Self::Spot { map } => map.sample_visibility(
                world_pos,
                normal,
                Some(DVec3::from_array(light.position)),
                light.shadow_bias,
                light.normal_bias,
                light.shadow_softness,
                light.soft_shadows,
            ),
            Self::Point { position, faces } => {
                let d = world_pos - *position;
                let ax = d.x.abs();
                let ay = d.y.abs();
                let az = d.z.abs();
                let face = if ax >= ay && ax >= az {
                    if d.x >= 0.0 { 0 } else { 1 }
                } else if ay >= ax && ay >= az {
                    if d.y >= 0.0 { 2 } else { 3 }
                } else if d.z >= 0.0 {
                    4
                } else {
                    5
                };
                faces[face].sample_visibility(
                    world_pos,
                    normal,
                    Some(*position),
                    light.shadow_bias,
                    light.normal_bias,
                    light.shadow_softness,
                    light.soft_shadows,
                )
            }
        }
    }
}

/// Build shadow maps for up to [`MAX_SHADOW_LIGHTS`] shadow-casting lights in deterministic order.
pub fn build_shadow_maps(
    lights: &[(String, LightDef)],
    triangles: &[RenderTriangle],
    bounds: [DVec3; 2],
) -> Vec<Option<PreparedShadow>> {
    let center = (bounds[0] + bounds[1]) * 0.5;
    let extent = (bounds[1] - bounds[0]).max(DVec3::splat(1.0));
    let radius = libm::sqrt(extent.length_squared()) * 0.5 + 1.0;

    let mut used = 0usize;
    lights
        .iter()
        .map(|(_, light)| {
            if !light.cast_shadows || used >= MAX_SHADOW_LIGHTS {
                return None;
            }
            used += 1;
            match &light.kind {
                LightKind::Directional { direction, .. } => {
                    let dir = safe_normalize(DVec3::from_array(*direction))?;
                    let up = if dir.z.abs() < 0.99 {
                        DVec3::Z
                    } else {
                        DVec3::Y
                    };
                    let eye = center - dir * (radius * 2.0);
                    let view = glam::dcamera::rh::view::look_at_mat4(eye, center, up);
                    let mut cascades = Vec::with_capacity(MAX_CASCADES);
                    // Tightest cascade covers the whole scene bounds for crisp accuracy on AC4/AC5.
                    let half = radius;
                    let near = 0.1;
                    let far = radius * 4.5;
                    for ci in 0..MAX_CASCADES {
                        let scale = if ci == 0 {
                            1.0
                        } else {
                            1.0 + (ci as f64) * 1.5
                        };
                        let proj = ortho_rh_dx(half * scale, half * scale, near, far);
                        let mut map = ShadowDepthMap::new(
                            DEFAULT_SHADOW_MAP_SIZE,
                            proj * view,
                            dir,
                            near,
                            far,
                        );
                        map.rasterize(triangles);
                        cascades.push(map);
                    }
                    Some(PreparedShadow::Directional { cascades })
                }
                LightKind::Spot {
                    direction,
                    spot_angle_degrees,
                    range,
                    ..
                } => {
                    let dir = safe_normalize(DVec3::from_array(*direction))?;
                    let pos = DVec3::from_array(light.position);
                    let up = if dir.z.abs() < 0.99 {
                        DVec3::Z
                    } else {
                        DVec3::Y
                    };
                    let view = glam::dcamera::rh::view::look_at_mat4(pos, pos + dir, up);
                    let near = 0.05;
                    let dist = libm::sqrt((pos - center).length_squared());
                    let far = range.unwrap_or(dist + radius * 2.0).max(near + 0.1);
                    let fov = spot_angle_degrees.clamp(1.0, 179.0).to_radians();
                    let proj = glam::dcamera::rh::proj::directx::perspective(fov, 1.0, near, far);
                    let mut map =
                        ShadowDepthMap::new(DEFAULT_SHADOW_MAP_SIZE, proj * view, dir, near, far);
                    map.rasterize(triangles);
                    Some(PreparedShadow::Spot { map })
                }
                LightKind::Point { range, .. } => {
                    let pos = DVec3::from_array(light.position);
                    let near = 0.05;
                    let dist = libm::sqrt((pos - center).length_squared());
                    let far = range.unwrap_or(dist + radius * 2.0).max(near + 0.1);
                    let proj = glam::dcamera::rh::proj::directx::perspective(
                        std::f64::consts::FRAC_PI_2,
                        1.0,
                        near,
                        far,
                    );
                    let targets = [
                        (DVec3::X, DVec3::NEG_Z),
                        (DVec3::NEG_X, DVec3::NEG_Z),
                        (DVec3::Y, DVec3::NEG_Z),
                        (DVec3::NEG_Y, DVec3::NEG_Z),
                        (DVec3::Z, DVec3::Y),
                        (DVec3::NEG_Z, DVec3::NEG_Y),
                    ];
                    let faces = std::array::from_fn(|fi| {
                        let (dir, up) = targets[fi];
                        let view = glam::dcamera::rh::view::look_at_mat4(pos, pos + dir, up);
                        let mut map = ShadowDepthMap::new(
                            DEFAULT_POINT_SHADOW_SIZE,
                            proj * view,
                            dir,
                            near,
                            far,
                        );
                        map.rasterize(triangles);
                        map
                    });
                    Some(PreparedShadow::Point {
                        position: pos,
                        faces: Box::new(faces),
                    })
                }
                LightKind::Area {
                    direction, range, ..
                } => {
                    let dir = safe_normalize(DVec3::from_array(*direction))?;
                    let pos = DVec3::from_array(light.position);
                    let up = if dir.z.abs() < 0.99 {
                        DVec3::Z
                    } else {
                        DVec3::Y
                    };
                    let view = glam::dcamera::rh::view::look_at_mat4(pos, pos + dir, up);
                    let near = 0.05;
                    let dist = libm::sqrt((pos - center).length_squared());
                    let far = range.unwrap_or(dist + radius * 2.0).max(near + 0.1);
                    let proj = glam::dcamera::rh::proj::directx::perspective(
                        120.0_f64.to_radians(),
                        1.0,
                        near,
                        far,
                    );
                    let mut map =
                        ShadowDepthMap::new(DEFAULT_SHADOW_MAP_SIZE, proj * view, dir, near, far);
                    map.rasterize(triangles);
                    Some(PreparedShadow::Spot { map })
                }
            }
        })
        .collect()
}
