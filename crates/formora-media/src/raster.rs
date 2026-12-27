//! Clean-room strip-based 8x8 supersampled CPU rasterizer for 2D vector strokes.
//! Uses even-odd polygon fills, flat/butt-capped variable-width stroke quads,
//! per-pixel 64-bit subpixel union masks, premultiplied `f64` Porter-Duff src-over blending,
//! and deterministic RGBA8 PNG encoding. See `docs/drawing.md`.
use formora_core::drawing::{DrawingDoc, Stroke, validate_dimensions, validate_stroke};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use sha2::{Digest, Sha256};

/// Supersampling resolution per axis (`8 x 8 = 64` subpixels per pixel).
const SUBSAMPLES: usize = 8;
/// Horizontal strip height in pixels to bound temporary bitmask and framebuffer memory even at 8K.
const TILE_ROWS: u32 = 64;

/// Computes the lower-case hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Encodes straight RGBA8 pixels into deterministic PNG bytes.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| {
            Error::new(
                Code::DrawingLimitExceeded,
                "/output",
                "RGBA framebuffer size overflowed",
            )
        })?;
    if rgba.len() != expected {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            format!("RGBA buffer length {} != expected {expected}", rgba.len()),
        ));
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::default());
    encoder.set_filter(png::Filter::Adaptive);
    let mut writer = encoder.write_header().map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("PNG header error: {e}"),
        )
    })?;
    writer.write_image_data(rgba).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("PNG write error: {e}"),
        )
    })?;
    drop(writer);
    Ok(out)
}

struct MaskBand<'a> {
    masks: &'a mut [u64],
    buf_w: usize,
    min_x: u32,
    max_x: u32,
}

struct BandContext<'a> {
    y0: u32,
    y1: u32,
    rgba: &'a mut [[f64; 4]],
    masks: &'a mut Vec<u64>,
    xs_scratch: &'a mut Vec<f64>,
}

/// Fills horizontal span `[xa, xb]` at subpixel row `sub_y` (0..8) of local band row `local_y`
/// by OR-ing covered subpixel bits into `band.masks`.
#[inline]
fn fill_subrow_span(band: &mut MaskBand<'_>, local_y: usize, sub_y: usize, xa: f64, xb: f64) {
    if !xa.is_finite() || !xb.is_finite() || xb < xa {
        return;
    }
    let x_lo_bound = (band.min_x as i64) * (SUBSAMPLES as i64);
    let x_hi_bound = (band.max_x as i64) * (SUBSAMPLES as i64) - 1;
    let s_start_f = libm::ceil(xa * (SUBSAMPLES as f64) - 0.5);
    let s_end_f = libm::floor(xb * (SUBSAMPLES as f64) - 0.5);
    if s_end_f < s_start_f {
        return;
    }
    if s_end_f < x_lo_bound as f64 || s_start_f > x_hi_bound as f64 {
        return;
    }
    let s_start = (s_start_f as i64).max(x_lo_bound) as usize;
    let s_end = (s_end_f as i64).min(x_hi_bound) as usize;
    if s_end < s_start {
        return;
    }

    let shift = sub_y * SUBSAMPLES;
    let row_off = local_y * band.buf_w;
    let px_start = s_start / SUBSAMPLES;
    let px_end = s_end / SUBSAMPLES;
    let sx_start = s_start % SUBSAMPLES;
    let sx_end = s_end % SUBSAMPLES;
    let min_px = band.min_x as usize;

    if px_start == px_end {
        let count = sx_end - sx_start + 1;
        let bits = (((1u16 << count) - 1) << sx_start) as u64;
        band.masks[row_off + (px_start - min_px)] |= bits << shift;
    } else {
        let left_count = SUBSAMPLES - sx_start;
        let left_bits = (((1u16 << left_count) - 1) << sx_start) as u64;
        band.masks[row_off + (px_start - min_px)] |= left_bits << shift;

        let full_bits = 0xFFu64 << shift;
        for px in (px_start + 1)..px_end {
            band.masks[row_off + (px - min_px)] |= full_bits;
        }

        let right_count = sx_end + 1;
        let right_bits = ((1u16 << right_count) - 1) as u64;
        band.masks[row_off + (px_end - min_px)] |= right_bits << shift;
    }
}

