//! Polygon triangulation: area, winding, coverage, determinism and diagnostics.
use formora::mesh::{DiagnosticCode, MeshAsset, Polygon, Tessellate, Tessellation};
use std::collections::BTreeMap;

type P2 = [f64; 2];
type P3 = [f64; 3];

fn ring(points: &[P3]) -> MeshAsset {
    let n = points.len();
    let id = |i: usize| format!("v{i:04}");
    MeshAsset {
        vertices: points
            .iter()
            .enumerate()
            .map(|(i, p)| (id(i), *p))
            .collect(),
        edges: (0..n)
            .map(|i| (format!("e{i:04}"), [id(i), id((i + 1) % n)]))
            .collect(),
        polygons: BTreeMap::from([(
            "face".into(),
            Polygon {
                vertices: (0..n).map(id).collect(),
                ..Polygon::default()
            },
        )]),
        ..MeshAsset::default()
    }
}
fn flat(points: &[P2]) -> Vec<P3> {
    points.iter().map(|p| [p[0], p[1], 0.]).collect()
}
fn tessellate(points: &[P3]) -> Tessellation {
    let asset = ring(points);
    let before = asset.clone();
    let output = asset.tessellate().unwrap();
    assert_eq!(asset, before);
    assert_eq!(output, asset.tessellate().unwrap(), "result must be stable");
    output
}
fn area(points: &[P2]) -> f64 {
    (0..points.len())
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % points.len()]);
            // Relative to the first point, so that a far origin does not cancel digits.
            let o = points[0];
            (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
        })
        .sum::<f64>()
        / 2.
}
/// Even-odd test. None when the point is too close to an edge to be a fair sample.
fn inside(polygon: &[P2], p: P2) -> Option<bool> {
    let mut result = false;
    for i in 0..polygon.len() {
        let (a, b) = (polygon[i], polygon[(i + 1) % polygon.len()]);
        let d = [b[0] - a[0], b[1] - a[1]];
        let length = d[0].hypot(d[1]);
        if length > 0. {
            let t = ((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / (length * length);
            let t = t.clamp(0., 1.);
            if (a[0] + t * d[0] - p[0]).hypot(a[1] + t * d[1] - p[1]) < 1e-9 {
                return None;
            }
        }
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < a[0] + (p[1] - a[1]) / d[1] * d[0] {
            result = !result;
        }
    }
    Some(result)
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> f64 {
        // SplitMix64 (Steele, Lea and Flood, 2014).
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1_u64 << 53) as f64
    }
    fn below(&mut self, n: usize) -> usize {
        ((self.next() * n as f64) as usize).min(n - 1)
    }
}

/// Check the triangles of `points` against its 2D source shape.
fn check(shape: &[P2], points: &[P3], random: &mut Random, label: &str) {
    let output = tessellate(points);
    assert!(
        output.diagnostics.is_empty(),
        "{label}: {:?}",
        output.diagnostics
    );
    assert_eq!(output.triangles.len(), shape.len() - 2, "{label}");
    check_cover(shape, &output, random, label);
}
fn check_cover(shape: &[P2], output: &Tessellation, random: &mut Random, label: &str) {
    let total = area(shape);
    let triangles: Vec<[P2; 3]> = output
        .triangles
        .iter()
        .map(|t| t.corners.map(|i| shape[i]))
        .collect();
    let mut sum = 0.;
    for t in &triangles {
        let a = area(t);
        assert!(
            a * total.signum() > -1e-12 * total.abs(),
            "{label}: turned over {t:?}"
        );
        sum += a;
    }
    assert!(
        (sum - total).abs() <= 1e-9 * total.abs(),
        "{label}: area {sum} != {total}"
    );
    let low = |i: usize| shape.iter().map(|p| p[i]).fold(f64::INFINITY, f64::min);
    let high = |i: usize| shape.iter().map(|p| p[i]).fold(f64::NEG_INFINITY, f64::max);
    for _ in 0..60 {
        let p = [0, 1].map(|i| low(i) + random.next() * (high(i) - low(i)));
        let near_diagonal = triangles.iter().any(|t| inside(t, p).is_none());
        let (Some(expected), false) = (inside(shape, p), near_diagonal) else {
            continue;
        };
        let count = triangles
            .iter()
            .filter(|t| inside(t.as_slice(), p) == Some(true))
            .count();
        assert_eq!(count, usize::from(expected), "{label}: coverage at {p:?}");
    }
}

/// Place a flat shape in a plane, optionally with small deviations from it.
fn place(shape: &[P2], frame: usize, noise: f64, random: &mut Random) -> Vec<P3> {
    let (u, v, n, o): (P3, P3, P3, P3) = match frame {
        0 => ([1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [0.; 3]),
        1 => ([0., 1., 0.], [0., 0., 1.], [1., 0., 0.], [7., -3., 2.]),
        2 => ([0., 0., 1.], [1., 0., 0.], [0., 1., 0.], [1e4, 1e4, -1e4]),
        _ => (
            [0.6, 0.8, 0.],
            [-0.64, 0.48, 0.6],
            [0.48, -0.36, 0.8],
            [0.1, 0.2, 0.3],
        ),
    };
    shape
        .iter()
        .map(|p| {
            let h = (random.next() - 0.5) * noise;
            std::array::from_fn(|i| o[i] + p[0] * u[i] + p[1] * v[i] + h * n[i])
        })
        .collect()
}

fn star(n: usize, random: &mut Random) -> Vec<P2> {
    (0..n)
        .map(|i| {
            let angle = (i as f64 + 0.8 * random.next()) / n as f64 * std::f64::consts::TAU;
            let radius = 0.2 + random.next();
            [radius * angle.cos(), radius * angle.sin()]
        })
        .collect()
}

fn side(a: P2, b: P2, c: P2) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}
/// Random points joined to a loop. Reversing the part between two crossing edges
/// always shortens the loop, so this ends with a simple polygon.
fn untangled(n: usize, random: &mut Random) -> Vec<P2> {
    let mut p: Vec<P2> = (0..n).map(|_| [random.next(), random.next()]).collect();
    'again: loop {
        for i in 0..n {
            for j in i + 2..n {
                if i == 0 && j == n - 1 {
                    continue;
                }
                let (a, b, c, d) = (p[i], p[i + 1], p[j], p[(j + 1) % n]);
                if side(a, b, c) * side(a, b, d) < 0. && side(c, d, a) * side(c, d, b) < 0. {
                    p[i + 1..=j].reverse();
                    continue 'again;
                }
            }
        }
        return p;
    }
}

