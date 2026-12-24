use formora::runtime::motion::{FootSample, Gait};

const WALK: Gait = Gait {
    stride: 0.49 / 0.6,
    stance: 0.6,
    lift: 0.09,
    heel_pitch: 0.12,
    toe_pitch: 0.17,
    forward_offset: 0.0,
};

fn sample(gait: Gait, cycle: f32, offset: f32) -> FootSample {
    gait.sample(cycle, offset).expect("valid gait")
}

fn near(actual: f32, expected: f32, tolerance: f32) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual} differs from {expected} by more than {tolerance}"
    );
}

fn channels(step: FootSample) -> [f32; 4] {
    [step.forward, step.lift, step.pitch, step.support]
}

#[test]
fn gait_contacts_with_bounded_lift_pitch_and_support() {
    let start = sample(WALK, 0.0, 0.0);
    near(start.forward, WALK.stride * WALK.stance * 0.5, 1e-6);
    assert_eq!(start.pitch, WALK.heel_pitch);
    assert_eq!(start.lift, 0.0);
    assert_eq!(start.support, 0.0);
    assert!(start.planted);

    let support = sample(WALK, WALK.stance / 2.0, 0.0);
    near(support.forward, 0.0, 1e-6);
    assert_eq!(support.pitch, 0.0);
    assert_eq!(support.lift, 0.0);
    assert_eq!(support.support, 1.0);
    assert!(support.planted);

    let toe_off = sample(WALK, WALK.stance, 0.0);
    near(toe_off.forward, -WALK.stride * WALK.stance * 0.5, 1e-6);
    assert_eq!(toe_off.pitch, -WALK.toe_pitch);
    assert_eq!(toe_off.support, 0.0);
    assert_eq!(toe_off.lift, 0.0);
    assert!(!toe_off.planted);

    let apex = sample(WALK, (WALK.stance + 1.0) * 0.5, 0.0);
    near(apex.forward, 0.0, 1e-6);
    near(apex.lift, WALK.lift, 1e-6);
    assert!(!apex.planted);

    for i in 0..1024 {
        let phase = i as f32 / 1024.0;
        let foot = sample(WALK, phase, 0.0);
        assert!((0.0..=WALK.lift).contains(&foot.lift));
        assert!((-WALK.toe_pitch..=WALK.heel_pitch).contains(&foot.pitch));
        assert!((0.0..=1.0).contains(&foot.support));
        if foot.planted {
            assert_eq!(foot.lift, 0.0);
        } else {
            assert_eq!(foot.support, 0.0);
        }
    }
}

#[test]
fn stance_travel_cancels_root_motion_at_walk_run_and_shamble_speeds() {
    for (stride, stance) in [(0.49 / 0.6, 0.6), (1.40, 0.46), (0.52, 0.74), (-0.8, 0.65)] {
        let gait = Gait {
            stride,
            stance,
            forward_offset: 0.06,
            ..WALK
        };
        for i in 0..100 {
            let cycle = 2.0 + stance * i as f32 / 100.0 - 0.375;
            let foot = sample(gait, cycle, 0.375);
            assert!(foot.planted);
            // World foot location is the body location plus the relative anchor.
            near(
                foot.forward + stride * (cycle + 0.375 - 2.0),
                0.06 + stride * stance / 2.0,
                1e-6,
            );
        }
    }
}

#[test]
fn wrap_offsets_and_asymmetry_are_repeatable() {
    for i in 0..128 {
        let p = i as f32 / 128.0;
        let right = sample(WALK, p, 0.0);
        assert_eq!(right, sample(WALK, p + 8.0, -3.0));
        assert_eq!(right, sample(WALK, p - 0.5, 0.5));
        assert_eq!(right, sample(WALK, p + 0.5, 0.5));
        assert_eq!(sample(WALK, p, 0.5), sample(WALK, p + 0.5, 0.0));
    }
    let slow = Gait {
        stance: 0.77,
        lift: 0.03,
        forward_offset: -0.05,
        ..WALK
    };
    let quick = Gait {
        stance: 0.62,
        lift: 0.08,
        forward_offset: 0.02,
        ..WALK
    };
    let slow_foot = sample(slow, 0.70, 0.0);
    let quick_foot = sample(quick, 0.70, 0.0);
    assert!(slow_foot.planted && !quick_foot.planted);
    assert_eq!(slow_foot.lift, 0.0);
    assert!(quick_foot.lift > 0.0);
    assert!(slow_foot.support > quick_foot.support);
}

