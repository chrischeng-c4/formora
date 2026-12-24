//! The example of docs/operations.md. A test below keeps the page equal to this file.
// example: start
use formora::error::{Code, Error, quoted};
use formora::operation::{EditContext, Operation, Project, RegistrationError, Registry, Result};
use formora::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Raise {
    /// The entity to move.
    id: String,
    /// Distance along the Z axis of its parent, in metres. Negative values move it down.
    #[serde(default = "one")]
    height: f64,
}

fn one() -> f64 {
    1.0
}

#[derive(Serialize, JsonSchema)]
struct Raised {
    /// The new translation in metres.
    translation: [f64; 3],
}

fn raise(cx: &mut EditContext, input: Raise) -> Result<Raised> {
    let Some(entity) = cx.scene_mut().entities.get_mut(&input.id) else {
        let message = format!("entity {} does not exist", quoted(&input.id));
        return Err(Error::new(Code::EntityNotFound, "/id", message));
    };
    entity.transform.translation[2] += input.height;
    let translation = entity.transform.translation;
    Ok(Raised { translation })
}

fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = json!({"id": "box", "kind": "cube"});
    registry.add(
        Operation::edit("scene.raise", "Move an entity up or down", raise).example_after(
            [("scene.create", cube)],
            json!({"id": "box", "height": 0.5}),
        ),
    )
}

#[test]
fn raise_moves_along_z() {
    let mut registry = formora::operations::registry().unwrap();
    register(&mut registry).unwrap();
    let mut scene = Scene::default();
    for (name, input) in [
        ("scene.create", json!({"id": "box", "kind": "cube"})),
        ("scene.raise", json!({"id": "box", "height": 0.5})),
    ] {
        let project = Project {
            scene: &scene,
            path: None,
        };
        scene = registry
            .run(name, input, Some(project))
            .unwrap()
            .scene
            .unwrap();
    }
    assert_eq!(scene.entities["box"].transform.translation, [0.0, 0.0, 0.5]);
    assert_eq!(scene.revision, 2);
}
// example: end

#[test]
fn the_page_shows_this_example() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let page = std::fs::read_to_string(format!("{root}/docs/operations.md")).unwrap();
    let source = include_str!("operation_example.rs");
    let example = source
        .split_once("// example: start\n")
        .and_then(|(_, rest)| rest.split_once("// example: end\n"))
        .unwrap()
        .0;
    assert!(
        page.contains(&format!("```rust\n{example}```\n")),
        "copy the example to docs/operations.md"
    );
}

#[test]
fn the_example_follows_every_rule_of_the_registry() {
    let mut registry = formora::operations::registry().unwrap();
    register(&mut registry).unwrap();
    assert_eq!(registry.audit(), Vec::<String>::new());
}
