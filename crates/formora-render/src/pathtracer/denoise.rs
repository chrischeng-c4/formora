//! Clean-room non-neural feature-guided edge-avoiding à-trous wavelet denoiser.
//!
//! Combines Dammertz et al. (2010) separable 5x5 B3-spline à-trous wavelets with a
//! guide-respecting prefiltered color buffer for noise-robust edge stopping, plus albedo and
//! world-normal AOV stopping functions. Uses deterministic `libm` math only.
use crate::exr_io::LinearImage;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;

/// Denoiser parameters.
#[derive(Debug, Clone, Copy)]
pub struct DenoiseOptions {
    /// Number of à-trous wavelet passes (`1..=8`, default `3`).
    pub iterations: u32,
    /// Optional color/luminance edge-stopping scale (`> 0`). Estimated automatically when `None`.
    pub sigma_color: Option<f64>,
    /// Normal edge-stopping scale (`> 0`, default `0.25`).
    pub sigma_normal: f64,
    /// Albedo edge-stopping scale (`> 0`, default `0.15`).
    pub sigma_albedo: f64,
}

impl Default for DenoiseOptions {
    fn default() -> Self {
        Self {
            iterations: 3,
            sigma_color: None,
            sigma_normal: 0.25,
            sigma_albedo: 0.15,
        }
    }
}

impl DenoiseOptions {
    pub fn validate(&self) -> Result<()> {
        if !(1..=8).contains(&self.iterations) {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/iterations",
                format!("iterations must be in 1..=8, got {}", self.iterations),
            ));
        }
        if let Some(sc) = self.sigma_color {
            if !sc.is_finite() || sc <= 0.0 {
                return Err(Error::new(
                    Code::RenderInvalidSetting,
                    "/sigma_color",
                    format!("sigma_color must be finite and > 0, got {sc}"),
                ));
            }
        }
        if !self.sigma_normal.is_finite() || self.sigma_normal <= 0.0 {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/sigma_normal",
                format!(
                    "sigma_normal must be finite and > 0, got {}",
                    self.sigma_normal
                ),
            ));
        }
        if !self.sigma_albedo.is_finite() || self.sigma_albedo <= 0.0 {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/sigma_albedo",
                format!(
                    "sigma_albedo must be finite and > 0, got {}",
                    self.sigma_albedo
                ),
            ));
        }
        Ok(())
    }
}

/// Summary statistics from a denoising run.
#[derive(Debug, Clone, Copy)]
pub struct DenoiseStats {
    pub mean_luminance_before: f64,
    pub mean_luminance_after: f64,
    pub luminance_change_rel: f64,
    pub sigma_color_used: f64,
}

#[inline]
fn luminance(rgb: [f64; 3]) -> f64 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

fn mean_image_luminance(img: &LinearImage) -> f64 {
    let pixels = (img.width as usize) * (img.height as usize);
    if pixels == 0 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    for i in 0..pixels {
        let base = i * 4;
        sum += luminance([
            f64::from(img.data[base]),
            f64::from(img.data[base + 1]),
            f64::from(img.data[base + 2]),
        ]);
    }
    sum / pixels as f64
}

#[inline]
fn guide_weight(
    albedo: Option<&[[f32; 3]]>,
    normal: Option<&[[f32; 3]]>,
    idx: usize,
    nidx: usize,
    inv_2_sigma_a2: f64,
    inv_sigma_n: f64,
) -> f64 {
    let mut w = 1.0_f64;
    if let Some(a_buf) = albedo {
        let ac = a_buf[idx];
        let an = a_buf[nidx];
        let da0 = f64::from(ac[0]) - f64::from(an[0]);
        let da1 = f64::from(ac[1]) - f64::from(an[1]);
        let da2 = f64::from(ac[2]) - f64::from(an[2]);
        w *= libm::exp(-(da0 * da0 + da1 * da1 + da2 * da2) * inv_2_sigma_a2);
    }
    if let Some(n_buf) = normal {
        let nc = n_buf[idx];
        let nn = n_buf[nidx];
        let nc_len2 = f64::from(nc[0]) * f64::from(nc[0])
            + f64::from(nc[1]) * f64::from(nc[1])
            + f64::from(nc[2]) * f64::from(nc[2]);
        let nn_len2 = f64::from(nn[0]) * f64::from(nn[0])
            + f64::from(nn[1]) * f64::from(nn[1])
            + f64::from(nn[2]) * f64::from(nn[2]);
        let w_n = if nc_len2 < 1e-6 && nn_len2 < 1e-6 {
            1.0
        } else if nc_len2 < 1e-6 || nn_len2 < 1e-6 {
            0.0
        } else {
            let inv = 1.0 / libm::sqrt(nc_len2 * nn_len2);
            let dot = (f64::from(nc[0]) * f64::from(nn[0])
                + f64::from(nc[1]) * f64::from(nn[1])
                + f64::from(nc[2]) * f64::from(nn[2]))
                * inv;
            let diff = (1.0 - dot.clamp(-1.0, 1.0)).max(0.0);
            libm::exp(-diff * inv_sigma_n * 4.0)
        };
        w *= w_n;
    }
    w
}

