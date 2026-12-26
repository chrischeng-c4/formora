//! Deterministic UV-space triangle rasterizer, overlap detector, and margin dilation.
//!
//! Bottom-left UV origin convention: `u ∈ [0, 1]` left-to-right, `v ∈ [0, 1]` bottom-to-top.
//! Image row `y = 0` is the **top** row (`v = 1.0`), so texel center `(x, y)` has:
//! `u = (x + 0.5) / size`, `v = 1.0 - (y + 0.5) / size`.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use std::collections::BTreeSet;

/// Rasterized UV texel sample mapped to a source triangle and barycentric weights.
#[derive(Debug, Clone, Copy)]
pub struct UvSample {
    pub tri_index: usize,
    /// Barycentric weights `(w, u, v)` for vertices `(0, 1, 2)` with `w + u + v = 1`.
    pub bary: [f64; 3],
}

/// UV triangle with face identifier for overlap diagnostics.
#[derive(Debug, Clone, Copy)]
pub struct UvTri<'a> {
    pub uvs: [[f64; 2]; 3],
    pub face_id: &'a str,
}

#[inline]
fn edge_fn(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// Strict 2D triangle-triangle overlap area check using Sutherland-Hodgman polygon clipping.
fn triangle_overlap_area(a: [[f64; 2]; 3], b: [[f64; 2]; 3]) -> f64 {
    let signed_area = |poly: &[[f64; 2]]| -> f64 {
        let mut s = 0.0;
        for i in 0..poly.len() {
            let p = poly[i];
            let q = poly[(i + 1) % poly.len()];
            s += p[0] * q[1] - q[0] * p[1];
        }
        0.5 * s
    };

    let mut poly_a = a.to_vec();
    if signed_area(&poly_a) < 0.0 {
        poly_a.reverse();
    }
    let mut clip = b.to_vec();
    if signed_area(&clip) < 0.0 {
        clip.reverse();
    }

    let mut output = poly_a;
    for i in 0..clip.len() {
        if output.is_empty() {
            return 0.0;
        }
        let cp1 = clip[i];
        let cp2 = clip[(i + 1) % clip.len()];
        let input = std::mem::take(&mut output);
        let Some(mut s) = input.last().copied() else {
            return 0.0;
        };
        for e in input {
            let e_in = edge_fn(cp1, cp2, e) >= -1e-15;
            let s_in = edge_fn(cp1, cp2, s) >= -1e-15;
            if e_in {
                if !s_in {
                    if let Some(inter) = line_intersect(s, e, cp1, cp2) {
                        output.push(inter);
                    }
                }
                output.push(e);
            } else if s_in {
                if let Some(inter) = line_intersect(s, e, cp1, cp2) {
                    output.push(inter);
                }
            }
            s = e;
        }
    }
    if output.len() < 3 {
        0.0
    } else {
        signed_area(&output).abs()
    }
}

fn line_intersect(p1: [f64; 2], p2: [f64; 2], q1: [f64; 2], q2: [f64; 2]) -> Option<[f64; 2]> {
    let r = [p2[0] - p1[0], p2[1] - p1[1]];
    let s = [q2[0] - q1[0], q2[1] - q1[1]];
    let denom = r[0] * s[1] - r[1] * s[0];
    if denom.abs() < 1e-18 {
        return None;
    }
    let qp = [q1[0] - p1[0], q1[1] - p1[1]];
    let t = (qp[0] * s[1] - qp[1] * s[0]) / denom;
    Some([p1[0] + t * r[0], p1[1] + t * r[1]])
}

/// Detect strictly overlapping UV triangles (shared edges/vertices are allowed).
///
/// Fails with `bake.overlapping_uv` listing the offending face IDs.
pub fn check_uv_overlaps(tris: &[UvTri<'_>], field_path: &str) -> Result<()> {
    // Sort indices by min_u for deterministic sweep-and-prune.
    let mut order: Vec<(f64, f64, f64, f64, usize)> = tris
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let min_u = t.uvs[0][0].min(t.uvs[1][0]).min(t.uvs[2][0]);
            let max_u = t.uvs[0][0].max(t.uvs[1][0]).max(t.uvs[2][0]);
            let min_v = t.uvs[0][1].min(t.uvs[1][1]).min(t.uvs[2][1]);
            let max_v = t.uvs[0][1].max(t.uvs[1][1]).max(t.uvs[2][1]);
            (min_u, max_u, min_v, max_v, i)
        })
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.4.cmp(&b.4)));

    let mut offending: BTreeSet<String> = BTreeSet::new();
    for i in 0..order.len() {
        let (_min_ui, max_ui, min_vi, max_vi, ti) = order[i];
        for &(min_uj, _max_uj, min_vj, max_vj, tj) in &order[i + 1..] {
            if min_uj > max_ui + 1e-12 {
                break;
            }
            if max_vj < min_vi - 1e-12 || min_vj > max_vi + 1e-12 {
                continue;
            }
            if tris[ti].face_id == tris[tj].face_id {
                // Triangles belonging to the same polygon face should not overlap unless folded.
                let area = triangle_overlap_area(tris[ti].uvs, tris[tj].uvs);
                if area > 1e-10 {
                    offending.insert(tris[ti].face_id.to_owned());
                }
                continue;
            }
            let area = triangle_overlap_area(tris[ti].uvs, tris[tj].uvs);
            if area > 1e-10 {
                offending.insert(tris[ti].face_id.to_owned());
                offending.insert(tris[tj].face_id.to_owned());
            }
        }
    }

    if !offending.is_empty() {
        let list: Vec<String> = offending.into_iter().take(32).collect();
        return Err(Error::new(
            Code::BakeOverlappingUv,
            field_path,
            format!(
                "target UV layer has overlapping triangles on faces: {}",
                list.join(", ")
            ),
        )
        .hint("re-pack or unwrap the target UV layer so islands do not overlap"));
    }
    Ok(())
}

