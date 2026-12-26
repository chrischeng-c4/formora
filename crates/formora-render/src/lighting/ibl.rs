//! Image-based lighting (IBL): equirectangular HDR/linear environments, 9-band SH diffuse
//! irradiance, prefiltered GGX specular cubemap mip chain, and 2D luminance marginal/conditional
//! CDF for path tracer importance sampling (`0.3-06`).
//!
//! All transcendental functions use `libm` for deterministic results across platforms.
use glam::DVec3;
use std::f64::consts::PI;

/// 9-band real spherical harmonics RGB irradiance representation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sh9 {
    /// Pre-convolved irradiance coefficients `L_lm * A_l` ordered as:
    /// `[0]=(0,0), [1]=(1,-1), [2]=(1,0), [3]=(1,1), [4]=(2,-2), [5]=(2,-1), [6]=(2,0), [7]=(2,1), [8]=(2,2)`.
    pub coeffs: [[f64; 3]; 9],
}

impl Sh9 {
    /// Evaluate diffuse irradiance (`W/m^2`, linear RGB) for unit surface normal `n`.
    ///
    /// For a uniform white environment of radiance `1.0`, `evaluate(n)` returns `[PI, PI, PI]`.
    pub fn evaluate(&self, n: DVec3) -> [f64; 3] {
        let basis = sh_basis(n);
        let mut out = [0.0_f64; 3];
        for (i, &b) in basis.iter().enumerate() {
            out[0] += self.coeffs[i][0] * b;
            out[1] += self.coeffs[i][1] * b;
            out[2] += self.coeffs[i][2] * b;
        }
        [out[0].max(0.0), out[1].max(0.0), out[2].max(0.0)]
    }
}

/// Real orthonormal spherical harmonics basis `Y_00 .. Y_22` (Z up).
#[inline]
pub(crate) fn sh_basis(d: DVec3) -> [f64; 9] {
    let x = d.x;
    let y = d.y;
    let z = d.z;
    [
        0.282_094_791_773_878_14,                       // Y_0,0
        0.488_602_511_902_919_9 * y,                    // Y_1,-1
        0.488_602_511_902_919_9 * z,                    // Y_1,0
        0.488_602_511_902_919_9 * x,                    // Y_1,1
        1.092_548_430_592_079_2 * x * y,                // Y_2,-2
        1.092_548_430_592_079_2 * y * z,                // Y_2,-1
        0.315_391_565_252_520_05 * (3.0 * z * z - 1.0), // Y_2,0
        1.092_548_430_592_079_2 * x * z,                // Y_2,1
        0.546_274_215_296_039_6 * (x * x - y * y),      // Y_2,2
    ]
}

/// Linear RGB luminance (Rec. 709).
#[inline]
fn luminance(rgb: [f64; 3]) -> f64 {
    (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]).max(0.0)
}

/// Direction from spherical angles `(theta, phi)` with Z up.
#[inline]
pub fn dir_from_spherical(theta: f64, phi: f64) -> DVec3 {
    let sin_t = libm::sin(theta);
    DVec3::new(
        sin_t * libm::cos(phi),
        sin_t * libm::sin(phi),
        libm::cos(theta),
    )
}

/// Convert a unit direction (Z up) to equirectangular UV `(u, v) in [0, 1]^2`.
#[inline]
pub fn dir_to_equirect_uv(dir: DVec3, rotation_rad: f64) -> (f64, f64) {
    let len = libm::sqrt(dir.length_squared()).max(1e-12);
    let d = dir / len;
    let mut phi = libm::atan2(d.y, d.x) - rotation_rad;
    phi = phi.rem_euclid(2.0 * PI);
    let theta = libm::acos(d.z.clamp(-1.0, 1.0));
    (phi / (2.0 * PI), theta / PI)
}

