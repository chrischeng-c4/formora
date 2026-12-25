//! Validation tests for `formora_core::game`.
use formora_core::game::{
    Axis, CompareOp, EndCondition, EntityGameComponents, GameValue, MAX_END_CONDITIONS,
    MAX_GAME_VARIABLES, MAX_TICKS, MAX_VALUE, RandomComponent, VelocityComponent, normalize_f64,
};
use formora_core::scene::{Entity, EntityKind, Geometry, Scene, Transform};
use serde_json::json;

fn scene_with_cube(id: &str) -> Scene {
    let mut s = Scene::default();
    s.entities.insert(
        id.into(),
        Entity {
            name: id.into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Cube {
                    size: [1.0, 1.0, 1.0],
                },
                material: None,
            },
        },
    );
    s
}

#[test]
fn game_value_and_helpers() {
    assert_eq!(normalize_f64(-0.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(normalize_f64(2.5), 2.5);

    assert!(GameValue::from_json(&json!(true)).unwrap().is_valid());
    assert_eq!(GameValue::from_json(&json!(3)).unwrap().as_f64(), Some(3.0));
    assert_eq!(
        GameValue::from_json(&json!(-0.0))
            .unwrap()
            .to_canonical_json(),
        json!(0.0)
    );
    assert_eq!(GameValue::from_json(&json!("hi")).unwrap().as_f64(), None);
    assert_eq!(GameValue::Bool(false).as_f64(), None);
    assert!(GameValue::from_json(&json!([])).is_err());
    assert!(GameValue::from_json(&json!(1e12)).is_err());
    assert!(!GameValue::Float(f64::NAN).is_valid());
    assert_eq!(GameValue::Float(-0.0).normalized(), GameValue::Float(0.0));

    assert!(CompareOp::Eq.evaluate(1.0, 1.0 + 1e-13));
    assert!(CompareOp::Gt.evaluate(2.0, 1.0));
    assert!(CompareOp::Gte.evaluate(1.0, 1.0));
    assert!(CompareOp::Lt.evaluate(1.0, 2.0));
    assert!(CompareOp::Lte.evaluate(2.0, 2.0));
    assert_eq!(
        (Axis::X.index(), Axis::Y.index(), Axis::Z.index()),
        (0, 1, 2)
    );
}

#[test]
fn validates_rules_and_components() {
    let mut s = scene_with_cube("crate");
    for i in 0..=MAX_GAME_VARIABLES {
        s.game
            .rules
            .variables
            .insert(format!("v{i}"), GameValue::Int(i as i64));
    }
    assert!(s.validate().is_err());
    s.game.rules.variables.clear();
    s.game
        .rules
        .variables
        .insert("bad id".into(), GameValue::Int(1));
    assert!(s.validate().is_err());
    s.game.rules.variables.clear();

    for i in 0..=MAX_END_CONDITIONS {
        s.game.rules.end_conditions.insert(
            format!("c{i}"),
            EndCondition::MaxTicks {
                ticks: 10,
                outcome: "done".into(),
            },
        );
    }
    assert!(s.validate().is_err());
    s.game.rules.end_conditions.clear();

    for (id, cond) in [
        (
            "bad id",
            EndCondition::MaxTicks {
                ticks: 1,
                outcome: "ok".into(),
            },
        ),
        (
            "c",
            EndCondition::MaxTicks {
                ticks: MAX_TICKS + 1,
                outcome: "ok".into(),
            },
        ),
        (
            "c",
            EndCondition::VariableEquals {
                variable: "bad id".into(),
                value: GameValue::Int(1),
                outcome: "ok".into(),
            },
        ),
        (
            "c",
            EndCondition::VariableCompare {
                variable: "v".into(),
                op: CompareOp::Gt,
                value: MAX_VALUE * 2.0,
                outcome: "ok".into(),
            },
        ),
        (
            "c",
            EndCondition::EntityPosition {
                entity: "ghost".into(),
                axis: Axis::X,
                op: CompareOp::Gt,
                value: 1.0,
                outcome: "ok".into(),
            },
        ),
    ] {
        s.game.rules.end_conditions.clear();
        s.game.rules.end_conditions.insert(id.into(), cond);
        assert!(s.validate().is_err(), "{id}");
    }
    s.game.rules.end_conditions.clear();

    // Missing entity in components.
    s.game
        .components
        .insert("ghost".into(), EntityGameComponents::default());
    assert!(s.validate().is_err());
    s.game.components.clear();

    // Invalid velocity, random, and entity variables.
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            velocity: Some(VelocityComponent {
                linear: [f64::INFINITY, 0.0, 0.0],
                angular: [0.0; 3],
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            random: Some(RandomComponent {
                stream_id: "s".into(),
                min: 5.0,
                max: 1.0,
                variable: None,
            }),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    let mut vars = std::collections::BTreeMap::new();
    for i in 0..=MAX_GAME_VARIABLES {
        vars.insert(format!("v{i}"), GameValue::Int(0));
    }
    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            variables: vars,
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());

    s.game.components.insert(
        "crate".into(),
        EntityGameComponents {
            variables: std::collections::BTreeMap::from([("bad id".into(), GameValue::Int(0))]),
            ..EntityGameComponents::default()
        },
    );
    assert!(s.validate().is_err());
}
