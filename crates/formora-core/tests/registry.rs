//! The registry with a few operations of its own. See docs/operations.md.
use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, Effect, ExternalContext, Operation, Project, ProjectUse, QueryContext,
    RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{Annotation, Scene};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Note {
    /// What to write.
    text: String,
}

fn count(cx: &mut QueryContext, _: Nothing) -> Result<usize> {
    Ok(cx.scene()?.annotations.len())
}

fn add(cx: &mut EditContext, input: Note) -> Result<usize> {
    // The registry owns this number, so a handler cannot set it.
    cx.scene_mut().revision = 99;
    cx.scene_mut().annotations.push(Annotation {
        entity: None,
        position: [0.0; 3],
        text: input.text.clone(),
    });
    if input.text == "fail" {
        return Err(Error::new(Code::EntityNotFound, "/text", "told to fail").hint("do not"));
    }
    cx.warn(Warning {
        code: Code::UsdIgnored,
        message: "a warning".into(),
        path: "/annotations/0".into(),
    });
    Ok(cx.scene().annotations.len())
}

fn whereabouts(cx: &mut ExternalContext, _: Nothing) -> Result<Option<String>> {
    cx.scene()?;
    Ok(cx.project_path().map(|path| path.display().to_string()))
}

fn size(cx: &mut QueryContext, _: Nothing) -> Result<usize> {
    Ok(cx.registry().len())
}

fn nothing<I>(_: &mut QueryContext, _: I) -> Result<()> {
    Ok(())
}

fn counting(name: &str) -> Operation {
    Operation::query(name, "Count the notes", count).example(json!({}))
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for operation in [
        counting("note.count"),
        Operation::edit("note.add", "Write a note", add).example(json!({"text": "hello"})),
        Operation::external("note.where", "Tell where the notes are", whereabouts)
            .example(json!({})),
        Operation::query("all.size", "Count the operations", size)
            .without_project()
            .example(json!({})),
        Operation::query("note.check", "Count notes of a broken scene", count)
            .unchecked()
            .example_after([("note.add", json!({"text": "a"}))], json!({})),
    ] {
        registry.add(operation).unwrap();
    }
    registry
}

fn project(scene: &Scene) -> Option<Project<'_>> {
    Some(Project::of(scene))
}

#[test]
fn operations_are_listed_in_the_order_of_their_names() {
    let registry = registry();
    let names: Vec<_> = registry.iter().map(Operation::name).collect();
    assert_eq!(
        names,
        [
            "all.size",
            "note.add",
            "note.check",
            "note.count",
            "note.where"
        ]
    );
    assert_eq!(registry.len(), 5);
    assert!(!registry.is_empty());
    assert!(Registry::new().is_empty());
}

#[test]
fn an_operation_tells_what_was_registered() {
    let registry = registry();
    let check = registry.find("note.check").unwrap();
    assert_eq!((check.domain(), check.verb()), ("note", "check"));
    assert_eq!(check.summary(), "Count notes of a broken scene");
    let example = &check.examples()[0];
    assert_eq!(example.input, json!({}));
    assert_eq!(example.after[0].operation, "note.add");
    assert_eq!(example.after[0].input, json!({"text": "a"}));
    for (name, effect, project) in [
        ("note.check", Effect::Query, ProjectUse::Unchecked),
        ("note.count", Effect::Query, ProjectUse::Required),
        ("note.add", Effect::Edit, ProjectUse::Required),
        ("note.where", Effect::External, ProjectUse::Required),
        ("all.size", Effect::Query, ProjectUse::None),
    ] {
        let operation = registry.find(name).unwrap();
        assert_eq!((operation.effect(), operation.project()), (effect, project));
    }
    let add = registry.find("note.add").unwrap();
    let input = add.input_schema();
    assert_eq!(input["properties"]["text"]["description"], "What to write.");
    assert_eq!(input["required"], json!(["text"]));
    assert_eq!(add.output_schema()["type"], "integer");
}

