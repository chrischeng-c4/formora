//! World transforms, checked against rotations computed point by point here.
use formora::scene::{Command, Editor, Entity, EntityKind, Scene, Transform};
use formora::transforms::{
    self, Channels, Delta, EulerOrder, MAX_PARENT_DEPTH, Precision, RotationAngles, RotationMode,
    TransformRotation,
};
use glam::DMat4;
use serde_json::json;
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};

const POINTS: [[f64; 3]; 4] = [[0., 0., 0.], [1., 0., 0.], [0.2, -0.3, 0.4], [-5., 7., 11.]];
const ORDERS: [(EulerOrder, RotationMode, [usize; 3]); 6] = [
    (EulerOrder::Xyz, RotationMode::Xyz, [0, 1, 2]),
    (EulerOrder::Xzy, RotationMode::Xzy, [0, 2, 1]),
    (EulerOrder::Yxz, RotationMode::Yxz, [1, 0, 2]),
    (EulerOrder::Yzx, RotationMode::Yzx, [1, 2, 0]),
    (EulerOrder::Zxy, RotationMode::Zxy, [2, 0, 1]),
    (EulerOrder::Zyx, RotationMode::Zyx, [2, 1, 0]),
];

/// Turn a point about one coordinate axis, counterclockwise when seen from its positive end.
fn about(mut p: [f64; 3], axis: usize, angle: f64) -> [f64; 3] {
    let (s, c) = angle.sin_cos();
    let (j, k) = ((axis + 1) % 3, (axis + 2) % 3);
    (p[j], p[k]) = (c * p[j] - s * p[k], s * p[j] + c * p[k]);
    p
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
/// Rodrigues' rotation formula.
fn rodrigues(p: [f64; 3], axis: [f64; 3], angle: f64) -> [f64; 3] {
    let length = axis.iter().map(|n| n * n).sum::<f64>().sqrt();
    let k = axis.map(|n| n / length);
    let (s, c) = angle.sin_cos();
    let kxp = cross(k, p);
    let dot: f64 = (0..3).map(|i| k[i] * p[i]).sum();
    std::array::from_fn(|i| p[i] * c + kxp[i] * s + k[i] * dot * (1. - c))
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] + b[i])
}
fn multiply(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] * b[i])
}
fn assert_maps(matrix: DMat4, expected: impl Fn([f64; 3]) -> [f64; 3]) {
    for point in POINTS {
        let actual = matrix.transform_point3(point.into()).to_array();
        let expected = expected(point);
        for i in 0..3 {
            assert!(
                (actual[i] - expected[i]).abs() <= 1e-12 * 100.,
                "{point:?}: {actual:?} != {expected:?}"
            );
        }
    }
}
fn entity(parent: Option<&str>, transform: Transform) -> Entity {
    Entity {
        name: "Entity".into(),
        parent: parent.map(str::to_owned),
        transform,
        content: EntityKind::Empty,
    }
}
fn scene(entities: impl IntoIterator<Item = (String, Entity)>) -> Scene {
    Scene {
        entities: entities.into_iter().collect(),
        ..Scene::default()
    }
}

#[test]
fn every_euler_order_turns_about_the_named_axes_in_sequence() {
    let angles = [0.31, -0.27, 0.43];
    for (order, _, axes) in ORDERS {
        let transform = Transform {
            translation: [0.17, -0.23, 0.31],
            rotation: TransformRotation::Authored(RotationAngles::Euler { angles, order }),
            scale: [1.2, -0.7, 1.1],
            ..Transform::default()
        };
        assert_maps(transforms::local_matrix(&transform).unwrap(), |p| {
            let scaled = multiply(p, transform.scale);
            let turned = axes
                .into_iter()
                .fold(scaled, |p, axis| about(p, axis, angles[axis]));
            add(turned, transform.translation)
        });
    }
}