#[test]
fn random_simple_polygons_are_covered_once_with_the_same_winding() {
    let mut random = Random(42);
    for round in 0..400 {
        let n = 3 + random.below(40);
        let mut shape = if round % 2 == 0 {
            star(n, &mut random)
        } else {
            untangled(n, &mut random)
        };
        if round % 3 == 0 {
            shape.reverse();
        }
        for frame in 0..4 {
            let points = place(&shape, frame, 0., &mut random);
            check(
                &shape,
                &points,
                &mut random,
                &format!("round {round} frame {frame}"),
            );
        }
    }
}

#[test]
fn nearly_planar_polygons_keep_every_corner() {
    let mut random = Random(7);
    for round in 0..100 {
        let n = 4 + random.below(20);
        let shape = star(n, &mut random);
        for frame in 0..3 {
            let points = place(&shape, frame, 1e-3, &mut random);
            check(
                &shape,
                &points,
                &mut random,
                &format!("round {round} frame {frame}"),
            );
        }
    }
}

const U: [P2; 8] = [
    [0., 0.],
    [3., 0.],
    [3., 3.],
    [2., 3.],
    [2., 1.],
    [1., 1.],
    [1., 3.],
    [0., 3.],
];

#[test]
fn scale_and_distance_from_the_origin_do_not_change_the_result() {
    let mut random = Random(1);
    let reference = tessellate(&flat(&U));
    for scale in [1e-150, 1e-9, 1., 1e6, 1e150, 5e307] {
        let points: Vec<P3> = U.iter().map(|p| [p[0] * scale, p[1] * scale, 0.]).collect();
        assert_eq!(tessellate(&points), reference, "scale {scale}");
    }
    let far: Vec<P3> = U.iter().map(|p| [p[0] + 1e9, p[1] - 1e9, 1e9]).collect();
    assert_eq!(tessellate(&far), reference);
    check_cover(&U, &reference, &mut random, "U");
}