/// Convert a cubemap face index (`0..6`: `+X,-X,+Y,-Y,+Z,-Z`) and texel `(u, v) in [-1, 1]`
/// to a unit direction vector.
pub fn cubemap_face_dir(face: usize, u: f64, v: f64) -> DVec3 {
    let d = match face {
        0 => DVec3::new(1.0, -u, -v),
        1 => DVec3::new(-1.0, u, -v),
        2 => DVec3::new(u, 1.0, v),
        3 => DVec3::new(u, -1.0, -v),
        4 => DVec3::new(u, -v, 1.0),
        _ => DVec3::new(-u, -v, -1.0),
    };
    let len = libm::sqrt(d.length_squared()).max(1e-12);
    d / len
}

/// 6-face linear RGB cubemap.
#[derive(Clone, Debug)]
pub struct Cubemap {
    pub size: usize,
    /// Six faces of length `size * size`.
    pub faces: [Vec<[f32; 3]>; 6],
}

impl Cubemap {
    /// Sample a cubemap face texel `(face, x, y)`.
    pub fn texel(&self, face: usize, x: usize, y: usize) -> [f32; 3] {
        self.faces[face][y * self.size + x]
    }
}

/// 2D luminance marginal/conditional CDF over equirectangular space for path tracer
/// importance sampling (`0.3-06`).
#[derive(Clone, Debug)]
pub struct EnvironmentCdf {
    pub width: usize,
    pub height: usize,
    pub rotation_rad: f64,
    /// Marginal CDF over rows (`height + 1` entries, ending at `1.0`).
    pub marginal: Vec<f64>,
    /// Row-major conditional CDF (`height * (width + 1)` entries).
    pub conditional: Vec<f64>,
    /// Stored linear RGB radiance texels (`height * width`).
    pub radiance: Vec<[f64; 3]>,
    /// Normalization sum of `luminance * d_omega`.
    pub total_weight: f64,
}

impl EnvironmentCdf {
    /// Binary search `u in [0, 1]` inside a monotonically non-decreasing CDF slice of length `n + 1`.
    fn sample_1d(cdf: &[f64], u: f64) -> (usize, f64) {
        let u = u.clamp(0.0, 1.0 - 1e-12);
        let n = cdf.len().saturating_sub(1);
        if n == 0 {
            return (0, 0.0);
        }
        let mut lo = 0usize;
        let mut hi = n;
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if cdf[mid] <= u {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let c0 = cdf[lo];
        let c1 = cdf[lo + 1];
        let t = if c1 > c0 { (u - c0) / (c1 - c0) } else { 0.0 };
        (lo, t.clamp(0.0, 1.0))
    }

    /// Sample a world-space unit direction, its solid-angle PDF (`1/sr`), and linear radiance.
    pub fn sample(&self, u1: f64, u2: f64) -> (DVec3, f64, [f64; 3]) {
        let (row, dv) = Self::sample_1d(&self.marginal, u1);
        let row_off = row * (self.width + 1);
        let row_cdf = &self.conditional[row_off..row_off + self.width + 1];
        let (col, du) = Self::sample_1d(row_cdf, u2);
        let v = (row as f64 + dv) / self.height as f64;
        let u = (col as f64 + du) / self.width as f64;
        let theta = v * PI;
        let phi = u * 2.0 * PI + self.rotation_rad;
        let dir = dir_from_spherical(theta, phi);
        let rad = self.radiance[row * self.width + col];
        let pdf = self.pdf_row_col(row, col);
        (dir, pdf, rad)
    }

    /// Solid-angle PDF (`1/sr`) for a given world-space unit direction.
    pub fn pdf(&self, dir: DVec3) -> f64 {
        let (u, v) = dir_to_equirect_uv(dir, self.rotation_rad);
        let col = ((u * self.width as f64) as usize).min(self.width.saturating_sub(1));
        let row = ((v * self.height as f64) as usize).min(self.height.saturating_sub(1));
        self.pdf_row_col(row, col)
    }

    fn pdf_row_col(&self, row: usize, col: usize) -> f64 {
        if self.total_weight <= 0.0 {
            return 1.0 / (4.0 * PI);
        }
        let rad = self.radiance[row * self.width + col];
        luminance(rad) / self.total_weight
    }
}

/// Maximum cubemap face size allowed when building IBL maps.
pub const MAX_IBL_FACE_SIZE: usize = 512;

/// Maximum CDF grid dimension allowed when building an [`EnvironmentCdf`].
pub const MAX_CDF_DIM: usize = 4096;

/// Environment map source (either solid linear RGB or an equirectangular linear image).
#[derive(Clone, Debug)]
pub struct EnvironmentMap {
    width: usize,
    height: usize,
    /// Linear RGB pixels stored row-major (`height * width`).
    pixels: Vec<[f64; 3]>,
    pub strength: f64,
    pub rotation_rad: f64,
}

impl EnvironmentMap {
    /// Construct a uniform solid-color environment map.
    pub fn solid(color: [f64; 3], strength: f64, rotation_degrees: f64) -> Self {
        Self {
            width: 1,
            height: 1,
            pixels: vec![color],
            strength: strength.max(0.0),
            rotation_rad: rotation_degrees.to_radians(),
        }
    }

