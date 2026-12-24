use formora::runtime::weather::{EMITTER_WGSL, Emitter, emitter_power, patina_map};

const EMITTERS: [Emitter; 9] = [
    Emitter::Point,
    Emitter::Down,
    Emitter::AgingDown,
    Emitter::Lantern,
    Emitter::TubeX,
    Emitter::TubeZ,
    Emitter::PanelX,
    Emitter::PanelZ,
    Emitter::Shelf,
];

#[test]
fn patina_fields_are_seeded_tiled_and_distributed() {
    let size = 256usize;
    let map = patina_map(size as u32, 42).unwrap();
    assert_eq!(map.len(), size * size * 4);
    assert_eq!(map, patina_map(size as u32, 42).unwrap());
    assert_ne!(map, patina_map(size as u32, 43).unwrap());
    for channel in 0..4 {
        let mut values: Vec<u8> = map.chunks_exact(4).map(|v| v[channel]).collect();
        values.sort_unstable();
        let p10 = values[values.len() / 10];
        let p90 = values[values.len() * 9 / 10];
        assert!(p10 < 100 && p90 > 155, "channel {channel}: {p10} {p90}");
        let at = |x, y| map[(y * size + x) * 4 + channel] as i32;
        for vertical in [false, true] {
            let mut seam = 0;
            let mut interior = 0;
            for y in 0..size {
                let read = |x| if vertical { at(y, x) } else { at(x, y) };
                seam += (read(0) - read(size - 1)).abs();
                for x in 1..size {
                    interior += (read(x) - read(x - 1)).abs();
                }
            }
            assert!(seam <= interior * 2 / (size as i32 - 1) + 5 * size as i32);
        }
    }
}

#[test]
fn patina_rejects_invalid_sizes() {
    assert!(patina_map(0, 0).is_err());
    assert!(patina_map(u32::MAX, 1).is_err());
    assert_eq!(patina_map(1, 0).unwrap().len(), 4);
    assert_eq!(patina_map(15, 123).unwrap().len(), 900);
}

#[test]
fn emitter_codes_decay_and_bounds() {
    for (i, emitter) in EMITTERS.into_iter().enumerate() {
        assert_eq!(emitter.code(), i as f32);
        let p = |d| emitter_power(emitter, d, 5., 0.);
        assert_eq!(p([0., 5., 0.]), 0.);
        assert_eq!(p([6., 0., 0.]), 0.);
        assert!(p([0., 0., 0.]).is_finite());
        assert!(p([0.4, 0.8, 0.6]) > p([1.2, 2.4, 1.8]));
        assert_eq!(emitter_power(emitter, [0., 1., 0.], 0., 0.), 0.);
        assert_eq!(emitter_power(emitter, [f32::NAN, 1., 0.], 5., 0.), 0.);
    }
    let ds: f32 = 2.;
    let expected = (1. - ds / 25.).powi(2) / (ds + 0.26);
    assert!((emitter_power(Emitter::Point, [1., 1., 0.], 5., 0.) - expected).abs() < 1e-6);
}

#[test]
fn emitter_profiles_follow_axes() {
    let p = |e, d| emitter_power(e, d, 5., 0.);
    assert!(p(Emitter::Down, [0., 1., 0.]) > p(Emitter::Down, [0., -1., 0.]));
    assert_eq!(
        p(Emitter::Lantern, [1., 0., 0.]),
        p(Emitter::Lantern, [0., 1., 0.])
    );
    assert!(p(Emitter::TubeX, [1., 0.5, 0.]) > p(Emitter::TubeX, [0., 0.5, 1.]));
    assert_eq!(
        p(Emitter::TubeX, [1., 0.5, 0.]),
        p(Emitter::TubeZ, [0., 0.5, 1.])
    );
    for (e, front, back, side) in [
        (Emitter::PanelX, [1., 0., 0.], [-1., 0., 0.], [0., 0., 1.]),
        (Emitter::PanelZ, [0., 0., 1.], [0., 0., -1.], [1., 0., 0.]),
    ] {
        assert_eq!(p(e, front), p(e, back));
        assert!(p(e, front) > p(e, side) * 2.);
    }
    assert!(p(Emitter::Shelf, [-1., 1., 0.]) > p(Emitter::Shelf, [1., 1., 0.]));
    let t = |time| emitter_power(Emitter::AgingDown, [0., 1., 0.], 5., time);
    assert!((t(1.) - t(1.016)).abs() < 0.01);
}

#[test]
fn wgsl_profile_parses_and_validates() {
    let shader = naga::front::wgsl::parse_str(EMITTER_WGSL).unwrap();
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&shader)
    .unwrap();
}

#[test]
fn aging_emitter_stays_finite_at_extreme_clocks_and_radii() {
    for clock in [f32::MAX, -f32::MAX] {
        let power = emitter_power(Emitter::AgingDown, [0., 1., 0.], 5., clock);
        assert!(power.is_finite() && power > 0.);
    }
    for emitter in EMITTERS {
        for radius in [
            0.,
            -1.,
            f32::NAN,
            f32::INFINITY,
            f32::MAX,
            f32::MIN_POSITIVE,
        ] {
            assert_eq!(emitter_power(emitter, [0., 0., 0.], radius, 1.), 0.);
        }
        let center = emitter_power(emitter, [0., 0., 0.], 0.00001, 1.);
        assert!(center.is_finite() && center >= 0.);
    }
}

