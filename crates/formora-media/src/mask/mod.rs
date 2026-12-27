//! Clean-room CPU spline mask rasterizer (closed cubic Bezier, scanline supersampling, feather).
//! See `docs/tracking-masks.md`.
pub mod operations;

use crate::composite::MaskBuffer;
use formora_core::composite::MAX_COMPOSITE_FRAMES;
use formora_core::error::{Code, Error};
use formora_core::tracking_mask::{
    MaskMode, MaskSpline, MaskVertex, SplineMaskDoc, validate_mask_doc,
};
use png::{BitDepth, ColorType, Encoder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Vertical subpixel scanline samples per pixel row (horizontal coverage is exact analytically).
const SUBPIXEL_SAMPLES_Y: usize = 8;
/// Adaptive de Casteljau flatness tolerance in pixels.
const FLATNESS_TOL_PX: f64 = 0.15;
/// Maximum recursive subdivision depth for cubic Bezier flattening.
const MAX_SUBDIV_DEPTH: u32 = 12;

/// Summary returned by `mask.render`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaskRenderResult {
    pub mask: String,
    pub output: PathBuf,
    pub start: u64,
    pub end: u64,
    pub frames: u64,
    pub width: u32,
    pub height: u32,
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn lerp_pair(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [lerp(a[0], b[0], t), lerp(a[1], b[1], t)]
}

/// Evaluates a spline's vertices at integer `frame` via linear interpolation between keyframes.
pub fn evaluate_spline_vertices(spline: &MaskSpline, frame: u64) -> Vec<MaskVertex> {
    if spline.keyframes.is_empty() {
        return spline.points.clone();
    }
    if spline.keyframes.len() == 1 || frame <= spline.keyframes[0].frame {
        return spline.keyframes[0].points.clone();
    }
    let last = &spline.keyframes[spline.keyframes.len() - 1];
    if frame >= last.frame {
        return last.points.clone();
    }
    for pair in spline.keyframes.windows(2) {
        let k0 = &pair[0];
        let k1 = &pair[1];
        if frame >= k0.frame && frame <= k1.frame {
            let span = (k1.frame - k0.frame) as f64;
            let t = if span > 0.0 {
                (frame - k0.frame) as f64 / span
            } else {
                0.0
            };
            return k0
                .points
                .iter()
                .zip(k1.points.iter())
                .map(|(v0, v1)| MaskVertex {
                    pos: lerp_pair(v0.pos, v1.pos, t),
                    handle_in: lerp_pair(v0.handle_in, v1.handle_in, t),
                    handle_out: lerp_pair(v0.handle_out, v1.handle_out, t),
                })
                .collect();
        }
    }
    spline.points.clone()
}

fn point_line_dist_sq(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-18 {
        let px = p[0] - a[0];
        let py = p[1] - a[1];
        return px * px + py * py;
    }
    let cross = (p[0] - a[0]) * dy - (p[1] - a[1]) * dx;
    (cross * cross) / len_sq
}

fn flatten_cubic(
    p0: [f64; 2],
    c1: [f64; 2],
    c2: [f64; 2],
    p3: [f64; 2],
    depth: u32,
    out: &mut Vec<[f64; 2]>,
) {
    let tol_sq = FLATNESS_TOL_PX * FLATNESS_TOL_PX;
    let d1 = point_line_dist_sq(c1, p0, p3);
    let d2 = point_line_dist_sq(c2, p0, p3);
    if depth >= MAX_SUBDIV_DEPTH || (d1 <= tol_sq && d2 <= tol_sq) {
        out.push(p3);
        return;
    }
    let p01 = lerp_pair(p0, c1, 0.5);
    let p12 = lerp_pair(c1, c2, 0.5);
    let p23 = lerp_pair(c2, p3, 0.5);
    let p012 = lerp_pair(p01, p12, 0.5);
    let p123 = lerp_pair(p12, p23, 0.5);
    let mid = lerp_pair(p012, p123, 0.5);
    flatten_cubic(p0, p01, p012, mid, depth + 1, out);
    flatten_cubic(mid, p123, p23, p3, depth + 1, out);
}

/// Flattens a closed cubic Bezier vertex loop into a dense polyline.
pub fn flatten_closed_bezier(points: &[MaskVertex]) -> Vec<[f64; 2]> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    let mut poly = Vec::with_capacity(n * 16);
    poly.push(points[0].pos);
    for i in 0..n {
        let a = &points[i];
        let b = &points[(i + 1) % n];
        let p0 = a.pos;
        let c1 = [a.pos[0] + a.handle_out[0], a.pos[1] + a.handle_out[1]];
        let c2 = [b.pos[0] + b.handle_in[0], b.pos[1] + b.handle_in[1]];
        let p3 = b.pos;
        flatten_cubic(p0, c1, c2, p3, 0, &mut poly);
    }
    // Remove duplicated closing vertex if present.
    if poly.len() > 1 {
        let first = poly[0];
        let last = poly[poly.len() - 1];
        if (first[0] - last[0]).abs() <= 1e-12 && (first[1] - last[1]).abs() <= 1e-12 {
            poly.pop();
        }
    }
    poly
}

