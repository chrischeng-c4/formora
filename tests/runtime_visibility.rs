use formora::runtime::visibility::Clusters;
use glam::{Mat4, Vec3};
use std::ops::Range;

const ID: [[f32; 4]; 4] = [
    [1., 0., 0., 0.],
    [0., 1., 0., 0.],
    [0., 0., 1., 0.],
    [0., 0., 0., 1.],
];

fn clusters(points: &[[f32; 3]], batch: usize) -> Clusters {
    let indices: Vec<_> = (0..points.len() as u32).collect();
    Clusters::build(points.len(), &indices, batch, |i| points[i]).unwrap()
}

fn visible(clusters: &Clusters, matrix: [[f32; 4]; 4]) -> Vec<Range<u32>> {
    let mut ranges = Vec::with_capacity(clusters.len());
    clusters.visible(matrix, &mut ranges);
    ranges
}

fn one_range(range: Range<u32>) -> [Range<u32>; 1] {
    [range]
}

#[test]
fn invalid_inputs_are_checked_before_positions_and_empty_is_valid() {
    assert!(Clusters::build(1, &[0, 0, 0], 0, |_| panic!()).is_err());
    assert!(Clusters::build(1, &[0, 0], 1, |_| panic!()).is_err());
    assert!(Clusters::build(1, &[0, 0, 0, 0, 0, 1], 1, |_| panic!()).is_err());
    assert!(Clusters::build(0, &[0, 0, 0], 1, |_| panic!()).is_err());
    assert!(Clusters::build(1, &[0, 0, 0], usize::MAX, |_| panic!()).is_err());
    let empty = Clusters::build(0, &[], 8, |_| panic!()).unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    let mut ranges = Vec::from(one_range(9..27));
    empty.visible(ID, &mut ranges);
    assert!(ranges.is_empty());
}

#[test]
fn batches_preserve_index_order_and_coalesce_adjacent_draws() {
    let points = [[0., 0., 0.5], [3., 0., 0.5], [-3., 0., 0.5]];
    // Nine triangles, at arbitrary vertex indices, two triangles per batch.
    let indices = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 2, 2, 2, 0, 0, 0, 0, 0, 0, 2, 2, 2,
    ];
    let batches = Clusters::build(points.len(), &indices, 2, |i| points[i]).unwrap();
    assert_eq!(batches.len(), 5);
    assert!(!batches.is_empty());
    let mut ranges = Vec::with_capacity(batches.len());
    let storage = ranges.as_ptr();
    // The two opposite-side triangles in one batch give a conservative bound spanning the view.
    batches.visible(ID, &mut ranges);
    assert_eq!(ranges, one_range(0..24));
    assert_eq!(storage, ranges.as_ptr());
    let translate = Mat4::from_translation(Vec3::new(3., 0., 0.)).to_cols_array_2d();
    batches.visible(translate, &mut ranges);
    assert_eq!(ranges, [12..18, 24..27]);
    assert_eq!(storage, ranges.as_ptr());
    batches.visible(
        Mat4::from_translation(Vec3::splat(99.)).to_cols_array_2d(),
        &mut ranges,
    );
    assert!(ranges.is_empty());
    let wide = Mat4::from_scale(Vec3::new(0.1, 0.1, 1.)).to_cols_array_2d();
    batches.visible(wide, &mut ranges);
    assert_eq!(ranges, one_range(0..27));
}

#[test]
fn every_clip_boundary_is_inclusive_in_wgpu_depth() {
    let boundary = [
        [-1., 0., 0.5],
        [1., 0., 0.5],
        [0., -1., 0.5],
        [0., 1., 0.5],
        [0., 0., 0.],
        [0., 0., 1.],
    ];
    let outside = [
        [-1.01, 0., 0.5],
        [1.01, 0., 0.5],
        [0., -1.01, 0.5],
        [0., 1.01, 0.5],
        [0., 0., -0.01],
        [0., 0., 1.01],
    ];
    for p in boundary {
        assert_eq!(visible(&clusters(&[p; 3], 1), ID), one_range(0..3));
    }
    for p in outside {
        assert!(visible(&clusters(&[p; 3], 1), ID).is_empty());
    }
    // No vertex is on-screen, but the triangle crosses the clip box.
    let spanning = [
        [-1000000., -1000000., 0.5],
        [1000000., -1000000., 0.5],
        [0., 1000000., 0.5],
    ];
    assert_eq!(visible(&clusters(&spanning, 1), ID), one_range(0..3));
}

#[test]
fn perspective_rotation_reflection_and_orthographic_shadow() {
    let camera = glam::camera::rh::proj::directx::perspective(1.0, 1.5, 0.1, 50.0)
        * glam::camera::rh::view::look_at_mat4(Vec3::new(3., 2., 4.), Vec3::ZERO, Vec3::Y);
    let p = [[0., 0., 0.], [0., 1., 0.], [1., 0., 0.]];
    let far = p.map(|v| [v[0] + 1000., v[1], v[2]]);
    let mesh = clusters(&[p, far].concat(), 1);
    assert_eq!(visible(&mesh, camera.to_cols_array_2d()), one_range(0..3));
    let mirror = camera * Mat4::from_scale(Vec3::new(1., -1., 1.));
    assert_eq!(visible(&mesh, mirror.to_cols_array_2d()), one_range(0..3));
    let shadow = glam::camera::rh::proj::directx::orthographic(-4., 4., -3., 3., 0., 30.)
        * glam::camera::rh::view::look_at_mat4(Vec3::new(-5., 4., 1.), Vec3::ZERO, Vec3::Y);
    assert_eq!(visible(&mesh, shadow.to_cols_array_2d()), one_range(0..3));
    // Reflection can move a previously rejected chunk into view.
    let y = clusters(&[[0., 2., 0.5]; 3], 1);
    let view = Mat4::from_translation(Vec3::new(0., 2., 0.));
    assert!(visible(&y, view.to_cols_array_2d()).is_empty());
    assert_eq!(
        visible(
            &y,
            (view * Mat4::from_scale(Vec3::new(1., -1., 1.))).to_cols_array_2d()
        ),
        one_range(0..3)
    );
}