/// Rasterize UV triangles into a `size × size` buffer of optional [`UvSample`] entries.
pub fn rasterize_uv_grid(tris: &[UvTri<'_>], size: u32) -> Vec<Option<UvSample>> {
    let s = size as usize;
    let mut grid = vec![None; s * s];
    let sf = size as f64;

    for (ti, tri) in tris.iter().enumerate() {
        let [a, b, c] = tri.uvs;
        let area = edge_fn(a, b, c);
        if area.abs() < 1e-18 {
            continue;
        }
        let inv_area = 1.0 / area;

        let min_u = a[0].min(b[0]).min(c[0]).clamp(0.0, 1.0);
        let max_u = a[0].max(b[0]).max(c[0]).clamp(0.0, 1.0);
        let min_v = a[1].min(b[1]).min(c[1]).clamp(0.0, 1.0);
        let max_v = a[1].max(b[1]).max(c[1]).clamp(0.0, 1.0);

        let x0 = libm::floor(min_u * sf).max(0.0) as usize;
        let x1 = (libm::ceil(max_u * sf) as usize).min(s);
        let y0 = libm::floor((1.0 - max_v) * sf).max(0.0) as usize;
        let y1 = (libm::ceil((1.0 - min_v) * sf) as usize).min(s);

        let eps = -1e-6;
        for y in y0..y1 {
            let v = 1.0 - (y as f64 + 0.5) / sf;
            for x in x0..x1 {
                let u = (x as f64 + 0.5) / sf;
                let p = [u, v];
                let bw = edge_fn(b, c, p) * inv_area;
                let bu = edge_fn(c, a, p) * inv_area;
                let bv = edge_fn(a, b, p) * inv_area;
                if bw >= eps && bu >= eps && bv >= eps {
                    let sum = bw + bu + bv;
                    let bary = [bw / sum, bu / sum, bv / sum];
                    grid[y * s + x] = Some(UvSample {
                        tri_index: ti,
                        bary,
                    });
                }
            }
        }
    }
    grid
}

/// Dilate valid texels outward by up to `margin` pixels using deterministic multi-pass
/// 8-neighbor averaging.
pub fn dilate_margin_rgba(size: u32, pixels: &mut [[f32; 4]], mask: &mut [bool], margin: u32) {
    if margin == 0 || size == 0 {
        return;
    }
    let s = size as usize;
    let mut next_pixels = pixels.to_vec();
    let mut next_mask = mask.to_vec();

    for _ in 0..margin {
        let mut any_filled = false;
        for y in 0..s {
            for x in 0..s {
                let idx = y * s + x;
                if mask[idx] {
                    continue;
                }
                let mut sum = [0.0_f64; 4];
                let mut count = 0u32;
                let y_lo = y.saturating_sub(1);
                let y_hi = (y + 1).min(s - 1);
                let x_lo = x.saturating_sub(1);
                let x_hi = (x + 1).min(s - 1);
                for ny in y_lo..=y_hi {
                    for nx in x_lo..=x_hi {
                        if nx == x && ny == y {
                            continue;
                        }
                        let nidx = ny * s + nx;
                        if mask[nidx] {
                            let p = pixels[nidx];
                            sum[0] += f64::from(p[0]);
                            sum[1] += f64::from(p[1]);
                            sum[2] += f64::from(p[2]);
                            sum[3] += f64::from(p[3]);
                            count += 1;
                        }
                    }
                }
                if count > 0 {
                    let inv = 1.0 / f64::from(count);
                    next_pixels[idx] = [
                        (sum[0] * inv) as f32,
                        (sum[1] * inv) as f32,
                        (sum[2] * inv) as f32,
                        (sum[3] * inv) as f32,
                    ];
                    next_mask[idx] = true;
                    any_filled = true;
                }
            }
        }
        pixels.copy_from_slice(&next_pixels);
        mask.copy_from_slice(&next_mask);
        if !any_filled {
            break;
        }
    }
}