struct Edge {
    x0: f64,
    y0: f64,
    dx_dy: f64,
    y_min: f64,
    y_max: f64,
    dir: i32,
}

/// Rasterizes a closed polygon using non-zero winding with 8 vertical subpixel scanlines
/// and exact horizontal fractional pixel coverage.
fn rasterize_polygon(poly: &[[f64; 2]], width: u32, height: u32) -> Vec<f32> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0.0f32; w * h];
    let n = poly.len();
    if n < 3 {
        return out;
    }

    let mut edges = Vec::with_capacity(n);
    let mut global_y_min = f64::INFINITY;
    let mut global_y_max = f64::NEG_INFINITY;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let dy = b[1] - a[1];
        if dy.abs() <= 1e-12 {
            continue;
        }
        let (y_min, y_max, dir) = if dy > 0.0 {
            (a[1], b[1], 1)
        } else {
            (b[1], a[1], -1)
        };
        if y_max <= 0.0 || y_min >= f64::from(height) {
            continue;
        }
        global_y_min = global_y_min.min(y_min);
        global_y_max = global_y_max.max(y_max);
        edges.push(Edge {
            x0: a[0],
            y0: a[1],
            dx_dy: (b[0] - a[0]) / dy,
            y_min,
            y_max,
            dir,
        });
    }
    if edges.is_empty() {
        return out;
    }

    let row_start = (libm::floor(global_y_min).max(0.0) as usize).min(h);
    let row_end = (libm::ceil(global_y_max).max(0.0) as usize).min(h);
    let inv_samples = 1.0 / (SUBPIXEL_SAMPLES_Y as f64);
    let wf = f64::from(width);
    let mut crossings: Vec<(f64, i32)> = Vec::with_capacity(32);

    for y in row_start..row_end {
        let row_offset = y * w;
        let row_base = y as f64;
        for s in 0..SUBPIXEL_SAMPLES_Y {
            let sy = row_base + (s as f64 + 0.5) * inv_samples;
            crossings.clear();
            for e in &edges {
                if sy >= e.y_min && sy < e.y_max {
                    let x = e.x0 + (sy - e.y0) * e.dx_dy;
                    crossings.push((x, e.dir));
                }
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));

            let mut winding = 0i32;
            let mut span_start = 0.0f64;
            for &(x, dir) in &crossings {
                let prev = winding;
                winding += dir;
                if prev == 0 && winding != 0 {
                    span_start = x;
                } else if prev != 0 && winding == 0 {
                    let x_l = span_start.max(0.0);
                    let x_r = x.min(wf);
                    if x_r > x_l {
                        let px_l = libm::floor(x_l) as usize;
                        let px_r = libm::floor(x_r) as usize;
                        if px_l == px_r && px_l < w {
                            out[row_offset + px_l] += ((x_r - x_l) * inv_samples) as f32;
                        } else {
                            if px_l < w {
                                let cov = ((px_l + 1) as f64 - x_l) * inv_samples;
                                out[row_offset + px_l] += cov as f32;
                            }
                            let full_end = px_r.min(w);
                            for px in (px_l + 1)..full_end {
                                out[row_offset + px] += inv_samples as f32;
                            }
                            if px_r < w && px_r > px_l {
                                let cov = (x_r - px_r as f64) * inv_samples;
                                out[row_offset + px_r] += cov as f32;
                            }
                        }
                    }
                }
            }
        }
    }

    for v in &mut out {
        *v = v.clamp(0.0, 1.0);
    }
    out
}

/// Applies separable 1D Gaussian feathering to a scalar mask buffer.
pub fn feather_mask(src: &MaskBuffer, feather: f64) -> MaskBuffer {
    if feather <= 1e-6 {
        return src.clone();
    }
    let sigma = feather * 0.5;
    let radius = (libm::ceil(sigma * 3.0) as usize).max(1);
    let mut kernel = Vec::with_capacity(radius * 2 + 1);
    let denom = 2.0 * sigma * sigma;
    let mut sum = 0.0;
    for i in -(radius as isize)..=(radius as isize) {
        let x = i as f64;
        let w = libm::exp(-(x * x) / denom);
        kernel.push(w);
        sum += w;
    }
    let inv_sum = 1.0 / sum;
    for w in &mut kernel {
        *w *= inv_sum;
    }

    let w = src.width as usize;
    let h = src.height as usize;
    let mut tmp = vec![0.0f32; w * h];
    let r = radius as isize;
    let max_x = w.saturating_sub(1) as isize;
    let max_y = h.saturating_sub(1) as isize;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - r).clamp(0, max_x) as usize;
                acc += f64::from(src.data[row + sx]) * kw;
            }
            tmp[row + x] = acc as f32;
        }
    }

    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - r).clamp(0, max_y) as usize;
                acc += f64::from(tmp[sy * w + x]) * kw;
            }
            out[row + x] = (acc as f32).clamp(0.0, 1.0);
        }
    }

    MaskBuffer {
        width: src.width,
        height: src.height,
        data: out,
    }
}