#[test]
fn nonfinite_and_overflowing_transforms_keep_conservative_draws() {
    let outside = [[5., 0., 0.5]; 3];
    let mut invalid = outside;
    invalid[1][0] = f32::NAN;
    let mesh = clusters(&[outside, invalid, outside].concat(), 1);
    assert_eq!(visible(&mesh, ID), one_range(3..6));
    let mut matrix = ID;
    matrix[2][3] = f32::INFINITY;
    assert_eq!(visible(&mesh, matrix), one_range(0..9));
    let extreme = clusters(&[[f32::MAX, 0., 0.5]; 3], 1);
    let matrix = Mat4::from_scale(Vec3::splat(2.)).to_cols_array_2d();
    assert_eq!(visible(&extreme, matrix), one_range(0..3));
    // Rows that cancel when building a clip plane may each have rounding error.
    let mut cancelled = ID;
    cancelled[0][0] = 1.0e12;
    cancelled[0][3] = 1.0e12;
    cancelled[3][0] = 1.0;
    cancelled[3][3] = 0.0;
    let mesh = clusters(&[[1., 0., 0.5]; 3], 1);
    assert_eq!(visible(&mesh, cancelled), one_range(0..3));
}

fn clip_distance(p: [f64; 4], plane: usize) -> f64 {
    match plane {
        0 => p[3] + p[0],
        1 => p[3] - p[0],
        2 => p[3] + p[1],
        3 => p[3] - p[1],
        4 => p[2],
        _ => p[3] - p[2],
    }
}

// Independently clip a triangle in homogeneous coordinates against all six planes.
fn oracle(positions: [[f32; 3]; 3], matrix: [[f32; 4]; 4]) -> bool {
    let mut polygon: Vec<_> = positions
        .into_iter()
        .map(|p| {
            std::array::from_fn(|row| {
                (0..3)
                    .map(|i| f64::from(matrix[i][row]) * f64::from(p[i]))
                    .sum::<f64>()
                    + f64::from(matrix[3][row])
            })
        })
        .collect();
    for plane in 0..6 {
        if polygon.is_empty() {
            return false;
        }
        let mut next = Vec::new();
        for i in 0..polygon.len() {
            let a = polygon[i];
            let b = polygon[(i + 1) % polygon.len()];
            let da = clip_distance(a, plane);
            let db = clip_distance(b, plane);
            if da >= 0. {
                next.push(a);
            }
            if (da >= 0.) != (db >= 0.) {
                let t = da / (da - db);
                next.push(std::array::from_fn(|j| a[j] + (b[j] - a[j]) * t));
            }
        }
        polygon = next;
    }
    !polygon.is_empty()
}

#[test]
fn randomized_triangle_culling_never_rejects_the_exact_clip_oracle() {
    let mut state = 0x5b3fae79u32;
    let mut sample = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        ((state >> 8) as f32 / (1 << 24) as f32) * 50. - 25.
    };
    let matrices = [
        Mat4::IDENTITY,
        glam::camera::rh::proj::directx::perspective(1.1, 1.3, 0.3, 35.)
            * glam::camera::rh::view::look_at_mat4(Vec3::new(3., 8., 12.), Vec3::ZERO, Vec3::Y),
        glam::camera::rh::proj::directx::perspective(0.75, 0.7, 0.2, 25.)
            * glam::camera::rh::view::look_at_mat4(Vec3::new(-3., 8., -12.), Vec3::ZERO, Vec3::Y)
            * Mat4::from_scale(Vec3::new(1., -1., 1.)),
        glam::camera::rh::proj::directx::orthographic(-9., 3., -6., 2., 0.3, 25.)
            * glam::camera::rh::view::look_at_mat4(Vec3::new(8., 9., 3.), Vec3::ZERO, Vec3::Y),
    ];
    let mut hits = 0;
    let mut rejections = 0;
    for transform in matrices {
        let matrix = transform.to_cols_array_2d();
        for _ in 0..2000 {
            let positions = std::array::from_fn(|_| std::array::from_fn(|_| sample()));
            let actual = !visible(&clusters(&positions, 1), matrix).is_empty();
            if oracle(positions, matrix) {
                hits += 1;
                assert!(actual, "false rejection for {positions:?} in {matrix:?}");
            }
            if !actual {
                rejections += 1;
            }
        }
    }
    assert!(
        hits > 1000 && rejections > 1000,
        "hits={hits}, rejections={rejections}"
    );
}

#[test]
fn subnormal_input_flush_cannot_cull_a_visible_triangle() {
    // A GPU may flush subnormal shader inputs to zero. Each product is
    // otherwise large enough to move the point outside the right clip plane.
    let tiny = f32::MIN_POSITIVE * 0.5;
    let mut matrix = ID;
    matrix[3][0] = 0.7;
    matrix[0][0] = tiny;
    let huge_position = clusters(&[[1.0e38, 0., 0.5]; 3], 1);
    assert_eq!(visible(&huge_position, matrix), one_range(0..3));
    matrix[0][0] = 1.0e38;
    let tiny_position = clusters(&[[tiny, 0., 0.5]; 3], 1);
    assert_eq!(visible(&tiny_position, matrix), one_range(0..3));
}
