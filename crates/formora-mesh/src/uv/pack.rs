//! Deterministic UV island shelf packing into `[0, 1]^2` with guaranteed post-scale margin.
use super::islands::UvIsland;
use super::math::tri_signed_area_2d;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::Mesh;
use formora_core::operation::Result;

#[derive(Debug, Clone)]
pub struct PackSummary {
    pub islands: usize,
    pub scale: f64,
    pub coverage: f64,
    pub min_distance: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct Placement {
    order_idx: usize,
    shelf_idx: usize,
    x: f64,
    y: f64,
    rotated: bool,
}

#[derive(Debug, Clone, Copy)]
struct BoxItem {
    island_idx: usize,
    w: f64,
    h: f64,
    rotated_base: bool,
}

fn shelf_place(
    items: &[BoxItem],
    scale: f64,
    margin: f64,
    allow_rotate: bool,
) -> Option<Vec<Placement>> {
    let mut shelves: Vec<(f64, f64, f64, usize)> = Vec::new(); // (y, used_w, height, count)
    let mut placements = Vec::with_capacity(items.len());
    let mut total_h = 0.0;

    for (order_idx, item) in items.iter().enumerate() {
        let mut best: Option<(usize, f64, f64, bool, f64)> = None; // (shelf, x, new_h_delta, rot, h_s)
        let orientations: &[(f64, f64, bool)] = if allow_rotate && item.w > item.h {
            &[(item.w, item.h, false), (item.h, item.w, true)]
        } else {
            &[(item.w, item.h, false)]
        };

        for &(ow, oh, rot) in orientations {
            let ws = ow * scale;
            let hs = oh * scale;
            if ws > 1.0 || hs > 1.0 {
                continue;
            }
            for (si, &(_, used_w, sh, count)) in shelves.iter().enumerate() {
                let x = if count == 0 { 0.0 } else { used_w + margin };
                if x + ws <= 1.0 {
                    let delta = (hs - sh).max(0.0);
                    if best.is_none_or(|(_, _, bdelta, _, _)| delta < bdelta) {
                        best = Some((si, x, delta, rot, hs));
                    }
                }
            }
        }

        if let Some((si, x, delta, rot, hs)) = best {
            let (sy, ref mut used_w, ref mut sh, ref mut count) = shelves[si];
            let ws = if rot { item.h * scale } else { item.w * scale };
            if total_h + delta > 1.0 {
                return None;
            }
            *used_w = x + ws;
            *sh = (*sh).max(hs);
            *count += 1;
            total_h += delta;
            placements.push(Placement {
                order_idx,
                shelf_idx: si,
                x,
                y: sy,
                rotated: rot ^ item.rotated_base,
            });
        } else {
            // Open a new shelf with the orientation giving minimum height that fits width <= 1.
            let mut chosen: Option<(f64, f64, bool)> = None;
            for &(ow, oh, rot) in orientations {
                let ws = ow * scale;
                let hs = oh * scale;
                if ws <= 1.0 && hs <= 1.0 && chosen.is_none_or(|(_, ch, _)| hs < ch) {
                    chosen = Some((ws, hs, rot));
                }
            }
            let (ws, hs, rot) = chosen?;
            let sy = if shelves.is_empty() {
                0.0
            } else {
                total_h + margin
            };
            if sy + hs > 1.0 {
                return None;
            }
            let shelf_idx = shelves.len();
            shelves.push((sy, ws, hs, 1));
            total_h = sy + hs;
            placements.push(Placement {
                order_idx,
                shelf_idx,
                x: 0.0,
                y: sy,
                rotated: rot ^ item.rotated_base,
            });
        }
    }

    // Recompute shelf Y positions tightly in case an earlier shelf grew in height.
    let mut y_cursor = 0.0;
    let mut shelf_y = vec![0.0; shelves.len()];
    for (si, &(_, _, sh, _)) in shelves.iter().enumerate() {
        if si > 0 {
            y_cursor += margin;
        }
        shelf_y[si] = y_cursor;
        y_cursor += sh;
    }
    if y_cursor > 1.0 {
        return None;
    }
    for p in &mut placements {
        p.y = shelf_y[p.shelf_idx];
    }
    Some(placements)
}

/// Computes minimum Euclidean distance between all pairs of island AABBs.
pub fn min_pairwise_aabb_distance(bounds: &[[f64; 4]]) -> Option<f64> {
    if bounds.len() < 2 {
        return None;
    }
    let mut best = f64::INFINITY;
    for i in 0..bounds.len() {
        let a = bounds[i];
        for b in &bounds[(i + 1)..] {
            let dx = (a[0] - b[2]).max(b[0] - a[2]).max(0.0);
            let dy = (a[1] - b[3]).max(b[1] - a[3]).max(0.0);
            best = best.min(libm::hypot(dx, dy));
        }
    }
    Some(best)
}

/// Computes total unsigned UV area across all triangulated faces.
pub fn total_uv_area(mesh: &Mesh, uvs: &[[f64; 2]]) -> f64 {
    let tri = crate::triangulate(mesh);
    let mut area = 0.0;
    for t in tri.triangles {
        area += tri_signed_area_2d(uvs[t[0].index()], uvs[t[1].index()], uvs[t[2].index()]).abs();
    }
    area
}

/// Packs `islands` in-place within `uvs` into `[0, 1]^2` with guaranteed post-scale distance >= `margin`.
pub fn pack_islands(
    mesh: &Mesh,
    islands: &[UvIsland],
    uvs: &mut [[f64; 2]],
    margin: f64,
    rotate: bool,
) -> Result<PackSummary> {
    if !margin.is_finite() || !(0.0..1.0).contains(&margin) {
        return Err(Error::new(
            Code::InputInvalid,
            "/margin",
            "margin must be finite and in [0, 1)",
        ));
    }
    if islands.is_empty() {
        return Ok(PackSummary {
            islands: 0,
            scale: 1.0,
            coverage: 0.0,
            min_distance: None,
        });
    }

    // Build sortable box items; when rotate is enabled, pre-orient landscape (w >= h).
    let mut items: Vec<BoxItem> = islands
        .iter()
        .enumerate()
        .map(|(island_idx, isl)| {
            let w = (isl.bounds[2] - isl.bounds[0]).max(0.0);
            let h = (isl.bounds[3] - isl.bounds[1]).max(0.0);
            if rotate && h > w {
                BoxItem {
                    island_idx,
                    w: h,
                    h: w,
                    rotated_base: true,
                }
            } else {
                BoxItem {
                    island_idx,
                    w,
                    h,
                    rotated_base: false,
                }
            }
        })
        .collect();

    // Sort deterministically: tallest first, then widest, then island index.
    items.sort_unstable_by(|a, b| {
        b.h.total_cmp(&a.h)
            .then_with(|| b.w.total_cmp(&a.w))
            .then_with(|| a.island_idx.cmp(&b.island_idx))
    });

    // Guard against floating-point overshoot by slightly widening margin during binary search.
    let search_margin = if margin > 0.0 {
        margin * (1.0 + 1e-12)
    } else {
        0.0
    };

    // Quick feasibility check for zero-size islands at the given margin.
    let zero_placed = shelf_place(&items, 0.0, search_margin, rotate).ok_or_else(|| {
        Error::new(
            Code::InputInvalid,
            "/margin",
            format!(
                "margin {margin} is too large to pack {} islands into [0, 1]^2",
                islands.len()
            ),
        )
        .hint("reduce --margin")
    })?;

    // Upper bound on scale from max dimension and total area.
    let max_dim = items
        .iter()
        .map(|it| it.w.max(it.h))
        .fold(0.0_f64, f64::max);
    let total_box_area: f64 = items.iter().map(|it| it.w * it.h).sum();
    let mut hi = if max_dim <= 1e-15 {
        1.0
    } else {
        let by_dim = 1.0 / max_dim;
        let by_area = if total_box_area > 1e-15 {
            1.0 / libm::sqrt(total_box_area)
        } else {
            by_dim
        };
        by_dim.min(by_area) * 1.0001
    };

    let mut lo = 0.0_f64;
    let mut best_scale = 0.0_f64;
    let mut best_placements = zero_placed;

    if let Some(placed) = shelf_place(&items, hi, search_margin, rotate) {
        best_scale = hi;
        best_placements = placed;
    } else {
        for _ in 0..70 {
            let mid = 0.5 * (lo + hi);
            if let Some(placed) = shelf_place(&items, mid, search_margin, rotate) {
                lo = mid;
                best_scale = mid;
                best_placements = placed;
            } else {
                hi = mid;
            }
        }
    }

    let placements = best_placements;
    if max_dim > 1e-15 && best_scale <= 1e-12 {
        return Err(Error::new(
            Code::InputInvalid,
            "/margin",
            format!(
                "margin {margin} leaves insufficient space to pack {} islands into [0, 1]^2",
                islands.len()
            ),
        )
        .hint("reduce --margin"));
    }

    let mut final_bounds = vec![[0.0; 4]; islands.len()];
    for p in placements {
        let item = items[p.order_idx];
        let isl = &islands[item.island_idx];
        let min_u = isl.bounds[0];
        let min_v = isl.bounds[1];
        let h_raw = (isl.bounds[3] - isl.bounds[1]).max(0.0);

        let mut b_min_u = f64::INFINITY;
        let mut b_min_v = f64::INFINITY;
        let mut b_max_u = f64::NEG_INFINITY;
        let mut b_max_v = f64::NEG_INFINITY;

        for &corner in &isl.corners {
            let old = uvs[corner.index()];
            let lx = old[0] - min_u;
            let ly = old[1] - min_v;
            let (rx, ry) = if p.rotated {
                // 90-degree CCW rotation: (x, y) -> (h - y, x), preserves orientation!
                (h_raw - ly, lx)
            } else {
                (lx, ly)
            };
            let nu = (p.x + rx * best_scale).clamp(0.0, 1.0);
            let nv = (p.y + ry * best_scale).clamp(0.0, 1.0);
            uvs[corner.index()] = [nu, nv];
            b_min_u = b_min_u.min(nu);
            b_min_v = b_min_v.min(nv);
            b_max_u = b_max_u.max(nu);
            b_max_v = b_max_v.max(nv);
        }
        final_bounds[item.island_idx] = [b_min_u, b_min_v, b_max_u, b_max_v];
    }

    let coverage = total_uv_area(mesh, uvs);
    let min_distance = min_pairwise_aabb_distance(&final_bounds);
    if min_distance.is_some_and(|d| d < margin - 1e-9) {
        return Err(Error::new(
            Code::InputInvalid,
            "/margin",
            format!(
                "margin {margin} cannot be satisfied for {} islands in [0, 1]^2",
                islands.len()
            ),
        )
        .hint("reduce --margin"));
    }
    Ok(PackSummary {
        islands: islands.len(),
        scale: best_scale,
        coverage,
        min_distance,
    })
}