#[test]
fn a_convex_polygon_becomes_a_fan_from_its_first_corner() {
    let quad = tessellate(&flat(&[[0., 0.], [1., 0.], [1., 1.], [0., 1.]]));
    let corners: Vec<_> = quad.triangles.iter().map(|t| t.corners).collect();
    assert_eq!(corners, [[0, 1, 2], [0, 2, 3]]);
    assert!(quad.triangles.iter().all(|t| t.polygon == "face"));
}

/// Leaving out a corner on a straight side would open a crack to the neighbour face.
#[test]
fn corners_on_a_straight_side_stay_in_the_triangles() {
    let mut random = Random(5);
    for steps in 1..5 {
        let shape: Vec<P2> = (0..U.len())
            .flat_map(|i| {
                let (a, b) = (U[i], U[(i + 1) % U.len()]);
                (0..steps).map(move |s| {
                    let t = s as f64 / steps as f64;
                    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
                })
            })
            .collect();
        for frame in 0..3 {
            let points = place(&shape, frame, 0., &mut random);
            check(
                &shape,
                &points,
                &mut random,
                &format!("steps {steps} frame {frame}"),
            );
        }
    }
}

fn collapsed(output: &Tessellation) -> &[usize] {
    let [diagnostic] = output.diagnostics.as_slice() else {
        panic!("{:?}", output.diagnostics)
    };
    assert_eq!(diagnostic.code, DiagnosticCode::CollapsedPolygonCorners);
    assert_eq!(diagnostic.polygon, "face");
    &diagnostic.corners
}

#[test]
fn repeated_points_and_zero_width_spikes_are_left_out_and_reported() {
    let mut random = Random(3);
    let repeated = [[0., 0.], [0., 0.], [2., 0.], [2., 2.], [2., 2.], [0., 2.]];
    let output = tessellate(&flat(&repeated));
    assert_eq!(output.triangles.len(), 2);
    assert_eq!(collapsed(&output).len(), 2);
    check_cover(&repeated, &output, &mut random, "repeated");

    let spike = [[0., 0.], [2., 0.], [5., 0.], [2., 0.], [2., 2.], [0., 2.]];
    let output = tessellate(&flat(&spike));
    assert_eq!(output.triangles.len(), 2);
    assert!(collapsed(&output).contains(&2));
    check_cover(&spike, &output, &mut random, "spike");
}

#[test]
fn a_hole_joined_by_a_bridge_stays_open() {
    let mut random = Random(11);
    let shape = [
        [0., 0.],
        [4., 0.],
        [4., 4.],
        [0., 4.],
        [0., 0.],
        [1., 1.],
        [1., 3.],
        [3., 3.],
        [3., 1.],
        [1., 1.],
    ];
    for frame in 0..4 {
        let points = place(&shape, frame, 0., &mut random);
        let output = tessellate(&points);
        assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
        assert_eq!(output.triangles.len(), 8);
        check_cover(&shape, &output, &mut random, "bridge");
    }
}

#[test]
fn polygons_without_area_give_no_triangles_and_a_diagnostic() {
    for points in [
        vec![[0.; 3]; 8],
        vec![[0.; 3], [1., 0., 0.], [2., 0., 0.]],
        vec![[0.; 3], [1., 1., 1.], [2., 2., 2.], [3., 3., 3.]],
        vec![[5., 5., 5.]; 3],
    ] {
        let output = tessellate(&points);
        assert!(output.triangles.is_empty(), "{points:?}");
        assert_eq!(output.diagnostics.len(), 1);
        assert_eq!(
            output.diagnostics[0].code,
            DiagnosticCode::DegeneratePolygon
        );
        assert_eq!(
            output.diagnostics[0].corners,
            (0..points.len()).collect::<Vec<_>>()
        );
    }
}