/// Rasterizes a closed edge list using the even-odd winding rule into `band.masks` for rows `band_y0..band_y1`.
fn rasterize_edges_even_odd(
    edges: &[([f64; 2], [f64; 2])],
    band_y0: u32,
    band_y1: u32,
    band: &mut MaskBand<'_>,
    xs_scratch: &mut Vec<f64>,
) {
    if edges.is_empty() || band.min_x >= band.max_x || band_y0 >= band_y1 {
        return;
    }
    let mut poly_min_y = f64::INFINITY;
    let mut poly_max_y = f64::NEG_INFINITY;
    for &(a, b) in edges {
        poly_min_y = poly_min_y.min(a[1]).min(b[1]);
        poly_max_y = poly_max_y.max(a[1]).max(b[1]);
    }
    if poly_max_y <= band_y0 as f64 || poly_min_y >= band_y1 as f64 {
        return;
    }
    let row_start = band_y0.max(libm::floor(poly_min_y).max(0.0) as u32);
    let row_end = band_y1.min(libm::ceil(poly_max_y).max(0.0) as u32);

    for py in row_start..row_end {
        let local_y = (py - band_y0) as usize;
        for sub_y in 0..SUBSAMPLES {
            let sy = py as f64 + (sub_y as f64 + 0.5) / (SUBSAMPLES as f64);
            if sy < poly_min_y || sy >= poly_max_y {
                continue;
            }
            xs_scratch.clear();
            for &(a, b) in edges {
                let y0 = a[1];
                let y1 = b[1];
                if (y0 <= sy && sy < y1) || (y1 <= sy && sy < y0) {
                    let dy = y1 - y0;
                    let t = if dy.is_finite() {
                        (sy - y0) / dy
                    } else {
                        (0.5 * sy - 0.5 * y0) / (0.5 * y1 - 0.5 * y0)
                    };
                    if !t.is_finite() {
                        continue;
                    }
                    let dx = b[0] - a[0];
                    let x = if dx.is_finite() {
                        a[0] + t * dx
                    } else {
                        (1.0 - t) * a[0] + t * b[0]
                    };
                    if x.is_finite() {
                        xs_scratch.push(x);
                    }
                }
            }
            if xs_scratch.len() < 2 {
                continue;
            }
            xs_scratch.sort_unstable_by(f64::total_cmp);
            for pair in xs_scratch.chunks_exact(2) {
                fill_subrow_span(band, local_y, sub_y, pair[0], pair[1]);
            }
        }
    }
}

/// Blends a coverage bitmask buffer onto premultiplied RGBA `band_rgba` using straight color `[r, g, b, a]`.
fn composite_masks(
    band_rgba: &mut [[f64; 4]],
    band_w: usize,
    min_x: u32,
    buf_w: usize,
    band_h: usize,
    masks: &[u64],
    color: [f64; 4],
) {
    let base_a = color[3].clamp(0.0, 1.0);
    if base_a <= 0.0 {
        return;
    }
    let src_r = color[0].clamp(0.0, 1.0);
    let src_g = color[1].clamp(0.0, 1.0);
    let src_b = color[2].clamp(0.0, 1.0);
    let min_px = min_x as usize;

    for ly in 0..band_h {
        let m_off = ly * buf_w;
        let d_off = ly * band_w;
        for lx in 0..buf_w {
            let mask = masks[m_off + lx];
            if mask == 0 {
                continue;
            }
            let cov = (mask.count_ones() as f64) / 64.0;
            let src_a = (base_a * cov).clamp(0.0, 1.0);
            let inv_a = 1.0 - src_a;
            let dst = &mut band_rgba[d_off + min_px + lx];
            dst[0] = src_r * src_a + dst[0] * inv_a;
            dst[1] = src_g * src_a + dst[1] * inv_a;
            dst[2] = src_b * src_a + dst[2] * inv_a;
            dst[3] = src_a + dst[3] * inv_a;
        }
    }
}

/// Computes integer pixel X bounds `[min_x, max_x)` clamped to `0..canvas_w` for a set of edges.
fn edges_x_bounds(edges: &[([f64; 2], [f64; 2])], canvas_w: u32) -> Option<(u32, u32)> {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    for &(a, b) in edges {
        min_x = min_x.min(a[0]).min(b[0]);
        max_x = max_x.max(a[0]).max(b[0]);
    }
    if !min_x.is_finite() || !max_x.is_finite() || max_x <= 0.0 || min_x >= canvas_w as f64 {
        return None;
    }
    let lo = libm::floor(min_x).max(0.0) as u32;
    let hi = (libm::ceil(max_x).max(0.0) as u32).min(canvas_w);
    (lo < hi).then_some((lo, hi))
}

