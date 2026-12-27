//! Multi-level pyramidal Lucas-Kanade optical flow with ZNCC confidence check.
//! Anchored on the initial frame template patch to prevent subpixel drift across frames.
use super::GrayImage;

/// Half-width of the tracking patch window (`15x15` pixels).
pub const PATCH_RADIUS: isize = 7;
/// Maximum pyramid levels (level 0 is full resolution).
pub const MAX_PYRAMID_LEVELS: usize = 4;
/// Maximum Gauss-Newton iterations per pyramid level.
const MAX_LK_ITERS: usize = 30;
/// Step convergence tolerance (pixels at the current pyramid level).
const CONVERGENCE_EPS: f64 = 1e-4;

/// A Gaussian image pyramid where pixel `(x, y)` at level `k` aligns exactly with `(2x, 2y)` at `k-1`.
#[derive(Debug, Clone)]
pub struct Pyramid {
    pub levels: Vec<GrayImage>,
}

impl Pyramid {
    pub fn build(base: &GrayImage) -> Self {
        let mut levels = Vec::with_capacity(MAX_PYRAMID_LEVELS);
        levels.push(base.clone());
        while levels.len() < MAX_PYRAMID_LEVELS {
            let prev = &levels[levels.len() - 1];
            if prev.width < 24 || prev.height < 24 {
                break;
            }
            levels.push(downsample_2x(prev));
        }
        Self { levels }
    }
}

/// Downsamples by 2x using the zero-phase symmetric 5-tap kernel `[1, 4, 6, 4, 1] / 16`
/// centered at `2*x, 2*y` so features remain centered at exact `p / 2^level` coordinates.
fn downsample_2x(src: &GrayImage) -> GrayImage {
    const W: [f64; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
    let sw = src.width as usize;
    let sh = src.height as usize;
    let dw = (sw + 1) / 2;
    let dh = (sh + 1) / 2;

    // Horizontal pass on full height, subsampled columns.
    let mut tmp = vec![0.0f64; dw * sh];
    let max_sx = sw as isize - 1;
    for y in 0..sh {
        let srow = y * sw;
        let trow = y * dw;
        for x in 0..dw {
            let cx = (x * 2) as isize;
            let mut acc = 0.0;
            for (ki, &kw) in W.iter().enumerate() {
                let sx = (cx + ki as isize - 2).clamp(0, max_sx) as usize;
                acc += src.data[srow + sx] * kw;
            }
            tmp[trow + x] = acc;
        }
    }

    // Vertical pass subsampled rows.
    let mut out = vec![0.0f64; dw * dh];
    let max_sy = sh as isize - 1;
    for y in 0..dh {
        let cy = (y * 2) as isize;
        let drow = y * dw;
        for x in 0..dw {
            let mut acc = 0.0;
            for (ki, &kw) in W.iter().enumerate() {
                let sy = (cy + ki as isize - 2).clamp(0, max_sy) as usize;
                acc += tmp[sy * dw + x] * kw;
            }
            out[drow + x] = acc;
        }
    }
    GrayImage::new(dw as u32, dh as u32, out)
}

/// Outcome of tracking one template point into a target pyramid frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackStepResult {
    pub x: f64,
    pub y: f64,
    pub confidence: f64,
}

/// Computes Zero-Mean Normalized Cross-Correlation (ZNCC) in `[-1, 1]` between two equal-length patches.
pub fn zncc(a: &[f64], b: &[f64]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return -1.0;
    }
    let n = a.len() as f64;
    let mean_a = a.iter().sum::<f64>() / n;
    let mean_b = b.iter().sum::<f64>() / n;
    let mut num = 0.0;
    let mut var_a = 0.0;
    let mut var_b = 0.0;
    for (&va, &vb) in a.iter().zip(b.iter()) {
        let da = va - mean_a;
        let db = vb - mean_b;
        num += da * db;
        var_a += da * da;
        var_b += db * db;
    }
    let denom = libm::sqrt(var_a * var_b);
    if denom <= 1e-12 {
        return -1.0;
    }
    (num / denom).clamp(-1.0, 1.0)
}

/// Checks whether a patch centered at `(cx, cy)` with `radius` lies strictly inside `img`.
#[inline]
fn in_bounds(img: &GrayImage, cx: f64, cy: f64, radius: isize) -> bool {
    let r = radius as f64 + 1.0;
    cx >= r && cy >= r && cx <= f64::from(img.width - 1) - r && cy <= f64::from(img.height - 1) - r
}

