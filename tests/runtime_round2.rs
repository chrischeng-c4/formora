use formora::runtime::{
    motion::{LocalPose, Rig},
    planar::{Barrier, Hinge, RouteCache, clear, clip, free, path, slide},
    surface::{Finish, Surface, tangent_basis},
};

const ID: [[f32; 4]; 4] = [
    [1., 0., 0., 0.],
    [0., 1., 0., 0.],
    [0., 0., 1., 0.],
    [0., 0., 0., 1.],
];
fn pose(position: [f32; 3]) -> LocalPose {
    LocalPose {
        position,
        rotation: [0., 0., 0., 1.],
        scale: [1.; 3],
    }
}
fn close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
}
fn close3(actual: [f32; 3], expected: [f32; 3]) {
    for i in 0..3 {
        close(actual[i], expected[i]);
    }
}
#[test]
fn shortest_arc_blends_non_unit_and_antipodal_quaternions() {
    let a = pose([0.; 3]);
    let b = LocalPose {
        rotation: [0., 0., -1., -1.],
        position: [2., 4., 6.],
        scale: [3.; 3],
    };
    let result = a.interpolate(b, 0.5);
    close3(result.position, [1., 2., 3.]);
    close3(result.scale, [2.; 3]);
    close(result.rotation[2], (std::f32::consts::PI / 8.).sin());
    close(result.rotation[3], (std::f32::consts::PI / 8.).cos());
    let opposite = LocalPose {
        rotation: [0., 0., 0., -3.],
        ..a
    };
    let result = a.try_interpolate(opposite, 0.5).unwrap();
    close(result.rotation[3], 1.);
    assert!(
        a.try_interpolate(
            LocalPose {
                rotation: [0.; 4],
                ..a
            },
            0.5
        )
        .is_err()
    );
    assert!(a.try_interpolate(b, f32::NAN).is_err());
    assert!(a.try_interpolate(b, -0.01).is_err());
}
#[test]
fn independent_pose_hierarchy_and_inverse_bind_in_joint_order() {
    let mut inverse = ID;
    inverse[3][0] = -2.;
    // Child before parent in the local pose array.
    let rig = Rig::new(
        vec![Some(1), None, Some(0)],
        vec![(2, ID), (0, inverse), (1, ID)],
    )
    .unwrap();
    let a = [pose([2., 0., 0.]), pose([0.; 3]), pose([0., 1., 0.])];
    let mut b = a;
    b[1] = LocalPose {
        rotation: [
            0.,
            0.,
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ],
        ..pose([5., 0., 0.])
    };
    let first = rig.skin(&a).unwrap();
    let second = rig.skin(&b).unwrap();
    assert_eq!(first[1], ID);
    close3(
        [second[0][3][0], second[0][3][1], second[0][3][2]],
        [4., 2., 0.],
    );
    close3(
        [second[1][3][0], second[1][3][1], second[1][3][2]],
        [5., 0., 0.],
    );
    assert_eq!(rig.skin(&a).unwrap(), first);
}
#[test]
fn reject_invalid_rigs_and_poses() {
    assert!(Rig::new(vec![Some(1), Some(0)], vec![]).is_err());
    assert!(Rig::new(vec![Some(0)], vec![]).is_err());
    assert!(Rig::new(vec![Some(7)], vec![]).is_err());
    assert!(Rig::new(vec![None], vec![(1, ID)]).is_err());
    assert!(Rig::new(vec![None], vec![(0, [[0.; 4]; 4])]).is_err());
    let rig = Rig::new(vec![None], vec![(0, ID)]).unwrap();
    assert!(rig.skin(&[]).is_err());
    assert!(rig.skin(&[pose([f32::NAN, 0., 0.])]).is_err());
    assert!(
        rig.skin(&[LocalPose {
            rotation: [0.; 4],
            ..pose([0.; 3])
        }])
        .is_err()
    );
    assert!(
        rig.skin(&[LocalPose {
            scale: [1., f32::INFINITY, 1.],
            ..pose([0.; 3])
        }])
        .is_err()
    );
}
#[test]
fn wetness_changes_surfaces_by_finish_without_changing_material_class() {
    let dry = Surface {
        color: [0.7, 0.6, 0.5],
        roughness: 0.8,
        metallic: 0.1,
    };
    let finishes = [
        Finish::Fabric,
        Finish::Leather,
        Finish::PaintedMetal,
        Finish::Skin,
        Finish::Masonry,
        Finish::Glass,
        Finish::Plastic,
        Finish::Asphalt,
    ];
    for finish in finishes {
        let same = dry.weathered(finish, 0.).unwrap();
        close3(same.color, dry.color);
        close(same.roughness, dry.roughness);
        let wet = dry.weathered(finish, 1.).unwrap();
        assert!(wet.roughness < dry.roughness && wet.roughness >= 0.);
        assert!(
            wet.color
                .iter()
                .zip(dry.color)
                .all(|(wet, dry)| *wet >= 0. && *wet <= dry)
        );
        close(wet.metallic, dry.metallic);
    }
    let cloth = dry.weathered(Finish::Fabric, 1.).unwrap();
    let glass = dry.weathered(Finish::Glass, 1.).unwrap();
    assert!(cloth.color[0] < glass.color[0]);
    assert!(dry.weathered(Finish::Fabric, -0.1).is_err());
    assert!(dry.weathered(Finish::Fabric, f32::NAN).is_err());
    assert!(
        Surface {
            color: [1.1, 0., 0.],
            ..dry
        }
        .weathered(Finish::Fabric, 1.)
        .is_err()
    );
    assert!(
        Surface {
            roughness: 1.2,
            ..dry
        }
        .weathered(Finish::Fabric, 1.)
        .is_err()
    );
    assert!(
        Surface {
            metallic: f32::INFINITY,
            ..dry
        }
        .weathered(Finish::Fabric, 0.)
        .is_err()
    );
}
#[test]
fn tangent_frames_follow_uv_axes_and_reflections() {
    let triangle = [[0., 0., 0.], [2., 0., 0.], [0., 3., 0.]];
    let normals = [[0., 0., 2.]; 3];
    let base = tangent_basis(triangle, normals, [[0., 0.], [1., 0.], [0., 1.]]).unwrap();
    let mirrored = tangent_basis(triangle, normals, [[0., 0.], [-1., 0.], [0., 1.]]).unwrap();
    let rotated = tangent_basis(triangle, normals, [[0., 0.], [0., -1.], [1., 0.]]).unwrap();
    for i in 0..3 {
        assert_eq!(base[i], [1., 0., 0., 1.]);
        assert_eq!(mirrored[i], [-1., 0., 0., -1.]);
        assert_eq!(rotated[i], [0., 1., 0., 1.]);
    }
    assert!(tangent_basis(triangle, normals, [[0.; 2]; 3]).is_err());
    assert!(tangent_basis([[0.; 3]; 3], normals, [[0., 0.], [1., 0.], [0., 1.]]).is_err());
    assert!(tangent_basis(triangle, [[0.; 3]; 3], [[0., 0.], [1., 0.], [0., 1.]]).is_err());
}
fn wall(center: [f32; 2], half: [f32; 2], angle: f32) -> Barrier {
    Barrier {
        center,
        half,
        angle,
        height: 3.,
    }
}
#[test]
fn discs_use_rounded_corners_and_height() {
    let b = wall([0.; 2], [1.; 2], 0.);
    assert!(free(&[b], [1.8, 1.8], 1., 0.));
    assert!(!free(&[b], [1.6, 1.6], 1., 0.));
    assert!(!free(&[b], [2., 0.], 1., 3.));
    assert!(free(&[b], [0., 0.], 0., 3.01));
    assert!(!clear(&[b], [0., 0.], [2., 0.], 0., 1.));
    assert!(!clear(&[b], [2., 0.], [1., 0.], 0., 1.));
    assert!(clear(&[b], [1.8, 1.8], [3., 3.], 1., 1.));
}
#[test]
fn thin_wall_blocks_fast_motion_and_camera_boom() {
    let b = wall([0.; 2], [0.02, 5.], 0.);
    let from = [-10., 0.];
    let target = [10., 2.];
    assert!(!clear(&[b], from, target, 0.2, 0.));
    let actual = slide(&[b], from, [20., 2.], 0.2, 0.);
    assert!(actual[0] < -0.22 && actual[0] > -0.25, "{actual:?}");
    close(actual[1], 2.);
    assert!(free(&[b], actual, 0.2, 0.));
    let boom = clip(&[b], from, [10., 0.], 0.3, 1.);
    assert!(boom[0] < -0.32 && boom[0] > -0.35, "{boom:?}");
    close(boom[1], 0.);
    assert!(free(&[b], boom, 0.3, 1.));
}
#[test]
fn rotated_wall_slides_and_corner_stops() {
    let angle = std::f32::consts::FRAC_PI_4;
    let b = wall([0.; 2], [4., 0.1], angle);
    let output = slide(&[b], [-1., 1.], [3., -1.], 0.2, 0.);
    assert!(free(&[b], output, 0.2, 0.));
    assert!(output[0] > 0.5 && output[1] > 0.9, "{output:?}");
    let walls = [
        wall([0., 1.], [0.05, 3.], 0.),
        wall([-1., 0.], [3., 0.05], 0.),
    ];
    let output = slide(&walls, [-2., 2.], [4., -4.], 0.2, 0.);
    assert!(free(&walls, output, 0.2, 0.));
    assert!(output[0] < -0.25 && output[1] > 0.25, "{output:?}");
    close(output[0], -0.2505);
    close(output[1], 0.2505);
}
#[test]
fn path_routes_around_columns_and_rechecks_door_state() {
    let column = wall([0.; 2], [1.; 2], 0.3);
    let start = [-3., 0.];
    let end = [3., 0.];
    let waypoints = path(&[column], start, end, 0.2, 0.).unwrap();
    assert!(waypoints.len() > 1);
    assert_eq!(waypoints.last(), Some(&end));
    let mut previous = start;
    for waypoint in waypoints {
        assert_ne!(waypoint, previous);
        assert!(clear(&[column], previous, waypoint, 0.2, 0.));
        previous = waypoint;
    }
    let hinge = Hinge {
        pivot: [-1., 0.],
        length: 2.,
        thickness: 0.1,
        height: 3.,
        closed: 0.,
        swing: std::f32::consts::FRAC_PI_2,
    };
    // Rectangular room with only one door. The hinge is attached to its north wall.
    let fixed = [
        wall([0., -4.], [4., 0.15], 0.),
        wall([-4., -2.], [0.15, 2.], 0.),
        wall([4., -2.], [0.15, 2.], 0.),
        wall([-2.5, 0.], [1.5, 0.15], 0.),
        wall([2.5, 0.], [1.5, 0.15], 0.),
    ];
    let mut walls = fixed.to_vec();
    walls.push(hinge.panel(0.));
    let inside = [0., -2.];
    let outside = [0., 2.];
    assert!(path(&walls, inside, outside, 0.2, 0.).is_none());
    walls[5] = hinge.panel(1.);
    assert_eq!(
        path(&walls, inside, outside, 0.2, 0.).unwrap(),
        vec![outside]
    );
    walls[5] = hinge.panel(0.);
    assert!(path(&walls, inside, outside, 0.2, 0.).is_none());
}
#[test]
fn hinge_panel_tracks_open_close_reverse_and_freeze() {
    let door = Hinge {
        pivot: [0., 0.],
        length: 2.,
        thickness: 0.1,
        height: 3.,
        closed: 0.,
        swing: -std::f32::consts::FRAC_PI_2,
    };
    let closed = door.panel(0.);
    let half = door.panel(0.5);
    let open = door.panel(1.);
    close(closed.center[0], 1.);
    close(open.center[1], -1.);
    close(half.center[0], std::f32::consts::FRAC_1_SQRT_2);
    assert!(!clear(&[closed], [1., -0.5], [1., 0.5], 0., 1.));
    assert!(clear(&[open], [1., -0.5], [1., 0.5], 0., 1.));
    assert!(half.blocks_disc(half.center, 0.2, 1.));
    assert!(half.blocks_segment([0., -1.], [1., 0.], 0., 1.));
    let reverse = door.panel(0.5);
    assert_eq!(half.center, reverse.center);
    assert_eq!(half.angle, reverse.angle);
    close(door.panel(-1.).angle, closed.angle);
    close(door.panel(2.).angle, open.angle);
}