#[test]
fn contact_and_cycle_seams_have_continuous_values_and_first_derivatives() {
    let h = 0.0001;
    for stance in [0.46, 0.60, 0.77] {
        let gait = Gait { stance, ..WALK };
        for seam in [0.0, stance, 1.0] {
            let before = channels(sample(gait, seam - h, 0.0));
            let at = channels(sample(gait, seam, 0.0));
            let after = channels(sample(gait, seam + h, 0.0));
            for i in 0..4 {
                let incoming = (at[i] - before[i]) / h;
                let outgoing = (after[i] - at[i]) / h;
                let expected = if i == 0 { -gait.stride } else { 0.0 };
                near(incoming, expected, 0.06);
                near(outgoing, expected, 0.06);
                near(incoming, outgoing, 0.06);
            }
        }
    }
}

#[test]
fn still_and_extreme_finite_inputs_have_stable_results() {
    let rest = Gait {
        stride: 0.0,
        lift: 0.0,
        heel_pitch: 0.0,
        toe_pitch: 0.0,
        forward_offset: -0.09,
        ..WALK
    };
    for i in 0..32 {
        let foot = sample(rest, i as f32 / 32.0, 0.0);
        assert_eq!(foot.forward, rest.forward_offset);
        assert_eq!(foot.lift, 0.0);
        assert_eq!(foot.pitch, 0.0);
    }
    for many in [-f32::MAX, f32::MAX, -16_777_216.0, 16_777_216.0] {
        assert_eq!(sample(WALK, many, 0.5), sample(WALK, 0.5, 0.0));
        assert_eq!(sample(WALK, 0.5, many), sample(WALK, 0.5, 0.0));
        assert_eq!(sample(WALK, many, many), sample(WALK, 0.0, 0.0));
    }
    for stride in [-f32::MAX, f32::MAX, f32::MIN_POSITIVE, 0.0] {
        for stance in [f32::from_bits(1), 0.5, f32::from_bits(1.0f32.to_bits() - 1)] {
            let gait = Gait {
                stride,
                stance,
                lift: f32::MAX,
                ..WALK
            };
            for phase in [0.0, 0.1, 0.5, 0.9, stance, 1.0] {
                let foot = sample(gait, phase, 0.0);
                assert!(channels(foot).into_iter().all(f32::is_finite));
            }
        }
    }
}

#[test]
fn invalid_profiles_clocks_and_unrepresentable_offsets_return_none() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for gait in [
            Gait {
                stride: value,
                ..WALK
            },
            Gait {
                stance: value,
                ..WALK
            },
            Gait {
                lift: value,
                ..WALK
            },
            Gait {
                heel_pitch: value,
                ..WALK
            },
            Gait {
                toe_pitch: value,
                ..WALK
            },
            Gait {
                forward_offset: value,
                ..WALK
            },
        ] {
            assert!(gait.sample(0.0, 0.0).is_none());
        }
        assert!(WALK.sample(value, 0.0).is_none());
        assert!(WALK.sample(0.0, value).is_none());
    }
    for stance in [-1.0, 0.0, 1.0, 2.0] {
        assert!(Gait { stance, ..WALK }.sample(0.0, 0.0).is_none());
    }
    assert!(Gait { lift: -0.1, ..WALK }.sample(0.0, 0.0).is_none());
    for pitch in [-0.1, 2.0] {
        assert!(
            Gait {
                heel_pitch: pitch,
                ..WALK
            }
            .sample(0.0, 0.0)
            .is_none()
        );
        assert!(
            Gait {
                toe_pitch: pitch,
                ..WALK
            }
            .sample(0.0, 0.0)
            .is_none()
        );
    }
    assert!(
        Gait {
            stride: f32::MAX,
            forward_offset: f32::MAX,
            ..WALK
        }
        .sample(0.0, 0.0)
        .is_none()
    );
}
