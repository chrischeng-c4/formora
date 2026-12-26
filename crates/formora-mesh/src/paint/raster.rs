//! Deterministic UV-triangle texture rasterization, linear blending, and seam bleed dilation.
use super::ColorStroke;
use super::blend::{BlendMode, blend_rgba, falloff_weight, point_to_stroke_distance};
use crate::triangulate;
use formora_core::image::{linear_rgba_to_srgb_u8, srgb_u8_to_linear_rgba};
use formora_core::mesh::topology::Mesh;

const BARY_EPS: f64 = 1e-9;
const UV_AREA_EPS: f64 = 1e-15;

struct UvTri {
    p: [[f64; 3]; 3],
    uv: [[f64; 2]; 3],
    inv_det: f64,
    min_x: u32,
    max_x: u32,
    min_y: u32,
    max_y: u32,
}

fn build_uv_triangles(mesh: &Mesh, uvs: &[[f64; 2]], width: u32, height: u32) -> Vec<UvTri> {
    let wf = f64::from(width);
    let hf = f64::from(height);
    let tri_list = triangulate(mesh);
    let mut out = Vec::with_capacity(tri_list.triangles.len());
    for corners in tri_list.triangles {
        let uv0 = uvs[corners[0].index()];
        let uv1 = uvs[corners[1].index()];
        let uv2 = uvs[corners[2].index()];
        if !uv0
            .iter()
            .chain(uv1.iter())
            .chain(uv2.iter())
            .all(|v| v.is_finite())
        {
            continue;
        }
        let det = (uv1[0] - uv0[0]) * (uv2[1] - uv0[1]) - (uv2[0] - uv0[0]) * (uv1[1] - uv0[1]);
        if !det.is_finite() || det.abs() <= UV_AREA_EPS {
            continue;
        }
        let min_u = uv0[0].min(uv1[0]).min(uv2[0]);
        let max_u = uv0[0].max(uv1[0]).max(uv2[0]);
        let min_v = uv0[1].min(uv1[1]).min(uv2[1]);
        let max_v = uv0[1].max(uv1[1]).max(uv2[1]);

        if max_u < 0.0 || min_u > 1.0 || max_v < 0.0 || min_v > 1.0 {
            continue;
        }
        let x0 = (libm::floor(min_u * wf) - 1.0).max(0.0) as u32;
        let x1 = ((libm::ceil(max_u * wf) + 1.0).min(wf - 1.0)).max(0.0) as u32;
        // v = 1 maps to row 0, v = 0 maps to row height - 1.
        let y0 = (libm::floor((1.0 - max_v) * hf) - 1.0).max(0.0) as u32;
        let y1 = ((libm::ceil((1.0 - min_v) * hf) + 1.0).min(hf - 1.0)).max(0.0) as u32;

        out.push(UvTri {
            p: corners.map(|c| mesh.position(mesh.corner_vertex(c))),
            uv: [uv0, uv1, uv2],
            inv_det: 1.0 / det,
            min_x: x0.min(width - 1),
            max_x: x1.min(width - 1),
            min_y: y0.min(height - 1),
            max_y: y1.min(height - 1),
        });
    }
    out
}

#[inline]
fn barycentric(tri: &UvTri, u: f64, v: f64) -> Option<[f64; 3]> {
    let du = u - tri.uv[0][0];
    let dv = v - tri.uv[0][1];
    let b1 =
        (du * (tri.uv[2][1] - tri.uv[0][1]) - (tri.uv[2][0] - tri.uv[0][0]) * dv) * tri.inv_det;
    let b2 =
        ((tri.uv[1][0] - tri.uv[0][0]) * dv - du * (tri.uv[1][1] - tri.uv[0][1])) * tri.inv_det;
    let b0 = 1.0 - b1 - b2;
    if b0 >= -BARY_EPS && b1 >= -BARY_EPS && b2 >= -BARY_EPS {
        Some([b0, b1, b2])
    } else {
        None
    }
}

#[inline]
fn interp3(p: [[f64; 3]; 3], b: [f64; 3]) -> [f64; 3] {
    [
        b[0] * p[0][0] + b[1] * p[1][0] + b[2] * p[2][0],
        b[0] * p[0][1] + b[1] * p[1][1] + b[2] * p[2][1],
        b[0] * p[0][2] + b[1] * p[1][2] + b[2] * p[2][2],
    ]
}

/// Result summary from painting onto an RGBA8 image buffer.
pub struct PaintTextureStats {
    pub pixels_modified: usize,
    pub bleed_pixels: usize,
}