#[test]
fn invalid_spatial_queries_fail_closed_and_keep_start() {
    let start = [4., 4.];
    let end = [6., 5.];
    let invalid = Barrier {
        height: f32::NAN,
        ..wall([0.; 2], [1.; 2], 0.)
    };
    assert!(!free(&[invalid], start, 0., 0.));
    assert!(!clear(&[invalid], start, end, 0., 0.));
    assert_eq!(clip(&[invalid], start, end, 0., 0.), start);
    assert_eq!(slide(&[invalid], start, [2., 1.], 0., 0.), start);
    assert!(path(&[invalid], start, end, 0., 0.).is_none());
    assert!(!free(&[], [f32::NAN, 4.], 0., 0.));
    assert!(!clear(&[], start, end, -1., 0.));
    assert!(!clear(&[], start, end, 1., -1.));
    assert_eq!(slide(&[], start, [f32::INFINITY, 1.], 0., 0.), start);
    assert_eq!(clip(&[], start, end, 0., 0.), end);
    assert_eq!(path(&[], start, start, 0., 0.), Some(vec![]));
    assert_eq!(slide(&[], start, [2., 1.], 0., 0.), end);
}

#[test]
fn swept_disc_grazes_rounded_corner_without_passing_through() {
    let b = wall([0.; 2], [1.; 2], 0.);
    let from = [-3., 1.8];
    let end = [3., 1.8];
    assert!(!clear(&[b], from, end, 1., 0.));
    let actual = clip(&[b], from, end, 1., 0.);
    assert!(actual[0] < -1.6 && actual[0] > -1.61, "{actual:?}");
    assert!(free(&[b], actual, 1., 0.));
    assert!(clear(&[b], from, actual, 1., 0.));
    assert!(!clear(&[b], [-3., 2.], [3., 2.], 1., 0.));
    assert!(clear(&[b], [-3., 2.001], [3., 2.001], 1., 0.));
}