#[test]
fn a_second_operation_of_one_name_is_refused() {
    let mut registry = registry();
    assert_eq!(
        registry.add(counting("note.count")),
        Err(RegistrationError::DuplicateName("note.count".into()))
    );
    assert_eq!(registry.len(), 5);
}

#[test]
fn names_are_a_domain_and_a_verb_in_snake_case() {
    for name in ["a.b", "render_queue.run", "mesh.primitive_ico_sphere"] {
        assert_eq!(Registry::new().add(counting(name)), Ok(()), "{name}");
    }
    for name in [
        "",
        ".",
        "mesh",
        "mesh.",
        ".bevel",
        "Mesh.bevel",
        "mesh.Bevel",
        "mesh.loop-cut",
        "mesh.loop__cut",
        "mesh._cut",
        "mesh.cut_",
        "_mesh.cut",
        "mesh.cut.all",
        "mesh.cut2",
        "mesh cut",
        "mesh.cut\n",
        "mesh.côte",
    ] {
        let expected = RegistrationError::InvalidName(name.into());
        assert_eq!(
            Registry::new().add(counting(name)),
            Err(expected),
            "{name:?}"
        );
    }
}

#[test]
fn a_summary_is_one_line_of_at_most_120_characters() {
    let add = |summary: &str| {
        let operation = Operation::query("note.count", summary, count).example(json!({}));
        Registry::new().add(operation)
    };
    // Characters count, not bytes.
    assert_eq!(add(&"é".repeat(120)), Ok(()));
    for summary in ["", "  ", "two\nlines", &"x".repeat(121)] {
        let expected = RegistrationError::InvalidSummary("note.count".into());
        assert_eq!(add(summary), Err(expected), "{summary:?}");
    }
}

#[test]
fn an_operation_needs_an_example_and_an_edit_needs_a_valid_project() {
    let bare = Operation::query("note.count", "Count the notes", count);
    let expected = RegistrationError::MissingExample("note.count".into());
    assert_eq!(Registry::new().add(bare), Err(expected));
    let edit = || Operation::edit("note.add", "Write", add).example(json!({"text": "a"}));
    for operation in [edit().without_project(), edit().unchecked()] {
        let error = Registry::new().add(operation).unwrap_err();
        assert_eq!(
            error,
            RegistrationError::InvalidProjectUse("note.add".into())
        );
        assert!(error.to_string().contains("note.add"));
    }
}

#[test]
fn an_edit_returns_a_new_scene_and_leaves_the_old_one() {
    let scene = Scene {
        revision: 7,
        ..Scene::default()
    };
    let outcome = registry()
        .run("note.add", json!({"text": "a"}), project(&scene))
        .unwrap();
    assert_eq!(outcome.result, json!(1));
    assert_eq!(outcome.warnings[0].message, "a warning");
    let after = outcome.scene.unwrap();
    assert_eq!((after.revision, after.annotations.len()), (8, 1));
    assert_eq!((scene.revision, scene.annotations.len()), (7, 0));
}

#[test]
fn a_query_and_an_external_operation_return_no_scene() {
    let scene = Scene::default();
    let registry = registry();
    let outcome = registry
        .run("note.count", json!({}), project(&scene))
        .unwrap();
    assert_eq!((outcome.scene, outcome.result), (None, json!(0)));
    let saved = Project {
        path: Some(Path::new("room.formora")),
        ..Project::of(&scene)
    };
    let outcome = registry.run("note.where", json!({}), Some(saved)).unwrap();
    assert_eq!(
        (outcome.scene, outcome.result),
        (None, json!("room.formora"))
    );
    let outcome = registry.run("all.size", json!({}), None).unwrap();
    assert_eq!(outcome.result, json!(5));
}

