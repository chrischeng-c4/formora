//! Irradiance probe grid global illumination (`0.3-05`).
//!
//! Uses the scene's deterministic SAH BVH (`pathtracer::bvh::Bvh`), uniform rotated Fibonacci
//! sphere rays, iterative multi-bounce propagation, backface invalidity detection, and 9-band SH
//! irradiance (`lighting::ibl::Sh9`) with Ramamoorthi-Hanrahan cosine convolution constants.
use crate::cpu_raster::TriangleSurface;
use crate::lighting::direct::{orthonormal_basis, range_window, safe_normalize, smoothstep};
use crate::lighting::ibl::{EnvironmentMap, Sh9, sh_basis};
use crate::pathtracer::bvh::Bvh;
use formora_core::error::{Code, Error};
use formora_core::gi_settings::{GiSettings, MAX_GI_PROBES};
use formora_core::lighting::{AreaShape, LightDef, LightKind};
use formora_core::operation::Result;
use glam::DVec3;
use std::f64::consts::PI;

const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653; // PI * (3 - sqrt(5))

#[derive(Clone, Debug)]
struct Probe {
    position: DVec3,
    sh: Sh9,
    valid: bool,
}

/// 3D grid of diffuse irradiance probes in world space.
#[derive(Clone, Debug)]
pub struct IrradianceGrid {
    dims: [usize; 3],
    bounds_min: DVec3,
    bounds_max: DVec3,
    cell_size: DVec3,
    probes: Vec<Probe>,
}