#[test]
fn ten_routes_with_district_scale_obstacle_count() {
    let mut walls = vec![wall([0., 0.], [0.3, 7.], 0.1)];
    for x in 0..11 {
        for y in 0..10 {
            if x == 5 && (4..=5).contains(&y) {
                continue;
            }
            walls.push(wall(
                [(x as f32 - 5.) * 8., (y as f32 - 4.5) * 4.],
                [1.2, 1.1],
                0.,
            ));
        }
    }
    assert_eq!(walls.len(), 109);
    for actor in 0..10 {
        let start = [-4., -2.0 + actor as f32 * 0.4];
        let end = [4., -2.0 + actor as f32 * 0.4];
        let route = path(&walls, start, end, 0.2, 0.).unwrap();
        assert!(route.len() > 1);
        let mut previous = start;
        for waypoint in route {
            assert!(clear(&walls, previous, waypoint, 0.2, 0.));
            previous = waypoint;
        }
        assert_eq!(previous, end);
    }
}

#[test]
fn separated_large_layout_and_reopened_thin_gaps() {
    let mut walls = Vec::new();
    for x in 0..10 {
        for y in 0..10 {
            walls.push(wall(
                [12. + 3. * x as f32, 12. + 3. * y as f32],
                [0.6; 2],
                0.2,
            ));
        }
    }
    // Tiny jamb gaps are too narrow for the actor but transparent to a sight ray.
    walls.extend([
        wall([0., -2.], [2., 0.05], 0.),
        wall([0., 2.], [2., 0.05], 0.),
        wall([-2., 0.], [0.05, 2.], 0.),
        wall([2., -1.05], [0.05, 0.95], 0.),
        wall([2., 1.05], [0.05, 0.95], 0.),
    ]);
    let start = [1., 0.];
    let goal = [3., 0.];
    assert!(clear(&walls, start, goal, 0., 0.));
    assert!(path(&walls, start, goal, 0.3, 0.).is_none());
    assert!(path(&walls, goal, start, 0.3, 0.).is_none());
    assert_eq!(path(&walls, start, goal, 0., 0.).unwrap(), vec![goal]);
    // Move a segment to open a wide gap. A route must become available again.
    walls[104].center[1] += 0.7;
    let route = path(&walls, start, goal, 0.3, 0.).unwrap();
    let mut previous = start;
    for waypoint in route {
        assert!(clear(&walls, previous, waypoint, 0.3, 0.));
        previous = waypoint;
    }
    assert_eq!(previous, goal);
}

