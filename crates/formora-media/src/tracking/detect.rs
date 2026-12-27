//! Shi-Tomasi minimum-eigenvalue corner detector with quadratic subpixel refinement.
//! Deterministic ordering using `libm` and `total_cmp`.
use super::GrayImage;

/// One detected corner feature point in pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectedCorner {
    pub x: f64,
    pub y: f64,
    pub score: f64,
}

/// Detects up to `max_corners` strong Shi-Tomasi corners separated by at least `min_distance_px`.
pub fn detect_corners(
    img: &GrayImage,
    max_corners: usize,
    min_distance_px: f64,
) -> Vec<DetectedCorner> {
    let w = img.width as usize;
    let h = img.height as usize;
    if w < 7 || h < 7 || max_corners == 0 {
        return Vec::new();
    }

    // Scharr 3x3 gradients (normalized by 32).
    let mut ix = vec![0.0f64; w * h];
    let mut iy = vec![0.0f64; w * h];
    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let p = |dx: isize, dy: isize| {
                img.get((x as isize + dx) as usize, (y as isize + dy) as usize)
            };
            let gx = (3.0 * (p(1, -1) - p(-1, -1))
                + 10.0 * (p(1, 0) - p(-1, 0))
                + 3.0 * (p(1, 1) - p(-1, 1)))
                * (1.0 / 32.0);
            let gy = (3.0 * (p(-1, 1) - p(-1, -1))
                + 10.0 * (p(0, 1) - p(0, -1))
                + 3.0 * (p(1, 1) - p(1, -1)))
                * (1.0 / 32.0);
            ix[y * w + x] = gx;
            iy[y * w + x] = gy;
        }
    }

    // Separable 5-tap Gaussian kernel [1, 4, 6, 4, 1] / 16 for structure tensor smoothing.
    const K: [f64; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
    let smooth_2d = |src: &[f64]| -> Vec<f64> {
        let mut tmp = vec![0.0f64; w * h];
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let mut s = 0.0;
                for (ki, &kw) in K.iter().enumerate() {
                    let sx = (x as isize + ki as isize - 2).clamp(0, w as isize - 1) as usize;
                    s += src[row + sx] * kw;
                }
                tmp[row + x] = s;
            }
        }
        let mut out = vec![0.0f64; w * h];
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let mut s = 0.0;
                for (ki, &kw) in K.iter().enumerate() {
                    let sy = (y as isize + ki as isize - 2).clamp(0, h as isize - 1) as usize;
                    s += tmp[sy * w + x] * kw;
                }
                out[row + x] = s;
            }
        }
        out
    };

    let mut sxx_raw = vec![0.0f64; w * h];
    let mut syy_raw = vec![0.0f64; w * h];
    let mut sxy_raw = vec![0.0f64; w * h];
    for i in 0..(w * h) {
        sxx_raw[i] = ix[i] * ix[i];
        syy_raw[i] = iy[i] * iy[i];
        sxy_raw[i] = ix[i] * iy[i];
    }
    let sxx = smooth_2d(&sxx_raw);
    let syy = smooth_2d(&syy_raw);
    let sxy = smooth_2d(&sxy_raw);

    // Minimum eigenvalue response: 0.5 * ((a + c) - sqrt((a - c)^2 + 4 b^2)).
    let mut resp = vec![0.0f64; w * h];
    let mut max_resp = 0.0f64;
    for y in 2..(h - 2) {
        for x in 2..(w - 2) {
            let idx = y * w + x;
            let a = sxx[idx];
            let c = syy[idx];
            let b = sxy[idx];
            let diff = a - c;
            let lambda = 0.5 * ((a + c) - libm::sqrt(diff * diff + 4.0 * b * b));
            if lambda > 0.0 {
                resp[idx] = lambda;
                if lambda > max_resp {
                    max_resp = lambda;
                }
            }
        }
    }
    if max_resp <= 1e-12 {
        return Vec::new();
    }
    let threshold = max_resp * 1e-3;

    // 3x3 non-maximum suppression.
    let mut candidates: Vec<(usize, usize, f64)> = Vec::new();
    for y in 3..(h - 3) {
        for x in 3..(w - 3) {
            let val = resp[y * w + x];
            if val <= threshold {
                continue;
            }
            let mut is_max = true;
            'nbr: for dy in -1isize..=1 {
                for dx in -1isize..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let n = resp[(y as isize + dy) as usize * w + (x as isize + dx) as usize];
                    if n > val {
                        is_max = false;
                        break 'nbr;
                    }
                }
            }
            if is_max {
                candidates.push((x, y, val));
            }
        }
    }

    // Deterministic descending score, ascending (y, x) tie-break.
    candidates.sort_by(|a, b| {
        b.2.total_cmp(&a.2)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.0.cmp(&b.0))
    });

    let min_dist_sq = min_distance_px.max(0.0) * min_distance_px.max(0.0);
    let mut selected: Vec<DetectedCorner> = Vec::with_capacity(max_corners.min(candidates.len()));

    for (ix_pos, iy_pos, score) in candidates {
        if selected.len() >= max_corners {
            break;
        }
        // Quadratic subpixel refinement clamped to [-0.5, 0.5].
        let r = |dx: isize, dy: isize| -> f64 {
            resp[(iy_pos as isize + dy) as usize * w + (ix_pos as isize + dx) as usize]
        };
        let c00 = r(0, 0);
        let gx = 0.5 * (r(1, 0) - r(-1, 0));
        let gy = 0.5 * (r(0, 1) - r(0, -1));
        let hxx = r(1, 0) - 2.0 * c00 + r(-1, 0);
        let hyy = r(0, 1) - 2.0 * c00 + r(0, -1);
        let hxy = 0.25 * (r(1, 1) - r(1, -1) - r(-1, 1) + r(-1, -1));
        let det = hxx * hyy - hxy * hxy;
        let (dx, dy) = if det.abs() > 1e-18 && hxx < 0.0 {
            let sx = -(hyy * gx - hxy * gy) / det;
            let sy = -(hxx * gy - hxy * gx) / det;
            if sx.is_finite() && sy.is_finite() {
                (sx.clamp(-0.5, 0.5), sy.clamp(-0.5, 0.5))
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        let px = ix_pos as f64 + dx;
        let py = iy_pos as f64 + dy;
        let too_close = selected.iter().any(|c| {
            let ddx = c.x - px;
            let ddy = c.y - py;
            ddx * ddx + ddy * ddy < min_dist_sq
        });
        if !too_close {
            selected.push(DetectedCorner {
                x: px,
                y: py,
                score,
            });
        }
    }

    selected
}