#[test]
fn quaternions_and_axis_angles_follow_the_rotation_formula() {
    let axis = [1., -2., 0.5];
    let angle = 1.1;
    let length = axis.iter().map(|n| n * n).sum::<f64>().sqrt();
    let (s, c) = (angle / 2.0_f64).sin_cos();
    let q = [
        axis[0] / length * s,
        axis[1] / length * s,
        axis[2] / length * s,
        c,
    ];
    let channels = |mode| Channels {
        mode,
        euler: [9.; 3],
        quaternion_wxyz: [3. * q[3], 3. * q[0], 3. * q[1], 3. * q[2]],
        axis_angle: [angle, axis[0], axis[1], axis[2]],
    };
    for rotation in [
        TransformRotation::Quaternion(q),
        TransformRotation::Authored(RotationAngles::AxisAngle {
            axis,
            radians: angle,
        }),
        TransformRotation::Authored(RotationAngles::Channels {
            channels: channels(RotationMode::Quaternion),
        }),
        TransformRotation::Authored(RotationAngles::Channels {
            channels: channels(RotationMode::AxisAngle),
        }),
    ] {
        let transform = Transform {
            rotation,
            ..Transform::default()
        };
        assert_maps(transforms::local_matrix(&transform).unwrap(), |p| {
            rodrigues(p, axis, angle)
        });
    }
}

#[test]
fn channels_use_only_the_active_mode() {
    let euler = [0.4, 0.2, -0.7];
    for (_, mode, axes) in ORDERS {
        let transform = Transform {
            rotation: TransformRotation::Authored(RotationAngles::Channels {
                channels: Channels {
                    mode,
                    euler,
                    quaternion_wxyz: [0.; 4],
                    axis_angle: [0.; 4],
                },
            }),
            ..Transform::default()
        };
        assert_maps(transforms::local_matrix(&transform).unwrap(), |p| {
            axes.into_iter().fold(p, |p, a| about(p, a, euler[a]))
        });
    }
    // An active channel without a direction leaves the object unrotated.
    for mode in [RotationMode::Quaternion, RotationMode::AxisAngle] {
        let transform = Transform {
            rotation: TransformRotation::Authored(RotationAngles::Channels {
                channels: Channels {
                    mode,
                    euler,
                    quaternion_wxyz: [0.; 4],
                    axis_angle: [1., 0., 0., 0.],
                },
            }),
            ..Transform::default()
        };
        assert_maps(transforms::local_matrix(&transform).unwrap(), |p| p);
    }
}

#[test]
fn delta_channels_apply_after_the_normal_rotation_in_the_same_mode() {
    let delta = Delta {
        translation: [0.25, -0.5, 1.],
        euler: [0.4, 0.2, -0.7],
        quaternion_wxyz: [-2., 0., 0., -2.],
        scale: [-2., 0.5, 3.],
    };
    let base = Transform {
        translation: [1., 2., 3.],
        scale: [2., 3., 4.],
        delta,
        ..Transform::default()
    };
    let scale = multiply(base.scale, delta.scale);
    let offset = add(base.translation, delta.translation);
    let angles = [0.31, -0.27, 0.43];
    for (order, _, axes) in ORDERS {
        let transform = Transform {
            rotation: TransformRotation::Authored(RotationAngles::Euler { angles, order }),
            ..base.clone()
        };
        assert_maps(transforms::local_matrix(&transform).unwrap(), |p| {
            let p = multiply(p, scale);
            let p = axes.into_iter().fold(p, |p, a| about(p, a, angles[a]));
            let p = axes.into_iter().fold(p, |p, a| about(p, a, delta.euler[a]));
            add(p, offset)
        });
    }
    // (-2, 0, 0, -2) has no unit length and is a quarter turn about Z.
    let quaternion = Transform {
        rotation: [FRAC_1_SQRT_2, 0., 0., FRAC_1_SQRT_2].into(),
        ..base.clone()
    };
    assert_maps(transforms::local_matrix(&quaternion).unwrap(), |p| {
        let p = about(multiply(p, scale), 0, FRAC_PI_2);
        add(about(p, 2, FRAC_PI_2), offset)
    });
    // The format has no axis-angle delta, so only translation and scale apply.
    let axis_angle = Transform {
        rotation: TransformRotation::Authored(RotationAngles::AxisAngle {
            axis: [0., 0., 5.],
            radians: FRAC_PI_2,
        }),
        ..base
    };
    assert_maps(transforms::local_matrix(&axis_angle).unwrap(), |p| {
        add(about(multiply(p, scale), 2, FRAC_PI_2), offset)
    });
}

