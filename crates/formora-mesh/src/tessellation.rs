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

/// The two segments cross at a point inside both of them.
fn cross_inside(a: [Point; 2], b: [Point; 2]) -> bool {
    let splits = |line: [Point; 2], ends: [Point; 2]| {
        let [first, second] = ends.map(|p| turn(line[0], line[1], p));
        first.is_ne() && second == first.reverse()
    };
    !apart(&a, &b) && splits(a, b) && splits(b, a)
}

/// `x` is inside the angle at `p` that goes counterclockwise from `u` to `v`.
/// `x` must not be in the direction of `u` or `v`.
fn in_angle(p: Point, u: Point, v: Point, x: Point) -> bool {
    let after_u = turn(p, u, x).is_gt();
    let before_v = turn(p, x, v).is_gt();
    match turn(p, u, v) {
        Ordering::Greater => after_u && before_v,
        Ordering::Less => after_u || before_v,
        Ordering::Equal => after_u,
    }
}

fn order(a: &Point, b: &Point) -> Ordering {
    a.partial_cmp(b).expect("finite coordinates")
}

/// The outline as a loop of places. A side that passes through another corner is split
/// there, so that two sides either are the same or meet only at their ends.
fn split_outline(points: &[Point], ring: &[usize]) -> (Vec<Point>, Vec<usize>) {
    let mut places: Vec<Point> = ring.iter().map(|i| points[*i]).collect();
    places.sort_by(order);
    places.dedup();
    let place = |i: usize| {
        places
            .binary_search_by(|p| order(p, &points[ring[i % ring.len()]]))
            .expect("every corner has a place")
    };
    let mut walk = Vec::new();
    for i in 0..ring.len() {
        let (from, to) = (place(i), place(i + 1));
        walk.push(from);
        // Places are sorted, so those inside a side are between its ends in the list.
        let inside = (from.min(to) + 1..from.max(to))
            .filter(|p| turn(places[from], places[to], places[*p]).is_eq());
        if from < to {
            walk.extend(inside);
        } else {
            walk.extend(inside.rev());
        }
    }
    (places, walk)
}

/// Whether the outline crosses itself, not only touches itself. Triangles that do not
/// overlap do not rule this out: where sides run along each other in opposite directions,
/// the outline can change over without covering anything twice.
fn crosses(points: &[Point], ring: &[usize]) -> bool {
    let side = |i: usize| [points[ring[i]], points[ring[(i + 1) % ring.len()]]];
    if (0..ring.len()).any(|i| (0..i).any(|j| cross_inside(side(i), side(j)))) {
        return true;
    }
    let (places, walk) = split_outline(points, ring);
    let count = walk.len();
    // The place that is `steps` after position `from` of the walk, in either direction.
    let at = |from: usize, steps: isize| {
        walk[(from as isize + steps).rem_euclid(count as isize) as usize]
    };
    let angle = |p: usize, u: usize, v: usize, x: usize| {
        in_angle(places[p], places[u], places[v], places[x])
    };
    let mut visits = vec![Vec::new(); places.len()];
    (0..count).for_each(|i| visits[walk[i]].push(i));
    visits.iter().any(|visits| {
        visits.iter().any(|&i| {
            let (p, back, next) = (walk[i], at(i, -1), at(i, 1));
            visits.iter().filter(|j| **j != i).any(|&j| {
                let other = [at(j, -1), at(j, 1)];
                if !other.contains(&back) && !other.contains(&next) {
                    return angle(p, back, next, other[0]) != angle(p, back, next, other[1]);
                }
                // The two visits share a path that starts here. They cross when the
                // other one is on the left at one end and on the right at the other.
                [1, -1].into_iter().any(|way| {
                    if at(j, way) != next || at(j, -way) == back {
                        return false;
                    }
                    let shared = |steps: isize| at(i, steps) == at(j, way * steps);
                    let Some(end) = (1..count as isize).find(|s| !shared(s + 1)) else {
                        return true;
                    };
                    let left_at_start = angle(p, next, back, at(j, -way));
                    let left_at_end = angle(
                        at(i, end),
                        at(i, end + 1),
                        at(i, end - 1),
                        at(j, way * (end + 1)),
                    );
                    left_at_start != left_at_end
                })
            })
        })
    })
}