#[test]
fn cached_routes_match_uncached_routes_and_invalidate_on_query_changes() {
    let mut cache = RouteCache::default();
    let mut walls = vec![
        wall([0., 0.], [0.3, 7.], 0.1),
        wall([-3., 5.], [1.2, 0.5], -0.2),
        wall([2., -4.], [0.7, 1.2], 0.3),
    ];
    for actor in 0..16 {
        let start = [-4., -2. + actor as f32 * 0.25];
        let goal = [4., 0.5];
        let expected = path(&walls, start, goal, 0.2, 0.);
        assert!(expected.as_ref().is_some_and(|r| r.len() > 1));
        assert_eq!(cache.path(&walls, start, goal, 0.2, 0.), expected);
        for point in expected.unwrap() {
            // A query endpoint can also be a generated graph node.
            assert_eq!(
                cache.path(&walls, point, goal, 0.2, 0.),
                path(&walls, point, goal, 0.2, 0.)
            );
        }
    }
    let start = [-4., 0.];
    let goal = [4., 0.5];
    for (radius, height) in [(0., 0.), (0.2, 0.), (0.6, 0.), (0.2, 99.)] {
        assert_eq!(
            cache.path(&walls, start, goal, radius, height),
            path(&walls, start, goal, radius, height)
        );
    }
    walls[0].angle += 0.6;
    walls[1].center[0] += 0.7;
    walls[2].half[1] -= 0.3;
    walls[0].height = 0.;
    walls.reverse();
    for height in [0., 0.1] {
        assert_eq!(
            cache.path(&walls, start, goal, 0.2, height),
            path(&walls, start, goal, 0.2, height)
        );
    }
    walls.pop();
    assert_eq!(
        cache.path(&walls, start, goal, 0.2, 0.),
        path(&walls, start, goal, 0.2, 0.)
    );
}