/// Robustly estimate high-frequency noise standard deviation from the 3x3 Laplacian residual
/// on interior co-planar, same-albedo pixels.
fn estimate_sigma_color(
    data: &[f64],
    w: usize,
    h: usize,
    albedo: Option<&[[f32; 3]]>,
    normal: Option<&[[f32; 3]]>,
) -> f64 {
    if w < 3 || h < 3 {
        return 0.15;
    }
    let collect = |use_guides: bool| -> Vec<f64> {
        let mut residuals = Vec::with_capacity((w - 2) * (h - 2));
        for y in 1..(h - 1) {
            for x in 1..(w - 1) {
                let idx = y * w + x;
                if use_guides {
                    if let Some(a) = albedo {
                        let ac = a[idx];
                        let mut edge = false;
                        for nidx in [idx - 1, idx + 1, idx - w, idx + w] {
                            let an = a[nidx];
                            let d2 = (ac[0] - an[0]).powi(2)
                                + (ac[1] - an[1]).powi(2)
                                + (ac[2] - an[2]).powi(2);
                            if d2 > 0.01 {
                                edge = true;
                                break;
                            }
                        }
                        if edge {
                            continue;
                        }
                    }
                    if let Some(n) = normal {
                        let nc = n[idx];
                        let mut edge = false;
                        for nidx in [idx - 1, idx + 1, idx - w, idx + w] {
                            let nn = n[nidx];
                            let dot = nc[0] * nn[0] + nc[1] * nn[1] + nc[2] * nn[2];
                            if dot < 0.9 {
                                edge = true;
                                break;
                            }
                        }
                        if edge {
                            continue;
                        }
                    }
                }
                let get_lum = |i: usize| -> f64 {
                    let b = i * 3;
                    luminance([data[b], data[b + 1], data[b + 2]])
                };
                let center = get_lum(idx);
                let nbr_mean = 0.25
                    * (get_lum(idx - 1) + get_lum(idx + 1) + get_lum(idx - w) + get_lum(idx + w));
                let res = (center - nbr_mean).abs();
                if res.is_finite() {
                    residuals.push(res);
                }
            }
        }
        residuals
    };

    let mut residuals = collect(true);
    if residuals.len() < 8 {
        residuals = collect(false);
    }
    if residuals.is_empty() {
        return 0.15;
    }
    residuals.sort_by(f64::total_cmp);
    // MAD estimator scaled for the 5-tap Laplacian variance (sqrt(1 + 4/16) = 1.118).
    let med = residuals[residuals.len() / 2];
    let sigma = (med * 1.4826 / 1.118_033_988_75).max(0.01);
    (sigma * 2.2).clamp(0.04, 4.0)
}

