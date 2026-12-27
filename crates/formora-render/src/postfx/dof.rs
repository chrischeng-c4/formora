//! Physical thin-lens Depth of Field with deterministic bokeh disc scatter.
use formora_core::postfx::CameraLens;

/// Safety clamp for bokeh disc radius in pixels to prevent unbounded work.
const MAX_COC_RADIUS_PX: f64 = 64.0;

/// Compute the physical thin-lens Circle of Confusion diameter in pixels.
///
/// Formula:
/// ```text
/// coc_mm = (f_mm * f_mm / (f_stop * (focus_mm - f_mm))) * |depth_mm - focus_mm| / depth_mm
/// coc_px = coc_mm * (image_width_px / sensor_width_mm)
/// ```
pub fn coc_diameter_px(depth_m: f64, lens: &CameraLens, image_width_px: u32) -> f64 {
    if !depth_m.is_finite() || depth_m <= 1e-6 {
        return 0.0;
    }
    let f_mm = lens.focal_mm;
    let focus_mm = lens.focus_m * 1000.0;
    let depth_mm = depth_m * 1000.0;
    let denom = lens.f_stop * (focus_mm - f_mm);
    if denom <= 1e-9 || !denom.is_finite() {
        return 0.0;
    }
    let coc_mm = (f_mm * f_mm / denom) * (depth_mm - focus_mm).abs() / depth_mm;
    coc_mm * (f64::from(image_width_px) / lens.sensor_width_mm)
}

/// Apply thin-lens Depth of Field using energy-conserving bokeh disc scattering.
pub fn apply_dof(
    color: &[[f32; 4]],
    depth: &[f32],
    width: u32,
    height: u32,
    lens: &CameraLens,
) -> Vec<[f32; 4]> {
    let w = width as usize;
    let h = height as usize;
    let len = w * h;
    if color.len() != len || depth.len() != len || len == 0 {
        return color.to_vec();
    }

    let mut accum = vec![[0.0_f64; 4]; len];
    let mut weight_sum = vec![0.0_f64; len];

    for sy in 0..h {
        for sx in 0..w {
            let sidx = sy * w + sx;
            let src = color[sidx];
            let d_m = f64::from(depth[sidx]);
            let diam = coc_diameter_px(d_m, lens, width);
            let radius = (diam * 0.5).clamp(0.0, MAX_COC_RADIUS_PX);

            if radius < 0.5 {
                accum[sidx][0] += f64::from(src[0]);
                accum[sidx][1] += f64::from(src[1]);
                accum[sidx][2] += f64::from(src[2]);
                accum[sidx][3] += f64::from(src[3]);
                weight_sum[sidx] += 1.0;
                continue;
            }

            let r_ceil = libm::ceil(radius) as isize;
            let r2 = radius * radius;
            // Collect exact covered pixels first to conserve energy precisely.
            let mut count = 0_usize;
            for dy in -r_ceil..=r_ceil {
                let ny = sy as isize + dy;
                if ny < 0 || ny >= h as isize {
                    continue;
                }
                for dx in -r_ceil..=r_ceil {
                    let nx = sx as isize + dx;
                    if nx < 0 || nx >= w as isize {
                        continue;
                    }
                    let dist2 = (dx * dx + dy * dy) as f64;
                    if dist2 <= r2 {
                        count += 1;
                    }
                }
            }
            if count == 0 {
                continue;
            }
            let wt = 1.0 / count as f64;
            let sr = f64::from(src[0]) * wt;
            let sg = f64::from(src[1]) * wt;
            let sb = f64::from(src[2]) * wt;
            let sa = f64::from(src[3]) * wt;
            for dy in -r_ceil..=r_ceil {
                let ny = sy as isize + dy;
                if ny < 0 || ny >= h as isize {
                    continue;
                }
                for dx in -r_ceil..=r_ceil {
                    let nx = sx as isize + dx;
                    if nx < 0 || nx >= w as isize {
                        continue;
                    }
                    let dist2 = (dx * dx + dy * dy) as f64;
                    if dist2 <= r2 {
                        let didx = ny as usize * w + nx as usize;
                        accum[didx][0] += sr;
                        accum[didx][1] += sg;
                        accum[didx][2] += sb;
                        accum[didx][3] += sa;
                        weight_sum[didx] += wt;
                    }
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