/// Applies optional fill and 3D object-space strokes in linear RGBA onto `rgba8`, then runs
/// `bleed` iterations of deterministic 8-neighbor pull-dilation across unwritten gutter pixels.
///
/// Pixels that are never modified preserve their original stored sRGB bytes without round-tripping.
#[allow(clippy::too_many_arguments)]
pub fn paint_texture_rgba8(
    mesh: &Mesh,
    uvs: &[[f64; 2]],
    width: u32,
    height: u32,
    rgba8: &mut [u8],
    fill: Option<[f64; 4]>,
    fill_blend: BlendMode,
    fill_strength: f64,
    strokes: &[ColorStroke],
    bleed: u32,
) -> PaintTextureStats {
    let total = (width as usize) * (height as usize);
    let mut linear: Vec<[f64; 4]> = Vec::with_capacity(total);
    for chunk in rgba8.chunks_exact(4) {
        linear.push(srgb_u8_to_linear_rgba([
            chunk[0], chunk[1], chunk[2], chunk[3],
        ]));
    }

    let tris = build_uv_triangles(mesh, uvs, width, height);
    let mut island_covered = vec![false; total];
    let mut modified = vec![false; total];
    let wf = f64::from(width);
    let hf = f64::from(height);

    // Build UV island coverage mask once (reused for fill and bleed boundary).
    for tri in &tris {
        for py in tri.min_y..=tri.max_y {
            let v = 1.0 - (f64::from(py) + 0.5) / hf;
            let row = (py as usize) * (width as usize);
            for px in tri.min_x..=tri.max_x {
                let u = (f64::from(px) + 0.5) / wf;
                if barycentric(tri, u, v).is_some() {
                    island_covered[row + px as usize] = true;
                }
            }
        }
    }

    // 1. Optional uniform fill over all covered UV texels.
    if let Some(color) = fill {
        if fill_strength > 0.0 {
            for (idx, &cov) in island_covered.iter().enumerate() {
                if cov {
                    linear[idx] = blend_rgba(linear[idx], color, fill_blend, fill_strength);
                    modified[idx] = true;
                }
            }
        }
    }

    // 2. 3D object-space strokes: each stroke stores minimum 3D distance per texel so shared
    //    triangle edges are blended exactly once.
    let mut best_dist = vec![f64::INFINITY; total];
    for stroke in strokes {
        if stroke.strength == 0.0 {
            continue;
        }
        best_dist.fill(f64::INFINITY);
        let mut hit_any = false;
        for tri in &tris {
            for py in tri.min_y..=tri.max_y {
                let v = 1.0 - (f64::from(py) + 0.5) / hf;
                let row = (py as usize) * (width as usize);
                for px in tri.min_x..=tri.max_x {
                    let u = (f64::from(px) + 0.5) / wf;
                    if let Some(b) = barycentric(tri, u, v) {
                        let p3 = interp3(tri.p, b);
                        let d = point_to_stroke_distance(p3, &stroke.points);
                        let idx = row + px as usize;
                        if d < stroke.radius && d < best_dist[idx] {
                            best_dist[idx] = d;
                            hit_any = true;
                        }
                    }
                }
            }
        }
        if hit_any {
            for (idx, &d) in best_dist.iter().enumerate() {
                if d < stroke.radius {
                    let w = falloff_weight(d, stroke.radius, stroke.falloff) * stroke.strength;
                    if w > 0.0 {
                        linear[idx] = blend_rgba(linear[idx], stroke.color, stroke.blend, w);
                        modified[idx] = true;
                    }
                }
            }
        }
    }

    // 3. Deterministic 8-neighbor seam/island pull-dilation into unwritten gutter pixels.
    let mut bleed_pixels = 0usize;
    if bleed > 0 {
        let mut written = island_covered;
        let w_i = width as i32;
        let h_i = height as i32;
        let mut next_written = written.clone();
        let mut next_linear = linear.clone();
        for _ in 0..bleed {
            let mut ring_added = 0usize;
            for y in 0..h_i {
                for x in 0..w_i {
                    let idx = (y as usize) * (width as usize) + (x as usize);
                    if written[idx] {
                        continue;
                    }
                    let mut sum = [0.0; 4];
                    let mut count = 0u32;
                    for dy in -1..=1 {
                        let ny = y + dy;
                        if ny < 0 || ny >= h_i {
                            continue;
                        }
                        for dx in -1..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nx = x + dx;
                            if nx < 0 || nx >= w_i {
                                continue;
                            }
                            let nidx = (ny as usize) * (width as usize) + (nx as usize);
                            if written[nidx] {
                                let c = linear[nidx];
                                sum[0] += c[0];
                                sum[1] += c[1];
                                sum[2] += c[2];
                                sum[3] += c[3];
                                count += 1;
                            }
                        }
                    }
                    if count > 0 {
                        let inv = 1.0 / f64::from(count);
                        next_linear[idx] = [sum[0] * inv, sum[1] * inv, sum[2] * inv, sum[3] * inv];
                        next_written[idx] = true;
                        modified[idx] = true;
                        ring_added += 1;
                    }
                }
            }
            if ring_added == 0 {
                break;
            }
            bleed_pixels += ring_added;
            written.copy_from_slice(&next_written);
            linear.copy_from_slice(&next_linear);
        }
    }

    let mut pixels_modified = 0usize;
    for (idx, &was_mod) in modified.iter().enumerate() {
        if was_mod {
            let px = linear_rgba_to_srgb_u8(linear[idx]);
            let base = idx * 4;
            rgba8[base..base + 4].copy_from_slice(&px);
            pixels_modified += 1;
        }
    }

    PaintTextureStats {
        pixels_modified,
        bleed_pixels,
    }
}