/// Tracks a feature located at `(tx, ty)` in `template` to `target`, starting from `(init_x, init_y)`.
/// Returns `None` if the patch leaves the image, has a singular structure tensor, or diverges.
pub fn track_point_pyramid(
    template: &Pyramid,
    tx: f64,
    ty: f64,
    target: &Pyramid,
    init_x: f64,
    init_y: f64,
) -> Option<TrackStepResult> {
    let levels = template.levels.len().min(target.levels.len());
    if levels == 0 {
        return None;
    }

    let mut cur_x = init_x;
    let mut cur_y = init_y;
    let mut first_active = true;

    for lvl in (0..levels).rev() {
        let scale = 1.0 / (1u32 << lvl) as f64;
        let t_img = &template.levels[lvl];
        let i_img = &target.levels[lvl];
        let ltx = tx * scale;
        let lty = ty * scale;
        let r = if lvl == 0 {
            PATCH_RADIUS
        } else {
            PATCH_RADIUS.min(5)
        };

        if !in_bounds(t_img, ltx, lty, r) {
            continue;
        }
        let (mut lcx, mut lcy) = if first_active {
            (cur_x * scale, cur_y * scale)
        } else {
            (cur_x * 2.0, cur_y * 2.0)
        };

        if !in_bounds(i_img, lcx, lcy, r) {
            if lvl > 0 {
                if !first_active {
                    cur_x = lcx;
                    cur_y = lcy;
                }
                continue;
            }
            return None;
        }
        first_active = false;

        // Sample template intensities and central-difference gradients (inverse compositional setup).
        let side = (2 * r + 1) as usize;
        let count = side * side;
        let mut t_vals = Vec::with_capacity(count);
        let mut t_gx = Vec::with_capacity(count);
        let mut t_gy = Vec::with_capacity(count);
        let mut h_xx = 0.0;
        let mut h_xy = 0.0;
        let mut h_yy = 0.0;

        for dy in -r..=r {
            for dx in -r..=r {
                let px = ltx + dx as f64;
                let py = lty + dy as f64;
                let val = t_img.sample_bilinear(px, py);
                let gx = 0.5
                    * (t_img.sample_bilinear(px + 1.0, py) - t_img.sample_bilinear(px - 1.0, py));
                let gy = 0.5
                    * (t_img.sample_bilinear(px, py + 1.0) - t_img.sample_bilinear(px, py - 1.0));
                t_vals.push(val);
                t_gx.push(gx);
                t_gy.push(gy);
                h_xx += gx * gx;
                h_xy += gx * gy;
                h_yy += gy * gy;
            }
        }

        let det = h_xx * h_yy - h_xy * h_xy;
        if det <= 1e-9 || !det.is_finite() {
            return None;
        }
        let inv_det = 1.0 / det;

        // Check eigenvalue ratio so flat/aperture-only regions are rejected.
        let trace = h_xx + h_yy;
        let disc = libm::sqrt(((h_xx - h_yy) * (h_xx - h_yy) + 4.0 * h_xy * h_xy).max(0.0));
        let lam_min = 0.5 * (trace - disc);
        let lam_max = 0.5 * (trace + disc);
        if lam_min <= 1e-6 || (lam_max > 1e-12 && lam_min / lam_max < 1e-3) {
            return None;
        }

        // Inverse-compositional Gauss-Newton iterations.
        for _ in 0..MAX_LK_ITERS {
            if !in_bounds(i_img, lcx, lcy, r) {
                return None;
            }
            let mut b_x = 0.0;
            let mut b_y = 0.0;
            let mut idx = 0usize;
            for dy in -r..=r {
                for dx in -r..=r {
                    let iw = i_img.sample_bilinear(lcx + dx as f64, lcy + dy as f64);
                    let err = iw - t_vals[idx];
                    b_x += t_gx[idx] * err;
                    b_y += t_gy[idx] * err;
                    idx += 1;
                }
            }
            let step_x = -(h_yy * b_x - h_xy * b_y) * inv_det;
            let step_y = -(-h_xy * b_x + h_xx * b_y) * inv_det;
            if !step_x.is_finite() || !step_y.is_finite() {
                return None;
            }
            // Clamp per-iteration step to avoid jumping out on strong clutter.
            let step_norm = libm::hypot(step_x, step_y);
            let max_step = r as f64;
            let (sx, sy) = if step_norm > max_step {
                let s = max_step / step_norm;
                (step_x * s, step_y * s)
            } else {
                (step_x, step_y)
            };
            lcx += sx;
            lcy += sy;
            if step_norm < CONVERGENCE_EPS {
                break;
            }
        }

        cur_x = lcx;
        cur_y = lcy;
    }

    // Final confidence evaluation at full resolution (level 0).
    let t0 = &template.levels[0];
    let i0 = &target.levels[0];
    if !in_bounds(t0, tx, ty, PATCH_RADIUS) || !in_bounds(i0, cur_x, cur_y, PATCH_RADIUS) {
        return None;
    }
    let side = (2 * PATCH_RADIUS + 1) as usize;
    let mut patch_t = Vec::with_capacity(side * side);
    let mut patch_i = Vec::with_capacity(side * side);
    for dy in -PATCH_RADIUS..=PATCH_RADIUS {
        for dx in -PATCH_RADIUS..=PATCH_RADIUS {
            patch_t.push(t0.sample_bilinear(tx + dx as f64, ty + dy as f64));
            patch_i.push(i0.sample_bilinear(cur_x + dx as f64, cur_y + dy as f64));
        }
    }
    let confidence = zncc(&patch_t, &patch_i);
    Some(TrackStepResult {
        x: cur_x,
        y: cur_y,
        confidence,
    })
}