/// Evaluates and rasterizes a [`SplineMaskDoc`] at integer `frame`.
pub fn rasterize_mask(mask: &SplineMaskDoc, frame: u64) -> Result<MaskBuffer, Error> {
    validate_mask_doc(mask, "")?;
    let w = mask.width as usize;
    let h = mask.height as usize;
    let mut accum = vec![0.0f32; w * h];
    for spline in &mask.splines {
        let verts = evaluate_spline_vertices(spline, frame);
        let poly = flatten_closed_bezier(&verts);
        let layer = rasterize_polygon(&poly, mask.width, mask.height);
        match spline.mode {
            MaskMode::Add => {
                for (a, l) in accum.iter_mut().zip(layer.iter()) {
                    *a = (*a + *l).clamp(0.0, 1.0);
                }
            }
            MaskMode::Subtract => {
                for (a, l) in accum.iter_mut().zip(layer.iter()) {
                    *a = (*a - *l).clamp(0.0, 1.0);
                }
            }
        }
    }
    let buf = MaskBuffer {
        width: mask.width,
        height: mask.height,
        data: accum,
    };
    Ok(feather_mask(&buf, mask.feather))
}

/// Encodes a scalar `[0, 1]` mask buffer as a deterministic 8-bit grayscale PNG.
pub fn encode_grayscale_png(mask: &MaskBuffer) -> Result<Vec<u8>, Error> {
    let mut gray = Vec::with_capacity(mask.data.len());
    for &v in &mask.data {
        gray.push(libm::round(f64::from(v.clamp(0.0, 1.0)) * 255.0) as u8);
    }
    let mut bytes = Vec::new();
    {
        let mut enc = Encoder::new(&mut bytes, mask.width, mask.height);
        enc.set_color(ColorType::Grayscale);
        enc.set_depth(BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "",
                format!("failed to write mask PNG header: {e}"),
            )
        })?;
        writer.write_image_data(&gray).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "",
                format!("failed to write mask PNG pixels: {e}"),
            )
        })?;
    }
    Ok(bytes)
}

fn write_atomic(path: &Path, bytes: &[u8], frame: u64) -> Result<(), Error> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("frame.png");
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let mut f = File::create(&tmp).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot create temp file for mask frame {frame}: {e}"),
        )
    })?;
    f.write_all(bytes)
        .and_then(|()| f.sync_all())
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("failed writing mask frame {frame}: {e}"),
            )
        })?;
    drop(f);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("failed renaming mask frame {frame}: {e}"),
        )
    })
}

/// Renders an inclusive frame range `[start, end]` of `mask` as grayscale PNGs `000000.png`.. .
pub fn render_mask_frames(
    mask_id: &str,
    mask: &SplineMaskDoc,
    start: u64,
    end: u64,
    output_dir: &Path,
) -> Result<MaskRenderResult, Error> {
    if end < start {
        return Err(Error::new(
            Code::MaskInvalidParameter,
            "/end",
            format!("end frame {end} must be >= start frame {start}"),
        ));
    }
    let frame_count = end
        .checked_sub(start)
        .and_then(|d| d.checked_add(1))
        .ok_or_else(|| Error::new(Code::LimitExceeded, "/end", "frame range overflows u64"))?;
    if frame_count > MAX_COMPOSITE_FRAMES {
        return Err(Error::new(
            Code::LimitExceeded,
            "/end",
            format!(
                "frame range {start}..={end} ({frame_count} frames) exceeds maximum {MAX_COMPOSITE_FRAMES}"
            ),
        ));
    }
    validate_mask_doc(mask, "")?;
    fs::create_dir_all(output_dir).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!(
                "cannot create mask output directory {}: {e}",
                output_dir.display()
            ),
        )
    })?;
    for idx in 0..frame_count {
        let frame = start + idx;
        let buf = rasterize_mask(mask, frame)?;
        let bytes = encode_grayscale_png(&buf)?;
        write_atomic(&output_dir.join(format!("{frame:06}.png")), &bytes, frame)?;
    }
    Ok(MaskRenderResult {
        mask: mask_id.to_owned(),
        output: output_dir.to_path_buf(),
        start,
        end,
        frames: frame_count,
        width: mask.width,
        height: mask.height,
    })
}
