//! Deterministic 1D and 2D blend-space evaluation with Bowyer-Watson Delaunay triangulation.
//! See `docs/anim-blending.md#blend-spaces-1d-and-2d`.
use formora_core::anim_graph::{BlendSpaceSample1D, BlendSpaceSample2D};
use formora_core::error::{Code, Error};

const DEGEN_EPS: f64 = 1e-12;

/// Evaluates a 1D blend space at `value`, clamping to `[min, max]`.
/// Returns `(original_sample_index, weight)` pairs with weights summing to `1.0`.
/// Rejects empty or overlapping samples with `anim.blend_space_degenerate`.
pub fn evaluate_1d(samples: &[BlendSpaceSample1D], value: f64) -> Result<Vec<(usize, f64)>, Error> {
    if samples.is_empty() {
        return Err(Error::new(
            Code::AnimBlendSpaceDegenerate,
            "/samples",
            "1D blend space must contain at least one sample",
        ));
    }
    if !value.is_finite() {
        return Err(Error::new(
            Code::AnimValueNotFinite,
            "/parameter",
            "1D blend space parameter value must be finite",
        ));
    }
    let mut order: Vec<(usize, f64)> = samples
        .iter()
        .enumerate()
        .map(|(i, s)| (i, s.position))
        .collect();
    for &(_, p) in &order {
        if !p.is_finite() {
            return Err(Error::new(
                Code::AnimValueNotFinite,
                "/samples",
                "1D blend space sample position must be finite",
            ));
        }
    }
    order.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    for w in order.windows(2) {
        if libm::fabs(w[1].1 - w[0].1) <= DEGEN_EPS {
            return Err(Error::new(
                Code::AnimBlendSpaceDegenerate,
                "/samples",
                format!(
                    "1D blend space has overlapping samples at position {}",
                    w[0].1
                ),
            ));
        }
    }

    if order.len() == 1 || value <= order[0].1 {
        return Ok(vec![(order[0].0, 1.0)]);
    }
    let last = order[order.len() - 1];
    if value >= last.1 {
        return Ok(vec![(last.0, 1.0)]);
    }

    for w in order.windows(2) {
        let (i0, x0) = w[0];
        let (i1, x1) = w[1];
        if value >= x0 && value <= x1 {
            let t = (value - x0) / (x1 - x0);
            let w0 = 1.0 - t;
            let w1 = t;
            let mut out = Vec::new();
            if w0 > 0.0 {
                out.push((i0, w0));
            }
            if w1 > 0.0 {
                out.push((i1, w1));
            }
            return Ok(out);
        }
    }

    Ok(vec![(last.0, 1.0)])
}

/// Validates a 1D blend space without evaluating a specific query.
pub fn validate_1d(samples: &[BlendSpaceSample1D]) -> Result<(), Error> {
    let _ = evaluate_1d(samples, 0.0)?;
    Ok(())
}

/// Validates a 2D blend space (checks >= 3 samples, no overlaps, not all collinear).
pub fn validate_2d(samples: &[BlendSpaceSample2D]) -> Result<Vec<[usize; 3]>, Error> {
    if samples.len() < 3 {
        return Err(Error::new(
            Code::AnimBlendSpaceDegenerate,
            "/samples",
            "2D blend space requires at least 3 non-collinear samples",
        ));
    }
    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(samples.len());
    for s in samples {
        if !s.position[0].is_finite() || !s.position[1].is_finite() {
            return Err(Error::new(
                Code::AnimValueNotFinite,
                "/samples",
                "2D blend space sample positions must be finite",
            ));
        }
        pts.push(s.position);
    }
    for i in 0..pts.len() {
        for j in (i + 1)..pts.len() {
            let dx = pts[j][0] - pts[i][0];
            let dy = pts[j][1] - pts[i][1];
            if dx * dx + dy * dy <= DEGEN_EPS * DEGEN_EPS {
                return Err(Error::new(
                    Code::AnimBlendSpaceDegenerate,
                    "/samples",
                    format!(
                        "2D blend space has overlapping samples at [{}, {}]",
                        pts[i][0], pts[i][1]
                    ),
                ));
            }
        }
    }
    // Check non-collinearity.
    let p0 = pts[0];
    let mut max_area2 = 0.0_f64;
    for i in 1..pts.len() {
        for j in (i + 1)..pts.len() {
            let area2 = libm::fabs(orient2d(p0, pts[i], pts[j]));
            if area2 > max_area2 {
                max_area2 = area2;
            }
        }
    }
    if max_area2 <= DEGEN_EPS {
        return Err(Error::new(
            Code::AnimBlendSpaceDegenerate,
            "/samples",
            "2D blend space samples are all collinear",
        ));
    }

    Ok(triangulate_delaunay(&pts))
}