#[test]
fn the_error_of_a_handler_arrives_unchanged() {
    let error = registry()
        .run(
            "note.add",
            json!({"text": "fail"}),
            project(&Scene::default()),
        )
        .unwrap_err();
    assert_eq!(
        json!(error),
        json!({"code": "entity.not_found", "message": "told to fail", "path": "/text", "hint": "do not"})
    );
}

#[test]
fn an_edit_that_breaks_the_scene_fails() {
    // The scene format refuses a note without text.
    let error = registry()
        .run("note.add", json!({"text": " "}), project(&Scene::default()))
        .unwrap_err();
    assert_eq!((error.code, error.path.as_str()), (Code::SceneInvalid, ""));
    assert!(error.message.contains("annotation"), "{}", error.message);
}

#[test]
fn the_last_revision_cannot_be_raised() {
    let scene = Scene {
        revision: u64::MAX,
        ..Scene::default()
    };
    let error = registry()
        .run("note.add", json!({"text": "a"}), project(&scene))
        .unwrap_err();
    assert_eq!(error.code, Code::SceneInvalid);
}

#[test]
fn a_call_gets_the_project_that_its_operation_states() {
    let registry = registry();
    for (name, input) in [
        ("note.count", json!({})),
        ("note.where", json!({})),
        ("note.check", json!({})),
        ("note.add", json!({"text": "a"})),
    ] {
        let error = registry.run(name, input, None).unwrap_err();
        assert_eq!(error.code, Code::ProjectRequired, "{name}");
    }
    let broken = Scene {
        active_camera: Some("ghost".into()),
        ..Scene::default()
    };
    let error = registry
        .run("note.count", json!({}), project(&broken))
        .unwrap_err();
    assert_eq!(error.code, Code::SceneInvalid);
    let outcome = registry
        .run("note.check", json!({}), project(&broken))
        .unwrap();
    assert_eq!(outcome.result, json!(0));
}

#[test]
fn an_unknown_name_gets_close_ones() {
    let registry = registry();
    let error = registry.run("note.cuont", json!({}), None).unwrap_err();
    assert_eq!(
        (error.code, error.path.as_str()),
        (Code::OpNotFound, "/operation")
    );
    assert!(error.message.contains("note.cuont"));
    assert!(error.hint.contains("note.count"), "{}", error.hint);
    assert!(!error.hint.contains("all.size"), "{}", error.hint);
    // Nothing is close to these. The last one must not come back whole.
    for name in ["", "zzzzzzzzzzzz", &"é".repeat(100_000)] {
        let error = registry.find(name).err().unwrap();
        assert_eq!(error.code, Code::OpNotFound);
        assert!(error.hint.contains("ops list"), "{}", error.hint);
        assert!(error.message.len() < 1000);
    }
}

#[test]
fn wrong_input_never_reaches_the_handler() {
    let registry = registry();
    let scene = Scene::default();
    for (input, code, path) in [
        (json!({}), Code::InputInvalid, "/text"),
        (json!({"text": 1}), Code::InputInvalid, "/text"),
        (json!({"text": null}), Code::InputInvalid, "/text"),
        (
            json!({"text": "a", "txet": 1}),
            Code::InputUnknownField,
            "/txet",
        ),
        (
            json!({"text": "a", "a/b~": 1}),
            Code::InputUnknownField,
            "/a~1b~0",
        ),
        (json!([]), Code::InputInvalid, ""),
        (json!(null), Code::InputInvalid, ""),
    ] {
        let error = registry
            .run("note.add", input.clone(), project(&scene))
            .unwrap_err();
        assert_eq!((error.code, error.path.as_str()), (code, path), "{input}");
        assert!(!error.message.is_empty());
    }
}

