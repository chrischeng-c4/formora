//! 2D stroke editing (RDP simplify, Laplacian smooth), arc-length resampling, and interpolation.
//! See `docs/drawing.md`.
use formora_core::drawing::{Stroke, StrokePoint};

/// Euclidean distance between two 2D stroke points using `libm::hypot`.
pub fn point_distance(a: StrokePoint, b: StrokePoint) -> f64 {
    libm::hypot(b.x - a.x, b.y - a.y)
}

/// Perpendicular distance from point `p` to line segment `a..=b`.
fn perpendicular_distance(p: StrokePoint, a: StrokePoint, b: StrokePoint) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = libm::hypot(dx, dy);
    if len == 0.0 {
        return libm::hypot(p.x - a.x, p.y - a.y);
    }
    ((p.x - a.x) * dy - (p.y - a.y) * dx).abs() / len
}

/// Iterative Ramer-Douglas-Peucker polyline simplification (deterministic, stack-safe up to 100k+ points).
pub fn simplify_points(points: &[StrokePoint], tolerance: f64) -> Vec<StrokePoint> {
    let n = points.len();
    if n <= 2 {
        return points.to_vec();
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;

    let mut stack: Vec<(usize, usize)> = vec![(0, n - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = points[start];
        let b = points[end];
        let mut max_dist = -1.0;
        let mut max_idx = start;
        for (i, &p) in points.iter().enumerate().take(end).skip(start + 1) {
            let d = perpendicular_distance(p, a, b);
            if d > max_dist {
                max_dist = d;
                max_idx = i;
            }
        }
        if max_dist > tolerance {
            keep[max_idx] = true;
            stack.push((start, max_idx));
            stack.push((max_idx, end));
        }
    }

    points
        .iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}

/// Deterministic double-buffered Laplacian smoothing (`iterations` passes).
/// Open strokes keep their first and last points fixed; closed strokes wrap modulo length.
pub fn smooth_points(points: &[StrokePoint], closed: bool, iterations: u32) -> Vec<StrokePoint> {
    let n = points.len();
    if n < 3 || iterations == 0 {
        return points.to_vec();
    }
    let mut cur = points.to_vec();
    let mut next = cur.clone();

    for _ in 0..iterations {
        for i in 0..n {
            if !closed && (i == 0 || i == n - 1) {
                next[i] = cur[i];
                continue;
            }
            let prev = cur[(i + n - 1) % n];
            let mid = cur[i];
            let succ = cur[(i + 1) % n];
            next[i] = StrokePoint {
                x: 0.25 * prev.x + 0.5 * mid.x + 0.25 * succ.x,
                y: 0.25 * prev.y + 0.5 * mid.y + 0.25 * succ.y,
                pressure: (0.25 * prev.pressure + 0.5 * mid.pressure + 0.25 * succ.pressure)
                    .clamp(0.0, 1.0),
            };
        }
        std::mem::swap(&mut cur, &mut next);
    }
    cur
}

/// Resamples a polyline to exactly `target_count` points evenly spaced by cumulative arc length.
/// Exact start and end points are preserved. Zero-length polylines repeat the first point.
pub fn resample_by_arc_length(points: &[StrokePoint], target_count: usize) -> Vec<StrokePoint> {
    if target_count == 0 || points.is_empty() {
        return Vec::new();
    }
    if target_count == 1 || points.len() == 1 {
        return vec![points[0]; target_count];
    }
    if points.len() == target_count {
        return points.to_vec();
    }

    let mut cumulative = Vec::with_capacity(points.len());
    cumulative.push(0.0);
    let mut total = 0.0;
    for pair in points.windows(2) {
        total += point_distance(pair[0], pair[1]);
        cumulative.push(total);
    }

    if total == 0.0 {
        return vec![points[0]; target_count];
    }

    let mut out = Vec::with_capacity(target_count);
    out.push(points[0]);
    let mut seg = 0usize;
    let last_seg = points.len() - 2;
    let steps = (target_count - 1) as f64;

    for i in 1..(target_count - 1) {
        let target_dist = (i as f64 / steps) * total;
        while seg < last_seg && cumulative[seg + 1] < target_dist {
            seg += 1;
        }
        let d0 = cumulative[seg];
        let d1 = cumulative[seg + 1];
        let seg_len = d1 - d0;
        let t = if seg_len > 0.0 {
            ((target_dist - d0) / seg_len).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let a = points[seg];
        let b = points[seg + 1];
        out.push(StrokePoint {
            x: a.x + (b.x - a.x) * t,
            y: a.y + (b.y - a.y) * t,
            pressure: (a.pressure + (b.pressure - a.pressure) * t).clamp(0.0, 1.0),
        });
    }
    out.push(points[points.len() - 1]);
    out
}

/// Linearly interpolates two strokes at parameter `t` in `0.0..=1.0`.
/// When point counts differ, both strokes are resampled by arc length to `max(a.len, b.len)`.
pub fn interpolate_stroke(a: &Stroke, b: &Stroke, t: f64, id: String) -> Stroke {
    let target = a.points.len().max(b.points.len());
    let pa = if a.points.len() == target {
        std::borrow::Cow::Borrowed(a.points.as_slice())
    } else {
        std::borrow::Cow::Owned(resample_by_arc_length(&a.points, target))
    };
    let pb = if b.points.len() == target {
        std::borrow::Cow::Borrowed(b.points.as_slice())
    } else {
        std::borrow::Cow::Owned(resample_by_arc_length(&b.points, target))
    };

    let points: Vec<StrokePoint> = pa
        .iter()
        .zip(pb.iter())
        .map(|(p0, p1)| StrokePoint {
            x: p0.x + (p1.x - p0.x) * t,
            y: p0.y + (p1.y - p0.y) * t,
            pressure: (p0.pressure + (p1.pressure - p0.pressure) * t).clamp(0.0, 1.0),
        })
        .collect();

    let color =
        std::array::from_fn(|c| (a.color[c] + (b.color[c] - a.color[c]) * t).clamp(0.0, 1.0));
    let fill = match (a.fill, b.fill) {
        (Some(fa), Some(fb)) => Some(std::array::from_fn(|c| {
            (fa[c] + (fb[c] - fa[c]) * t).clamp(0.0, 1.0)
        })),
        (Some(fa), None) if t < 0.5 => Some(fa),
        (None, Some(fb)) if t >= 0.5 => Some(fb),
        _ => None,
    };

    Stroke {
        id,
        points,
        width: (a.width + (b.width - a.width) * t).max(0.0),
        color,
        fill,
        closed: if t < 0.5 { a.closed } else { b.closed },
    }
}

/// Computes total arc length of a stroke (including closing edge if `closed`).
pub fn stroke_length(stroke: &Stroke) -> f64 {
    let mut total = 0.0;
    for pair in stroke.points.windows(2) {
        total += point_distance(pair[0], pair[1]);
    }
    if stroke.closed && stroke.points.len() >= 2 {
        total += point_distance(stroke.points[stroke.points.len() - 1], stroke.points[0]);
    }
    total
}

/// Expands an optional `[min_x, min_y, max_x, max_y]` bounding box to include all points of `points`.
pub fn extend_bounds(bounds: &mut Option<[f64; 4]>, points: &[StrokePoint]) {
    for pt in points {
        match bounds {
            Some(b) => {
                b[0] = b[0].min(pt.x);
                b[1] = b[1].min(pt.y);
                b[2] = b[2].max(pt.x);
                b[3] = b[3].max(pt.y);
            }
            None => *bounds = Some([pt.x, pt.y, pt.x, pt.y]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f64, y: f64) -> StrokePoint {
        StrokePoint {
            x,
            y,
            pressure: 1.0,
        }
    }

    #[test]
    fn rdp_simplifies_1000_collinear_points_to_2() {
        let pts: Vec<StrokePoint> = (0..1000).map(|i| pt(i as f64, 42.0)).collect();
        let out = simplify_points(&pts, 0.5);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], pt(0.0, 42.0));
        assert_eq!(out[1], pt(999.0, 42.0));
    }

    #[test]
    fn rdp_preserves_corner_exceeding_tolerance() {
        let pts = vec![pt(0.0, 0.0), pt(50.0, 10.0), pt(100.0, 0.0)];
        let out = simplify_points(&pts, 0.5);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn smooth_keeps_open_endpoints() {
        let pts = vec![pt(0.0, 0.0), pt(50.0, 100.0), pt(100.0, 0.0)];
        let out = smooth_points(&pts, false, 1);
        assert_eq!(out[0], pt(0.0, 0.0));
        assert_eq!(out[2], pt(100.0, 0.0));
        assert!((out[1].y - 50.0).abs() <= 1e-12);
    }

    #[test]
    fn resample_preserves_endpoints_and_even_spacing() {
        let pts = vec![pt(0.0, 0.0), pt(100.0, 0.0)];
        let out = resample_by_arc_length(&pts, 5);
        assert_eq!(out.len(), 5);
        for (i, p) in out.iter().enumerate() {
            assert!((p.x - i as f64 * 25.0).abs() <= 1e-12);
            assert!((p.y - 0.0).abs() <= 1e-12);
        }
    }
}
