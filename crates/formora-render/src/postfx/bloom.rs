//! Bright-pass bloom with separable Gaussian blur.
//!
//! Returns `None` when disabled, when `intensity == 0.0`, or when `threshold` is greater
//! than or equal to the maximum RGB channel value in the buffer, guaranteeing byte-identical
//! output for no-op configurations.
use formora_core::postfx::BloomSettings;

/// Fixed 9-tap normalized Gaussian kernel weights (sigma ~= 2.0).
const KERNEL_RADIUS: isize = 4;

fn gaussian_weights() -> [f64; 9] {
    let sigma = 2.0_f64;
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut w = [0.0_f64; 9];
    let mut sum = 0.0_f64;
    for (idx, weight) in w.iter_mut().enumerate() {
        let d = (idx as isize - KERNEL_RADIUS) as f64;
        let val = libm::exp(-(d * d) * inv_2s2);
        *weight = val;
        sum += val;
    }
    for weight in &mut w {
        *weight /= sum;
    }
    w
}

/// Apply bright-pass bloom to linear HDR RGBA pixels.
/// Returns `None` if bloom produces zero contribution (byte-identical no-op).
pub fn apply_bloom(
    color: &[[f32; 4]],
    width: u32,
    height: u32,
    settings: &BloomSettings,
) -> Option<Vec<[f32; 4]>> {
    if !settings.enabled || settings.intensity <= 0.0 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    if color.len() != w * h || w == 0 || h == 0 {
        return None;
    }

    let threshold = settings.threshold as f32;
    let mut max_val = 0.0_f32;
    for px in color {
        let m = px[0].max(px[1]).max(px[2]);
        if m > max_val {
            max_val = m;
        }
    }
    if max_val <= threshold {
        return None;
    }

    // Extract bright excess above threshold.
    let mut bright = vec![[0.0_f32; 3]; color.len()];
    for (dst, src) in bright.iter_mut().zip(color.iter()) {
        let m = src[0].max(src[1]).max(src[2]);
        if m > threshold && m > 0.0 {
            let scale = (m - threshold) / m;
            dst[0] = src[0] * scale;
            dst[1] = src[1] * scale;
            dst[2] = src[2] * scale;
        }
    }

    let weights = gaussian_weights();

    // Horizontal blur pass.
    let mut tmp = vec![[0.0_f32; 3]; color.len()];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0_f64; 3];
            for k in -KERNEL_RADIUS..=KERNEL_RADIUS {
                let sx = (x as isize + k).clamp(0, w as isize - 1) as usize;
                let p = bright[y * w + sx];
                let wt = weights[(k + KERNEL_RADIUS) as usize];
                acc[0] += f64::from(p[0]) * wt;
                acc[1] += f64::from(p[1]) * wt;
                acc[2] += f64::from(p[2]) * wt;
            }
            tmp[y * w + x] = [acc[0] as f32, acc[1] as f32, acc[2] as f32];
        }
    }

    // Vertical blur pass and additive composite.
    let intensity = settings.intensity;
    let mut out = color.to_vec();
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0_f64; 3];
            for k in -KERNEL_RADIUS..=KERNEL_RADIUS {
                let sy = (y as isize + k).clamp(0, h as isize - 1) as usize;
                let p = tmp[sy * w + x];
                let wt = weights[(k + KERNEL_RADIUS) as usize];
                acc[0] += f64::from(p[0]) * wt;
                acc[1] += f64::from(p[1]) * wt;
                acc[2] += f64::from(p[2]) * wt;
            }
            let dst = &mut out[y * w + x];
            dst[0] = (f64::from(dst[0]) + acc[0] * intensity) as f32;
            dst[1] = (f64::from(dst[1]) + acc[1] * intensity) as f32;
            dst[2] = (f64::from(dst[2]) + acc[2] * intensity) as f32;
        }
    }

    Some(out)
}