#[test]
fn search_scores_the_name_then_the_summary_then_the_fields() {
    let registry = registry();
    let names = |domain, text| -> Vec<_> {
        let found = registry.search(domain, text).into_iter();
        found.map(Operation::name).collect()
    };
    // One has the word in its name (4), two in the summary (2).
    assert_eq!(
        names(None, "COUNT"),
        ["note.count", "all.size", "note.check"]
    );
    // Only an input field has it.
    assert_eq!(names(None, "text"), ["note.add"]);
    // Every word has to occur: 4 + 4, then 4 + 2.
    assert_eq!(names(None, "note count"), ["note.count", "note.check"]);
    assert_eq!(names(None, "note-count"), ["note.count", "note.check"]);
    assert_eq!(names(None, "note nowhere"), Vec::<&str>::new());
    assert_eq!(names(Some("all"), "count"), ["all.size"]);
    assert_eq!(names(Some("note"), "").len(), 4);
    assert_eq!(names(Some("not"), "").len(), 0);
}

#[test]
fn audit_accepts_good_operations() {
    assert_eq!(registry().audit(), Vec::<String>::new());
}

#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct Open {
    /// Text.
    text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Reserved {
    /// Text.
    project: Option<String>,
}

/// The command line reads the flags of these names itself.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Flags {
    /// Text.
    glb: Option<String>,
    /// Text.
    help: Option<String>,
    /// Text.
    request: Option<String>,
    /// Text.
    scene: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[allow(dead_code)]
struct Camel {
    /// Text.
    some_text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Undocumented {
    text: Option<String>,
}

#[test]
fn audit_names_each_mistake() {
    let empty = || json!({});
    for (operation, word) in [
        (
            Operation::query("x.open", "X", nothing::<Open>).example(empty()),
            "unknown fields",
        ),
        (
            Operation::query("x.reserved", "X", nothing::<Reserved>).example(empty()),
            "project",
        ),
        (
            Operation::query("x.camel", "X", nothing::<Camel>).example(empty()),
            "someText",
        ),
        (
            Operation::query("x.bare", "X", nothing::<Undocumented>).example(empty()),
            "text",
        ),
        (
            Operation::query("x.list", "X", nothing::<Vec<u8>>).example(json!([])),
            "object",
        ),
        (
            Operation::query("x.wrong", "X", nothing::<Note>).example(json!({"text": 1})),
            "/text",
        ),
        (
            Operation::query("x.absent", "X", count)
                .example_after([("no.where", empty())], empty()),
            "no.where",
        ),
        (
            Operation::query("x.reads", "X", count)
                .example_after([("note.count", empty())], empty()),
            "note.count",
        ),
    ] {
        let name = operation.name().to_owned();
        let mut registry = registry();
        registry.add(operation).unwrap();
        let found = registry.audit();
        assert!(
            found
                .iter()
                .any(|line| line.contains(&name) && line.contains(word)),
            "{name} needs a line with {word:?}: {found:?}"
        );
    }
}

#[test]
fn audit_refuses_the_flags_of_the_command_line() {
    let mut registry = registry();
    registry
        .add(Operation::query("x.flags", "X", nothing::<Flags>).example(json!({})))
        .unwrap();
    let expected = ["glb", "help", "request", "scene"]
        .map(|field| format!("x.flags: the field name {field} is reserved"));
    assert_eq!(registry.audit(), expected);
}

#[test]
fn codes_are_unique_and_have_an_area_and_a_reason() {
    let names: Vec<_> = Code::ALL.iter().map(|code| code.as_str()).collect();
    assert!(
        names.windows(2).all(|pair| pair[0] < pair[1]),
        "each code once, in order"
    );
    for (code, name) in Code::ALL.iter().zip(&names) {
        let (area, reason) = name.split_once('.').unwrap();
        for part in [area, reason] {
            let valid = |b: u8| b.is_ascii_lowercase() || b == b'_';
            assert!(!part.is_empty() && part.bytes().all(valid), "{name}");
        }
        assert_eq!(Code::from_name(name), Some(*code));
        assert!(code.meaning().ends_with('.'), "{name}");
    }
    assert_eq!(Code::from_name("op.unknown"), None);
    assert_eq!(json!(Code::OpNotFound), Value::from("op.not_found"));
}