    /// Construct from linear RGB equirectangular pixels (`width * height`).
    pub fn from_linear_equirect(
        width: usize,
        height: usize,
        pixels: Vec<[f64; 3]>,
        strength: f64,
        rotation_degrees: f64,
    ) -> formora_core::operation::Result<Self> {
        let Some(expected) = width.checked_mul(height) else {
            return Err(formora_core::error::Error::new(
                formora_core::error::Code::LightInvalidValue,
                "/environment/texture",
                "environment image dimensions overflow usize",
            ));
        };
        if width == 0 || height == 0 || pixels.len() != expected {
            return Err(formora_core::error::Error::new(
                formora_core::error::Code::LightInvalidValue,
                "/environment/texture",
                format!(
                    "environment image requires non-zero dimensions with {expected} pixels, got {width}x{} ({} pixels)",
                    height,
                    pixels.len()
                ),
            ));
        }
        Ok(Self {
            width,
            height,
            pixels,
            strength: strength.max(0.0),
            rotation_rad: rotation_degrees.to_radians(),
        })
    }

    /// Sample linear radiance along unit world direction `dir`.
    pub fn sample_direction(&self, dir: DVec3) -> [f64; 3] {
        if self.width == 1 && self.height == 1 {
            let p = self.pixels[0];
            return [
                p[0] * self.strength,
                p[1] * self.strength,
                p[2] * self.strength,
            ];
        }
        let (u, v) = dir_to_equirect_uv(dir, self.rotation_rad);
        let fx = u * self.width as f64 - 0.5;
        let fy = v * self.height as f64 - 0.5;
        let x0 = libm::floor(fx) as isize;
        let y0 = libm::floor(fy) as isize;
        let tx = fx - x0 as f64;
        let ty = fy - y0 as f64;
        let w = self.width as isize;
        let h = self.height as isize;
        let fetch = |x: isize, y: isize| -> [f64; 3] {
            let cx = x.rem_euclid(w) as usize;
            let cy = y.clamp(0, h - 1) as usize;
            self.pixels[cy * self.width + cx]
        };
        let p00 = fetch(x0, y0);
        let p10 = fetch(x0 + 1, y0);
        let p01 = fetch(x0, y0 + 1);
        let p11 = fetch(x0 + 1, y0 + 1);
        let mut out = [0.0; 3];
        for c in 0..3 {
            let top = p00[c] + (p10[c] - p00[c]) * tx;
            let bot = p01[c] + (p11[c] - p01[c]) * tx;
            out[c] = (top + (bot - top) * ty) * self.strength;
        }
        out
    }