/// Builds the closed polygon edge list for a stroke's fill pass.
fn fill_edges(stroke: &Stroke) -> Vec<([f64; 2], [f64; 2])> {
    let pts = &stroke.points;
    if pts.len() < 3 {
        return Vec::new();
    }
    let mut edges = Vec::with_capacity(pts.len());
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        edges.push(([a.x, a.y], [b.x, b.y]));
    }
    edges
}

/// Builds flat/butt-capped segment quads (trapezoids when pressure differs) for a stroke pass.
fn segment_quads(stroke: &Stroke) -> Vec<[([f64; 2], [f64; 2]); 4]> {
    let pts = &stroke.points;
    if pts.len() < 2 || stroke.width <= 0.0 {
        return Vec::new();
    }
    let seg_count = if stroke.closed {
        pts.len()
    } else {
        pts.len() - 1
    };
    let mut quads = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let (nx, ny) = if dx.is_finite() && dy.is_finite() {
            let len = libm::hypot(dx, dy);
            if !len.is_finite() || len == 0.0 {
                continue;
            }
            (-dy / len, dx / len)
        } else {
            let sdx = 0.5 * b.x - 0.5 * a.x;
            let sdy = 0.5 * b.y - 0.5 * a.y;
            let slen = libm::hypot(sdx, sdy);
            if !slen.is_finite() || slen == 0.0 {
                continue;
            }
            (-sdy / slen, sdx / slen)
        };
        if !nx.is_finite() || !ny.is_finite() {
            continue;
        }
        let r0 = 0.5 * stroke.width * a.pressure;
        let r1 = 0.5 * stroke.width * b.pressure;
        if r0 <= 0.0 && r1 <= 0.0 {
            continue;
        }
        let c0 = [a.x + nx * r0, a.y + ny * r0];
        let c1 = [b.x + nx * r1, b.y + ny * r1];
        let c2 = [b.x - nx * r1, b.y - ny * r1];
        let c3 = [a.x - nx * r0, a.y - ny * r0];
        if ![c0, c1, c2, c3]
            .iter()
            .all(|pt| pt[0].is_finite() && pt[1].is_finite())
        {
            continue;
        }
        quads.push([(c0, c1), (c1, c2), (c2, c3), (c3, c0)]);
    }
    quads
}

fn draw_pass_into_band(
    doc: &DrawingDoc,
    frame: u64,
    band: &mut BandContext<'_>,
    tint: Option<[f64; 3]>,
    alpha_scale: f64,
) {
    let band_w = doc.width as usize;
    let band_h = (band.y1 - band.y0) as usize;

    for layer in &doc.layers {
        if !layer.visible || layer.opacity <= 0.0 {
            continue;
        }
        let strokes = DrawingDoc::active_layer_strokes(layer, frame);
        let layer_alpha = layer.opacity * alpha_scale;
        if layer_alpha <= 0.0 {
            continue;
        }
        for stroke in strokes {
            // Fill pass (closed strokes with explicit fill color, even-odd rule).
            if stroke.closed {
                if let Some(fill) = stroke.fill {
                    let color = match tint {
                        Some([tr, tg, tb]) => [tr, tg, tb, fill[3] * layer_alpha],
                        None => [fill[0], fill[1], fill[2], fill[3] * layer_alpha],
                    };
                    if color[3] > 0.0 {
                        let edges = fill_edges(stroke);
                        if let Some((min_x, max_x)) = edges_x_bounds(&edges, doc.width) {
                            let buf_w = (max_x - min_x) as usize;
                            let needed = buf_w * band_h;
                            band.masks.clear();
                            band.masks.resize(needed, 0);
                            let mut mask_band = MaskBand {
                                masks: band.masks.as_mut_slice(),
                                buf_w,
                                min_x,
                                max_x,
                            };
                            rasterize_edges_even_odd(
                                &edges,
                                band.y0,
                                band.y1,
                                &mut mask_band,
                                band.xs_scratch,
                            );
                            composite_masks(
                                band.rgba, band_w, min_x, buf_w, band_h, band.masks, color,
                            );
                        }
                    }
                }
            }

            // Stroke pass (flat/butt-capped segments unioned via 64-bit subpixel mask).
            let stroke_color = match tint {
                Some([tr, tg, tb]) => [tr, tg, tb, stroke.color[3] * layer_alpha],
                None => [
                    stroke.color[0],
                    stroke.color[1],
                    stroke.color[2],
                    stroke.color[3] * layer_alpha,
                ],
            };
            if stroke.width > 0.0 && stroke_color[3] > 0.0 {
                let quads = segment_quads(stroke);
                if quads.is_empty() {
                    continue;
                }
                let mut q_min_x = f64::INFINITY;
                let mut q_max_x = f64::NEG_INFINITY;
                for q in &quads {
                    for &(a, b) in q {
                        q_min_x = q_min_x.min(a[0]).min(b[0]);
                        q_max_x = q_max_x.max(a[0]).max(b[0]);
                    }
                }
                if !q_min_x.is_finite()
                    || !q_max_x.is_finite()
                    || q_max_x <= 0.0
                    || q_min_x >= doc.width as f64
                {
                    continue;
                }
                let min_x = libm::floor(q_min_x).max(0.0) as u32;
                let max_x = (libm::ceil(q_max_x).max(0.0) as u32).min(doc.width);
                if min_x >= max_x {
                    continue;
                }
                let buf_w = (max_x - min_x) as usize;
                let needed = buf_w * band_h;
                band.masks.clear();
                band.masks.resize(needed, 0);
                {
                    let mut mask_band = MaskBand {
                        masks: band.masks.as_mut_slice(),
                        buf_w,
                        min_x,
                        max_x,
                    };
                    for q in &quads {
                        rasterize_edges_even_odd(
                            q,
                            band.y0,
                            band.y1,
                            &mut mask_band,
                            band.xs_scratch,
                        );
                    }
                }
                composite_masks(
                    band.rgba,
                    band_w,
                    min_x,
                    buf_w,
                    band_h,
                    band.masks,
                    stroke_color,
                );
            }
        }
    }
}