#[test]
fn parents_compose_from_the_root_down_whatever_the_id_order() {
    let root = Transform {
        translation: [10., 0., 0.],
        rotation: [0., 0., FRAC_1_SQRT_2, FRAC_1_SQRT_2].into(),
        scale: [2., 1., 1.],
        ..Transform::default()
    };
    let middle = Transform {
        translation: [1., 2., 3.],
        rotation: TransformRotation::Authored(RotationAngles::Euler {
            angles: [0.3, 0., 0.],
            order: EulerOrder::Xyz,
        }),
        ..Transform::default()
    };
    let leaf = Transform {
        scale: [1., -1., 0.],
        ..Transform::default()
    };
    let scene = scene([
        ("z_root".into(), entity(None, root)),
        ("m_middle".into(), entity(Some("z_root"), middle)),
        ("a_leaf".into(), entity(Some("m_middle"), leaf)),
    ]);
    let expected = |p| {
        let p = multiply(p, [1., -1., 0.]);
        let p = add(about(p, 0, 0.3), [1., 2., 3.]);
        add(
            about(multiply(p, [2., 1., 1.]), 2, FRAC_PI_2),
            [10., 0., 0.],
        )
    };
    assert_maps(
        transforms::world_matrices(&scene).unwrap()["a_leaf"],
        expected,
    );
    assert_maps(
        transforms::world_matrix(&scene, "a_leaf").unwrap(),
        expected,
    );
    assert!(
        transforms::world_matrix(&scene, "nobody")
            .unwrap_err()
            .0
            .contains("nobody")
    );
}

#[test]
fn a_stored_parent_inverse_sits_between_the_parent_and_the_child() {
    let mut scene = scene([
        (
            "parent".into(),
            entity(
                None,
                Transform {
                    translation: [1., 0., 0.],
                    scale: [2.; 3],
                    ..Transform::default()
                },
            ),
        ),
        (
            "child".into(),
            entity(
                Some("parent"),
                Transform {
                    translation: [0., 1., 0.],
                    ..Transform::default()
                },
            ),
        ),
    ]);
    let context = json!({"states":{"child":{"parent_inverse":
        [[1.,0.,0.,5.],[0.,1.,0.,6.],[0.,0.,3.,7.],[0.,0.,0.,1.]]}}});
    scene.object_context = Some(context.clone());
    let expected = |p: [f64; 3]| {
        let p = add(p, [0., 1., 0.]);
        let p = [p[0] + 5., p[1] + 6., 3. * p[2] + 7.];
        add(p.map(|n| 2. * n), [1., 0., 0.])
    };
    assert_maps(
        transforms::world_matrices(&scene).unwrap()["child"],
        expected,
    );

    // Without a parent there is nothing to invert.
    scene.entities.get_mut("child").unwrap().parent = None;
    assert_maps(transforms::world_matrices(&scene).unwrap()["child"], |p| {
        add(p, [0., 1., 0.])
    });

    for bad in [
        json!([[1., 0., 0., 0.]]),
        json!([
            [1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., 1., 0.],
            [0., 0., 1., 1.]
        ]),
        json!("identity"),
    ] {
        let mut context = context.clone();
        context["states"]["child"]["parent_inverse"] = bad;
        scene.object_context = Some(context);
        let error = scene.validate().unwrap_err().0;
        assert!(
            error.contains("child") && error.contains("parent_inverse"),
            "{error}"
        );
    }

    // A new entity with a used ID must not inherit the placement of the old one.
    scene.object_context = Some(context);
    let mut editor = Editor::new(scene).unwrap();
    editor
        .apply(&[Command::DeleteEntity { id: "child".into() }], None)
        .unwrap();
    assert_eq!(editor.scene().object_context, Some(json!({"states":{}})));
}