    /// Project the environment into 9-band SH diffuse irradiance coefficients using
    /// Ramamoorthi & Hanrahan (2001) cosine-lobe convolution constants.
    pub fn build_sh_irradiance(&self) -> Sh9 {
        // Cosine lobe convolution constants A_0, A_1, A_2.
        const A0: f64 = PI;
        const A1: f64 = 2.0 * PI / 3.0;
        const A2: f64 = PI / 4.0;
        const A: [f64; 9] = [A0, A1, A1, A1, A2, A2, A2, A2, A2];

        const THETA_STEPS: usize = 32;
        const PHI_STEPS: usize = 64;
        let d_theta = PI / THETA_STEPS as f64;
        let d_phi = (2.0 * PI) / PHI_STEPS as f64;

        let mut coeffs = [[0.0_f64; 3]; 9];
        for it in 0..THETA_STEPS {
            let theta = (it as f64 + 0.5) * d_theta;
            let sin_t = libm::sin(theta);
            let d_omega = sin_t * d_theta * d_phi;
            for ip in 0..PHI_STEPS {
                let phi = (ip as f64 + 0.5) * d_phi;
                let dir = dir_from_spherical(theta, phi);
                let rad = self.sample_direction(dir);
                let basis = sh_basis(dir);
                for i in 0..9 {
                    let w = basis[i] * d_omega;
                    coeffs[i][0] += rad[0] * w;
                    coeffs[i][1] += rad[1] * w;
                    coeffs[i][2] += rad[2] * w;
                }
            }
        }
        for i in 0..9 {
            coeffs[i][0] *= A[i];
            coeffs[i][1] *= A[i];
            coeffs[i][2] *= A[i];
        }
        Sh9 { coeffs }
    }

    /// Build a 6-face diffuse irradiance cubemap from the projected SH irradiance.
    pub fn build_irradiance_cubemap(&self, face_size: usize) -> Cubemap {
        let sh = self.build_sh_irradiance();
        let size = face_size.clamp(1, MAX_IBL_FACE_SIZE);
        let faces = std::array::from_fn(|face| {
            let mut data = Vec::with_capacity(size * size);
            for y in 0..size {
                let v = ((y as f64 + 0.5) / size as f64) * 2.0 - 1.0;
                for x in 0..size {
                    let u = ((x as f64 + 0.5) / size as f64) * 2.0 - 1.0;
                    let dir = cubemap_face_dir(face, u, v);
                    let irr = sh.evaluate(dir);
                    data.push([irr[0] as f32, irr[1] as f32, irr[2] as f32]);
                }
            }
            data
        });
        Cubemap { size, faces }
    }

    /// Build a prefiltered GGX specular cubemap mip chain across roughness `[0, 1]`.
    pub fn build_prefiltered_specular_mips(
        &self,
        base_size: usize,
        mip_count: usize,
        samples_per_texel: usize,
    ) -> Vec<Cubemap> {
        let mips = mip_count.max(1);
        let samples = samples_per_texel.max(1);
        let capped_base = base_size.clamp(1, MAX_IBL_FACE_SIZE);
        (0..mips)
            .map(|mip| {
                let size = (capped_base >> mip).max(1);
                let roughness = if mips == 1 {
                    0.0
                } else {
                    mip as f64 / (mips - 1) as f64
                };
                let alpha = (roughness * roughness).max(1e-4);
                let faces = std::array::from_fn(|face| {
                    let mut data = Vec::with_capacity(size * size);
                    for y in 0..size {
                        let v = ((y as f64 + 0.5) / size as f64) * 2.0 - 1.0;
                        for x in 0..size {
                            let u = ((x as f64 + 0.5) / size as f64) * 2.0 - 1.0;
                            let n = cubemap_face_dir(face, u, v);
                            let (tangent, bitangent) = super::direct::orthonormal_basis(n);
                            let mut sum = [0.0_f64; 3];
                            let mut weight_sum = 0.0_f64;
                            for i in 0..samples {
                                let xi1 = i as f64 / samples as f64;
                                let xi2 = radical_inverse_vdc(i as u32);
                                let phi = 2.0 * PI * xi1;
                                let cos_theta = libm::sqrt(
                                    (1.0 - xi2) / (1.0 + (alpha * alpha - 1.0) * xi2).max(1e-12),
                                );
                                let sin_theta = libm::sqrt((1.0 - cos_theta * cos_theta).max(0.0));
                                let h = tangent * (sin_theta * libm::cos(phi))
                                    + bitangent * (sin_theta * libm::sin(phi))
                                    + n * cos_theta;
                                let l = h * (2.0 * n.dot(h)) - n;
                                let ndotl = n.dot(l).max(0.0);
                                if ndotl > 0.0 {
                                    let rad = self.sample_direction(l);
                                    sum[0] += rad[0] * ndotl;
                                    sum[1] += rad[1] * ndotl;
                                    sum[2] += rad[2] * ndotl;
                                    weight_sum += ndotl;
                                }
                            }
                            if weight_sum > 0.0 {
                                data.push([
                                    (sum[0] / weight_sum) as f32,
                                    (sum[1] / weight_sum) as f32,
                                    (sum[2] / weight_sum) as f32,
                                ]);
                            } else {
                                let rad = self.sample_direction(n);
                                data.push([rad[0] as f32, rad[1] as f32, rad[2] as f32]);
                            }
                        }
                    }
                    data
                });
                Cubemap { size, faces }
            })
            .collect()
    }