/// Renders one frame of `doc` to straight RGBA8 bytes (`width * height * 4`).
/// Onion-skin options are preview-only and never mutate `doc`.
pub fn render_frame_rgba(
    doc: &DrawingDoc,
    frame: u64,
    onion_before: u64,
    onion_after: u64,
) -> Result<Vec<u8>> {
    validate_dimensions(doc.width, doc.height)?;
    for (li, layer) in doc.layers.iter().enumerate() {
        for (kf, strokes) in &layer.keyframes {
            for (si, stroke) in strokes.iter().enumerate() {
                validate_stroke(stroke, &format!("/layers/{li}/keyframes/{kf}/{si}"))?;
            }
        }
    }

    let width = doc.width;
    let height = doc.height;
    let total_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| {
            Error::new(
                Code::DrawingLimitExceeded,
                "/output",
                "RGBA canvas buffer overflowed",
            )
        })?;
    let mut out = vec![0u8; total_bytes];
    let mut masks = Vec::new();
    let mut xs_scratch = Vec::new();

    let mut band_y0 = 0u32;
    while band_y0 < height {
        let band_y1 = band_y0.saturating_add(TILE_ROWS).min(height);
        let band_h = (band_y1 - band_y0) as usize;
        let band_pixels = (width as usize) * band_h;
        let mut band_rgba = vec![[0.0f64; 4]; band_pixels];

        let mut band = BandContext {
            y0: band_y0,
            y1: band_y1,
            rgba: &mut band_rgba,
            masks: &mut masks,
            xs_scratch: &mut xs_scratch,
        };

        // Onion skin previous frames (cool blue tint, oldest behind newest).
        for k in (1..=onion_before).rev() {
            if frame >= k {
                let alpha_scale = 0.35 / (k as f64);
                draw_pass_into_band(
                    doc,
                    frame - k,
                    &mut band,
                    Some([0.25, 0.55, 1.0]),
                    alpha_scale,
                );
            }
        }
        // Onion skin upcoming frames (warm amber tint, farthest behind nearest).
        for k in (1..=onion_after).rev() {
            if let Some(next_frame) = frame.checked_add(k) {
                let alpha_scale = 0.35 / (k as f64);
                draw_pass_into_band(
                    doc,
                    next_frame,
                    &mut band,
                    Some([1.0, 0.45, 0.2]),
                    alpha_scale,
                );
            }
        }
        // Active frame on top with full color and layer opacity.
        draw_pass_into_band(doc, frame, &mut band, None, 1.0);

        let dst_start = (band_y0 as usize) * (width as usize) * 4;
        for (i, &[pr, pg, pb, a]) in band_rgba.iter().enumerate() {
            let off = dst_start + i * 4;
            if a <= 0.0 {
                continue;
            }
            let inv = 1.0 / a;
            let r = (pr * inv).clamp(0.0, 1.0);
            let g = (pg * inv).clamp(0.0, 1.0);
            let b = (pb * inv).clamp(0.0, 1.0);
            let aa = a.clamp(0.0, 1.0);
            out[off] = libm::floor(r * 255.0 + 0.5) as u8;
            out[off + 1] = libm::floor(g * 255.0 + 0.5) as u8;
            out[off + 2] = libm::floor(b * 255.0 + 0.5) as u8;
            out[off + 3] = libm::floor(aa * 255.0 + 0.5) as u8;
        }

        band_y0 = band_y1;
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::drawing::{DrawingLayer, StrokePoint};
    use std::collections::BTreeMap;

    fn make_doc(width: u32, height: u32, strokes: Vec<Stroke>) -> DrawingDoc {
        let mut keyframes = BTreeMap::new();
        keyframes.insert(0, strokes);
        DrawingDoc {
            width,
            height,
            layers: vec![DrawingLayer {
                name: "ink".into(),
                opacity: 1.0,
                visible: true,
                keyframes,
            }],
            next_stroke_id: 2,
        }
    }

    #[test]
    fn filled_square_exact_10000_coverage() {
        let doc = make_doc(
            300,
            300,
            vec![Stroke {
                id: "s1".into(),
                points: vec![
                    StrokePoint {
                        x: 100.0,
                        y: 100.0,
                        pressure: 1.0,
                    },
                    StrokePoint {
                        x: 200.0,
                        y: 100.0,
                        pressure: 1.0,
                    },
                    StrokePoint {
                        x: 200.0,
                        y: 200.0,
                        pressure: 1.0,
                    },
                    StrokePoint {
                        x: 100.0,
                        y: 200.0,
                        pressure: 1.0,
                    },
                ],
                width: 0.0,
                color: [0.0, 0.0, 0.0, 1.0],
                fill: Some([1.0, 0.0, 0.0, 1.0]),
                closed: true,
            }],
        );
        let rgba = render_frame_rgba(&doc, 0, 0, 0).unwrap();
        let sum: f64 = rgba
            .chunks_exact(4)
            .map(|px| f64::from(px[3]) / 255.0)
            .sum();
        assert!((sum - 10_000.0).abs() <= 50.0, "sum={sum}");
    }

    #[test]
    fn butt_capped_segment_exact_1600_coverage() {
        let doc = make_doc(
            400,
            200,
            vec![Stroke {
                id: "s1".into(),
                points: vec![
                    StrokePoint {
                        x: 100.0,
                        y: 100.0,
                        pressure: 1.0,
                    },
                    StrokePoint {
                        x: 300.0,
                        y: 100.0,
                        pressure: 1.0,
                    },
                ],
                width: 8.0,
                color: [0.0, 0.0, 0.0, 1.0],
                fill: None,
                closed: false,
            }],
        );
        let rgba = render_frame_rgba(&doc, 0, 0, 0).unwrap();
        let sum: f64 = rgba
            .chunks_exact(4)
            .map(|px| f64::from(px[3]) / 255.0)
            .sum();
        assert!((sum - 1_600.0).abs() <= 16.0, "sum={sum}");
    }

    #[test]
    fn extreme_finite_coordinates_produce_no_nan_artifacts() {
        let stroke = Stroke {
            id: "s1".into(),
            points: vec![
                StrokePoint {
                    x: -1e308,
                    y: 32.0,
                    pressure: 1.0,
                },
                StrokePoint {
                    x: 1e308,
                    y: 32.0,
                    pressure: 1.0,
                },
            ],
            width: 4.0,
            color: [1.0, 0.0, 0.0, 1.0],
            fill: None,
            closed: false,
        };
        let quads = segment_quads(&stroke);
        assert_eq!(quads.len(), 1);
        for &(a, b) in &quads[0] {
            assert!(a[0].is_finite() && a[1].is_finite());
            assert!(b[0].is_finite() && b[1].is_finite());
        }
        // NaN span must be ignored cleanly.
        let mut masks = vec![0u64; 8];
        let mut band = MaskBand {
            masks: &mut masks,
            buf_w: 8,
            min_x: 0,
            max_x: 8,
        };
        fill_subrow_span(&mut band, 0, 0, f64::NAN, 4.0);
        assert!(masks.iter().all(|&m| m == 0));
    }
}