#[test]
fn aging_oscillator_repeats_and_crosses_period_seam_smoothly() {
    let p = |t| emitter_power(Emitter::AgingDown, [0., 1., 0.], 5., t);
    for t in [-255.25, -1.5, 0.0, 1.5, 127.25] {
        assert!((p(t) - p(t + 256.0)).abs() < 1e-6);
    }
    assert!((p(-0.001) - p(0.001)).abs() < 0.001);
    assert!((p(255.999) - p(256.001)).abs() < 0.001);
    assert!((p(f32::MAX) - p(0.0)).abs() < 1e-6);
    assert!((p(-f32::MAX) - p(0.0)).abs() < 1e-6);
}

#[test]
fn skinned_bounds_follow_pose_and_each_pass_without_rejecting_edges() {
    use formora::runtime::visibility::SkinnedBounds;
    let identity = [
        [1., 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 0.],
        [0., 0., 0., 1.],
    ];
    let skin = SkinnedBounds::build(
        2,
        [
            ([0., 0., 0.5], [0, 1, 0, 0], [127, 128, 0, 0]),
            ([0.2, 0.1, 0.5], [0, 1, 0, 0], [255, 0, 0, 0]),
        ],
    )
    .unwrap();
    let moved = |x: f32, y: f32| {
        let mut m = identity;
        m[3][0] = x;
        m[3][1] = y;
        m
    };
    assert!(skin.posed(&[identity, identity]).visible(identity));
    assert!(
        !skin
            .posed(&[moved(3., 0.), moved(4., 0.)])
            .visible(identity)
    );
    assert!(
        skin.posed(&[moved(-2., 0.), moved(4., 0.)])
            .visible(identity)
    );
    // The weighted vertex lies on or very near a clip plane.
    assert!(
        skin.posed(&[moved(1., 0.), moved(1., 0.)])
            .visible(identity)
    );
    let posed = skin.posed(&[moved(3., 0.), moved(4., 0.)]);
    assert!(posed.visible(moved(-3., 0.)));
    let mut mirror = identity;
    mirror[1][1] = -1.;
    assert!(skin.posed(&[moved(0., 1.), moved(0., 1.)]).visible(mirror));
    let mut shadow = identity;
    shadow[2][2] = 2.;
    assert!(skin.posed(&[identity, identity]).visible(shadow));
}

#[test]
fn skinned_bounds_preserve_uncertain_inputs() {
    use formora::runtime::visibility::SkinnedBounds;
    let identity = [
        [1., 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 0.],
        [0., 0., 0., 1.],
    ];
    assert!(SkinnedBounds::build(2, [([0.; 3], [0, 2, 0, 0], [255, 0, 0, 0])]).is_err());
    assert!(SkinnedBounds::build(2, [([0.; 3], [0, 1, 0, 0], [0; 4])]).is_err());
    assert!(SkinnedBounds::build(2, [([f32::NAN, 0., 0.], [0; 4], [255, 0, 0, 0])]).is_err());
    let skin = SkinnedBounds::build(1, [([2., 0., 0.5], [0; 4], [255, 0, 0, 0])]).unwrap();
    assert!(skin.posed(&[]).visible(identity));
    let mut bad = identity;
    bad[0][3] = 0.5;
    assert!(skin.posed(&[bad]).visible(identity));
    let mut huge = identity;
    huge[0][0] = f32::MAX;
    assert!(skin.posed(&[huge]).visible(identity));
    let mut invalid = identity;
    invalid[0][0] = f32::NAN;
    assert!(skin.posed(&[invalid]).visible(identity));
    assert!(skin.posed(&[identity]).visible(invalid));
    // Cancellation in the GPU transform must not cause edge rejection.
    let skin = SkinnedBounds::build(1, [([10000., 0., 0.5], [0; 4], [255, 0, 0, 0])]).unwrap();
    let mut cancel = identity;
    cancel[3][0] = -9999.;
    assert!(skin.posed(&[cancel]).visible(identity));
}

#[test]
fn skinned_bounds_validate_counts_and_preserve_empty_or_extreme_meshes() {
    use formora::runtime::visibility::SkinnedBounds;
    let identity = [
        [1., 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 0.],
        [0., 0., 0., 1.],
    ];
    assert!(SkinnedBounds::build(0, []).is_err());
    assert!(SkinnedBounds::build(257, []).is_err());
    assert!(SkinnedBounds::build(256, []).is_ok());
    let empty = SkinnedBounds::build(1, []).unwrap();
    assert!(empty.posed(&[identity]).visible(identity));
    let huge = SkinnedBounds::build(1, [([f32::MAX, 0., 0.5], [0; 4], [255, 0, 0, 0])]).unwrap();
    assert!(huge.posed(&[identity]).visible(identity));
    let subnormal = f32::from_bits(1);
    assert!(SkinnedBounds::build(1, [([subnormal, 0., 0.5], [0; 4], [255, 0, 0, 0])]).is_err());
    let skin = SkinnedBounds::build(1, [([3., 0., 0.5], [0; 4], [255, 0, 0, 0])]).unwrap();
    let mut tiny = identity;
    tiny[2][0] = subnormal;
    assert!(skin.posed(&[tiny]).visible(identity));
    let mut projective = identity;
    projective[3][3] = 2.0;
    assert!(skin.posed(&[projective]).visible(identity));
}