/// Evaluates a 2D blend space at `query` using Delaunay barycentric weights, clamping outside the
/// convex hull to the nearest boundary edge or vertex.
pub fn evaluate_2d(
    samples: &[BlendSpaceSample2D],
    query: [f64; 2],
) -> Result<Vec<(usize, f64)>, Error> {
    if !query[0].is_finite() || !query[1].is_finite() {
        return Err(Error::new(
            Code::AnimValueNotFinite,
            "/parameter",
            "2D blend space parameter value must be finite",
        ));
    }
    let tris = validate_2d(samples)?;
    let pts: Vec<[f64; 2]> = samples.iter().map(|s| s.position).collect();

    // Exact vertex hit check.
    for (i, p) in pts.iter().enumerate() {
        let dx = query[0] - p[0];
        let dy = query[1] - p[1];
        if dx * dx + dy * dy <= DEGEN_EPS * DEGEN_EPS {
            return Ok(vec![(i, 1.0)]);
        }
    }

    // Check triangles in deterministic order.
    for tri in &tris {
        let a = pts[tri[0]];
        let b = pts[tri[1]];
        let c = pts[tri[2]];
        if let Some(bary) = barycentric(query, a, b, c) {
            if bary[0] >= -1e-12 && bary[1] >= -1e-12 && bary[2] >= -1e-12 {
                let mut w = [bary[0].max(0.0), bary[1].max(0.0), bary[2].max(0.0)];
                let sum = w[0] + w[1] + w[2];
                if sum > 0.0 {
                    w[0] /= sum;
                    w[1] /= sum;
                    w[2] /= sum;
                }
                let mut out = Vec::new();
                for k in 0..3 {
                    if w[k] > 0.0 {
                        out.push((tri[k], w[k]));
                    }
                }
                return Ok(out);
            }
        }
    }

    // Outside convex hull: clamp to nearest boundary edge.
    let mut edge_counts: std::collections::BTreeMap<(usize, usize), usize> =
        std::collections::BTreeMap::new();
    for tri in &tris {
        for &(u, v) in &[(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
            let key = if u < v { (u, v) } else { (v, u) };
            *edge_counts.entry(key).or_insert(0) += 1;
        }
    }

    let mut best_dist2 = f64::INFINITY;
    let mut best: Vec<(usize, f64)> = vec![(0, 1.0)];
    for ((i, j), count) in edge_counts {
        if count != 1 {
            continue;
        }
        let a = pts[i];
        let b = pts[j];
        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        let len2 = abx * abx + aby * aby;
        if len2 <= DEGEN_EPS * DEGEN_EPS {
            continue;
        }
        let t = (((query[0] - a[0]) * abx + (query[1] - a[1]) * aby) / len2).clamp(0.0, 1.0);
        let px = a[0] + abx * t;
        let py = a[1] + aby * t;
        let d2 = (query[0] - px) * (query[0] - px) + (query[1] - py) * (query[1] - py);
        if d2 < best_dist2 {
            best_dist2 = d2;
            let w0 = 1.0 - t;
            let w1 = t;
            best.clear();
            if w0 > 0.0 {
                best.push((i, w0));
            }
            if w1 > 0.0 {
                best.push((j, w1));
            }
        }
    }

    Ok(best)
}

fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn barycentric(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> Option<[f64; 3]> {
    let denom = orient2d(a, b, c);
    if libm::fabs(denom) <= DEGEN_EPS {
        return None;
    }
    let u = orient2d(p, b, c) / denom;
    let v = orient2d(a, p, c) / denom;
    let w = 1.0 - u - v;
    Some([u, v, w])
}

fn in_circumcircle(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let (a, b, c) = if orient2d(a, b, c) >= 0.0 {
        (a, b, c)
    } else {
        (a, c, b)
    };
    let ax = a[0] - p[0];
    let ay = a[1] - p[1];
    let bx = b[0] - p[0];
    let by = b[1] - p[1];
    let cx = c[0] - p[0];
    let cy = c[1] - p[1];
    let det = (ax * ax + ay * ay) * (bx * cy - cx * by) - (bx * bx + by * by) * (ax * cy - cx * ay)
        + (cx * cx + cy * cy) * (ax * by - bx * ay);
    det > 1e-12
}

/// Deterministic Bowyer-Watson Delaunay triangulation.
fn triangulate_delaunay(points: &[[f64; 2]]) -> Vec<[usize; 3]> {
    let n = points.len();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in points {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    let dx = (max_x - min_x).max(1.0);
    let dy = (max_y - min_y).max(1.0);
    let dmax = dx.max(dy);
    let mid_x = (min_x + max_x) * 0.5;
    let mid_y = (min_y + max_y) * 0.5;

    // Super-triangle vertices appended after real points.
    let mut all = points.to_vec();
    all.push([mid_x - 20.0 * dmax, mid_y - dmax]);
    all.push([mid_x, mid_y + 20.0 * dmax]);
    all.push([mid_x + 20.0 * dmax, mid_y - dmax]);

    let mut tris: Vec<[usize; 3]> = vec![[n, n + 1, n + 2]];

    // Sort insertion order deterministically by (x, y, index).
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&i, &j| {
        points[i][0]
            .total_cmp(&points[j][0])
            .then_with(|| points[i][1].total_cmp(&points[j][1]))
            .then_with(|| i.cmp(&j))
    });

    for idx in order {
        let p = all[idx];
        let mut bad = Vec::new();
        let mut keep = Vec::new();
        for t in tris {
            if in_circumcircle(p, all[t[0]], all[t[1]], all[t[2]]) {
                bad.push(t);
            } else {
                keep.push(t);
            }
        }
        let mut edge_counts: std::collections::BTreeMap<(usize, usize), usize> =
            std::collections::BTreeMap::new();
        for t in &bad {
            for &(u, v) in &[(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                let key = if u < v { (u, v) } else { (v, u) };
                *edge_counts.entry(key).or_insert(0) += 1;
            }
        }
        tris = keep;
        for ((u, v), count) in edge_counts {
            if count == 1 {
                let mut tri = [u, v, idx];
                if orient2d(all[tri[0]], all[tri[1]], all[tri[2]]) < 0.0 {
                    tri.swap(1, 2);
                }
                tris.push(tri);
            }
        }
    }

    tris.retain(|t| t[0] < n && t[1] < n && t[2] < n);
    // Discard degenerate collinear triangles.
    tris.retain(|t| libm::fabs(orient2d(points[t[0]], points[t[1]], points[t[2]])) > DEGEN_EPS);
    tris.sort();
    tris
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s1(action: &str, position: f64) -> BlendSpaceSample1D {
        BlendSpaceSample1D {
            action: action.into(),
            position,
            speed: None,
            period: None,
        }
    }

    fn s2(action: &str, x: f64, y: f64) -> BlendSpaceSample2D {
        BlendSpaceSample2D {
            action: action.into(),
            position: [x, y],
            speed: None,
            period: None,
        }
    }

    #[test]
    fn blend_space_1d_midpoint_and_clamp() {
        let samples = vec![s1("walk", 1.4), s1("run", 4.0)];
        let mid = evaluate_1d(&samples, 2.7).unwrap();
        assert_eq!(mid.len(), 2);
        assert!((mid[0].1 - 0.5).abs() <= 1e-12);
        assert!((mid[1].1 - 0.5).abs() <= 1e-12);
        assert_eq!(evaluate_1d(&samples, 0.0).unwrap(), vec![(0, 1.0)]);
        assert_eq!(evaluate_1d(&samples, 10.0).unwrap(), vec![(1, 1.0)]);
    }

    #[test]
    fn blend_space_2d_barycentric_and_degenerate() {
        let samples = vec![
            s2("a", 0.0, 0.0),
            s2("b", 1.0, 0.0),
            s2("c", 0.0, 1.0),
            s2("d", 1.0, 1.0),
        ];
        let w = evaluate_2d(&samples, [0.25, 0.25]).unwrap();
        let sum: f64 = w.iter().map(|(_, x)| x).sum();
        assert!((sum - 1.0).abs() <= 1e-9);

        let collinear = vec![s2("a", 0.0, 0.0), s2("b", 1.0, 1.0), s2("c", 2.0, 2.0)];
        assert_eq!(
            evaluate_2d(&collinear, [0.5, 0.5]).unwrap_err().code,
            Code::AnimBlendSpaceDegenerate
        );
    }
}
