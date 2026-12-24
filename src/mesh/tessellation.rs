//! Polygon triangulation by ear clipping (Meisters, "Polygons have ears", 1975).
//!
//! Every decision uses the exact sign of an orientation determinant, calculated with
//! the expansion arithmetic of Shewchuk, "Adaptive Precision Floating-Point Arithmetic
//! and Fast Robust Geometric Predicates", 1997. There is no tolerance to tune, so the
//! result does not depend on the size or the position of the polygon.
//!
//! The corners are projected by leaving out one coordinate. This does not round, and a
//! planar polygon keeps its topology.
use super::DiagnosticCode;
use std::cmp::Ordering;

type Point = [f64; 2];

fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let sum = a + b;
    let virtual_b = sum - a;
    (sum, (a - (sum - virtual_b)) + (b - virtual_b))
}

/// The exact sign of a sum of products. Products below about 1e-290 can underflow.
fn sign_of_sum(products: impl IntoIterator<Item = (f64, f64)>) -> Ordering {
    // Components do not overlap and grow in magnitude, so the last one has the sign.
    let mut expansion: Vec<f64> = Vec::new();
    for (a, b) in products {
        let product = a * b;
        for term in [a.mul_add(b, -product), product] {
            let mut carry = term;
            let mut next = Vec::with_capacity(expansion.len() + 1);
            for part in &expansion {
                let (sum, error) = two_sum(carry, *part);
                if error != 0. {
                    next.push(error);
                }
                carry = sum;
            }
            if carry != 0. {
                next.push(carry);
            }
            expansion = next;
        }
    }
    sign(expansion.last().copied().unwrap_or(0.))
}

fn sign(value: f64) -> Ordering {
    value.partial_cmp(&0.).expect("finite coordinates")
}

/// Greater when a, b, c turn left, Equal when they are on one line.
fn turn(a: Point, b: Point, c: Point) -> Ordering {
    let left = (a[0] - c[0]) * (b[1] - c[1]);
    let right = (a[1] - c[1]) * (b[0] - c[0]);
    // Shewchuk's bound on the error of the rounded determinant: (3 + 16e)e, e = 2^-53.
    if (left - right).abs() > 3.330_669_073_875_471_6e-16 * (left.abs() + right.abs()) {
        return sign(left - right);
    }
    sign_of_sum([
        (a[0], b[1]),
        (-a[1], b[0]),
        (b[0], c[1]),
        (-b[1], c[0]),
        (c[0], a[1]),
        (-c[1], a[0]),
    ])
}

fn apart(a: &[Point], b: &[Point]) -> bool {
    (0..2).any(|i| {
        let range = |points: &[Point]| {
            points
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), p| {
                    (low.min(p[i]), high.max(p[i]))
                })
        };
        let ((a_low, a_high), (b_low, b_high)) = (range(a), range(b));
        a_high < b_low || b_high < a_low
    })
}

/// One side of the left-turning triangle has all the points outside or on it.
fn side_separates(triangle: [Point; 3], points: &[Point]) -> bool {
    (0..3).any(|i| {
        points
            .iter()
            .all(|p| turn(triangle[i], triangle[(i + 1) % 3], *p).is_le())
    })
}

/// The segment has a part inside the triangle. Touching the border does not count.
fn enters(triangle: [Point; 3], segment: [Point; 2]) -> bool {
    if apart(&triangle, &segment) || side_separates(triangle, &segment) {
        return false;
    }
    let turns = triangle.map(|p| turn(segment[0], segment[1], p));
    !(turns.iter().all(|t| t.is_le()) || turns.iter().all(|t| t.is_ge()))
}

fn overlap(a: [Point; 3], b: [Point; 3]) -> bool {
    !(apart(&a, &b) || side_separates(a, &b) || side_separates(b, &a))
}

/// `p` is on the line through a and c. Tells whether it is between them.
fn between(a: Point, c: Point, p: Point) -> bool {
    let axis = usize::from((a[0] - c[0]).abs() < (a[1] - c[1]).abs());
    a[axis].min(c[axis]) < p[axis] && p[axis] < a[axis].max(c[axis])
}

/// Remove repeated points and spikes, where the outline turns back on itself.
/// They enclose no area. Corners on a straight side stay.
fn remove_empty_corners(points: &[Point], ring: &mut Vec<usize>) {
    let mut index = 0;
    let mut checked = 0;
    while ring.len() >= 3 && checked < ring.len() {
        let count = ring.len();
        index %= count;
        let [a, b, c] = around(ring, index).map(|i| points[i]);
        let turns_back = || turn(a, b, c).is_eq() && !between(a, c, b);
        if a == b || b == c || turns_back() {
            ring.remove(index);
            // The neighbours have a new neighbour now, so check them again.
            index = (index + count - 1) % count;
            checked = 0;
        } else {
            index += 1;
            checked += 1;
        }
    }
}

fn around(ring: &[usize], index: usize) -> [usize; 3] {
    let count = ring.len();
    [
        ring[(index + count - 1) % count],
        ring[index],
        ring[(index + 1) % count],
    ]
}