#[test]
fn cached_routes_match_closed_room_and_moving_door() {
    let mut cache = RouteCache::default();
    let door = Hinge {
        pivot: [-1., 0.],
        length: 2.,
        thickness: 0.1,
        height: 3.,
        closed: 0.,
        swing: std::f32::consts::FRAC_PI_2,
    };
    let mut walls = vec![
        wall([0., -4.], [4., 0.15], 0.),
        wall([-4., -2.], [0.15, 2.], 0.),
        wall([4., -2.], [0.15, 2.], 0.),
        wall([-2.5, 0.], [1.5, 0.15], 0.),
        wall([2.5, 0.], [1.5, 0.15], 0.),
        door.panel(0.),
    ];
    for openness in [0., 0.5, 1., 0.5, 0.] {
        walls[5] = door.panel(openness);
        for x in [-0.2, 0., 0.2] {
            let start = [x, -2.];
            let goal = [0., 2.];
            let expected = path(&walls, start, goal, 0.2, 0.);
            if openness == 0. {
                assert!(expected.is_none());
            }
            assert_eq!(cache.path(&walls, start, goal, 0.2, 0.), expected);
            assert_eq!(
                cache.path(&walls, goal, start, 0.2, 0.),
                path(&walls, goal, start, 0.2, 0.)
            );
        }
    }
}