#[test]
fn crossing_polygons_give_a_diagnostic_and_no_partial_triangles() {
    let pentagram: Vec<P2> = (0..5)
        .map(|i| {
            let a = (i * 2) as f64 / 5. * std::f64::consts::TAU;
            [a.cos(), a.sin()]
        })
        .collect();
    let twice: Vec<P2> = [[0., 0.], [1., 0.], [0., 1.]].repeat(2);
    // The arms of this ring overlap, but every turn looks like that of a simple polygon.
    let overlapping = vec![
        [0., 0.],
        [6., 0.],
        [6., 4.],
        [2., 4.],
        [2., -2.],
        [3., -2.],
        [3., 3.],
        [5., 3.],
        [5., 1.],
        [0., 1.],
    ];
    for shape in [
        vec![[0., 0.], [2., 2.], [0., 2.], [2., 0.]],
        vec![[0., 0.], [3., 3.], [0., 3.], [2., 0.], [3., 0.]],
        // Two loops with opposite turns that meet in one repeated point.
        vec![
            [0., 0.],
            [1., -1.],
            [2., 0.],
            [1., 1.],
            [0., 0.],
            [-1., -1.],
            [-2., 0.],
            [-1., 1.],
        ],
        pentagram,
        twice,
        overlapping,
    ] {
        let output = tessellate(&flat(&shape));
        assert!(output.triangles.is_empty(), "{shape:?}");
        assert_eq!(output.diagnostics.len(), 1);
        assert_eq!(
            output.diagnostics[0].code,
            DiagnosticCode::SelfIntersectingPolygon,
            "{shape:?}"
        );
    }
}

#[test]
fn one_bad_polygon_does_not_hide_the_others() {
    let mut asset = ring(&flat(&[[0., 0.], [2., 2.], [0., 2.], [2., 0.]]));
    asset
        .edges
        .insert("d0".into(), ["v0001".into(), "v0003".into()]);
    asset.polygons.insert(
        "good".into(),
        Polygon {
            vertices: ["v0001", "v0002", "v0003"].map(str::to_owned).to_vec(),
            ..Polygon::default()
        },
    );
    let output = asset.tessellate().unwrap();
    assert_eq!(output.triangles.len(), 1);
    assert_eq!(output.triangles[0].polygon, "good");
    assert_eq!(output.diagnostics[0].polygon, "face");
    assert_eq!(
        serde_json::to_value(&output.diagnostics[0]).unwrap(),
        serde_json::json!({"polygon":"face","code":"self_intersecting_polygon","corners":[0,1,2,3]})
    );
}

/// The winding number of these outlines is 0 or 1 everywhere, so their triangles do not
/// overlap. They cross where two sides run along each other.
#[test]
fn crossings_hidden_by_overlapping_sides_are_reported() {
    let shapes: [[P2; 7]; 2] = [
        [
            [4., 1.],
            [3., 3.],
            [1., 5.],
            [3., 4.],
            [2., 2.],
            [2., 4.],
            [5., 1.],
        ],
        [
            [5., 2.],
            [3., 1.],
            [0., 4.],
            [2., 0.],
            [3., 4.],
            [2., 2.],
            [4., 0.],
        ],
    ];
    for shape in shapes {
        for mut shape in [shape.to_vec(), shape.iter().rev().copied().collect()] {
            for first in 0..shape.len() {
                let output = tessellate(&flat(&shape));
                assert!(output.triangles.is_empty(), "{first}: {shape:?}");
                assert_eq!(
                    output.diagnostics[0].code,
                    DiagnosticCode::SelfIntersectingPolygon,
                    "{first}: {shape:?}"
                );
                shape.rotate_left(1);
            }
        }
    }
}

/// The two sides of a bridge need not have their corners at the same places.
#[test]
fn a_bridge_with_corners_on_one_side_only_stays_open() {
    let mut random = Random(13);
    let shape = [
        [0., 0.],
        [4., 0.],
        [4., 4.],
        [0., 4.],
        [0., 0.],
        [0.25, 0.25],
        [0.75, 0.75],
        [1., 1.],
        [1., 3.],
        [3., 3.],
        [3., 1.],
        [1., 1.],
        [0.5, 0.5],
    ];
    let output = tessellate(&flat(&shape));
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    check_cover(&shape, &output, &mut random, "uneven bridge");
}

#[test]
fn a_polygon_has_at_most_1024_corners() {
    let circle = |n: usize| -> Vec<P3> {
        (0..n)
            .map(|i| {
                let a = i as f64 / n as f64 * std::f64::consts::TAU;
                [a.cos(), a.sin(), 0.]
            })
            .collect()
    };
    let output = ring(&circle(1024)).tessellate().unwrap();
    assert_eq!(output.triangles.len(), 1022);
    let error = ring(&circle(1025)).validate().unwrap_err().0;
    for part in ["polygon face", "1024"] {
        assert!(error.contains(part), "{error}");
    }
}