    /// Build a 2D solid-angle-weighted luminance marginal/conditional CDF for importance sampling.
    pub fn build_luminance_cdf(&self, width: usize, height: usize) -> EnvironmentCdf {
        let w = width.clamp(1, MAX_CDF_DIM);
        let h = height.clamp(1, MAX_CDF_DIM);
        let d_theta = PI / h as f64;
        let d_phi = (2.0 * PI) / w as f64;
        let mut radiance = Vec::with_capacity(w * h);
        let mut marginal = Vec::with_capacity(h + 1);
        let mut conditional = Vec::with_capacity(h * (w + 1));
        marginal.push(0.0);

        let mut total_weight = 0.0_f64;
        let mut solid_angle_marginal = Vec::with_capacity(h);
        for row in 0..h {
            let theta = (row as f64 + 0.5) * d_theta;
            let sin_t = libm::sin(theta).max(1e-6);
            let d_omega = sin_t * d_theta * d_phi;
            solid_angle_marginal.push(d_omega * w as f64);
            let mut row_weights = Vec::with_capacity(w);
            let mut row_sum = 0.0_f64;
            for col in 0..w {
                let phi = (col as f64 + 0.5) * d_phi + self.rotation_rad;
                let dir = dir_from_spherical(theta, phi);
                let rad = self.sample_direction(dir);
                radiance.push(rad);
                let weight = luminance(rad) * d_omega;
                row_weights.push(weight);
                row_sum += weight;
            }
            conditional.push(0.0);
            let mut running = 0.0_f64;
            if row_sum > 0.0 {
                for weight in row_weights {
                    running += weight / row_sum;
                    conditional.push(running);
                }
                if let Some(last) = conditional.last_mut() {
                    *last = 1.0;
                }
            } else {
                for col in 0..w {
                    conditional.push((col + 1) as f64 / w as f64);
                }
            }
            total_weight += row_sum;
            marginal.push(total_weight);
        }
        if total_weight > 0.0 {
            for v in &mut marginal {
                *v /= total_weight;
            }
            if let Some(last) = marginal.last_mut() {
                *last = 1.0;
            }
        } else {
            // Fall back to solid-angle-weighted uniform sphere distribution so sample() and pdf()
            // agree exactly at 1 / (4 * PI).
            let sa_total: f64 = solid_angle_marginal.iter().sum();
            let mut running = 0.0_f64;
            marginal[0] = 0.0;
            for (row, &sa) in solid_angle_marginal.iter().enumerate() {
                running += sa / sa_total.max(1e-12);
                marginal[row + 1] = running;
            }
            if let Some(last) = marginal.last_mut() {
                *last = 1.0;
            }
        }

        EnvironmentCdf {
            width: w,
            height: h,
            rotation_rad: self.rotation_rad,
            marginal,
            conditional,
            radiance,
            total_weight,
        }
    }
}

/// Van der Corput radical inverse in base 2 for deterministic Hammersley sequences.
fn radical_inverse_vdc(mut bits: u32) -> f64 {
    bits = bits.rotate_right(16);
    bits = ((bits & 0x5555_5555) << 1) | ((bits & 0xAAAA_AAAA) >> 1);
    bits = ((bits & 0x3333_3333) << 2) | ((bits & 0xCCCC_CCCC) >> 2);
    bits = ((bits & 0x0F0F_0F0F) << 4) | ((bits & 0xF0F0_F0F0) >> 4);
    bits = ((bits & 0x00FF_00FF) << 8) | ((bits & 0xFF00_FF00) >> 8);
    bits as f64 * 2.328_306_436_538_696_3e-10
}