/// Deterministic counter-based splitmix64 mixer returning a value in `[0, 1)`.
#[inline]
fn hash_u01(seed: u64, index: u64, stream: u64) -> f64 {
    let mut x = seed
        ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ stream.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    // Use upper 53 bits for uniform IEEE-754 f64 in [0, 1).
    ((x >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

/// Build an orthonormal rotation matrix from two uniform random values in `[0, 1)` so probe
/// Fibonacci sphere directions are isotropically rotated per probe while staying deterministic.
fn random_rotation(seed: u64, probe_idx: u64) -> [DVec3; 3] {
    let angle = hash_u01(seed, probe_idx, 1) * 2.0 * PI;
    let z = 1.0 - 2.0 * hash_u01(seed, probe_idx, 2);
    let r = libm::sqrt((1.0 - z * z).max(0.0));
    let phi = hash_u01(seed, probe_idx, 3) * 2.0 * PI;
    let axis = DVec3::new(r * libm::cos(phi), r * libm::sin(phi), z);
    let c = libm::cos(angle);
    let s = libm::sin(angle);
    let t = 1.0 - c;
    let (x, y, z) = (axis.x, axis.y, axis.z);
    [
        DVec3::new(t * x * x + c, t * x * y - s * z, t * x * z + s * y),
        DVec3::new(t * x * y + s * z, t * y * y + c, t * y * z - s * x),
        DVec3::new(t * x * z - s * y, t * y * z + s * x, t * z * z + c),
    ]
}

#[inline]
fn apply_rot(rot: &[DVec3; 3], v: DVec3) -> DVec3 {
    DVec3::new(rot[0].dot(v), rot[1].dot(v), rot[2].dot(v))
}

/// Generate a unit direction on the sphere for ray `i` of `n` using a rotated Fibonacci lattice.
#[inline]
fn fibonacci_ray_dir(i: u32, n: u32, rot: &[DVec3; 3]) -> DVec3 {
    let nf = n as f64;
    let z = 1.0 - (2.0 * (i as f64) + 1.0) / nf;
    let r = libm::sqrt((1.0 - z * z).max(0.0));
    let theta = (i as f64) * GOLDEN_ANGLE;
    let local = DVec3::new(r * libm::cos(theta), r * libm::sin(theta), z);
    apply_rot(rot, local)
}

/// Evaluate BVH-occluded direct irradiance (`W/m^2`) from a physical light at `(pos, normal)`.
pub(crate) fn eval_light_irradiance_bvh(
    light: &LightDef,
    pos: DVec3,
    normal: DVec3,
    bvh: &Bvh,
    triangles: &[[DVec3; 3]],
) -> [f64; 3] {
    let color = light.color;
    let bias_origin = pos + normal * 1e-3;
    let has_geometry = !triangles.is_empty();

    let is_visible = |target_dir: DVec3, max_dist: f64| -> bool {
        if !has_geometry || !light.cast_shadows {
            return true;
        }
        !bvh.occluded(triangles, bias_origin, target_dir, 1e-4, max_dist)
    };

    match &light.kind {
        LightKind::Directional {
            irradiance,
            direction,
        } => {
            let Some(travel) = safe_normalize(DVec3::from_array(*direction)) else {
                return [0.0; 3];
            };
            let to_light = -travel;
            let ndotl = normal.dot(to_light).max(0.0);
            if ndotl <= 0.0 || !is_visible(to_light, 1e9) {
                return [0.0; 3];
            }
            let e = *irradiance * ndotl;
            [color[0] * e, color[1] * e, color[2] * e]
        }
        LightKind::Point { power, range } => {
            let to_l = DVec3::from_array(light.position) - bias_origin;
            let d_sq = to_l.length_squared().max(1e-12);
            let d = libm::sqrt(d_sq);
            let dir = to_l / d;
            let ndotl = normal.dot(dir).max(0.0);
            if ndotl <= 0.0 {
                return [0.0; 3];
            }
            let window = range_window(d, *range);
            if window <= 0.0 || !is_visible(dir, (d - 2e-3).max(1e-4)) {
                return [0.0; 3];
            }
            let e = (*power / (4.0 * PI)) * ndotl * window / d_sq;
            [color[0] * e, color[1] * e, color[2] * e]
        }
        LightKind::Spot {
            power,
            direction,
            spot_angle_degrees,
            inner_angle_degrees,
            range,
        } => {
            let Some(axis) = safe_normalize(DVec3::from_array(*direction)) else {
                return [0.0; 3];
            };
            let to_l = DVec3::from_array(light.position) - bias_origin;
            let d_sq = to_l.length_squared().max(1e-12);
            let d = libm::sqrt(d_sq);
            let dir = to_l / d;
            let ndotl = normal.dot(dir).max(0.0);
            if ndotl <= 0.0 {
                return [0.0; 3];
            }
            let cos_outer = libm::cos((*spot_angle_degrees * 0.5).to_radians());
            let inner = inner_angle_degrees.unwrap_or(*spot_angle_degrees * 0.8);
            let cos_inner = libm::cos((inner * 0.5).to_radians());
            let cone = smoothstep(cos_outer, cos_inner, (-dir).dot(axis));
            if cone <= 0.0 {
                return [0.0; 3];
            }
            let window = range_window(d, *range);
            if window <= 0.0 || !is_visible(dir, (d - 2e-3).max(1e-4)) {
                return [0.0; 3];
            }
            let e = (*power / (4.0 * PI)) * ndotl * window * cone / d_sq;
            [color[0] * e, color[1] * e, color[2] * e]
        }
        LightKind::Area {
            power,
            shape,
            width,
            height,
            direction,
            range,
        } => {
            let Some(axis) = safe_normalize(DVec3::from_array(*direction)) else {
                return [0.0; 3];
            };
            let center = DVec3::from_array(light.position);
            let (t, b) = orthonormal_basis(axis);
            let area = match shape {
                AreaShape::Rect => (width * height).max(1e-12),
                AreaShape::Disk => (PI * (width * 0.5) * (width * 0.5)).max(1e-12),
            };
            let radiance = *power / (PI * area);
            const N: usize = 4;
            let sample_count = (N * N) as f64;
            let d_area = area / sample_count;
            let mut sum_e = 0.0_f64;
            for iy in 0..N {
                let v = (iy as f64 + 0.5) / (N as f64);
                for ix in 0..N {
                    let u = (ix as f64 + 0.5) / (N as f64);
                    let lp = match shape {
                        AreaShape::Rect => {
                            center + t * ((u - 0.5) * width) + b * ((v - 0.5) * height)
                        }
                        AreaShape::Disk => {
                            let radius = width * 0.5 * libm::sqrt(u);
                            let phi = 2.0 * PI * v;
                            center + t * (radius * libm::cos(phi)) + b * (radius * libm::sin(phi))
                        }
                    };
                    let to_l = lp - bias_origin;
                    let d_sq = to_l.length_squared().max(1e-12);
                    let d = libm::sqrt(d_sq);
                    let dir = to_l / d;
                    let ndotl = normal.dot(dir).max(0.0);
                    let cos_emit = (-dir).dot(axis).max(0.0);
                    if ndotl <= 0.0 || cos_emit <= 0.0 {
                        continue;
                    }
                    let window = range_window(d, *range);
                    if window <= 0.0 || !is_visible(dir, (d - 2e-3).max(1e-4)) {
                        continue;
                    }
                    sum_e += radiance * ndotl * cos_emit * window * d_area / d_sq;
                }
            }
            [color[0] * sum_e, color[1] * sum_e, color[2] * sum_e]
        }
    }
}

fn auto_grid_dims(bounds_min: DVec3, bounds_max: DVec3) -> [usize; 3] {
    let ext = (bounds_max - bounds_min).max(DVec3::splat(1e-3));
    let max_ext = ext.x.max(ext.y).max(ext.z).max(1e-3);
    [
        (libm::round(ext.x / max_ext * 5.0) as usize).clamp(2, 6),
        (libm::round(ext.y / max_ext * 5.0) as usize).clamp(2, 6),
        (libm::round(ext.z / max_ext * 5.0) as usize).clamp(2, 6),
    ]
}

impl IrradianceGrid {
    /// Build and solve the multi-bounce irradiance probe grid against the scene SAH BVH.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        settings: &GiSettings,
        positions: &[[DVec3; 3]],
        normals: &[[DVec3; 3]],
        surfaces: &[TriangleSurface],
        bvh: &Bvh,
        lights: &[(String, LightDef)],
        env_map: Option<&EnvironmentMap>,
        scene_bounds: [DVec3; 2],
    ) -> Result<Self> {
        settings.validate_error()?;
        let bounds_min = settings
            .bounds_min
            .map(DVec3::from_array)
            .unwrap_or(scene_bounds[0]);
        let bounds_max = settings
            .bounds_max
            .map(DVec3::from_array)
            .unwrap_or(scene_bounds[1]);

        let dims = match settings.grid_dims {
            Some([nx, ny, nz]) => {
                let total = u64::from(nx)
                    .saturating_mul(u64::from(ny))
                    .saturating_mul(u64::from(nz));
                if total > u64::from(MAX_GI_PROBES) {
                    return Err(Error::new(
                        Code::RenderProbeLimit,
                        "/gi/grid_dims",
                        format!(
                            "gi probe count {nx}x{ny}x{nz} = {total} exceeds limit {MAX_GI_PROBES}"
                        ),
                    ));
                }
                [nx as usize, ny as usize, nz as usize]
            }
            None => auto_grid_dims(bounds_min, bounds_max),
        };

        let extent = (bounds_max - bounds_min).max(DVec3::splat(1e-4));
        let cell_size = DVec3::new(
            extent.x / (dims[0] as f64),
            extent.y / (dims[1] as f64),
            extent.z / (dims[2] as f64),
        );

        let total_probes = dims[0] * dims[1] * dims[2];
        let mut probes = Vec::with_capacity(total_probes);
        for iz in 0..dims[2] {
            for iy in 0..dims[1] {
                for ix in 0..dims[0] {
                    let pos = DVec3::new(
                        bounds_min.x + (ix as f64 + 0.5) * cell_size.x,
                        bounds_min.y + (iy as f64 + 0.5) * cell_size.y,
                        bounds_min.z + (iz as f64 + 0.5) * cell_size.z,
                    );
                    probes.push(Probe {
                        position: pos,
                        sh: Sh9::default(),
                        valid: true,
                    });
                }
            }
        }

        // Cache ray hits once per probe so multi-bounce iterations avoid re-tracing the BVH.
        let rays_per_probe = settings.rays_per_probe;
        let has_geom = !positions.is_empty();

        #[derive(Clone, Copy)]
        struct CachedHit {
            dir: DVec3,
            hit_pos: DVec3,
            hit_normal: DVec3,
            tri_index: usize,
            direct_rad: [f64; 3],
            is_miss: bool,
            is_backface: bool,
        }

        let mut probe_rays: Vec<Vec<CachedHit>> = Vec::with_capacity(total_probes);
        let solid_angle = (4.0 * PI) / (rays_per_probe as f64);

        const A0: f64 = PI;
        const A1: f64 = 2.0 * PI / 3.0;
        const A2: f64 = PI / 4.0;
        const A: [f64; 9] = [A0, A1, A1, A1, A2, A2, A2, A2, A2];

        for (p_idx, probe) in probes.iter_mut().enumerate() {
            let rot = random_rotation(settings.seed, p_idx as u64);
            let mut hits = Vec::with_capacity(rays_per_probe as usize);
            let mut backface_count = 0u32;

            for r_idx in 0..rays_per_probe {
                let dir = fibonacci_ray_dir(r_idx, rays_per_probe, &rot);
                let hit = if has_geom {
                    bvh.intersect(positions, probe.position, dir, 1e-4, 1e9)
                } else {
                    None
                };
                if let Some(h) = hit {
                    let tri = positions[h.tri_index];
                    let geo_n_raw = (tri[1] - tri[0]).cross(tri[2] - tri[0]);
                    let geo_n = safe_normalize(geo_n_raw).unwrap_or(DVec3::Z);
                    // Backface check against ray direction.
                    if geo_n.dot(dir) > 0.0 {
                        backface_count += 1;
                        hits.push(CachedHit {
                            dir,
                            hit_pos: DVec3::ZERO,
                            hit_normal: DVec3::Z,
                            tri_index: h.tri_index,
                            direct_rad: [0.0; 3],
                            is_miss: false,
                            is_backface: true,
                        });
                        continue;
                    }
                    let ns = normals[h.tri_index];
                    let w = 1.0 - h.u - h.v;
                    let interp_n =
                        safe_normalize(ns[0] * w + ns[1] * h.u + ns[2] * h.v).unwrap_or(geo_n);
                    let hit_normal = if interp_n.dot(dir) > 0.0 {
                        -interp_n
                    } else {
                        interp_n
                    };
                    let hit_pos = probe.position + dir * h.t;
                    let surf = &surfaces[h.tri_index];
                    let mut direct_rad = surf.emission;
                    let diffuse_w = (1.0 - surf.metallic).clamp(0.0, 1.0);
                    if diffuse_w > 0.0 {
                        let inv_pi = diffuse_w / PI;
                        for (_, light) in lights {
                            let e = eval_light_irradiance_bvh(
                                light, hit_pos, hit_normal, bvh, positions,
                            );
                            direct_rad[0] += surf.albedo[0] * e[0] * inv_pi;
                            direct_rad[1] += surf.albedo[1] * e[1] * inv_pi;
                            direct_rad[2] += surf.albedo[2] * e[2] * inv_pi;
                        }
                    }
                    hits.push(CachedHit {
                        dir,
                        hit_pos,
                        hit_normal,
                        tri_index: h.tri_index,
                        direct_rad,
                        is_miss: false,
                        is_backface: false,
                    });
                } else {
                    let rad = env_map.map(|m| m.sample_direction(dir)).unwrap_or([0.0; 3]);
                    hits.push(CachedHit {
                        dir,
                        hit_pos: DVec3::ZERO,
                        hit_normal: DVec3::Z,
                        tri_index: 0,
                        direct_rad: rad,
                        is_miss: true,
                        is_backface: false,
                    });
                }
            }

            if backface_count.saturating_mul(4) > rays_per_probe {
                probe.valid = false;
            }
            probe_rays.push(hits);
        }

        let mut grid = Self {
            dims,
            bounds_min,
            bounds_max,
            cell_size,
            probes,
        };

        let bounce_weight = settings.bounce_weight.clamp(0.0, 1.0);
        let iterations = settings.bounce_iterations.max(1);

        for iter in 0..iterations {
            let prev = if iter > 0 { Some(grid.clone()) } else { None };
            for (p_idx, rays) in probe_rays.iter().enumerate() {
                if !grid.probes[p_idx].valid {
                    continue;
                }
                let mut coeffs = [[0.0_f64; 3]; 9];
                for hit in rays {
                    if hit.is_backface {
                        continue;
                    }
                    let mut rad = hit.direct_rad;
                    if !hit.is_miss {
                        if let Some(ref prev_grid) = prev {
                            let surf = &surfaces[hit.tri_index];
                            let diffuse_w = (1.0 - surf.metallic).clamp(0.0, 1.0);
                            if diffuse_w > 0.0 {
                                let irr = prev_grid.sample_irradiance(
                                    hit.hit_pos,
                                    hit.hit_normal,
                                    bvh,
                                    positions,
                                );
                                let scale = bounce_weight * diffuse_w / PI;
                                rad[0] += surf.albedo[0] * irr[0] * scale;
                                rad[1] += surf.albedo[1] * irr[1] * scale;
                                rad[2] += surf.albedo[2] * irr[2] * scale;
                            }
                        }
                    }
                    let basis = sh_basis(hit.dir);
                    for i in 0..9 {
                        let w = basis[i] * solid_angle;
                        coeffs[i][0] += rad[0] * w;
                        coeffs[i][1] += rad[1] * w;
                        coeffs[i][2] += rad[2] * w;
                    }
                }
                for i in 0..9 {
                    coeffs[i][0] *= A[i];
                    coeffs[i][1] *= A[i];
                    coeffs[i][2] *= A[i];
                }
                grid.probes[p_idx].sh = Sh9 { coeffs };
            }
        }

        Ok(grid)
    }

    #[inline]
    fn probe_index(&self, ix: usize, iy: usize, iz: usize) -> usize {
        (iz * self.dims[1] + iy) * self.dims[0] + ix
    }

    /// Sample diffuse irradiance (`W/m^2`, linear RGB) at `(world_pos, normal)` using
    /// normal-biased trilinear interpolation with validity, direction, and BVH visibility weights.
    pub fn sample_irradiance(
        &self,
        world_pos: DVec3,
        normal: DVec3,
        bvh: &Bvh,
        triangles: &[[DVec3; 3]],
    ) -> [f64; 3] {
        let cell_diag = libm::sqrt(self.cell_size.length_squared());
        let bias = (0.04 * cell_diag).min(0.05);
        let p = world_pos + normal * bias;

        let gx = ((p.x - self.bounds_min.x) / self.cell_size.x - 0.5)
            .clamp(0.0, (self.dims[0].saturating_sub(1)) as f64);
        let gy = ((p.y - self.bounds_min.y) / self.cell_size.y - 0.5)
            .clamp(0.0, (self.dims[1].saturating_sub(1)) as f64);
        let gz = ((p.z - self.bounds_min.z) / self.cell_size.z - 0.5)
            .clamp(0.0, (self.dims[2].saturating_sub(1)) as f64);

        let ix0 = (libm::floor(gx) as usize).min(self.dims[0].saturating_sub(1));
        let iy0 = (libm::floor(gy) as usize).min(self.dims[1].saturating_sub(1));
        let iz0 = (libm::floor(gz) as usize).min(self.dims[2].saturating_sub(1));
        let ix1 = (ix0 + 1).min(self.dims[0].saturating_sub(1));
        let iy1 = (iy0 + 1).min(self.dims[1].saturating_sub(1));
        let iz1 = (iz0 + 1).min(self.dims[2].saturating_sub(1));

        let fx = (gx - ix0 as f64).clamp(0.0, 1.0);
        let fy = (gy - iy0 as f64).clamp(0.0, 1.0);
        let fz = (gz - iz0 as f64).clamp(0.0, 1.0);

        let mut sum_irr = [0.0_f64; 3];
        let mut sum_w = 0.0_f64;

        for dz in 0..2 {
            let wz = if dz == 0 { 1.0 - fz } else { fz };
            let iz = if dz == 0 { iz0 } else { iz1 };
            for dy in 0..2 {
                let wy = if dy == 0 { 1.0 - fy } else { fy };
                let iy = if dy == 0 { iy0 } else { iy1 };
                for dx in 0..2 {
                    let wx = if dx == 0 { 1.0 - fx } else { fx };
                    let ix = if dx == 0 { ix0 } else { ix1 };
                    let tri_w = wx * wy * wz;
                    if tri_w <= 1e-6 {
                        continue;
                    }
                    let probe = &self.probes[self.probe_index(ix, iy, iz)];
                    if !probe.valid {
                        continue;
                    }
                    let to_probe = probe.position - p;
                    let dist_sq = to_probe.length_squared();
                    if dist_sq > 1e-10 {
                        let dist = libm::sqrt(dist_sq);
                        let dir = to_probe / dist;
                        let wrap = (dir.dot(normal) + 1.0) * 0.5;
                        let dir_w = wrap * wrap;
                        if dir_w <= 1e-4 {
                            continue;
                        }
                        if bvh.occluded(triangles, p, dir, 1e-4, (dist - 1e-3).max(0.0)) {
                            continue;
                        }
                        let w = tri_w * dir_w;
                        let irr = probe.sh.evaluate(normal);
                        sum_irr[0] += irr[0] * w;
                        sum_irr[1] += irr[1] * w;
                        sum_irr[2] += irr[2] * w;
                        sum_w += w;
                    } else {
                        let irr = probe.sh.evaluate(normal);
                        sum_irr[0] += irr[0] * tri_w;
                        sum_irr[1] += irr[1] * tri_w;
                        sum_irr[2] += irr[2] * tri_w;
                        sum_w += tri_w;
                    }
                }
            }
        }

        if sum_w > 1e-9 {
            [sum_irr[0] / sum_w, sum_irr[1] / sum_w, sum_irr[2] / sum_w]
        } else {
            // Fallback to nearest valid probe (ignoring occlusion if all corners were shadowed).
            let mut best_d2 = f64::INFINITY;
            let mut best_irr = [0.0_f64; 3];
            for probe in &self.probes {
                if !probe.valid {
                    continue;
                }
                let d2 = (probe.position - world_pos).length_squared();
                if d2 < best_d2 {
                    best_d2 = d2;
                    best_irr = probe.sh.evaluate(normal);
                }
            }
            best_irr
        }
    }

    pub fn probe_count(&self) -> usize {
        self.probes.len()
    }

    pub fn dims(&self) -> [usize; 3] {
        self.dims
    }

    pub fn bounds(&self) -> [DVec3; 2] {
        [self.bounds_min, self.bounds_max]
    }
}