#[test]
fn cached_routes_match_invalid_extreme_and_coincident_inputs() {
    let tiny = f32::from_bits(1);
    let mut cache = RouteCache::default();
    let walls = [wall([0., 0.], [1., 1.], 0.)];
    let invalid = [Barrier {
        angle: f32::NAN,
        ..walls[0]
    }];
    let large = [wall([0., 0.], [f32::MAX, tiny], 0.)];
    let many = vec![wall([0., 0.], [1., 1.], 0.); 257];
    for walls in [&walls[..], &invalid, &large, &[], &many, &walls] {
        for (start, end, radius, height) in [
            ([-3., 0.], [3., 0.], 0.2, 0.),
            ([-3., -0.], [3., tiny], tiny, -0.),
            ([-3., 0.], [-3., -0.], 0., 0.),
            ([0., 0.], [0., 0.], 0., 0.),
            ([tiny, 2.], [0., 2.], tiny, 0.),
            ([f32::NAN, 0.], [3., 0.], 0., 0.),
            ([-3., 0.], [f32::INFINITY, 0.], 0., 0.),
            ([-3., 0.], [3., 0.], -1., 0.),
            ([-3., 0.], [3., 0.], 0., f32::NAN),
        ] {
            let bits = |route: Option<Vec<[f32; 2]>>| {
                route.map(|r| {
                    r.into_iter()
                        .map(|p| p.map(f32::to_bits))
                        .collect::<Vec<_>>()
                })
            };
            assert_eq!(
                bits(cache.path(walls, start, end, radius, height)),
                bits(path(walls, start, end, radius, height))
            );
        }
    }
}

#[test]
fn finite_local_poses_can_exceed_transform_and_skin_matrix_ranges() {
    let large = LocalPose {
        scale: [f32::MAX; 3],
        ..pose([0.; 3])
    };
    let rig = Rig::new(vec![None, Some(0)], vec![(1, ID)]).unwrap();
    assert!(rig.skin(&[large, pose([0.; 3])]).is_ok());
    assert!(rig.skin(&[large; 2]).is_err());

    let mut parents = vec![None];
    parents.extend((0..8).map(Some));
    let rig = Rig::new(parents, vec![(8, ID)]).unwrap();
    assert!(rig.skin(&[large; 9]).is_err());
}

#[test]
fn tangent_frames_reject_non_finite_and_degenerate_normals() {
    let triangle = [[0., 0., 0.], [2., 0., 0.], [0., 3., 0.]];
    let uvs = [[0., 0.], [1., 0.], [0., 1.]];
    for normal in [
        [0., 0., f32::NAN],
        [0., 0., f32::INFINITY],
        [1., 0., 0.], // Parallel to the texture tangent.
        [0., 1., 0.], // Handedness cannot be determined.
    ] {
        let normals = [[0., 0., 1.], normal, [0., 0., 1.]];
        assert!(tangent_basis(triangle, normals, uvs).is_err());
    }
}

#[test]
fn narrow_diagonal_passage_uses_rounded_corner_clearance() {
    // The square offset of the central pillar reaches into the diagonal wall.
    // A radius-one disc still has room to trace the actual rounded corner.
    let walls = [
        wall([0., 0.], [1., 1.], 0.),
        wall([-1., 1.], [0.1, 4.], 0.),
        wall([1., -1.], [4., 0.1], 0.),
        wall([2.6, 2.6], [4.5, 0.1], -std::f32::consts::FRAC_PI_4),
    ];
    let start = [0.5, 2.1];
    let goal = [2.1, 0.5];
    let radius = 1.;
    assert!(free(&walls, start, radius, 0.));
    assert!(free(&walls, goal, radius, 0.));
    assert!(!clear(&walls, start, goal, radius, 0.));
    let route = path(&walls, start, goal, radius, 0.).unwrap();
    assert!(route.len() > 1);
    let mut cache = RouteCache::default();
    for _ in 0..2 {
        assert_eq!(
            cache.path(&walls, start, goal, radius, 0.),
            Some(route.clone())
        );
    }
    let mut previous = start;
    for waypoint in route {
        assert_ne!(waypoint, previous);
        assert!(clear(&walls, previous, waypoint, radius, 0.));
        previous = waypoint;
    }
    assert_eq!(previous, goal);
}