/// The fan of a triangle or a convex quad, which most faces are. Four turns in one direction
/// add up to less than two full circles, so the outline goes around once and cannot cross itself.
fn small_convex(points: &[Point], ring: &[usize]) -> Option<Vec<[usize; 3]>> {
    let turn_at = |i: usize| {
        let [a, b, c] = around(ring, i).map(|i| points[i]);
        turn(a, b, c)
    };
    let first = turn_at(0);
    let convex = ring.len() <= 4 && first.is_ne() && (1..ring.len()).all(|i| turn_at(i) == first);
    convex.then(|| {
        ring[1..]
            .windows(2)
            .map(|side| [ring[0], side[0], side[1]])
            .collect()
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
    let outline = ring.clone();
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
    // that number is 0 or 1 everywhere and each part of the surface is covered once.
    let shapes: Vec<_> = triangles.iter().map(|t| t.map(|i| points[i])).collect();
    let covered_twice = (0..shapes.len()).any(|i| (0..i).any(|j| overlap(shapes[i], shapes[j])));
    (!covered_twice && !crosses(points, &outline)).then_some(triangles)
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

/// The outline in the plane where it is seen, and its corners without the empty ones.
/// None when nothing is left, because all corners are on one line or in one point.
fn outline(points: &[[f64; 3]]) -> Option<(Vec<Point>, Vec<usize>)> {
    let points = normalized(points);
    let normal = area_vector(&points);
    let mut axes = [0, 1, 2];
    axes.sort_by(|a, b| normal[*b].abs().total_cmp(&normal[*a].abs()));
    // An outline that crosses itself can have a zero area vector although its corners
    // are not on one line. The other projections find that out.
    axes.into_iter().find_map(|axis| {
        let projected: Vec<Point> = points
            .iter()
            .map(|p| [p[(axis + 1) % 3], p[(axis + 2) % 3]])
            .collect();
        let mut ring: Vec<_> = (0..projected.len()).collect();
        remove_empty_corners(&projected, &mut ring);
        (ring.len() >= 3).then_some((projected, ring))
    })
}

/// Whether [`triangulate`] would report a degenerate polygon.
pub(super) fn is_degenerate(points: &[[f64; 3]]) -> bool {
    outline(points).is_none()
}

/// Corner indices of the triangles, in the winding of the polygon. The points must be finite.
pub(super) fn triangulate(points: &[[f64; 3]]) -> (Vec<[usize; 3]>, Option<Problem>) {
    let every_corner = |code| {
        let corners = (0..points.len()).collect();
        (Vec::new(), Some(Problem { code, corners }))
    };
    let Some((mut projected, ring)) = outline(points) else {
        return every_corner(DiagnosticCode::DegeneratePolygon);
    };
    let fan = small_convex(&projected, &ring);
    let Some(triangles) = fan.or_else(|| clip(&mut projected, ring)) else {
        return every_corner(DiagnosticCode::SelfIntersectingPolygon);
    };
    let mut used = vec![false; points.len()];
    triangles.iter().flatten().for_each(|i| used[*i] = true);
    let unused: Vec<_> = (0..points.len()).filter(|i| !used[*i]).collect();
    let problem = (!unused.is_empty()).then_some(Problem {
        code: DiagnosticCode::CollapsedPolygonCorners,
        corners: unused,
    });
    (triangles, problem)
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

    /// Every quad with corners on a grid of 4 by 4 points, also those that cross themselves.
    #[test]
    fn the_fan_of_a_small_face_is_what_clipping_gives() {
        let mut convex = 0;
        for code in 0..16_usize.pow(4) {
            for count in [3, 4] {
                let mut points: Vec<Point> = (0..count)
                    .map(|k| code >> (4 * k))
                    .map(|n| [(n % 4) as f64, (n / 4 % 4) as f64])
                    .collect();
                let mut ring: Vec<_> = (0..count).collect();
                remove_empty_corners(&points, &mut ring);
                if ring.len() < 3 {
                    continue;
                }
                if let Some(fan) = small_convex(&points, &ring) {
                    convex += 1;
                    assert_eq!(clip(&mut points, ring), Some(fan), "{code} {count}");
                }
            }
        }
        assert!(convex > 10_000, "{convex}");
    }
}
