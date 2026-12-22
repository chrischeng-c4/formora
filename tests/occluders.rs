use formora::runtime::Occluders;

fn barrier(z: f32) -> [[f32; 3]; 3] {
    [[-1., -1., z], [1., -1., z], [0., 1., z]]
}

#[test]
fn only_actual_surfaces_inside_the_segment_are_blockers() {
    let tree = Occluders::from_triangles([barrier(0.)]).unwrap();
    assert!(tree.blocks([0., 0., 1.], [0., 0., -1.]));
    assert!(tree.blocks([0., 0., -1.], [0., 0., 1.]));
    assert!(tree.blocks([1., 0., 1.], [-1., 0., -1.]));
    assert!(!tree.blocks([0., 0., 1.], [0., 0., 0.1]));
    assert!(!tree.blocks([0., 0., -1.], [0., 0., -2.]));
    assert!(!tree.blocks([0.9, 0.9, 1.], [0.9, 0.9, -1.]));
    assert!(!tree.blocks([0., 0., 1.], [1., 0., 1.]));
    assert!(!tree.blocks([0., 0., 0.], [1., 0., 0.]));
    assert!(!tree.blocks([0., 0., 0.], [0., 0., 1.]));
    assert!(!tree.blocks([3., 0., 1.], [0., 0., 0.]));
    assert!(!tree.blocks([0., 0., 0.0005], [0., 0., -1.]));
    assert!(!tree.blocks([0., 0., 1.], [0., 0., -0.0005]));
    assert!(!tree.blocks([0., 0., 0.0005], [0., 0., -0.0005]));
    assert!(tree.blocks([0., 0., 0.005], [0., 0., -0.005]));
}

#[test]
fn empty_degenerate_invalid_inputs_do_not_create_blockers() {
    let empty = Occluders::default();
    assert!(!empty.blocks([0., 0., 1.], [0., 0., -1.]));
    let degenerate =
        Occluders::from_triangles([[[0., 0., 0.], [0., 0., 0.], [1., 0., 0.]]]).unwrap();
    assert!(!degenerate.blocks([0., 0., 1.], [0., 0., -1.]));
    let tree = Occluders::from_triangles([barrier(0.)]).unwrap();
    assert!(!tree.blocks([0., 0., 1.], [0., 0., 1.]));
    assert!(!tree.blocks([0., 0., f32::INFINITY], [0., 0., -1.]));
    assert!(!tree.blocks([0., 0., 1.], [0., f32::NAN, -1.]));
    assert!(Occluders::from_triangles([barrier(f32::NAN)]).is_err());
    assert!(Occluders::from_triangles([barrier(f32::INFINITY)]).is_err());
}

#[test]
fn many_separated_blockers_support_repeated_queries() {
    let now = std::time::Instant::now();
    let tree = Occluders::from_triangles((0..50_000).map(|n| {
        barrier(0.).map(|mut point| {
            point[0] += n as f32 * 4.;
            point
        })
    }))
    .unwrap();
    let build = now.elapsed();
    let now = std::time::Instant::now();
    for n in 0..2000 {
        let x = (n * 23) as f32 * 4.;
        assert!(tree.blocks([x, 0., 1.], [x, 0., -1.]));
        assert!(!tree.blocks([x + 2., 0., 1.], [x + 2., 0., -1.]));
    }
    eprintln!(
        "50,000 triangles: build {:?}, 4,000 queries {:?}",
        build,
        now.elapsed()
    );
}