fn is_ear(points: &[Point], ring: &[usize], index: usize) -> bool {
    let count = ring.len();
    let ear = around(ring, index).map(|i| points[i]);
    let [a, b, c] = ear;
    if !turn(a, b, c).is_gt() {
        return false;
    }
    // Positions after the two sides of the ear, back to its first corner.
    (index + 1..index + count - 1).all(|i| {
        let segment = [points[ring[i % count]], points[ring[(i + 1) % count]]];
        let cuts_diagonal =
            i > index + 1 && turn(a, c, segment[0]).is_eq() && between(a, c, segment[0]);
        !cuts_diagonal && !enters(ear, segment)
    })
}

/// Triangles of a ring without empty corners, or None when the outline crosses itself.
fn clip(points: &mut [Point], mut ring: Vec<usize>) -> Option<Vec<[usize; 3]>> {
    let area = sign_of_sum((0..ring.len()).flat_map(|i| {
        let (a, b) = (points[ring[i]], points[ring[(i + 1) % ring.len()]]);
        [(a[0], b[1]), (-a[1], b[0])]
    }));
    match area {
        Ordering::Equal => return None,
        // Mirror the plane, so that the rest only has to handle left turns.
        Ordering::Less => points.iter_mut().for_each(|p| p.swap(0, 1)),
        Ordering::Greater => {}
    }
    let mut triangles = Vec::with_capacity(ring.len() - 2);
    // Starting here makes a convex polygon a fan from its first corner.
    let mut start = 1;
    while ring.len() >= 3 {
        let count = ring.len();
        let ear = (start..start + count)
            .map(|i| i % count)
            .find(|i| is_ear(points, &ring, *i))?;
        triangles.push(around(&ring, ear));
        ring.remove(ear);
        remove_empty_corners(points, &mut ring);
        start = ear;
    }
    // The triangles add up to the winding number of the outline. If no two overlap,
    // that number is 0 or 1 everywhere: the outline does not cross itself and each
    // part of the surface is covered once.
    let shapes: Vec<_> = triangles.iter().map(|t| t.map(|i| points[i])).collect();
    let crossing = (0..shapes.len()).any(|i| (0..i).any(|j| overlap(shapes[i], shapes[j])));
    (!crossing).then_some(triangles)
}

fn normalized(points: &[[f64; 3]]) -> Vec<[f64; 3]> {
    let largest = points.iter().flatten().fold(0_f64, |m, n| m.max(n.abs()));
    let exponent = ((largest.to_bits() >> 52) as i64 - 1023).clamp(-1000, 1000);
    // A power of two changes only the exponent, so the coordinates stay exact.
    let scale = f64::from_bits(((1023 - exponent) as u64) << 52);
    points.iter().map(|p| p.map(|n| n * scale)).collect()
}

/// Area vector of the outline (Newell's method), relative to the first corner.
fn area_vector(points: &[[f64; 3]]) -> [f64; 3] {
    let from_first = |i: usize| -> [f64; 3] {
        std::array::from_fn(|k| points[i % points.len()][k] - points[0][k])
    };
    let mut sum = [0.; 3];
    for i in 0..points.len() {
        let (a, b) = (from_first(i), from_first(i + 1));
        for (k, total) in sum.iter_mut().enumerate() {
            let (u, v) = ((k + 1) % 3, (k + 2) % 3);
            *total += a[u] * b[v] - a[v] * b[u];
        }
    }
    sum
}

pub(super) struct Problem {
    pub code: DiagnosticCode,
    pub corners: Vec<usize>,
}

/// Corner indices of the triangles, in the winding of the polygon. The points must be finite.
pub(super) fn triangulate(points: &[[f64; 3]]) -> (Vec<[usize; 3]>, Option<Problem>) {
    let every_corner = |code| {
        let corners = (0..points.len()).collect();
        (Vec::new(), Some(Problem { code, corners }))
    };
    let points = normalized(points);
    let normal = area_vector(&points);
    let mut axes = [0, 1, 2];
    axes.sort_by(|a, b| normal[*b].abs().total_cmp(&normal[*a].abs()));
    // An outline that crosses itself can have a zero area vector although its corners
    // are not on one line. The other projections find that out.
    for axis in axes {
        let mut projected: Vec<Point> = points
            .iter()
            .map(|p| [p[(axis + 1) % 3], p[(axis + 2) % 3]])
            .collect();
        let mut ring: Vec<_> = (0..projected.len()).collect();
        remove_empty_corners(&projected, &mut ring);
        if ring.len() < 3 {
            continue;
        }
        let Some(triangles) = clip(&mut projected, ring) else {
            return every_corner(DiagnosticCode::SelfIntersectingPolygon);
        };
        let mut used = vec![false; points.len()];
        triangles.iter().flatten().for_each(|i| used[*i] = true);
        let unused: Vec<_> = (0..points.len()).filter(|i| !used[*i]).collect();
        let problem = (!unused.is_empty()).then_some(Problem {
            code: DiagnosticCode::CollapsedPolygonCorners,
            corners: unused,
        });
        return (triangles, problem);
    }
    every_corner(DiagnosticCode::DegeneratePolygon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_is_exact_where_the_rounded_determinant_is_not() {
        // One step of the last digit off the diagonal through (12, 12) and (24, 24).
        let step = f64::EPSILON / 2.;
        for i in 0..64 {
            for j in 0..64 {
                let p = [0.5 + i as f64 * step, 0.5 + j as f64 * step];
                assert_eq!(turn(p, [12., 12.], [24., 24.]), j.cmp(&i), "{i} {j}");
                assert_eq!(turn([12., 12.], p, [24., 24.]), i.cmp(&j), "{i} {j}");
            }
        }
    }
}