#[test]
fn cycles_missing_parents_and_excess_depth_name_the_entity() {
    let chain = |count: usize| {
        scene((0..count).map(|i| {
            let parent = (i > 0).then(|| format!("e{:05}", i - 1));
            let step = Transform {
                translation: [1., 0., 0.],
                ..Transform::default()
            };
            (format!("e{i:05}"), entity(parent.as_deref(), step))
        }))
    };
    let deepest = chain(MAX_PARENT_DEPTH + 1);
    let world = transforms::world_matrices(&deepest).unwrap();
    assert_eq!(
        world[&format!("e{MAX_PARENT_DEPTH:05}")].w_axis.x,
        (MAX_PARENT_DEPTH + 1) as f64
    );
    let error = chain(MAX_PARENT_DEPTH + 2).validate().unwrap_err().0;
    assert!(
        error.contains(&format!("e{:05}", MAX_PARENT_DEPTH + 1)) && error.contains("depth"),
        "{error}"
    );

    let mut cycle = chain(4);
    cycle.entities.get_mut("e00001").unwrap().parent = Some("e00003".into());
    let error = cycle.validate().unwrap_err().0;
    assert!(
        error.contains("parent cycle") && error.contains("e0000"),
        "{error}"
    );
    assert!(transforms::world_matrix(&cycle, "e00002").is_err());

    let mut missing = chain(2);
    missing.entities.get_mut("e00001").unwrap().parent = Some("ghost".into());
    let error = missing.validate().unwrap_err().0;
    assert!(
        error.contains("ghost") && error.contains("e00001"),
        "{error}"
    );
}

#[test]
fn invalid_channels_are_rejected_even_when_inactive() {
    let valid = scene([("target".into(), entity(None, Transform::default()))]);
    let mut bad = Vec::new();
    let mut t = Transform::default();
    t.delta.euler[0] = f64::NAN;
    bad.push(t);
    bad.push(Transform {
        rotation: [0., 0., -2., -2.].into(),
        ..Transform::default()
    });
    bad.push(Transform {
        rotation: TransformRotation::Authored(RotationAngles::AxisAngle {
            axis: [0.; 3],
            radians: 1.,
        }),
        ..Transform::default()
    });
    bad.push(Transform {
        rotation: TransformRotation::Authored(RotationAngles::Euler {
            angles: [0., f64::INFINITY, 0.],
            order: EulerOrder::Zyx,
        }),
        ..Transform::default()
    });
    let mut t = Transform::default();
    t.translation[0] = 1e308;
    t.delta.translation[0] = 1e308;
    bad.push(t);
    for transform in bad {
        let mut editor = Editor::new(valid.clone()).unwrap();
        let error = editor
            .apply(
                &[Command::SetTransform {
                    id: "target".into(),
                    transform,
                }],
                Some(0),
            )
            .unwrap_err();
        assert!(error.0.contains("target"), "{error}");
        assert_eq!(editor.scene(), &valid);
    }
}

#[test]
fn old_transform_json_stays_free_of_new_fields_and_authored_modes_round_trip() {
    let old = json!({"translation":[1.000000000003,2.0,3.0],"rotation":[0.0,0.0,0.0,1.0],"scale":[1.0,1.0,1.0]});
    let transform: Transform = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(transform.precision, Precision::F64);
    assert_eq!(serde_json::to_value(&transform).unwrap(), old);

    for rotation in [
        json!({"kind":"euler","angles":[0.1,0.2,0.3],"order":"zxy"}),
        json!({"kind":"axis_angle","axis":[0.0,0.0,5.0],"radians":0.5}),
        json!({"kind":"channels","channels":{"mode":"axis_angle","euler":[0.1,0.2,0.3],"quaternion_wxyz":[2.0,0.0,0.0,2.0],"axis_angle":[0.5,0.0,3.0,4.0]}}),
    ] {
        let mut value = old.clone();
        value["rotation"] = rotation;
        value["precision"] = json!("f32");
        value["delta"] = json!({"translation":[0.0,-0.0,0.0],"euler":[0.0,0.0,0.0],"quaternion_wxyz":[1.0,0.0,0.0,0.0],"scale":[1.0,1.0,1.0]});
        let transform: Transform = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&transform).unwrap(), value);
    }
    let default_order: TransformRotation =
        serde_json::from_value(json!({"kind":"euler","angles":[0,0,1]})).unwrap();
    assert_eq!(
        default_order,
        TransformRotation::Authored(RotationAngles::Euler {
            angles: [0., 0., 1.],
            order: EulerOrder::Xyz
        })
    );
    // A wrong rotation says what is wrong, not only that no form matched.
    let error =
        serde_json::from_value::<TransformRotation>(json!({"kind":"euler","angel":[0,0,1]}))
            .unwrap_err()
            .to_string();
    assert!(error.contains("angel"), "{error}");
}