/// Denoise `input` using a separable 5x5 B3-spline edge-avoiding à-trous wavelet filter with
/// guide-smoothed color distance weights so Monte Carlo outliers do not lock themselves in.
pub fn denoise_image(
    input: &LinearImage,
    albedo: Option<&[[f32; 3]]>,
    normal: Option<&[[f32; 3]]>,
    options: &DenoiseOptions,
) -> Result<(LinearImage, DenoiseStats)> {
    options.validate()?;
    let w = input.width as usize;
    let h = input.height as usize;
    let pixels = w * h;
    if input.data.len() != pixels * 4 || w == 0 || h == 0 {
        return Err(Error::new(
            Code::ImageInvalid,
            "/file",
            format!(
                "input image buffer length {} does not match {w}x{h}x4",
                input.data.len()
            ),
        ));
    }
    if let Some(a) = albedo {
        if a.len() != pixels {
            return Err(Error::new(
                Code::ImageSizeMismatch,
                "/albedo",
                format!("albedo guide has {} pixels, expected {pixels}", a.len()),
            ));
        }
    }
    if let Some(n) = normal {
        if n.len() != pixels {
            return Err(Error::new(
                Code::ImageSizeMismatch,
                "/normal",
                format!("normal guide has {} pixels, expected {pixels}", n.len()),
            ));
        }
    }

    let mean_before = mean_image_luminance(input);

    let mut current = vec![0.0_f64; pixels * 3];
    for i in 0..pixels {
        let base = i * 4;
        current[i * 3] = f64::from(input.data[base]);
        current[i * 3 + 1] = f64::from(input.data[base + 1]);
        current[i * 3 + 2] = f64::from(input.data[base + 2]);
    }

    let sigma_c = options
        .sigma_color
        .unwrap_or_else(|| estimate_sigma_color(&current, w, h, albedo, normal));
    let inv_2_sigma_a2 = 1.0 / (2.0 * options.sigma_albedo * options.sigma_albedo);
    let inv_sigma_n = 1.0 / options.sigma_normal;

    // Build a noise-suppressed 3x3 guide color buffer using ONLY the noise-free geometry guides
    // (when available) so color edge-stopping does not reject noisy outliers on flat surfaces.
    let guide_color = if albedo.is_some() || normal.is_some() {
        let mut g = vec![0.0_f64; pixels * 3];
        for y in 0..h {
            let yi = y as isize;
            for x in 0..w {
                let xi = x as isize;
                let idx = y * w + x;
                let mut sr = 0.0_f64;
                let mut sg = 0.0_f64;
                let mut sb = 0.0_f64;
                let mut sw = 0.0_f64;
                for dy in -1isize..=1 {
                    let sy = yi + dy;
                    if sy < 0 || sy >= h as isize {
                        continue;
                    }
                    for dx in -1isize..=1 {
                        let sx = xi + dx;
                        if sx < 0 || sx >= w as isize {
                            continue;
                        }
                        let nidx = (sy as usize) * w + (sx as usize);
                        let gw =
                            guide_weight(albedo, normal, idx, nidx, inv_2_sigma_a2, inv_sigma_n);
                        let off = nidx * 3;
                        sr += current[off] * gw;
                        sg += current[off + 1] * gw;
                        sb += current[off + 2] * gw;
                        sw += gw;
                    }
                }
                let out_off = idx * 3;
                if sw > 1e-18 {
                    g[out_off] = sr / sw;
                    g[out_off + 1] = sg / sw;
                    g[out_off + 2] = sb / sw;
                } else {
                    g[out_off] = current[out_off];
                    g[out_off + 1] = current[out_off + 1];
                    g[out_off + 2] = current[out_off + 2];
                }
            }
        }
        g
    } else {
        current.clone()
    };

    // Separable B3-spline kernel weights: [1/16, 4/16, 6/16, 4/16, 1/16].
    const KERNEL: [f64; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];

    let max_dim = w.max(h) as isize;
    let mut next = vec![0.0_f64; current.len()];

    for iter in 0..options.iterations {
        let step = 1isize << iter;
        // Stop widening once the filter stride exceeds half the image dimension.
        if iter > 0 && step * 2 > max_dim {
            break;
        }
        // Decay color bandwidth moderately at coarser scales to preserve smooth shading gradients.
        let phi_c = (sigma_c * libm::pow(0.75, f64::from(iter))).max(0.01);
        let inv_2_phi_c2 = 1.0 / (2.0 * phi_c * phi_c);

        // On pass 0 compare against the guide-smoothed color to suppress outliers immediately;
        // on subsequent passes compare against the already-denoised `current` buffer.
        let ref_color: &[f64] = if iter == 0 { &guide_color } else { &current };

        for y in 0..h {
            let yi = y as isize;
            for x in 0..w {
                let xi = x as isize;
                let idx = y * w + x;
                let c0 = idx * 3;
                let rc_r = ref_color[c0];
                let rc_g = ref_color[c0 + 1];
                let rc_b = ref_color[c0 + 2];

                let mut sum_r = 0.0_f64;
                let mut sum_g = 0.0_f64;
                let mut sum_b = 0.0_f64;
                let mut sum_w = 0.0_f64;

                for (ky_i, &kw_y) in KERNEL.iter().enumerate() {
                    let sy = yi + (ky_i as isize - 2) * step;
                    if sy < 0 || sy >= h as isize {
                        continue;
                    }
                    let sy = sy as usize;
                    for (kx_i, &kw_x) in KERNEL.iter().enumerate() {
                        let sx = xi + (kx_i as isize - 2) * step;
                        if sx < 0 || sx >= w as isize {
                            continue;
                        }
                        let sx = sx as usize;
                        let nidx = sy * w + sx;
                        let noff = nidx * 3;

                        let dr = rc_r - ref_color[noff];
                        let dg = rc_g - ref_color[noff + 1];
                        let db = rc_b - ref_color[noff + 2];
                        let d_col2 = dr * dr + dg * dg + db * db;
                        let w_c = libm::exp(-d_col2 * inv_2_phi_c2);
                        let w_g =
                            guide_weight(albedo, normal, idx, nidx, inv_2_sigma_a2, inv_sigma_n);
                        let w_edge = kw_x * kw_y * w_c * w_g;

                        sum_r += current[noff] * w_edge;
                        sum_g += current[noff + 1] * w_edge;
                        sum_b += current[noff + 2] * w_edge;
                        sum_w += w_edge;
                    }
                }

                if sum_w > 1e-18 {
                    next[c0] = sum_r / sum_w;
                    next[c0 + 1] = sum_g / sum_w;
                    next[c0 + 2] = sum_b / sum_w;
                } else {
                    next[c0] = current[c0];
                    next[c0 + 1] = current[c0 + 1];
                    next[c0 + 2] = current[c0 + 2];
                }
            }
        }
        std::mem::swap(&mut current, &mut next);
    }

    let mut out_data = vec![0.0_f32; pixels * 4];
    for i in 0..pixels {
        let src = i * 3;
        let dst = i * 4;
        out_data[dst] = current[src] as f32;
        out_data[dst + 1] = current[src + 1] as f32;
        out_data[dst + 2] = current[src + 2] as f32;
        out_data[dst + 3] = input.data[dst + 3];
    }

    let output = LinearImage {
        width: input.width,
        height: input.height,
        data: out_data,
    };
    let mean_after = mean_image_luminance(&output);
    let rel = if mean_before > 1e-9 {
        (mean_after - mean_before).abs() / mean_before
    } else {
        (mean_after - mean_before).abs()
    };

    Ok((
        output,
        DenoiseStats {
            mean_luminance_before: mean_before,
            mean_luminance_after: mean_after,
            luminance_change_rel: rel,
            sigma_color_used: sigma_c,
        },
    ))
}

