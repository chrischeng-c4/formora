//! Real-time screen-space Motion Blur driven by `EvaluatedScene` velocity vectors.
//!
//! Disabled automatically when `subframe_accumulation` is `true` (offline subframe
//! accumulation handles motion blur instead) or when all velocity vectors are zero.

/// Safety cap for blur streak length in pixels.
const MAX_BLUR_LEN_PX: f64 = 256.0;

/// Apply deterministic energy-conserving line-scatter motion blur along screen-space
/// velocity scaled by `shutter_degrees / 360.0`.
pub fn apply_motion_blur(
    color: &[[f32; 4]],
    velocity: &[[f32; 2]],
    width: u32,
    height: u32,
    shutter_degrees: f64,
    subframe_accumulation: bool,
) -> Vec<[f32; 4]> {
    if subframe_accumulation || !shutter_degrees.is_finite() || shutter_degrees <= 0.0 {
        return color.to_vec();
    }
    let w = width as usize;
    let h = height as usize;
    let len = w * h;
    if color.len() != len || velocity.len() != len || len == 0 {
        return color.to_vec();
    }
    if velocity.iter().all(|v| v[0] == 0.0 && v[1] == 0.0) {
        return color.to_vec();
    }

    let shutter_scale = shutter_degrees / 360.0;
    let mut accum = vec![[0.0_f64; 4]; len];
    let mut weight_sum = vec![0.0_f64; len];

    for sy in 0..h {
        for sx in 0..w {
            let sidx = sy * w + sx;
            let src = color[sidx];
            let v = velocity[sidx];
            let vx = f64::from(v[0]) * shutter_scale;
            let vy = f64::from(v[1]) * shutter_scale;
            let mag = (vx * vx + vy * vy).sqrt().min(MAX_BLUR_LEN_PX);

            if mag < 0.5 {
                accum[sidx][0] += f64::from(src[0]);
                accum[sidx][1] += f64::from(src[1]);
                accum[sidx][2] += f64::from(src[2]);
                accum[sidx][3] += f64::from(src[3]);
                weight_sum[sidx] += 1.0;
                continue;
            }

            let raw_mag = (vx * vx + vy * vy).sqrt();
            let dir_x = vx / raw_mag;
            let dir_y = vy / raw_mag;
            let steps = (libm::round(mag) as usize).max(1);
            let wt = 1.0 / steps as f64;
            let half = 0.5 * (steps.saturating_sub(1) as f64);

            for i in 0..steps {
                let t = i as f64 - half;
                let tx = libm::round(sx as f64 + dir_x * t) as isize;
                let ty = libm::round(sy as f64 + dir_y * t) as isize;
                if tx >= 0 && tx < w as isize && ty >= 0 && ty < h as isize {
                    let didx = ty as usize * w + tx as usize;
                    accum[didx][0] += f64::from(src[0]) * wt;
                    accum[didx][1] += f64::from(src[1]) * wt;
                    accum[didx][2] += f64::from(src[2]) * wt;
                    accum[didx][3] += f64::from(src[3]) * wt;
                    weight_sum[didx] += wt;
                }
            }
        }
    }

    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let ws = weight_sum[i];
        if ws > 1e-12 {
            let a = accum[i];
            out.push([
                (a[0] / ws) as f32,
                (a[1] / ws) as f32,
                (a[2] / ws) as f32,
                (a[3] / ws) as f32,
            ]);
        } else {
            out.push(color[i]);
        }
    }
    out
}
