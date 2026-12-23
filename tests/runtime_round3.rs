use formora::runtime::{
    planar::{Barrier, Hinge},
    strike::{ArcStrike, Swing, Target},
};

const STRIKE: ArcStrike = ArcStrike {
    origin: [0., 0.],
    forward: [1., 0.],
    reach: 2.,
    half_angle: 0.4,
    height: 1.,
};

fn target(id: usize, center: [f32; 2], radius: f32) -> Target {
    Target { id, center, radius }
}

#[test]
fn finite_sector_accepts_disc_edges_and_rejects_corner_misses() {
    assert_eq!(
        STRIKE.first_hit(&[], &[target(1, [2.2, 0.], 0.25)]),
        Some(1)
    );
    assert_eq!(STRIKE.first_hit(&[], &[target(1, [2.3, 0.], 0.25)]), None);
    assert_eq!(
        STRIKE.first_hit(&[], &[target(1, [1.5, 0.8], 0.2)]),
        Some(1)
    );
    assert_eq!(STRIKE.first_hit(&[], &[target(1, [1.5, 0.8], 0.1)]), None);
    assert_eq!(STRIKE.first_hit(&[], &[target(1, [-1., 0.], 0.4)]), None);
    assert_eq!(STRIKE.first_hit(&[], &[target(1, [2., 0.], 0.)]), Some(1));
    assert_eq!(STRIKE.first_hit(&[], &[target(1, [1., 0.25], 0.)]), Some(1));
    assert_eq!(STRIKE.first_hit(&[], &[target(1, [0., 0.], 0.1)]), Some(1));
    // The centre is within radius of both infinite boundaries, but the
    // target disc misses the finite sector's shared corner.
    let corner = [2. * 0.4_f32.cos(), 2. * 0.4_f32.sin()];
    let outside = [corner[0] + 0.12, corner[1] + 0.25];
    assert_eq!(STRIKE.first_hit(&[], &[target(1, outside, 0.2)]), None);
    let rotated = ArcStrike {
        origin: [3., 4.],
        forward: [0., 2.],
        ..STRIKE
    };
    assert_eq!(
        rotated.first_hit(&[], &[target(1, [3., 5.5], 0.2)]),
        Some(1)
    );
}

#[test]
fn nearest_contact_alignment_and_id_are_stable() {
    let targets = [target(5, [1.5, 0.], 0.5), target(1, [1.25, 0.], 0.125)];
    assert_eq!(STRIKE.first_hit(&[], &targets), Some(5));
    let tie = [target(9, [3., 4.], 4.), target(8, [5., 0.], 4.)];
    let wide = ArcStrike {
        half_angle: 1.2,
        ..STRIKE
    };
    assert_eq!(wide.first_hit(&[], &tie), Some(8));
    let identical = [target(9, [1., 0.], 0.25), target(3, [1., 0.], 0.25)];
    assert_eq!(STRIKE.first_hit(&[], &identical), Some(3));
    assert_eq!(
        STRIKE.first_hit(&[], &[identical[1], identical[0]]),
        Some(3)
    );
}

#[test]
fn solid_barriers_block_melee_at_strike_height() {
    let targets = [target(1, [1.8, 0.], 0.3)];
    let wall = Barrier {
        center: [1., 0.],
        half: [0.1, 1.],
        angle: 0.4,
        height: 1.,
    };
    assert_eq!(STRIKE.first_hit(&[wall], &targets), None);
    assert_eq!(
        STRIKE.first_hit(
            &[Barrier {
                height: 0.9,
                ..wall
            }],
            &targets
        ),
        Some(1)
    );
    let hinge = Hinge {
        pivot: [1., -0.5],
        length: 1.,
        thickness: 0.12,
        height: 2.,
        closed: std::f32::consts::FRAC_PI_2,
        swing: -std::f32::consts::FRAC_PI_2,
    };
    assert_eq!(STRIKE.first_hit(&[hinge.panel(0.)], &targets), None);
    assert_eq!(STRIKE.first_hit(&[hinge.panel(1.)], &targets), Some(1));
    // The disc protrudes through the wall into reach, but its centre is blocked.
    let sliver = Barrier {
        center: [1.6, 0.],
        half: [0.05, 0.3],
        angle: 0.,
        height: 2.,
    };
    assert_eq!(STRIKE.first_hit(&[sliver], &targets), None);
    // A pillar blocks the nearest point on the sector edge even though the
    // target centre line passes outside the pillar.
    let pillar = Barrier {
        center: [0.9, 0.9 * 0.4_f32.tan()],
        half: [0.04, 0.015],
        angle: 0.4,
        height: 2.,
    };
    assert_eq!(
        STRIKE.first_hit(&[pillar], &[target(1, [1.5, 0.8], 0.2)]),
        None
    );
}