/// Convert a [`LinearImage`] into per-pixel RGB triples for use as a guide AOV.
pub fn image_to_rgb_guide(img: &LinearImage) -> Vec<[f32; 3]> {
    let pixels = (img.width as usize) * (img.height as usize);
    let mut out = Vec::with_capacity(pixels);
    for i in 0..pixels {
        let b = i * 4;
        out.push([img.data[b], img.data[b + 1], img.data[b + 2]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pathtracer::rng::PathRng;

    #[test]
    fn denoise_reduces_gaussian_noise_and_preserves_mean_luminance() {
        let w = 32usize;
        let h = 32usize;
        let mut ref_data = vec![0.0f32; w * h * 4];
        let mut noisy_data = vec![0.0f32; w * h * 4];
        let mut albedo = vec![[0.0f32; 3]; w * h];
        let mut normal = vec![[0.0f32; 3]; w * h];

        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                let col = if x < w / 2 {
                    [0.7f32, 0.2, 0.2]
                } else {
                    [0.2f32, 0.7, 0.3]
                };
                albedo[idx] = col;
                normal[idx] = [0.0, 0.0, 1.0];
                let mut rng = PathRng::new(77, x as u32, y as u32, 0);
                for c in 0..3 {
                    let noise =
                        ((rng.next_f64() + rng.next_f64() + rng.next_f64()) / 3.0 - 0.5) * 0.6;
                    ref_data[idx * 4 + c] = col[c];
                    noisy_data[idx * 4 + c] = (col[c] as f64 + noise).max(0.0) as f32;
                }
                ref_data[idx * 4 + 3] = 1.0;
                noisy_data[idx * 4 + 3] = 1.0;
            }
        }

        let noisy = LinearImage {
            width: w as u32,
            height: h as u32,
            data: noisy_data,
        };
        let (clean, stats) = denoise_image(
            &noisy,
            Some(&albedo),
            Some(&normal),
            &DenoiseOptions::default(),
        )
        .unwrap();

        let rmse = |d: &[f32]| -> f64 {
            let mut s = 0.0_f64;
            for i in 0..(w * h) {
                for c in 0..3 {
                    let diff = f64::from(d[i * 4 + c]) - f64::from(ref_data[i * 4 + c]);
                    s += diff * diff;
                }
            }
            (s / (w * h * 3) as f64).sqrt()
        };
        assert!(rmse(&clean.data) <= 0.4 * rmse(&noisy.data));
        assert!(stats.luminance_change_rel <= 0.02);
    }
}