#[test]
fn invalid_strikes_and_targets_fail_closed() {
    let valid = target(1, [1., 0.], 0.2);
    assert_eq!(
        ArcStrike {
            forward: [0., 0.],
            ..STRIKE
        }
        .first_hit(&[], &[valid]),
        None
    );
    assert_eq!(
        ArcStrike {
            half_angle: f32::NAN,
            ..STRIKE
        }
        .first_hit(&[], &[valid]),
        None
    );
    assert_eq!(
        ArcStrike {
            reach: -1.,
            ..STRIKE
        }
        .first_hit(&[], &[valid]),
        None
    );
    assert_eq!(
        STRIKE.first_hit(&[], &[valid, target(2, [f32::NAN, 0.], 1.)]),
        None
    );
    assert_eq!(STRIKE.first_hit(&[], &[target(2, [1., 0.], -1.)]), None);
    let invalid = Barrier {
        center: [f32::NAN, 0.],
        half: [1., 1.],
        angle: 0.,
        height: 0.,
    };
    assert_eq!(STRIKE.first_hit(&[invalid], &[valid]), None);
}

#[test]
fn swing_timing_handles_skipped_frames_and_authored_phases() {
    let swing = Swing {
        windup: 0.25,
        impact: 0.5,
        duration: 1.,
    };
    assert!(swing.crossed_impact(0.1, 0.8));
    assert!(swing.crossed_impact(0.49, 0.5));
    assert!(!swing.crossed_impact(0.5, 0.7));
    assert!(!swing.crossed_impact(0.8, 0.1));
    assert!(!swing.crossed_impact(f32::NAN, 0.5));
    assert_eq!(swing.phase(0.), Some(0.));
    assert_eq!(swing.phase(0.25), Some(0.35));
    assert_eq!(swing.phase(0.5), Some(0.55));
    assert_eq!(swing.phase(1.), Some(1.));
    assert_eq!(swing.phase(2.), Some(1.));
    assert_eq!(swing.phase(-1.), None);
    assert_eq!(
        Swing {
            impact: 0.1,
            ..swing
        }
        .phase(0.5),
        None
    );
}

#[test]
fn sector_origin_and_extreme_angles_include_only_actual_contact() {
    // These off-axis discs reach the origin, which belongs to every sector.
    assert_eq!(
        STRIKE.first_hit(&[], &[target(1, [0., 0.5], 0.75)]),
        Some(1)
    );
    assert_eq!(
        STRIKE.first_hit(&[], &[target(1, [-0.5, 0.], 0.5)]),
        Some(1)
    );
    assert_eq!(STRIKE.first_hit(&[], &[target(1, [-0.5, 0.], 0.499)]), None);

    let ray = ArcStrike {
        half_angle: 0.,
        ..STRIKE
    };
    assert_eq!(ray.first_hit(&[], &[target(1, [1., 0.25], 0.25)]), Some(1));
    assert_eq!(ray.first_hit(&[], &[target(1, [1., 0.25], 0.249)]), None);

    let circle = ArcStrike {
        half_angle: std::f32::consts::PI,
        ..STRIKE
    };
    assert_eq!(
        circle.first_hit(&[], &[target(1, [-2.25, 0.], 0.25)]),
        Some(1)
    );
    assert_eq!(
        circle.first_hit(&[], &[target(1, [-2.25, 0.], 0.249)]),
        None
    );
}
