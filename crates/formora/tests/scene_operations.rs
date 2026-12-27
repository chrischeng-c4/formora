//! Structure operations, collections, instances and `scene.query`, as docs/scene.md describes them.
use formora::call::{Completed, Options};
use formora::error::Error;
use formora::evaluated::{EvaluatedScene, Evaluator, Stage};
use formora::operation::{Effect, ProjectUse, Registry};
use formora::operations::registry;
use formora::project::call;
use formora::scene::{Editor, Scene};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

fn operations() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| registry().unwrap())
}

/// A temporary folder with a project, on which operations run in this process.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn step(operation: &str, input: Value) -> Value {
    json!({"operation": operation, "input": input})
}

fn empty(id: &str) -> Value {
    step("scene.create", json!({"id": id, "kind": "empty"}))
}

fn cube(id: &str, translation: [f64; 3]) -> Value {
    let input = json!({"id": id, "kind": "cube", "translation": translation});
    step("scene.create", input)
}

fn collection(id: &str, members: &[&str]) -> [Value; 2] {
    [
        step("collection.create", json!({"id": id})),
        step("collection.link", json!({"id": id, "add": members})),
    ]
}

fn instance(id: &str, collection: &str, translation: [f64; 3]) -> Value {
    let input = json!({
        "id": id, "kind": "instance", "collection": collection, "translation": translation
    });
    step("scene.create", input)
}

fn triangle() -> Value {
    json!({
        "vertices": {"a": [0, 0, 0], "b": [1, 0, 0], "c": [0, 1, 0]},
        "triangles": {"t": {"vertices": ["a", "b", "c"], "uv_layers": {},
            "corner_normals": null, "material_slot": null}},
        "material_slots": []
    })
}

fn material(id: &str, red: f64) -> Value {
    let input = json!({"id": id, "base_color": [red, 0, 0, 1], "roughness": 0.5, "metallic": 0});
    step("material.set", input)
}

#[track_caller]
fn close(found: &Value, expected: &[f64]) {
    let found: Vec<f64> =
        serde_json::from_value(found.clone()).unwrap_or_else(|error| panic!("{error}: {found}"));
    assert_eq!(found.len(), expected.len(), "{found:?}");
    for (found_value, expected_value) in found.iter().zip(expected) {
        assert!(
            (found_value - expected_value).abs() < 1e-9,
            "{found:?} is not {expected:?}"
        );
    }
}

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-scene-operations-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let folder = Self(path);
        folder.ok("project.init", json!({}));
        folder
    }

    /// With the result of these steps.
    #[track_caller]
    fn with(steps: impl IntoIterator<Item = Value>) -> Self {
        let folder = Self::new();
        folder.batch(steps);
        folder
    }

    fn project(&self) -> PathBuf {
        self.0.join("p.formora")
    }

    fn try_run(&self, name: &str, input: Value) -> Result<Completed, Error> {
        let path = self.project();
        call(operations(), name, input, Some(&path), Options::default())
    }

    #[track_caller]
    fn ok(&self, name: &str, input: Value) -> Completed {
        let shown = input.to_string();
        self.try_run(name, input)
            .unwrap_or_else(|error| panic!("{name} {shown:.300}: {error} at {}", error.path))
    }

    #[track_caller]
    fn batch(&self, steps: impl IntoIterator<Item = Value>) -> Completed {
        let steps: Vec<_> = steps.into_iter().collect();
        self.ok("batch.run", json!({ "operations": steps }))
    }

    /// The error of a call that left the document as it was.
    #[track_caller]
    fn fails(&self, name: &str, input: Value, code: &str, path: &str) -> Error {
        let before = self.bytes();
        let shown = input.to_string();
        let error = match self.try_run(name, input) {
            Ok(done) => panic!("{name} {shown:.300} did not fail: {}", done.result),
            Err(error) => error,
        };
        assert_eq!(
            (error.code.as_str(), error.path.as_str()),
            (code, path),
            "{name} {shown:.300}: {error}"
        );
        assert!(self.bytes() == before, "{name} changed the project");
        error
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.project().join("project.json")).unwrap()
    }

    fn document(&self) -> Value {
        serde_json::from_slice(&self.bytes()).unwrap()
    }

    /// The document without its revision.
    fn content(&self) -> Value {
        let mut document = self.document();
        document.as_object_mut().unwrap().remove("revision");
        document
    }

    fn write(&self, document: &Value) {
        fs::write(self.project().join("project.json"), document.to_string()).unwrap();
    }

    fn assets(&self) -> usize {
        fs::read_dir(self.project().join("assets")).map_or(0, |files| files.count())
    }

    #[track_caller]
    fn query(&self, input: Value) -> Value {
        self.ok("scene.query", input).result
    }

    /// The fields of one entity.
    #[track_caller]
    fn item(&self, id: &str, fields: &[&str]) -> Value {
        let result = self.query(json!({"fields": fields, "limit": 1000}));
        let items = result["items"].as_array().unwrap();
        items
            .iter()
            .find(|item| item["id"] == id)
            .unwrap_or_else(|| panic!("{id} is not in {result}"))
            .clone()
    }

    #[track_caller]
    fn found(&self, filter: Value) -> Vec<String> {
        let result = self.query(json!({"where": filter, "fields": ["id"]}));
        ids(&result)
    }

    #[track_caller]
    fn world(&self, id: &str) -> Vec<f64> {
        let done = self.ok("scene.inspect", json!({"id": id, "world": true}));
        let rows: [[f64; 4]; 4] =
            serde_json::from_value(done.result["world_matrix"].clone()).unwrap();
        rows.concat()
    }

    #[track_caller]
    fn center(&self, id: &str) -> Vec<f64> {
        let bounds = self.item(id, &["world_bounds"])["world_bounds"].clone();
        let side =
            |name: &str| -> [f64; 3] { serde_json::from_value(bounds[name].clone()).unwrap() };
        let (min, max) = (side("min"), side("max"));
        (0..3).map(|i| (min[i] + max[i]) / 2.0).collect()
    }

    /// The report of `scene.diagnose` with the geometry.
    #[track_caller]
    fn diagnose(&self) -> Value {
        self.ok("scene.diagnose", json!({"geometry": true})).result
    }

    #[track_caller]
    fn export(&self, name: &str) -> (Completed, String) {
        let output = self.0.join(name);
        let done = self.ok("usd.export", json!({"output": output}));
        (done, fs::read_to_string(output).unwrap())
    }
}

fn ids(result: &Value) -> Vec<String> {
    let items = result["items"].as_array().unwrap();
    items
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}

fn same_matrix(before: &[f64], after: &[f64]) {
    for (old, new) in before.iter().zip(after) {
        assert!((old - new).abs() < 1e-9, "{before:?} became {after:?}");
    }
}

// ---- the registry ----

#[test]
fn the_operations_of_the_issue_are_registered() {
    for (name, effect) in [
        ("scene.create", Effect::Edit),
        ("scene.set_transform", Effect::Edit),
        ("scene.rename", Effect::Edit),
        ("scene.reparent", Effect::Edit),
        ("scene.duplicate", Effect::Edit),
        ("scene.delete", Effect::Edit),
        ("collection.create", Effect::Edit),
        ("collection.link", Effect::Edit),
        ("collection.set_visible", Effect::Edit),
        ("collection.delete", Effect::Edit),
        ("scene.query", Effect::Query),
    ] {
        let operation = operations().find(name).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(operation.effect(), effect, "{name}");
    }
}

#[test]
fn every_edit_is_one_step_that_undo_takes_back() {
    let edits: Vec<_> = operations()
        .iter()
        .filter(|o| o.effect() == Effect::Edit && o.project() == ProjectUse::Required)
        .filter(|o| o.domain() != "history")
        .collect();
    for name in [
        "scene.rename",
        "scene.reparent",
        "scene.duplicate",
        "collection.create",
        "collection.link",
        "collection.set_visible",
        "collection.delete",
    ] {
        assert!(edits.iter().any(|o| o.name() == name), "{name}");
    }
    for operation in edits {
        for example in operation.examples() {
            let resolve_fixture_file = |mut val: Value| -> Value {
                if let Some(rel) = val.get("file").and_then(Value::as_str) {
                    let candidate = Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../tests/fixtures")
                        .join(rel);
                    if candidate.exists() {
                        val["file"] = json!(candidate.to_string_lossy());
                    }
                }
                val
            };
            let folder = Folder::new();
            let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
            let rewrite = |value: &Value| {
                let mut out = value.clone();
                for key in ["file", "font", "manifest"] {
                    if let Some(rel) = out.get(key).and_then(Value::as_str) {
                        if !Path::new(rel).is_absolute() {
                            let candidate = fixtures.join(rel);
                            if candidate.exists() {
                                out[key] = json!(candidate.to_string_lossy());
                            }
                        }
                    }
                }
                if let Some(rel) = out.get("path").and_then(Value::as_str) {
                    let stripped = rel.strip_prefix("../").unwrap_or(rel);
                    let candidate = fixtures.join(stripped);
                    if candidate.exists() {
                        out["path"] = json!(candidate.to_string_lossy());
                    }
                }
                out
            };
            for before in &example.after {
                folder.ok(
                    &before.operation,
                    resolve_fixture_file(rewrite(&before.input)),
                );
            }
            if operation.name() == "merge.resolve" {
                folder.ok("scene.create", json!({"id": "box", "kind": "cube"}));
                let pj = folder.project().join("project.json");
                let mut doc: Value = serde_json::from_slice(&fs::read(&pj).unwrap()).unwrap();
                doc["conflicts"] = json!({
                    "/entities/box/transform/translation": {
                        "path": "/entities/box/transform/translation",
                        "kind": "modify_modify",
                        "base": [0.0, 0.0, 0.0],
                        "ours": [1.0, 0.0, 0.0],
                        "theirs": [2.0, 0.0, 0.0]
                    }
                });
                fs::write(&pj, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
            }
            let before = folder.content();
            let input = resolve_fixture_file(rewrite(&example.input));
            folder.ok(operation.name(), input);
            folder.ok("history.undo", json!({}));
            assert_eq!(folder.content(), before, "{}", operation.name());
        }
    }
}

/// Every kind of reference at once, so that each operation has something to lose.
fn furnished() -> Folder {
    let turn = json!([0, 0, 0, 1]);
    let folder = Folder::with([
        material("paint", 0.5),
        step(
            "mesh.set_asset",
            json!({"mesh": "seat", "asset": triangle()}),
        ),
        empty("table"),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "mesh", "mesh": "seat", "material": "paint",
                "parent": "table", "translation": [1, 2, 3]}),
        ),
        step(
            "scene.create",
            json!({"id": "leg", "kind": "cube", "parent": "chair"}),
        ),
        step("scene.create", json!({"id": "eye", "kind": "camera"})),
        step("scene.set_active_camera", json!({"id": "eye"})),
        step(
            "door.create",
            json!({"id": "d", "entity": "table", "closed_rotation": turn,
                "open_rotation": [0, 0, 1, 0], "duration_seconds": 1}),
        ),
        step("annotation.add", json!({"text": "a", "entity": "chair"})),
    ]);
    folder.batch(collection("set", &["chair", "leg"]));
    folder.batch([instance("copy", "set", [5.0, 0.0, 0.0])]);
    folder
}

#[test]
fn each_structure_edit_is_undone_exactly() {
    for (name, input) in [
        (
            "scene.create",
            json!({"id": "n", "kind": "instance", "collection": "set"}),
        ),
        (
            "scene.set_transform",
            json!({"id": "chair", "translation": [1, 0, 0], "relative": true}),
        ),
        (
            "scene.rename",
            json!({"id": "chair", "new_id": "seat2", "name": "Seat"}),
        ),
        ("scene.rename", json!({"id": "eye", "new_id": "lens"})),
        ("scene.reparent", json!({"id": "chair"})),
        (
            "scene.duplicate",
            json!({"id": "chair", "new_id": "c2", "offset": [1, 0, 0]}),
        ),
        ("scene.delete", json!({"id": "copy"})),
        (
            "collection.create",
            json!({"id": "other", "visible": false}),
        ),
        (
            "collection.link",
            json!({"id": "set", "add": ["table"], "remove": ["leg"]}),
        ),
        (
            "collection.set_visible",
            json!({"id": "set", "visible": false}),
        ),
    ] {
        let folder = furnished();
        let before = folder.content();
        folder.ok(name, input);
        let after = folder.content();
        assert_ne!(after, before, "{name}");
        folder.ok("history.undo", json!({}));
        assert_eq!(folder.content(), before, "{name}");
        folder.ok("history.redo", json!({}));
        assert_eq!(folder.content(), after, "{name}");
    }
    let folder = furnished();
    folder.ok("scene.delete", json!({"id": "copy"}));
    let before = folder.content();
    folder.ok("collection.delete", json!({"id": "set"}));
    folder.ok("history.undo", json!({}));
    assert_eq!(folder.content(), before);
}

// ---- collections ----

#[test]
fn collections_have_one_form_and_an_old_project_has_no_new_field() {
    let folder = Folder::with([empty("b"), empty("a")]);
    assert!(folder.document().get("collections").is_none());
    assert_eq!(folder.document()["schema_version"], 2);
    let done = folder.ok("collection.create", json!({"id": "set"}));
    assert_eq!(
        done.changes.unwrap(),
        json!({"collections": {"added": ["set"]}})
    );
    assert_eq!(
        folder.document()["collections"],
        json!({"set": {"entities": [], "visible": true}})
    );
    folder.ok(
        "collection.link",
        json!({"id": "set", "add": ["b", "a", "b"]}),
    );
    assert_eq!(
        folder.document()["collections"]["set"]["entities"],
        json!(["a", "b"])
    );
    // Linking a member again and removing a stranger change nothing.
    let before = folder.content();
    folder.ok("collection.link", json!({"id": "set", "add": ["a"]}));
    folder.ok("collection.create", json!({"id": "none"}));
    folder.ok("collection.link", json!({"id": "none", "remove": ["a"]}));
    folder.ok("collection.delete", json!({"id": "none"}));
    assert_eq!(folder.content(), before);
    folder.ok("collection.delete", json!({"id": "set"}));
    assert!(folder.document().get("collections").is_none());
    assert_eq!(folder.found(json!({})), ["a", "b"]);
}

#[test]
fn a_wrong_collection_call_names_the_bad_item_and_changes_nothing() {
    let folder = Folder::with([empty("chair")]);
    folder.ok("collection.create", json!({"id": "set"}));
    let add = |add: Value| json!({"id": "set", "add": add});
    folder.fails(
        "collection.create",
        json!({"id": "set"}),
        "collection.exists",
        "/id",
    );
    folder.fails(
        "collection.create",
        json!({"id": "a b"}),
        "input.invalid",
        "/id",
    );
    folder.fails(
        "collection.link",
        json!({"id": "ghost", "add": ["chair"]}),
        "collection.not_found",
        "/id",
    );
    let error = folder.fails(
        "collection.link",
        add(json!(["chair", "chiar"])),
        "entity.not_found",
        "/add/1",
    );
    assert!(error.hint.contains("chair"), "{}", error.hint);
    folder.fails(
        "collection.link",
        json!({"id": "set", "remove": ["ghost"]}),
        "entity.not_found",
        "/remove/0",
    );
    folder.fails(
        "collection.link",
        json!({"id": "set", "add": ["chair"], "remove": ["chair"]}),
        "input.invalid",
        "/remove/0",
    );
    for nothing in [
        json!({"id": "set"}),
        json!({"id": "set", "add": []}),
        json!({"id": "set", "add": [], "remove": []}),
    ] {
        folder.fails("collection.link", nothing, "input.invalid", "");
    }
    folder.fails(
        "collection.link",
        add(json!("chair")),
        "input.invalid",
        "/add",
    );
    folder.fails(
        "collection.set_visible",
        json!({"id": "ghost", "visible": true}),
        "collection.not_found",
        "/id",
    );
    folder.fails(
        "collection.delete",
        json!({"id": "ghost"}),
        "collection.not_found",
        "/id",
    );
}

// ---- instances ----

#[test]
fn an_instance_places_its_members_in_its_own_frame() {
    let folder = Folder::with([cube("chair", [1.0, 2.0, 0.0])]);
    folder.batch(collection("set", &["chair"]));
    folder.batch([instance("copy", "set", [5.0, 0.0, 0.0])]);
    assert_eq!(
        folder.document()["entities"]["copy"]["content"],
        json!({"kind": "instance", "collection": "set"})
    );
    close(&json!(folder.center("copy")), &[6.0, 2.0, 0.0]);
    // A quarter turn about Z takes (1, 2) to (-2, 1), then the instance adds (5, 0).
    folder.ok(
        "scene.set_transform",
        json!({"id": "copy", "rotation_euler_degrees": [0, 0, 90]}),
    );
    close(&json!(folder.center("copy")), &[3.0, 1.0, 0.0]);
}

#[test]
fn a_member_keeps_the_placement_of_parents_that_are_not_members() {
    let folder = Folder::with([
        step(
            "scene.create",
            json!({"id": "root", "kind": "empty", "translation": [0, 0, 7]}),
        ),
        step(
            "scene.create",
            json!({"id": "box", "kind": "cube", "parent": "root"}),
        ),
        step(
            "scene.create",
            json!({"id": "lid", "kind": "cube", "parent": "box", "translation": [0, 0, 1]}),
        ),
    ]);
    folder.batch(collection("set", &["box"]));
    folder.batch([instance("copy", "set", [5.0, 0.0, 0.0])]);
    // Only the member: not its child `lid`, which would raise the top from 7.5 to 8.5.
    let bounds = &folder.item("copy", &["world_bounds"])["world_bounds"];
    close(&bounds["min"], &[4.5, -0.5, 6.5]);
    close(&bounds["max"], &[5.5, 0.5, 7.5]);
}

#[test]
fn an_instance_needs_a_collection_and_takes_no_field_of_another_kind() {
    let folder = Folder::with([cube("chair", [0.0; 3])]);
    folder.batch(collection("set", &["chair"]));
    let create = |extra: Value| {
        let mut input = json!({"id": "copy", "kind": "instance"});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        input
    };
    folder.fails(
        "scene.create",
        create(json!({})),
        "input.invalid",
        "/collection",
    );
    folder.fails(
        "scene.create",
        create(json!({"collection": "ghost"})),
        "collection.not_found",
        "/collection",
    );
    folder.fails(
        "scene.create",
        create(json!({"collection": "set", "size": [1, 1, 1]})),
        "input.invalid",
        "/size",
    );
    folder.fails(
        "scene.create",
        json!({"id": "x", "kind": "empty", "collection": "set"}),
        "input.invalid",
        "/collection",
    );
}

#[test]
fn a_collection_never_contains_itself() {
    let folder = Folder::new();
    for id in ["a", "b"] {
        folder.ok("collection.create", json!({ "id": id }));
    }
    folder.batch([
        instance("of_a", "a", [0.0; 3]),
        instance("of_b", "b", [0.0; 3]),
        empty("x"),
    ]);
    let link = |id: &str, add: Value| json!({"id": id, "add": add});
    folder.fails(
        "collection.link",
        link("a", json!(["x", "of_a"])),
        "scene.instance_cycle",
        "/add/1",
    );
    folder.ok("collection.link", link("a", json!(["of_b"])));
    folder.fails(
        "collection.link",
        link("b", json!(["of_a"])),
        "scene.instance_cycle",
        "/add/0",
    );
}

#[test]
fn a_project_that_already_has_a_cycle_or_a_dangling_reference_is_invalid() {
    let folder = Folder::with([empty("x")]);
    folder.ok("collection.create", json!({"id": "a"}));
    folder.batch([instance("of_a", "a", [0.0; 3])]);
    let good = folder.document();
    for entities in [json!(["of_a"]), json!(["ghost"])] {
        let mut bad = good.clone();
        bad["collections"]["a"]["entities"] = entities;
        folder.write(&bad);
        folder.fails("scene.query", json!({}), "scene.invalid", "");
    }
    let mut bad = good.clone();
    bad["entities"]["of_a"]["content"]["collection"] = json!("ghost");
    folder.write(&bad);
    folder.fails("scene.query", json!({}), "scene.invalid", "");
}

#[test]
fn a_collection_in_a_file_has_its_two_fields_and_no_member_twice() {
    let folder = Folder::with([empty("x")]);
    folder.ok("collection.create", json!({"id": "a"}));
    let good = folder.document();
    for collection in [
        json!({"entities": ["x", "x"], "visible": true}),
        json!({"entities": [], "visible": true, "color": 1}),
        json!({"entities": []}),
    ] {
        let mut bad = good.clone();
        bad["collections"]["a"] = collection;
        folder.write(&bad);
        folder.fails("scene.query", json!({}), "project.corrupt", "");
    }
}

#[test]
fn a_file_with_instances_nested_too_deep_is_invalid() {
    let folder = Folder::with([empty("seed")]);
    let chain = |levels: usize| {
        let mut document = folder.document();
        let template = document["entities"]["seed"].clone();
        let mut collections = serde_json::Map::new();
        let holds = |id: &str| json!({"entities": [id], "visible": true});
        collections.insert("c00".into(), holds("seed"));
        for level in 1..=levels {
            let id = format!("i{level:02}");
            let mut entity = template.clone();
            entity["content"] =
                json!({"kind": "instance", "collection": format!("c{:02}", level - 1)});
            collections.insert(format!("c{level:02}"), holds(&id));
            document["entities"][id] = entity;
        }
        document["collections"] = collections.into();
        document
    };
    let (deepest, deeper) = (chain(32), chain(33));
    folder.write(&deepest);
    folder.ok("scene.query", json!({}));
    folder.write(&deeper);
    folder.fails("scene.query", json!({}), "scene.invalid", "");
}

/// A scene file of version 1 with a hidden collection and an instance of it.
fn version_1() -> Value {
    let entity = |name: &str, content: Value| {
        let transform =
            json!({"translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1]});
        json!({"name": name, "parent": null, "transform": transform, "content": content})
    };
    let cube = json!({"kind": "mesh", "geometry": {"kind": "cube", "size": [1, 1, 1]},
        "material": null});
    json!({"schema_version": 1, "revision": 0, "time_seconds": 0,
        "entities": {
            "chair": entity("chair", cube),
            "copy": entity("copy", json!({"kind": "instance", "collection": "set"}))},
        "materials": {}, "doors": {}, "active_camera": null, "annotations": [],
        "collections": {"set": {"entities": ["chair"], "visible": false}}})
}

#[test]
fn migrate_keeps_collections_and_the_old_delete_leaves_them() {
    let folder = Folder::new();
    let file = folder.0.join("old.json");
    fs::write(&file, version_1().to_string()).unwrap();
    let project = folder.0.join("m.formora");
    let input = json!({ "file": file });
    let options = Options::default();
    call(
        operations(),
        "project.migrate",
        input,
        Some(&project),
        options,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let document: Value =
        serde_json::from_slice(&fs::read(project.join("project.json")).unwrap()).unwrap();
    assert_eq!(document["collections"], version_1()["collections"]);
    assert_eq!(document["entities"]["copy"]["content"]["collection"], "set");

    let scene: Scene = serde_json::from_value(version_1()).unwrap();
    let mut editor = Editor::new(scene).unwrap();
    let delete = formora::scene::Command::DeleteEntity { id: "chair".into() };
    editor.apply(&[delete], None).unwrap();
    let after = serde_json::to_value(editor.scene()).unwrap();
    assert_eq!(after["collections"]["set"]["entities"], json!([]));
}

#[test]
fn instances_nest_32_deep_and_no_deeper() {
    let folder = Folder::new();
    // c00 holds an empty, and each next collection an instance of the one before.
    let mut steps = vec![empty("seed")];
    steps.extend(collection("c00", &["seed"]));
    for level in 1..=32 {
        let id = format!("i{level:02}");
        steps.push(instance(&id, &format!("c{:02}", level - 1), [0.0; 3]));
        if level < 32 {
            steps.extend(collection(&format!("c{level:02}"), &[&id]));
        }
    }
    folder.batch(steps);
    // An instance of c32 would be the 33rd in a row, when it is made or when c32 is filled.
    for id in ["c32", "d32"] {
        folder.ok("collection.create", json!({ "id": id }));
    }
    folder.batch([instance("of_d", "d32", [0.0; 3])]);
    let link = |id: &str| json!({"id": id, "add": ["i32"]});
    folder.fails("collection.link", link("d32"), "limit.exceeded", "/add/0");
    folder.ok("collection.link", link("c32"));
    folder.fails(
        "scene.create",
        json!({"id": "i33", "kind": "instance", "collection": "c32"}),
        "limit.exceeded",
        "/collection",
    );
}

/// Two instances of the level below on each of 32 levels: 3 * 2^31 - 2 copies for the top one.
#[test]
fn billions_of_copies_are_refused_at_once_and_stay_editable() {
    let folder = Folder::new();
    let mut steps = vec![cube("seed", [0.0; 3])];
    steps.extend(collection("c00", &["seed"]));
    for level in 1..32 {
        let below = format!("c{:02}", level - 1);
        let (a, b) = (format!("a{level:02}"), format!("b{level:02}"));
        steps.push(instance(&a, &below, [0.0; 3]));
        steps.push(instance(&b, &below, [0.0; 3]));
        steps.extend(collection(&format!("c{level:02}"), &[&a, &b]));
    }
    steps.push(instance("top", "c31", [0.0; 3]));
    folder.batch(steps);

    let started = Instant::now();
    folder.fails(
        "scene.query",
        json!({"fields": ["world_bounds"]}),
        "limit.exceeded",
        "",
    );
    let output = folder.0.join("big.usda");
    folder.fails(
        "usd.export",
        json!({"output": output}),
        "limit.exceeded",
        "",
    );
    assert!(!output.exists());
    let report = folder.diagnose();
    assert_eq!(report["passed"], false, "{report}");
    assert_eq!(
        report["checks"][4]["error"]["code"], "diagnose.geometry_limit",
        "{report}"
    );
    // A query that needs no copy still answers.
    assert_eq!(folder.query(json!({"fields": ["id", "kind"]}))["total"], 64);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    folder.ok("scene.delete", json!({"id": "top"}));
}

// ---- transforms ----

/// A table turned 30 degrees about Z with the given scale, and a chair beside it.
fn table_and_chair(scale: [f64; 3], chair_degrees: [f64; 3]) -> Folder {
    Folder::with([
        step(
            "scene.create",
            json!({"id": "table", "kind": "empty", "translation": [1, 2, 3],
                "rotation_euler_degrees": [0, 0, 30], "scale": scale}),
        ),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "cube", "translation": [4, -1, 2],
                "rotation_euler_degrees": chair_degrees, "scale": [1, 2, 3]}),
        ),
    ])
}

#[test]
fn reparent_keeps_the_world_placement() {
    for (scale, degrees) in [
        ([2.0, 2.0, 2.0], [10.0, 20.0, 30.0]),
        ([-2.0, -2.0, -2.0], [10.0, 20.0, 30.0]),
        // Uneven scale without shear: the chair is turned a quarter further than the table.
        ([2.0, 1.0, 1.0], [0.0, 0.0, 120.0]),
        ([-1.0, 1.0, 1.0], [0.0, 0.0, 30.0]),
    ] {
        let folder = table_and_chair(scale, degrees);
        let before = folder.world("chair");
        folder.ok("scene.reparent", json!({"id": "chair", "parent": "table"}));
        assert_eq!(folder.document()["entities"]["chair"]["parent"], "table");
        same_matrix(&before, &folder.world("chair"));
        // And back to the root.
        folder.ok("scene.reparent", json!({"id": "chair"}));
        assert_eq!(
            folder.document()["entities"]["chair"]["parent"],
            Value::Null
        );
        same_matrix(&before, &folder.world("chair"));
    }
}

#[test]
fn reparent_keeps_a_child_of_scale_zero_or_below() {
    for scale in [json!([0, 2, 3]), json!([-1, 2, 3])] {
        let folder = table_and_chair([2.0; 3], [10.0, 20.0, 30.0]);
        folder.ok(
            "scene.set_transform",
            json!({"id": "chair", "scale": scale}),
        );
        let before = folder.world("chair");
        folder.ok("scene.reparent", json!({"id": "chair", "parent": "table"}));
        same_matrix(&before, &folder.world("chair"));
    }
}

#[test]
fn shear_and_a_flat_parent_cannot_be_kept() {
    let fail = |folder: &Folder| {
        folder.fails(
            "scene.reparent",
            json!({"id": "chair", "parent": "table"}),
            "scene.unrepresentable_transform",
            "/parent",
        );
    };
    fail(&table_and_chair([2.0, 1.0, 1.0], [0.0, 0.0, 75.0]));
    fail(&table_and_chair([0.0, 1.0, 1.0], [0.0, 0.0, 0.0]));
    // 1e-4 degrees of skew are far above the tolerance, 1e-11 degrees far below it.
    fail(&table_and_chair([2.0, 1.0, 1.0], [0.0, 0.0, 30.0001]));
    let folder = table_and_chair([2.0, 1.0, 1.0], [0.0, 0.0, 30.000_000_000_01]);
    folder.ok("scene.reparent", json!({"id": "chair", "parent": "table"}));
    // Without keeping the world the same call works, and the stored transform stays.
    let folder = table_and_chair([0.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    let stored = folder.document()["entities"]["chair"]["transform"].clone();
    folder.ok(
        "scene.reparent",
        json!({"id": "chair", "parent": "table", "keep_world": false}),
    );
    assert_eq!(folder.document()["entities"]["chair"]["transform"], stored);
}

#[test]
fn reparent_refuses_a_cycle_and_a_missing_entity() {
    let folder = Folder::with([
        empty("a"),
        step(
            "scene.create",
            json!({"id": "b", "kind": "empty", "parent": "a"}),
        ),
        step(
            "scene.create",
            json!({"id": "c", "kind": "empty", "parent": "b"}),
        ),
    ]);
    let revision = folder.document()["revision"].clone();
    for parent in ["a", "b", "c"] {
        folder.fails(
            "scene.reparent",
            json!({"id": "a", "parent": parent}),
            "scene.parent_cycle",
            "/parent",
        );
    }
    assert_eq!(folder.document()["revision"], revision);
    folder.fails(
        "scene.reparent",
        json!({"id": "ghost"}),
        "entity.not_found",
        "/id",
    );
    folder.fails(
        "scene.reparent",
        json!({"id": "a", "parent": "ghost"}),
        "entity.not_found",
        "/parent",
    );
    let before = folder.content();
    folder.ok("scene.reparent", json!({"id": "b", "parent": "a"}));
    assert_eq!(folder.content(), before);
}

#[test]
fn reparent_drops_the_parent_inverse_of_the_old_parent() {
    let folder = Folder::with([
        empty("a"),
        step(
            "scene.create",
            json!({"id": "b", "kind": "empty", "parent": "a"}),
        ),
    ]);
    let mut document = folder.document();
    let inverse = json!([[1, 0, 0, 9], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]);
    document["object_context"] =
        json!({"states": {"b": {"parent_inverse": inverse, "locked": true}}});
    folder.write(&document);
    let before = folder.world("b");
    folder.ok("scene.rename", json!({"id": "b", "new_id": "moved"}));
    same_matrix(&before, &folder.world("moved"));
    folder.ok("scene.reparent", json!({"id": "moved"}));
    same_matrix(&before, &folder.world("moved"));
    assert_eq!(
        folder.document()["object_context"]["states"],
        json!({"moved": {"locked": true}})
    );
}

/// `a` with the child `b`, whose `parent_inverse` moves it 9 m along X.
fn with_parent_inverse() -> Folder {
    let folder = Folder::with([
        empty("a"),
        step(
            "scene.create",
            json!({"id": "b", "kind": "empty", "parent": "a"}),
        ),
    ]);
    let mut document = folder.document();
    let inverse = json!([[1, 0, 0, 9], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]);
    let state = json!({ "parent_inverse": inverse });
    document["object_context"] = json!({"states": {"b": state, "c": state, "d": state}});
    folder.write(&document);
    folder
}

#[test]
fn rename_and_duplicate_ignore_state_that_was_left_over() {
    let folder = Folder::with([
        empty("a"),
        step(
            "scene.create",
            json!({"id": "b", "kind": "empty", "parent": "a"}),
        ),
    ]);
    let mut document = folder.document();
    let leftover = json!({"parent_inverse":
        [[1, 0, 0, 9], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]});
    document["object_context"] = json!({"states": {"c": leftover, "d": leftover}});
    folder.write(&document);
    let before = folder.world("b");
    folder.ok("scene.rename", json!({"id": "b", "new_id": "c"}));
    same_matrix(&before, &folder.world("c"));
    assert!(
        folder.document()["object_context"]["states"]
            .get("c")
            .is_none()
    );
    folder.ok("scene.duplicate", json!({"id": "c", "new_id": "d"}));
    same_matrix(&before, &folder.world("d"));
    assert!(
        folder.document()["object_context"]["states"]
            .get("d")
            .is_none()
    );
}

#[test]
fn duplicate_copies_parent_inverse_and_adds_the_offset_below_it() {
    let folder = with_parent_inverse();
    folder.ok(
        "scene.duplicate",
        json!({"id": "b", "new_id": "two", "offset": [0, 1, 0]}),
    );
    let expected = [
        1.0, 0.0, 0.0, 9.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];
    same_matrix(&expected, &folder.world("two"));
}

#[test]
fn a_distant_entity_is_held_to_the_same_shear() {
    let far = |degrees: f64| {
        let folder = table_and_chair([2.0, 1.0, 1.0], [0.0, 0.0, degrees]);
        folder.ok(
            "scene.set_transform",
            json!({"id": "chair", "translation": [1_000_000, 0, 0]}),
        );
        folder
    };
    far(30.0001).fails(
        "scene.reparent",
        json!({"id": "chair", "parent": "table"}),
        "scene.unrepresentable_transform",
        "/parent",
    );
    far(30.0).ok("scene.reparent", json!({"id": "chair", "parent": "table"}));
}

#[test]
fn a_sheared_world_cannot_become_a_root() {
    let folder = table_and_chair([2.0, 1.0, 1.0], [0.0, 0.0, 75.0]);
    folder.ok(
        "scene.reparent",
        json!({"id": "chair", "parent": "table", "keep_world": false}),
    );
    folder.fails(
        "scene.reparent",
        json!({"id": "chair"}),
        "scene.unrepresentable_transform",
        "/parent",
    );
}

#[test]
fn reparent_folds_every_channel_and_leaves_the_children_where_they_are() {
    let channels = json!({
        "translation": [4, -1, 2],
        "rotation": {"kind": "euler", "angles": [0.1, 0.2, 0.3], "order": "zyx"},
        "scale": [1, 2, 3], "precision": "f32",
        "delta": {"translation": [1, 0, 0], "euler": [0, 0.4, 0],
            "quaternion_wxyz": [1, 0, 0, 0], "scale": [2, 1, 1]}
    });
    let folder = Folder::with([
        step(
            "scene.create",
            json!({"id": "table", "kind": "empty", "translation": [1, 2, 3],
                "rotation_euler_degrees": [0, 0, 30], "scale": [2, 2, 2]}),
        ),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "empty", "transform": channels}),
        ),
        step(
            "scene.create",
            json!({"id": "leg", "kind": "empty", "parent": "chair", "translation": [0, 0, 1]}),
        ),
    ]);
    let (chair, leg) = (folder.world("chair"), folder.world("leg"));
    folder.ok("scene.reparent", json!({"id": "chair", "parent": "table"}));
    same_matrix(&chair, &folder.world("chair"));
    same_matrix(&leg, &folder.world("leg"));
    let transform = folder.document()["entities"]["chair"]["transform"].clone();
    assert_eq!(
        transform["rotation"].as_array().map(Vec::len),
        Some(4),
        "{transform}"
    );
    assert_eq!(transform["precision"], "f32");
    assert!(transform.get("delta").is_none(), "{transform}");
    // From one parent to another.
    folder.ok("scene.reparent", json!({"id": "leg", "parent": "table"}));
    same_matrix(&leg, &folder.world("leg"));
}

#[test]
fn a_door_cannot_be_turned_by_reparent() {
    let turn = json!([0, 0, 0, 1]);
    let folder = Folder::with([
        cube("hinge", [1.0, 0.0, 0.0]),
        step(
            "scene.create",
            json!({"id": "moved", "kind": "empty", "translation": [0, 3, 0]}),
        ),
        step(
            "scene.create",
            json!({"id": "turned", "kind": "empty", "rotation_euler_degrees": [0, 0, 45]}),
        ),
        step(
            "door.create",
            json!({"id": "d", "entity": "hinge", "closed_rotation": turn,
                "open_rotation": [0, 0, 1, 0], "duration_seconds": 1}),
        ),
    ]);
    let error = folder.fails(
        "scene.reparent",
        json!({"id": "hinge", "parent": "turned"}),
        "scene.in_use",
        "/parent",
    );
    assert!(error.message.contains("door/d"), "{}", error.message);
    folder.ok("scene.reparent", json!({"id": "hinge", "parent": "moved"}));
}

#[test]
fn a_relative_transform_adds_turns_and_multiplies() {
    let folder = Folder::with([step(
        "scene.create",
        json!({"id": "a", "kind": "empty", "translation": [1, 2, 3],
            "rotation_euler_degrees": [90, 0, 0], "scale": [2, 2, 2]}),
    )]);
    folder.ok(
        "scene.set_transform",
        json!({"id": "a", "relative": true, "translation": [1, 0, -1],
            "rotation_euler_degrees": [0, 0, 90], "scale": [1, 3, -1]}),
    );
    let transform = &folder.document()["entities"]["a"]["transform"];
    close(&transform["translation"], &[2.0, 2.0, 2.0]);
    close(&transform["scale"], &[2.0, 6.0, -2.0]);
    // (0,0,s,c) * (s,0,0,c) with s = c = sqrt(1/2).
    close(&transform["rotation"], &[0.5, 0.5, 0.5, 0.5]);
    folder.fails(
        "scene.set_transform",
        json!({"id": "a", "relative": true, "transform": transform}),
        "input.invalid",
        "/transform",
    );
}

#[test]
fn a_relative_turn_is_about_the_axes_of_the_parent_also_with_a_delta() {
    let transform = json!({
        "translation": [1, 2, 3],
        "rotation": {"kind": "euler", "angles": [0.3, 0, 0], "order": "xyz"},
        "scale": [1, 2, 3],
        "delta": {"translation": [0, 0, 1], "euler": [0, 0.5, 0],
            "quaternion_wxyz": [1, 0, 0, 0], "scale": [1, 1, 2]}
    });
    let folder = Folder::with([step(
        "scene.create",
        json!({"id": "a", "kind": "empty", "transform": transform}),
    )]);
    let before = folder.world("a");
    folder.ok(
        "scene.set_transform",
        json!({"id": "a", "relative": true, "rotation_euler_degrees": [0, 0, 90]}),
    );
    // A quarter turn about Z: the new row x is the old row y with the other sign,
    // and the new row y is the old row x. The position stays.
    let mut expected = before.clone();
    for column in 0..3 {
        expected[column] = -before[4 + column];
        expected[4 + column] = before[column];
    }
    same_matrix(&expected, &folder.world("a"));
    let delta = &folder.document()["entities"]["a"]["transform"]["delta"];
    close(&delta["translation"], &[0.0, 0.0, 1.0]);
    close(&delta["scale"], &[1.0, 1.0, 2.0]);
}

#[test]
fn an_unknown_entity_gets_the_closest_id_as_a_hint() {
    let folder = Folder::with([
        empty("chair"),
        empty("table"),
        step("scene.create", json!({"id": "eye", "kind": "camera"})),
    ]);
    let turn = json!([0, 0, 0, 1]);
    let door = json!({"id": "d", "entity": "tabel", "closed_rotation": turn,
        "open_rotation": turn, "duration_seconds": 1});
    for (name, input, path, meant) in [
        (
            "scene.set_transform",
            json!({"id": "chiar"}),
            "/id",
            "chair",
        ),
        ("scene.delete", json!({"id": "chiar"}), "/id", "chair"),
        (
            "scene.duplicate",
            json!({"id": "chiar", "new_id": "x"}),
            "/id",
            "chair",
        ),
        ("scene.reparent", json!({"id": "chiar"}), "/id", "chair"),
        (
            "scene.reparent",
            json!({"id": "chair", "parent": "tabel"}),
            "/parent",
            "table",
        ),
        (
            "scene.create",
            json!({"id": "x", "kind": "empty", "parent": "tabel"}),
            "/parent",
            "table",
        ),
        (
            "scene.set_active_camera",
            json!({"id": "eya"}),
            "/id",
            "eye",
        ),
        ("scene.inspect", json!({"id": "chiar"}), "/id", "chair"),
        (
            "scene.query",
            json!({"where": {"parent": "tabel"}}),
            "/where/parent",
            "table",
        ),
        (
            "scene.query",
            json!({"where": {"referenced_by": "entity/chiar"}}),
            "/where/referenced_by",
            "chair",
        ),
        ("door.create", door, "/entity", "table"),
        (
            "annotation.add",
            json!({"text": "a", "entity": "chiar"}),
            "/entity",
            "chair",
        ),
    ] {
        let error = folder.fails(name, input, "entity.not_found", path);
        assert!(error.hint.contains(meant), "{name}: {:?}", error.hint);
    }
}

// ---- rename ----

#[test]
fn rename_moves_every_reference() {
    let folder = furnished();
    for (old, new) in [("chair", "stool"), ("table", "desk"), ("eye", "lens")] {
        let done = folder.ok("scene.rename", json!({"id": old, "new_id": new}));
        assert_eq!(done.result, json!({ "id": new }));
    }
    let document = folder.document();
    assert_eq!(document["entities"]["leg"]["parent"], "stool");
    assert_eq!(document["entities"]["stool"]["parent"], "desk");
    assert_eq!(
        document["collections"]["set"]["entities"],
        json!(["leg", "stool"])
    );
    assert_eq!(document["doors"]["d"]["entity"], "desk");
    assert_eq!(document["annotations"][0]["entity"], "stool");
    assert_eq!(document["active_camera"], "lens");
    // The name was the old ID. A new ID does not change it.
    assert_eq!(document["entities"]["stool"]["name"], "chair");
    assert_eq!(folder.diagnose()["passed"], true);
    let error = folder.fails(
        "scene.delete",
        json!({"id": "chair"}),
        "entity.not_found",
        "/id",
    );
    assert!(error.message.contains("chair"));
    for name in ["scene.reparent", "scene.set_transform"] {
        folder.fails(name, json!({"id": "chair"}), "entity.not_found", "/id");
    }
}

#[test]
fn rename_checks_its_input() {
    let folder = Folder::with([empty("chair"), empty("table")]);
    folder.fails("scene.rename", json!({"id": "chair"}), "input.invalid", "");
    folder.fails(
        "scene.rename",
        json!({"id": "chair", "new_id": "table"}),
        "entity.exists",
        "/new_id",
    );
    folder.fails(
        "scene.rename",
        json!({"id": "chair", "new_id": "a/b"}),
        "input.invalid",
        "/new_id",
    );
    let error = folder.fails(
        "scene.rename",
        json!({"id": "chiar", "name": "x"}),
        "entity.not_found",
        "/id",
    );
    assert!(error.hint.contains("chair"), "{}", error.hint);
    folder.ok(
        "scene.rename",
        json!({"id": "chair", "new_id": "chair", "name": "table"}),
    );
    assert_eq!(folder.document()["entities"]["chair"]["name"], "table");
}

// ---- duplicate ----

#[test]
fn a_hundred_linked_copies_share_mesh_and_material() {
    let folder = Folder::with([
        material("paint", 0.25),
        step(
            "mesh.set_asset",
            json!({"mesh": "seat", "asset": triangle()}),
        ),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "mesh", "mesh": "seat", "material": "paint"}),
        ),
    ]);
    let assets = folder.assets();
    folder.batch((0..100).map(|i| {
        let input = json!({"id": "chair", "new_id": format!("copy{i:03}"), "linked": true,
            "offset": [i, 0, 0]});
        step("scene.duplicate", input)
    }));
    assert_eq!(folder.assets(), assets);
    let document = folder.document();
    assert_eq!(document["mesh_assets"].as_object().unwrap().len(), 1);
    assert_eq!(document["materials"].as_object().unwrap().len(), 1);
    folder.batch([material("paint", 0.75)]);
    let result = folder.query(json!({"fields": ["material"], "limit": 1000}));
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 101);
    for item in items {
        assert_eq!(item["material"]["id"], "paint", "{item}");
        assert_eq!(
            item["material"]["base_color"],
            json!([0.75, 0.0, 0.0, 1.0]),
            "{item}"
        );
    }
    assert_eq!(
        folder.document()["entities"]["copy007"]["transform"]["translation"],
        json!([7.0, 0.0, 0.0])
    );
}

#[test]
fn duplicate_copies_the_subtree_and_without_linked_its_data() {
    let mut asset = triangle();
    asset["material_slots"] = json!(["paint"]);
    asset["triangles"]["t"]["material_slot"] = json!(0);
    let folder = Folder::with([
        material("paint", 0.25),
        step("mesh.set_asset", json!({"mesh": "seat", "asset": asset})),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "mesh", "mesh": "seat"}),
        ),
        step(
            "scene.create",
            json!({"id": "leg", "kind": "cube", "parent": "chair", "material": "paint"}),
        ),
        step("annotation.add", json!({"text": "a", "entity": "chair"})),
    ]);
    folder.batch(collection("set", &["chair"]));
    let done = folder.ok(
        "scene.duplicate",
        json!({"id": "chair", "new_id": "two", "offset": [1, 0, 0]}),
    );
    assert_eq!(
        done.result,
        json!({"id": "two", "entities": {"chair": "two", "leg": "two_leg"}})
    );
    let document = folder.document();
    assert_eq!(document["entities"]["two_leg"]["parent"], "two");
    assert_eq!(
        document["entities"]["two"]["content"]["geometry"]["id"],
        "two_seat"
    );
    assert_eq!(
        document["entities"]["two_leg"]["content"]["material"],
        "two_paint"
    );
    assert_eq!(
        document["collections"]["set"]["entities"],
        json!(["chair", "two"])
    );
    assert_eq!(document["annotations"].as_array().unwrap().len(), 1);
    let mesh = folder
        .ok("scene.inspect", json!({"mesh": "two_seat"}))
        .result;
    assert_eq!(mesh["mesh_asset"]["material_slots"], json!(["two_paint"]));
    // The original does not follow its copy.
    folder.batch([material("two_paint", 0.9)]);
    assert_eq!(
        folder.document()["materials"]["paint"]["base_color"][0],
        0.25
    );
}

#[test]
fn duplicate_refuses_ids_that_are_taken_or_too_long() {
    let folder = Folder::with([
        cube("chair", [0.0; 3]),
        step(
            "scene.create",
            json!({"id": "leg", "kind": "empty", "parent": "chair"}),
        ),
        empty("two_leg"),
    ]);
    let input = |id: &str, new_id: &str| json!({"id": id, "new_id": new_id, "linked": true});
    folder.fails(
        "scene.duplicate",
        input("ghost", "two"),
        "entity.not_found",
        "/id",
    );
    folder.fails(
        "scene.duplicate",
        input("chair", "leg"),
        "entity.exists",
        "/new_id",
    );
    // The name of the copy of `leg` is taken.
    folder.fails(
        "scene.duplicate",
        input("chair", "two"),
        "entity.exists",
        "/new_id",
    );
    // 124 bytes fit for the root, and with "_leg" they make 128. 125 do not.
    folder.fails(
        "scene.duplicate",
        input("chair", &"a".repeat(125)),
        "input.invalid",
        "/new_id",
    );
    folder.ok("scene.duplicate", input("chair", &"a".repeat(124)));
}

#[test]
fn duplicate_leaves_doors_notes_and_the_camera_and_joins_the_collections() {
    let folder = furnished();
    folder.fails(
        "scene.duplicate",
        json!({"id": "table"}),
        "input.invalid",
        "/new_id",
    );
    folder.ok(
        "scene.duplicate",
        json!({"id": "table", "new_id": "desk", "linked": true}),
    );
    let document = folder.document();
    assert_eq!(document["doors"].as_object().unwrap().len(), 1);
    assert_eq!(document["doors"]["d"]["entity"], "table");
    assert_eq!(document["annotations"].as_array().unwrap().len(), 1);
    assert_eq!(document["entities"]["desk_leg"]["parent"], "desk_chair");
    assert_eq!(
        document["collections"]["set"]["entities"],
        json!(["chair", "desk_chair", "desk_leg", "leg"])
    );
    folder.ok("scene.duplicate", json!({"id": "eye", "new_id": "lens"}));
    assert_eq!(folder.document()["active_camera"], "eye");
    // A copy of an instance shows the same collection, also when the data is not linked.
    folder.ok("scene.duplicate", json!({"id": "copy", "new_id": "other"}));
    let document = folder.document();
    assert_eq!(
        document["entities"]["other"]["content"],
        json!({"kind": "instance", "collection": "set"})
    );
    assert_eq!(document["collections"].as_object().unwrap().len(), 1);
}

#[test]
fn an_unlinked_copy_needs_free_ids_for_its_data() {
    for taken in [
        material("two_paint", 0.1),
        step(
            "mesh.set_asset",
            json!({"mesh": "two_seat", "asset": triangle()}),
        ),
    ] {
        let folder = Folder::with([
            material("paint", 0.25),
            step(
                "mesh.set_asset",
                json!({"mesh": "seat", "asset": triangle()}),
            ),
            step(
                "scene.create",
                json!({"id": "chair", "kind": "mesh", "mesh": "seat", "material": "paint"}),
            ),
            taken,
        ]);
        folder.fails(
            "scene.duplicate",
            json!({"id": "chair", "new_id": "two"}),
            "input.invalid",
            "/new_id",
        );
        folder.ok(
            "scene.duplicate",
            json!({"id": "chair", "new_id": "two", "linked": true}),
        );
    }
}

// ---- delete ----

#[test]
fn delete_of_a_parent_needs_recursive() {
    let folder = furnished();
    folder.ok("scene.delete", json!({"id": "copy"}));
    // The note also refers to `chair`. Its child is reported first.
    let error = folder.fails(
        "scene.delete",
        json!({"id": "chair"}),
        "scene.has_children",
        "/id",
    );
    assert_eq!(error.details.unwrap()["children"], json!(["leg"]));
    // `leg` is only in a collection, which does not block it.
    folder.ok("scene.delete", json!({"id": "leg"}));
    assert_eq!(
        folder.document()["collections"]["set"]["entities"],
        json!(["chair"])
    );
}

#[test]
fn delete_names_every_referrer_also_of_a_subtree() {
    let folder = furnished();
    let error = folder.fails(
        "scene.delete",
        json!({"id": "table", "recursive": true}),
        "scene.in_use",
        "/id",
    );
    assert_eq!(
        error.details.unwrap()["referenced_by"],
        json!(["annotation/0", "door/d"])
    );
    let error = folder.fails("scene.delete", json!({"id": "eye"}), "scene.in_use", "/id");
    assert_eq!(
        error.details.unwrap()["referenced_by"],
        json!(["active_camera"])
    );
    let error = folder.fails(
        "collection.delete",
        json!({"id": "set"}),
        "scene.in_use",
        "/id",
    );
    assert_eq!(
        error.details.unwrap()["referenced_by"],
        json!(["entity/copy"])
    );
    let folder = Folder::with([
        empty("a"),
        step(
            "scene.create",
            json!({"id": "b", "kind": "empty", "parent": "a"}),
        ),
        step(
            "scene.create",
            json!({"id": "c", "kind": "empty", "parent": "b"}),
        ),
    ]);
    folder.batch(collection("set", &["a", "c"]));
    folder.ok("scene.delete", json!({"id": "a", "recursive": true}));
    assert_eq!(folder.document()["entities"], json!({}));
    assert_eq!(
        folder.document()["collections"]["set"]["entities"],
        json!([])
    );
}

// ---- query ----

#[test]
fn pages_of_250_entities_are_100_100_and_50_in_byte_order() {
    // Created out of order, and upper case sorts before lower case.
    let names: Vec<_> = (0..250)
        .map(|i| {
            let n = (i * 7) % 250;
            if n % 2 == 0 {
                format!("e{n:03}")
            } else {
                format!("Z{n:03}")
            }
        })
        .collect();
    let folder = Folder::with(names.iter().map(|id| empty(id)));
    let (mut all, mut sizes, mut input) = (Vec::new(), Vec::new(), json!({"limit": 100}));
    loop {
        let result = folder.query(input.clone());
        assert_eq!(result["total"], 250);
        let page = ids(&result);
        sizes.push(page.len());
        all.extend(page);
        if result["next_cursor"].is_null() {
            break;
        }
        input["cursor"] = result["next_cursor"].clone();
    }
    assert_eq!(sizes, [100, 100, 50]);
    let mut expected = names;
    expected.sort();
    assert_eq!(all, expected);
    assert_eq!(
        folder.query(json!({}))["items"].as_array().unwrap().len(),
        100
    );
    folder.fails(
        "scene.query",
        json!({"limit": 0}),
        "input.invalid",
        "/limit",
    );
    folder.fails(
        "scene.query",
        json!({"limit": 1001}),
        "input.invalid",
        "/limit",
    );
}

#[test]
fn a_cursor_belongs_to_one_revision() {
    let folder = Folder::with([empty("a"), empty("b")]);
    let cursor = folder.query(json!({"limit": 1}))["next_cursor"].clone();
    assert!(cursor.is_string());
    assert_eq!(
        ids(&folder.query(json!({"limit": 1, "cursor": cursor}))),
        ["b"]
    );
    folder.ok("scene.advance", json!({"seconds": 1}));
    folder.fails(
        "scene.query",
        json!({"cursor": cursor}),
        "revision.conflict",
        "/cursor",
    );
    for bad in ["", "a", "1:", ":a", "x:a", "99999999999999999999999:a"] {
        folder.fails(
            "scene.query",
            json!({ "cursor": bad }),
            "input.invalid",
            "/cursor",
        );
    }
}

#[test]
fn query_filters_combine() {
    let folder = furnished();
    assert_eq!(folder.found(json!({"kind": "mesh"})), ["chair", "leg"]);
    assert_eq!(folder.found(json!({"kind": "instance"})), ["copy"]);
    assert_eq!(folder.found(json!({"kind": "camera"})), ["eye"]);
    assert_eq!(folder.found(json!({"kind": "empty"})), ["table"]);
    assert_eq!(folder.found(json!({"kind": "light"})), Vec::<String>::new());
    assert_eq!(folder.found(json!({"name": "c*"})), ["chair", "copy"]);
    assert_eq!(folder.found(json!({"name": "?e?"})), ["leg"]);
    assert_eq!(folder.found(json!({"name": "C*"})), Vec::<String>::new());
    assert_eq!(
        folder.found(json!({"collection": "set", "kind": "mesh"})),
        ["chair", "leg"]
    );
    assert_eq!(folder.found(json!({"parent": "table"})), ["chair"]);
    assert_eq!(folder.found(json!({"material": "paint"})), ["chair"]);
    for (referrer, expected) in [
        ("entity/chair", vec!["table"]),
        ("collection/set", vec!["chair", "leg"]),
        ("door/d", vec!["table"]),
        ("annotation/0", vec!["chair"]),
        ("active_camera", vec!["eye"]),
    ] {
        assert_eq!(
            folder.found(json!({ "referenced_by": referrer })),
            expected,
            "{referrer}"
        );
    }
    assert_eq!(
        folder.item(
            "chair",
            &["name", "kind", "parent", "collections", "referenced_by"]
        ),
        json!({"id": "chair", "name": "chair", "kind": "mesh", "parent": "table",
            "collections": ["set"],
            "referenced_by": ["annotation/0", "collection/set", "entity/leg"]})
    );
    // The default fields.
    let result = folder.query(json!({"where": {"name": "table"}}));
    assert_eq!(
        result["items"],
        json!([{"id": "table", "name": "table", "kind": "empty", "parent": null}])
    );
    let only_id = folder.query(json!({"where": {"name": "table"}, "fields": []}));
    assert_eq!(only_id["items"], json!([{"id": "table"}]));
    let item = folder.item("table", &["world_bounds", "transform", "world_matrix"]);
    assert_eq!(item["world_bounds"], Value::Null);
    assert_eq!(
        item["transform"],
        folder.document()["entities"]["table"]["transform"]
    );
    let rows: [[f64; 4]; 4] = serde_json::from_value(item["world_matrix"].clone()).unwrap();
    assert_eq!(rows.concat(), folder.world("table"));
}

#[test]
fn the_material_of_a_slot_and_the_box_of_bounds_are_filters() {
    let mut asset = triangle();
    asset["material_slots"] = json!(["paint"]);
    asset["triangles"]["t"]["material_slot"] = json!(0);
    let folder = Folder::with([
        material("paint", 0.5),
        material("other", 0.5),
        step("mesh.set_asset", json!({"mesh": "seat", "asset": asset})),
        step(
            "scene.create",
            json!({"id": "slot", "kind": "mesh", "mesh": "seat", "translation": [10, 0, 0]}),
        ),
        step(
            "scene.create",
            json!({"id": "over", "kind": "mesh", "mesh": "seat", "material": "other", "translation": [20, 0, 0]}),
        ),
        cube("near", [0.0; 3]),
        cube("far", [3.0, 0.0, 0.0]),
        empty("point"),
    ]);
    assert_eq!(folder.found(json!({"material": "paint"})), ["slot"]);
    assert_eq!(folder.found(json!({"material": "other"})), ["over"]);
    // The face of `near` at x = 0.5 touches the box.
    let filter = json!({"bounds": {"min": [0.5, -1, -1], "max": [1, 1, 1]}});
    assert_eq!(folder.found(filter), ["near"]);
    let filter = json!({"bounds": {"min": [-100, -100, -100], "max": [100, 100, 100]}});
    assert_eq!(folder.found(filter), ["far", "near", "over", "slot"]);
    let bounds = &folder.item("slot", &["world_bounds"])["world_bounds"];
    close(&bounds["min"], &[10.0, 0.0, 0.0]);
    close(&bounds["max"], &[11.0, 1.0, 0.0]);
}

#[test]
fn a_wrong_query_names_what_it_knows() {
    let folder = furnished();
    let error = folder.fails(
        "scene.query",
        json!({"where": {"colour": 1}}),
        "input.unknown_field",
        "/where/colour",
    );
    let text = format!("{} {}", error.message, error.hint);
    for filter in [
        "kind",
        "name",
        "collection",
        "parent",
        "material",
        "bounds",
        "referenced_by",
    ] {
        assert!(text.contains(filter), "{filter}: {text}");
    }
    let error = folder.fails(
        "scene.query",
        json!({"fields": ["id", "colour"]}),
        "input.invalid",
        "/fields/1",
    );
    let text = format!("{} {}", error.message, error.hint);
    assert!(text.contains("world_bounds"), "{text}");
    for (filter, code, path) in [
        (json!({"kind": "cube"}), "input.invalid", "/where/kind"),
        (
            json!({"collection": "ghost"}),
            "collection.not_found",
            "/where/collection",
        ),
        (
            json!({"parent": "ghost"}),
            "entity.not_found",
            "/where/parent",
        ),
        (
            json!({"material": "ghost"}),
            "material.not_found",
            "/where/material",
        ),
        (
            json!({"referenced_by": "chair"}),
            "input.invalid",
            "/where/referenced_by",
        ),
        (
            json!({"bounds": {"min": [1, 0, 0], "max": [0, 0, 0]}}),
            "input.invalid",
            "/where/bounds",
        ),
        (
            json!({"bounds": {"min": [0, 0], "max": [1, 1, 1]}}),
            "input.invalid",
            "/where/bounds/min",
        ),
    ] {
        folder.fails("scene.query", json!({ "where": filter }), code, path);
    }
    // `ops describe` explains the filters.
    let schema = operations().find("scene.query").unwrap().input_schema();
    let schema = schema.to_string();
    for filter in [
        "kind",
        "name",
        "collection",
        "parent",
        "material",
        "bounds",
        "referenced_by",
    ] {
        assert!(
            schema.contains(&format!("\"{filter}\"")),
            "{filter}: {schema}"
        );
    }
}

#[test]
fn a_name_pattern_counts_characters_and_stays_fast() {
    let long = "a".repeat(5000);
    let named = |id: &str, name: &str| {
        let input = json!({"id": id, "kind": "empty", "name": name});
        step("scene.create", input)
    };
    let folder = Folder::with([
        named("cn", "椅子"),
        named("long", &long),
        named("stool", "oak stool"),
    ]);
    for (pattern, expected) in [
        ("??", vec!["cn"]),
        ("?子", vec!["cn"]),
        ("oak*", vec!["stool"]),
        ("oak stool*", vec!["stool"]),
        ("*o*t*l", vec!["stool"]),
        ("*", vec!["cn", "long", "stool"]),
    ] {
        assert_eq!(
            folder.found(json!({ "name": pattern })),
            expected,
            "{pattern}"
        );
    }
    // 100 stars: to try every way of sharing the text between them would never end.
    let started = Instant::now();
    let pattern = format!("{}b", "*a".repeat(100));
    assert_eq!(
        folder.found(json!({ "name": pattern })),
        Vec::<String>::new()
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    folder.found(json!({"name": "?".repeat(256)}));
    folder.fails(
        "scene.query",
        json!({"where": {"name": "?".repeat(257)}}),
        "input.invalid",
        "/where/name",
    );
}

#[test]
fn a_referrer_that_does_not_exist_is_refused() {
    let folder = furnished();
    for (referrer, code) in [
        ("entity/ghost", "entity.not_found"),
        ("collection/ghost", "collection.not_found"),
        ("door/ghost", "door.not_found"),
        ("annotation/1", "input.invalid"),
        ("annotation/x", "input.invalid"),
        ("entity/", "input.invalid"),
        ("active_camera/eye", "input.invalid"),
    ] {
        folder.fails(
            "scene.query",
            json!({"where": {"referenced_by": referrer}}),
            code,
            "/where/referenced_by",
        );
    }
    folder.ok("scene.set_active_camera", json!({}));
    assert_eq!(
        folder.found(json!({"referenced_by": "active_camera"})),
        Vec::<String>::new()
    );
}

#[test]
fn an_instance_without_geometry_has_no_bounds() {
    let folder = Folder::with([empty("point")]);
    folder.ok("collection.create", json!({"id": "none"}));
    folder.batch(collection("points", &["point"]));
    folder.batch([
        instance("of_none", "none", [0.0; 3]),
        instance("of_points", "points", [0.0; 3]),
    ]);
    for id in ["of_none", "of_points"] {
        let item = folder.item(id, &["world_bounds"]);
        assert_eq!(item["world_bounds"], Value::Null, "{item}");
    }
}

#[test]
fn query_reads_an_asset_only_when_it_needs_it() {
    let folder = Folder::with([
        material("paint", 0.5),
        step(
            "mesh.set_asset",
            json!({"mesh": "seat", "asset": triangle()}),
        ),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "mesh", "mesh": "seat"}),
        ),
    ]);
    for file in fs::read_dir(folder.project().join("assets")).unwrap() {
        fs::write(file.unwrap().path(), "damaged").unwrap();
    }
    assert_eq!(
        folder.query(json!({"fields": ["id", "kind", "transform", "world_matrix"]}))["total"],
        1
    );
    for input in [
        json!({"fields": ["world_bounds"]}),
        json!({"where": {"bounds": {"min": [0, 0, 0], "max": [1, 1, 1]}}}),
        json!({"where": {"material": "paint"}}),
    ] {
        let error = folder.try_run("scene.query", input).unwrap_err();
        assert_eq!(error.code.as_str(), "project.corrupt", "{error}");
    }
}

// ---- drawing and export ----

/// A cube in the collection `set` and an instance of it at x = 5.
fn copied() -> Folder {
    let folder = Folder::with([cube("chair", [0.0; 3])]);
    folder.batch(collection("set", &["chair"]));
    folder.batch([instance("copy", "set", [5.0, 0.0, 0.0])]);
    folder
}

#[test]
fn diagnose_has_the_copies_and_not_the_hidden_entities() {
    let folder = copied();
    let report = folder.diagnose();
    assert_eq!(report["geometry"]["triangles"], 24, "{report}");
    assert_eq!(report["geometry"]["bounds"]["max"][0], 5.5, "{report}");
    assert_eq!(report["counts"]["entities"], 2);
    // The original is hidden. The instance still shows it.
    folder.ok(
        "collection.set_visible",
        json!({"id": "set", "visible": false}),
    );
    let report = folder.diagnose();
    assert_eq!(report["geometry"]["triangles"], 12, "{report}");
    assert_eq!(report["geometry"]["bounds"]["min"][0], 4.5, "{report}");
    // Now the instance is hidden too.
    folder.ok("collection.create", json!({"id": "off", "visible": false}));
    folder.ok("collection.link", json!({"id": "off", "add": ["copy"]}));
    assert_eq!(folder.diagnose()["geometry"]["triangles"], 0);
    // A query still returns hidden entities.
    assert_eq!(folder.found(json!({})), ["chair", "copy"]);
}

#[test]
fn usd_writes_copies_as_geometry_and_hidden_ones_as_invisible() {
    let folder = copied();
    let (done, text) = folder.export("a.usda");
    assert_eq!(done.result["meshes"], 2, "{}", done.result);
    assert_eq!(done.result["entities"], 3, "{}", done.result);
    assert!(text.contains("def Xform \"Instance\""), "{text}");
    assert!(!text.contains("invisible"), "{text}");
    assert!(
        done.warnings.iter().any(|w| w.path == "/collections"),
        "{:?}",
        done.warnings
    );
    folder.ok(
        "collection.set_visible",
        json!({"id": "set", "visible": false}),
    );
    let (_, text) = folder.export("b.usda");
    assert_eq!(
        text.matches("token visibility = \"invisible\"").count(),
        1,
        "{text}"
    );
}

#[test]
fn an_image_shows_copies_and_leaves_out_hidden_entities() {
    let folder = copied();
    folder.batch([
        step(
            "scene.create",
            json!({"id": "eye", "kind": "camera", "translation": [2.5, 0, 12]}),
        ),
        step("scene.set_active_camera", json!({"id": "eye"})),
    ]);
    let render = |folder: &Folder, name: &str| -> Option<Vec<u8>> {
        let output = folder.0.join(name);
        let input = json!({"output": output, "width": 64, "height": 64});
        match folder.try_run("render.image", input) {
            Ok(_) => Some(fs::read(output).unwrap()),
            Err(error)
                if ["render.no_adapter", "render.unavailable"].contains(&error.code.as_str()) =>
            {
                if formora::adapter::require_gpu_enabled()
                    && (error.code.as_str() == "render.no_adapter" || cfg!(feature = "preview"))
                {
                    panic!("render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping: {error}");
                }
                eprintln!("skipped: {error}");
                None
            }
            Err(error) => panic!("{error}"),
        }
    };
    let Some(both) = render(&folder, "both.png") else {
        return;
    };
    folder.ok(
        "collection.set_visible",
        json!({"id": "set", "visible": false}),
    );
    let copy_only = render(&folder, "copy.png").unwrap();
    assert!(both != copy_only);
    // The same picture as from a scene with only the cube at the place of the copy.
    let plain = Folder::with([
        cube("box", [5.0, 0.0, 0.0]),
        step(
            "scene.create",
            json!({"id": "eye", "kind": "camera", "translation": [2.5, 0, 12]}),
        ),
        step("scene.set_active_camera", json!({"id": "eye"})),
    ]);
    assert!(render(&plain, "plain.png").unwrap() == copy_only);
}

#[test]
fn usd_writes_what_the_copies_use_also_for_the_instance_alone() {
    let folder = Folder::with([
        material("paint", 0.25),
        step(
            "mesh.set_asset",
            json!({"mesh": "seat", "asset": triangle()}),
        ),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "mesh", "mesh": "seat", "material": "paint"}),
        ),
    ]);
    folder.batch(collection("set", &["chair"]));
    folder.batch([
        instance("copy", "set", [5.0, 0.0, 0.0]),
        // A child with the name of the prim that holds the copies.
        step(
            "scene.create",
            json!({"id": "Instance", "kind": "empty", "parent": "copy"}),
        ),
    ]);
    let output = folder.0.join("one.usda");
    let done = folder.ok("usd.export", json!({"output": output, "ids": ["copy"]}));
    let text = fs::read_to_string(output).unwrap();
    assert_eq!(done.result["entities"], 3, "{}", done.result);
    assert_eq!(done.result["meshes"], 1, "{}", done.result);
    assert_eq!(done.result["materials"], 1, "{}", done.result);
    assert!(
        text.contains("custom string formora:id = \"copy/chair\""),
        "{text}"
    );
    assert_eq!(text.matches("def Xform \"Instance\"").count(), 1, "{text}");
    assert!(text.contains("def Xform \"id_496e7374616e6365\""), "{text}");
}

#[test]
fn usd_writes_nested_instances_and_only_the_hidden_copies_invisible() {
    let folder = Folder::with([cube("chair", [0.0; 3])]);
    folder.batch(collection("room", &["chair"]));
    folder.batch([instance("copy", "room", [0.0, 2.0, 0.0])]);
    folder.batch(collection("house", &["copy"]));
    folder.batch([instance("house1", "house", [0.0, 0.0, 3.0])]);
    let (done, text) = folder.export("a.usda");
    assert_eq!(done.result["entities"], 6, "{}", done.result);
    assert_eq!(done.result["meshes"], 3, "{}", done.result);
    assert!(!text.contains("invisible"), "{text}");
    // `chair` and `copy` are hidden. The copy of `copy` inside `house1` is not.
    folder.ok(
        "collection.set_visible",
        json!({"id": "room", "visible": false}),
    );
    folder.ok("collection.create", json!({"id": "off", "visible": false}));
    folder.ok("collection.link", json!({"id": "off", "add": ["copy"]}));
    let (_, text) = folder.export("b.usda");
    assert_eq!(
        text.matches("token visibility = \"invisible\"").count(),
        2,
        "{text}"
    );
}

fn hide_box(_: &Scene, evaluated: &mut EvaluatedScene) -> formora::operation::Result<()> {
    if let Some(element) = evaluated.elements.get_mut("box") {
        element.visible = false;
    }
    Ok(())
}

#[test]
fn drawing_and_export_read_what_the_evaluators_made() {
    let mut with_evaluator = registry().unwrap();
    with_evaluator
        .add_evaluator(Evaluator {
            stage: Stage::Modifier,
            name: "hide_box",
            run: hide_box,
        })
        .unwrap();
    let folder = Folder::with([
        cube("box", [0.0; 3]),
        step(
            "scene.create",
            json!({"id": "eye", "kind": "camera", "translation": [0, 0, 6]}),
        ),
        step("scene.set_active_camera", json!({"id": "eye"})),
    ]);
    let before = folder.bytes();
    let path = folder.project();
    let run = |registry: &Registry, name: &str, input: Value| {
        call(registry, name, input, Some(&path), Options::default())
    };
    let output = folder.0.join("hidden.usda");
    run(&with_evaluator, "usd.export", json!({"output": output})).unwrap();
    let text = fs::read_to_string(output).unwrap();
    assert!(text.contains("token visibility = \"invisible\""), "{text}");
    let input = json!({"geometry": true});
    let report = run(&with_evaluator, "scene.diagnose", input).unwrap();
    assert_eq!(report.result["geometry"]["triangles"], 0);
    assert_eq!(folder.diagnose()["geometry"]["triangles"], 12);
    assert!(folder.bytes() == before);

    let render = |registry: &Registry, name: &str| -> Option<Vec<u8>> {
        let output = folder.0.join(name);
        let input = json!({"output": output, "width": 64, "height": 64});
        match run(registry, "render.image", input) {
            Ok(_) => Some(fs::read(output).unwrap()),
            Err(error)
                if ["render.no_adapter", "render.unavailable"].contains(&error.code.as_str()) =>
            {
                if formora::adapter::require_gpu_enabled()
                    && (error.code.as_str() == "render.no_adapter" || cfg!(feature = "preview"))
                {
                    panic!("render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping: {error}");
                }
                eprintln!("skipped: {error}");
                None
            }
            Err(error) => panic!("{error}"),
        }
    };
    let Some(_shown) = render(operations(), "shown.png") else {
        return;
    };
    let hidden_err = run(
        &with_evaluator,
        "render.image",
        json!({"output": folder.0.join("hidden.png"), "width": 64, "height": 64}),
    )
    .unwrap_err();
    assert_eq!(hidden_err.code.as_str(), "render.empty_scene");
    folder.ok("scene.delete", json!({"id": "box"}));
    let gone_err = run(
        operations(),
        "render.image",
        json!({"output": folder.0.join("gone.png"), "width": 64, "height": 64}),
    )
    .unwrap_err();
    assert_eq!(gone_err.code.as_str(), "render.empty_scene");
}

#[test]
fn a_hidden_camera_still_looks() {
    let folder = Folder::with([
        cube("box", [0.0; 3]),
        step(
            "scene.create",
            json!({"id": "eye", "kind": "camera", "translation": [0, 0, 6]}),
        ),
        step("scene.set_active_camera", json!({"id": "eye"})),
    ]);
    let render = |name: &str| -> Option<Vec<u8>> {
        let output = folder.0.join(name);
        let input = json!({"output": output, "width": 64, "height": 64});
        match folder.try_run("render.image", input) {
            Ok(_) => Some(fs::read(output).unwrap()),
            Err(error)
                if ["render.no_adapter", "render.unavailable"].contains(&error.code.as_str()) =>
            {
                if formora::adapter::require_gpu_enabled()
                    && (error.code.as_str() == "render.no_adapter" || cfg!(feature = "preview"))
                {
                    panic!("render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping: {error}");
                }
                eprintln!("skipped: {error}");
                None
            }
            Err(error) => panic!("{error}"),
        }
    };
    let shown = render("shown.png");
    folder.ok("collection.create", json!({"id": "off", "visible": false}));
    folder.ok("collection.link", json!({"id": "off", "add": ["eye"]}));
    assert!(folder.diagnose()["passed"] == true);
    let Some(shown) = shown else {
        return;
    };
    assert!(render("hidden.png").unwrap() == shown);
}

fn refuse(_: &Scene, _: &mut EvaluatedScene) -> formora::operation::Result<()> {
    let code = formora::error::Code::SceneInvalid;
    Err(Error::new(code, "", "this evaluator always fails"))
}

#[test]
fn an_evaluator_error_is_a_finding_of_diagnose_and_an_error_of_the_export() {
    let mut with_evaluator = registry().unwrap();
    with_evaluator
        .add_evaluator(Evaluator {
            stage: Stage::Modifier,
            name: "refuse",
            run: refuse,
        })
        .unwrap();
    let folder = Folder::with([cube("box", [0.0; 3])]);
    let path = folder.project();
    let run = |name: &str, input: Value| {
        call(
            &with_evaluator,
            name,
            input,
            Some(&path),
            Options::default(),
        )
    };
    let report = run("scene.diagnose", json!({"geometry": true})).unwrap();
    assert_eq!(report.result["passed"], false, "{}", report.result);
    assert!(
        report
            .result
            .to_string()
            .contains("diagnose.geometry_range"),
        "{}",
        report.result
    );
    let output = folder.0.join("no.usda");
    let error = run("usd.export", json!({"output": output})).unwrap_err();
    assert_eq!(error.code.as_str(), "scene.invalid", "{error}");
    assert!(error.message.contains("always fails"), "{error}");
    assert!(!output.exists());
}

// ---- the command line ----

/// The words of a shell command. A quoted word has single quotes around all of it.
fn words(line: &str) -> Vec<&str> {
    let parts = line.split('\'').enumerate();
    parts
        .flat_map(|(i, part)| match i % 2 {
            0 => part.split_whitespace().collect(),
            _ => vec![part],
        })
        .collect()
}

impl Folder {
    /// The answer of one command of the binary, which has to succeed. It runs in this folder.
    #[track_caller]
    fn command(&self, line: &str) -> Value {
        let words = words(line);
        assert_eq!(words[0], "formora", "{line}");
        let output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(&words[1..])
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{line}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

#[test]
fn the_commands_of_the_issue_run() {
    let folder = Folder::new();
    for line in [
        "formora project init --project room.formora",
        "formora scene create --project room.formora --id floor --kind cube --size 4,3,0.1 --translation 0,0,-0.05",
        "formora scene set-transform --project room.formora --id floor --translation 0,0,-0.05 --rotation-euler-degrees 0,0,90",
        "formora scene rename --project room.formora --id floor --new-id ground",
        "formora scene create --project room.formora --id table --kind empty",
        "formora scene create --project room.formora --id chair --kind cube",
        "formora scene reparent --project room.formora --id chair --parent table",
        "formora scene duplicate --project room.formora --id chair --new-id chair2 --linked true --offset 1,0,0",
        "formora scene delete --project room.formora --id table --recursive true",
        "formora scene create --project room.formora --id wall_north --kind cube",
        "formora scene create --project room.formora --id wall_south --kind cube",
        "formora collection create --project room.formora --id walls",
        "formora collection link --project room.formora --id walls --add wall_north,wall_south",
    ] {
        folder.command(line);
    }
    let answer = folder.command(
        r#"formora scene query --project room.formora --where '{"kind":"mesh","collection":"walls"}' --fields id,world_bounds --limit 50"#,
    );
    assert_eq!(ids(&answer["result"]), ["wall_north", "wall_south"]);
    let alias = folder.command("formora query --project room.formora --limit 1");
    assert_eq!(alias["operation"], "scene.query");
    folder.command("formora collection delete --project room.formora --id walls");
    let left = folder.command("formora query --project room.formora");
    assert_eq!(ids(&left["result"]), ["ground", "wall_north", "wall_south"]);
}

#[test]
fn the_example_of_the_scene_page_gives_the_answer_that_it_shows() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/scene.md");
    let page = fs::read_to_string(page).unwrap();
    let (_, example) = page.split_once("\n### Example\n").expect("a section");
    let block = |language: &str| {
        let fence = format!("```{language}\n");
        let (_, rest) = example.split_once(&fence).expect("a block");
        rest.split_once("```").expect("an end").0
    };
    let folder = Folder::new();
    let mut last = Value::Null;
    for line in block("sh").lines() {
        last = folder.command(line);
    }
    let shown: Value = serde_json::from_str(block("json")).unwrap();
    assert_eq!(last, shown);
}

// ---- repair coverage (#128) ----

/// A mesh asset with `count` triangles on the XY plane.
fn fan_mesh(count: usize) -> Value {
    let mut vertices = serde_json::Map::new();
    let mut triangles = serde_json::Map::new();
    vertices.insert("c".into(), json!([0.0, 0.0, 0.0]));
    for i in 0..=count {
        let angle = (i as f64) * 0.001;
        vertices.insert(format!("v{i}"), json!([angle.cos(), angle.sin(), 0.0]));
    }
    for i in 0..count {
        triangles.insert(
            format!("t{i}"),
            json!({"vertices": ["c", format!("v{i}"), format!("v{}", i + 1)], "uv_layers": {}}),
        );
    }
    json!({"vertices": vertices, "triangles": triangles, "material_slots": []})
}

#[test]
fn render_image_and_diagnose_refuse_too_many_drawn_triangles() {
    let folder = Folder::new();
    let mut steps = vec![
        step(
            "mesh.set_asset",
            json!({"mesh": "fan", "asset": fan_mesh(1_000)}),
        ),
        step(
            "scene.create",
            json!({"id": "part", "kind": "mesh", "mesh": "fan"}),
        ),
        step(
            "scene.create",
            json!({"id": "eye", "kind": "camera", "translation": [0, 0, 5]}),
        ),
        step("scene.set_active_camera", json!({"id": "eye"})),
        step("collection.create", json!({"id": "unit"})),
        step("collection.link", json!({"id": "unit", "add": ["part"]})),
    ];
    let mut row = Vec::new();
    for i in 0..100 {
        let id = format!("r{i:02}");
        steps.push(instance(&id, "unit", [0.0; 3]));
        row.push(id);
    }
    steps.push(step("collection.create", json!({"id": "hundred"})));
    steps.push(step(
        "collection.link",
        json!({"id": "hundred", "add": row}),
    ));
    // 1 authored + 100 row copies + 40 * 100 nested copies = 4101 * 1000 > 4_000_000 triangles.
    for i in 0..40 {
        steps.push(instance(&format!("g{i:02}"), "hundred", [0.0; 3]));
    }
    folder.batch(steps);

    let output = folder.0.join("too_many.png");
    folder.fails(
        "render.image",
        json!({"output": output, "width": 64, "height": 64}),
        "limit.exceeded",
        "",
    );
    let report = folder.diagnose();
    assert_eq!(report["passed"], false, "{report}");
    assert_eq!(
        report["checks"][4]["error"]["code"], "diagnose.geometry_limit",
        "{report}"
    );
}

#[test]
fn query_parent_null_keeps_only_roots() {
    let folder = Folder::with([
        empty("root_a"),
        empty("root_b"),
        step(
            "scene.create",
            json!({"id": "child", "kind": "empty", "parent": "root_a"}),
        ),
    ]);
    assert_eq!(folder.found(json!({"parent": null})), ["root_a", "root_b"]);
    assert_eq!(folder.found(json!({"parent": "root_a"})), ["child"]);
    assert_eq!(folder.found(json!({})), ["child", "root_a", "root_b"]);
}

#[test]
fn query_world_bounds_refuses_non_finite_coordinates() {
    let folder = Folder::with([step(
        "scene.create",
        json!({"id": "huge", "kind": "cube", "size": [1e308, 1.0, 1.0], "translation": [1.5e308, 0.0, 0.0]}),
    )]);
    folder.fails(
        "scene.query",
        json!({"fields": ["world_bounds"]}),
        "scene.invalid",
        "",
    );
}

#[test]
fn query_bounds_filter_and_world_bounds_field_return_matching_bounds() {
    let folder = Folder::with([cube("near", [0.0, 0.0, 0.0]), cube("far", [10.0, 0.0, 0.0])]);
    let found = folder.ok(
        "scene.query",
        json!({
            "where": {"bounds": {"min": [-1.0, -1.0, -1.0], "max": [1.0, 1.0, 1.0]}},
            "fields": ["id", "world_bounds"]
        }),
    );
    let items = found.result["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "near");
    close(&items[0]["world_bounds"]["min"], &[-0.5, -0.5, -0.5]);
    close(&items[0]["world_bounds"]["max"], &[0.5, 0.5, 0.5]);
}

#[test]
fn hidden_parent_keeps_visible_child_in_diagnose_and_usd() {
    let folder = Folder::with([
        cube("parent", [2.0, 0.0, 0.0]),
        step(
            "scene.create",
            json!({"id": "child", "kind": "cube", "parent": "parent", "translation": [0.0, 3.0, 0.0]}),
        ),
        step("collection.create", json!({"id": "off", "visible": false})),
        step("collection.link", json!({"id": "off", "add": ["parent"]})),
    ]);
    let report = folder.diagnose();
    assert_eq!(report["geometry"]["triangles"], 12, "{report}");
    close(&report["geometry"]["bounds"]["min"], &[1.5, 2.5, -0.5]);
    close(&report["geometry"]["bounds"]["max"], &[2.5, 3.5, 0.5]);
    let (_, text) = folder.export("parent_hidden.usda");
    assert_eq!(
        text.matches("token visibility = \"invisible\"").count(),
        1,
        "{text}"
    );
    let parent_block = text.split("def Xform \"parent\"").nth(1).unwrap();
    let before_geom = parent_block.split("def Mesh \"Geometry\"").next().unwrap();
    assert!(!before_geom.contains("invisible"), "{before_geom}");
    let after_child = parent_block.split("def Xform \"child\"").nth(1).unwrap();
    assert!(!after_child.contains("invisible"), "{after_child}");
}

#[test]
fn hidden_outer_instance_hides_nested_copies_in_diagnose_and_usd() {
    let folder = Folder::with([cube("chair", [0.0; 3])]);
    folder.batch(collection("room", &["chair"]));
    folder.batch([instance("copy", "room", [0.0, 2.0, 0.0])]);
    folder.batch(collection("house", &["copy"]));
    folder.batch([
        instance("house1", "house", [0.0, 0.0, 3.0]),
        step("collection.create", json!({"id": "off", "visible": false})),
        step("collection.link", json!({"id": "off", "add": ["house1"]})),
    ]);
    // Only `chair` and `copy/chair` are visible (24 triangles); `house1/copy/chair` is hidden.
    assert_eq!(folder.diagnose()["geometry"]["triangles"], 24);
    let (_, text) = folder.export("outer_hidden.usda");
    assert_eq!(
        text.matches("token visibility = \"invisible\"").count(),
        1,
        "{text}"
    );
    let house1_block = text.split("def Xform \"house1\"").nth(1).unwrap();
    assert!(
        house1_block.contains("token visibility = \"invisible\""),
        "{house1_block}"
    );
}

#[test]
fn an_image_leaves_out_a_hidden_light() {
    let folder = Folder::with([
        cube("box", [0.0; 3]),
        step(
            "scene.create",
            json!({"id": "eye", "kind": "camera", "translation": [0, 0, 5]}),
        ),
        step(
            "scene.create",
            json!({"id": "lamp", "kind": "light", "translation": [0, 0, 2], "color": [1, 0, 0], "intensity": 800}),
        ),
        step("scene.set_active_camera", json!({"id": "eye"})),
    ]);
    let render = |folder: &Folder, name: &str| -> Option<Vec<u8>> {
        let output = folder.0.join(name);
        let input = json!({"output": output, "width": 64, "height": 64});
        match folder.try_run("render.image", input) {
            Ok(_) => Some(fs::read(output).unwrap()),
            Err(error)
                if ["render.no_adapter", "render.unavailable"].contains(&error.code.as_str()) =>
            {
                if formora::adapter::require_gpu_enabled()
                    && (error.code.as_str() == "render.no_adapter" || cfg!(feature = "preview"))
                {
                    panic!("render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping: {error}");
                }
                eprintln!("skipped: {error}");
                None
            }
            Err(error) => panic!("{error}"),
        }
    };
    let Some(lit) = render(&folder, "lit.png") else {
        return;
    };
    folder.batch([
        step("collection.create", json!({"id": "off", "visible": false})),
        step("collection.link", json!({"id": "off", "add": ["lamp"]})),
    ]);
    let hidden = render(&folder, "hidden.png").unwrap();
    assert!(lit != hidden);
    let plain = Folder::with([
        cube("box", [0.0; 3]),
        step(
            "scene.create",
            json!({"id": "eye", "kind": "camera", "translation": [0, 0, 5]}),
        ),
        step("scene.set_active_camera", json!({"id": "eye"})),
    ]);
    assert!(render(&plain, "plain.png").unwrap() == hidden);
}

#[test]
fn usd_marks_hidden_camera_and_light_on_their_content_prim() {
    let folder = Folder::with([
        step("scene.create", json!({"id": "eye", "kind": "camera"})),
        step("scene.create", json!({"id": "lamp", "kind": "light"})),
        step("collection.create", json!({"id": "off", "visible": false})),
        step(
            "collection.link",
            json!({"id": "off", "add": ["eye", "lamp"]}),
        ),
    ]);
    let (_, text) = folder.export("cam_light.usda");
    assert_eq!(
        text.matches("token visibility = \"invisible\"").count(),
        2,
        "{text}"
    );
    let eye_block = text.split("def Xform \"eye\"").nth(1).unwrap();
    let eye_xform = eye_block.split("def Camera \"Camera\"").next().unwrap();
    assert!(!eye_xform.contains("invisible"), "{eye_xform}");
    let eye_cam = eye_block
        .split("def Camera \"Camera\"")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap();
    assert!(
        eye_cam.contains("token visibility = \"invisible\""),
        "{eye_cam}"
    );

    let lamp_block = text.split("def Xform \"lamp\"").nth(1).unwrap();
    let lamp_xform = lamp_block
        .split("def SphereLight \"Light\"")
        .next()
        .unwrap();
    assert!(!lamp_xform.contains("invisible"), "{lamp_xform}");
    let lamp_light = lamp_block
        .split("def SphereLight \"Light\"")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap();
    assert!(
        lamp_light.contains("token visibility = \"invisible\""),
        "{lamp_light}"
    );
}

/// Parses the `matrix4d xformOp:transform` following `custom string formora:id = "<id>"`
/// into a column-major 4x4 matrix (USD stores row-vector rows, which are our columns).
fn usd_matrix(text: &str, id: &str) -> glam::DMat4 {
    let marker = format!("custom string formora:id = \"{id}\"");
    let after = text
        .split_once(&marker)
        .unwrap_or_else(|| panic!("missing {marker} in:\n{text}"))
        .1;
    let line = after
        .lines()
        .find(|l| l.contains("matrix4d xformOp:transform = "))
        .unwrap();
    let rhs = line.split("= ").nth(1).unwrap().trim();
    let numbers: Vec<f64> = rhs
        .replace(['(', ')'], " ")
        .split(',')
        .map(|s| s.trim().parse::<f64>().unwrap())
        .collect();
    assert_eq!(numbers.len(), 16, "{line}");
    glam::DMat4::from_cols_slice(&numbers)
}

#[test]
fn usd_xform_transform_of_moved_and_turned_copies_including_nested() {
    let folder = Folder::with([step(
        "scene.create",
        json!({
            "id": "chair",
            "kind": "cube",
            "translation": [1.0, 2.0, 3.0],
            "rotation_euler_degrees": [0.0, 0.0, 90.0]
        }),
    )]);
    folder.batch(collection("room", &["chair"]));
    folder.batch([step(
        "scene.create",
        json!({
            "id": "copy",
            "kind": "instance",
            "collection": "room",
            "translation": [4.0, 0.0, 0.0],
            "rotation_euler_degrees": [90.0, 0.0, 0.0]
        }),
    )]);
    folder.batch(collection("house", &["copy"]));
    folder.batch([step(
        "scene.create",
        json!({
            "id": "house1",
            "kind": "instance",
            "collection": "house",
            "translation": [0.0, 5.0, 0.0],
            "rotation_euler_degrees": [0.0, 90.0, 0.0]
        }),
    )]);
    let (_, text) = folder.export("transforms.usda");

    let m_chair = usd_matrix(&text, "chair");
    let m_copy = usd_matrix(&text, "copy");
    let m_copy_chair = usd_matrix(&text, "copy/chair");
    let m_house1 = usd_matrix(&text, "house1");
    let m_house1_copy = usd_matrix(&text, "house1/copy");
    let m_house1_copy_chair = usd_matrix(&text, "house1/copy/chair");

    // Each copy's local USD xformOp:transform equals its member's world matrix.
    let same = |a: glam::DMat4, b: glam::DMat4| {
        for (x, y) in a.to_cols_array().iter().zip(b.to_cols_array()) {
            assert!((x - y).abs() < 1e-9, "{a:?} != {b:?}");
        }
    };
    same(m_copy_chair, m_chair);
    same(m_house1_copy, m_copy);
    same(m_house1_copy_chair, m_chair);

    // Composing the USD hierarchy matches the evaluated world placement.
    let expected_copy_chair = m_copy * m_chair;
    let expected_deep = m_house1 * m_copy * m_chair;
    let copy_world = m_copy * m_copy_chair;
    let deep_world = m_house1 * m_house1_copy * m_house1_copy_chair;
    same(copy_world, expected_copy_chair);
    same(deep_world, expected_deep);
    // Verify the actual composed origin of house1/copy/chair:
    // chair origin (1, 2, 3) -> copy rotX(90) + (4,0,0) = (5, -3, 2) -> house1 rotY(90) + (0,5,0) = (2, 2, -5)
    let p = deep_world.transform_point3(glam::DVec3::ZERO);
    close(&json!(p.to_array()), &[2.0, 2.0, -5.0]);
}

#[test]
fn world_bounds_of_instance_with_two_members_and_nested_instance() {
    let folder = Folder::with([cube("a", [0.0, 0.0, 0.0]), cube("b", [4.0, 2.0, 0.0])]);
    folder.batch(collection("pair", &["a", "b"]));
    folder.batch([instance("copy", "pair", [10.0, 0.0, 0.0])]);
    let bounds = &folder.item("copy", &["world_bounds"])["world_bounds"];
    close(&bounds["min"], &[9.5, -0.5, -0.5]);
    close(&bounds["max"], &[14.5, 2.5, 0.5]);

    folder.batch(collection("outer", &["copy"]));
    folder.batch([instance("nested", "outer", [0.0, 0.0, 3.0])]);
    let nested_bounds = &folder.item("nested", &["world_bounds"])["world_bounds"];
    close(&nested_bounds["min"], &[9.5, -0.5, 2.5]);
    close(&nested_bounds["max"], &[14.5, 2.5, 3.5]);
}

#[test]
fn reparent_to_present_parent_keeps_transform_form_and_parent_inverse() {
    let folder = with_parent_inverse();
    let mut document = folder.document();
    document["entities"]["b"]["transform"]["rotation"] =
        json!({"kind": "euler", "angles": [0.1, 0.2, 0.3], "order": "xyz"});
    document["entities"]["b"]["transform"]["delta"] = json!({
        "translation": [1.0, 0.0, 0.0],
        "euler": [0.0, 0.0, 0.0],
        "quaternion_wxyz": [1.0, 0.0, 0.0, 0.0],
        "scale": [1.0, 1.0, 1.0]
    });
    folder.write(&document);
    let before = folder.content();
    folder.ok("scene.reparent", json!({"id": "b", "parent": "a"}));
    assert_eq!(folder.content(), before);
    // Root reparented to root also keeps everything unchanged.
    folder.ok("scene.reparent", json!({"id": "a"}));
    assert_eq!(folder.content(), before);
}

#[test]
fn reparent_keep_world_false_drops_parent_inverse() {
    let folder = Folder::with([
        step(
            "scene.create",
            json!({"id": "a", "kind": "empty", "translation": [1.0, 0.0, 0.0]}),
        ),
        step(
            "scene.create",
            json!({"id": "other", "kind": "empty", "translation": [0.0, 0.0, 5.0]}),
        ),
        step(
            "scene.create",
            json!({"id": "b", "kind": "empty", "parent": "a", "translation": [0.0, 2.0, 0.0]}),
        ),
    ]);
    let mut document = folder.document();
    let inverse = json!([[1, 0, 0, 9], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]);
    document["object_context"] =
        json!({"states": {"b": {"parent_inverse": inverse, "locked": true}}});
    folder.write(&document);
    let stored_before = folder.document()["entities"]["b"]["transform"].clone();
    folder.ok(
        "scene.reparent",
        json!({"id": "b", "parent": "other", "keep_world": false}),
    );
    assert_eq!(
        folder.document()["entities"]["b"]["transform"],
        stored_before
    );
    assert_eq!(
        folder.document()["object_context"]["states"],
        json!({"b": {"locked": true}})
    );
    let expected = [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 2.0, 0.0, 0.0, 1.0, 5.0, 0.0, 0.0, 0.0, 1.0,
    ];
    same_matrix(&expected, &folder.world("b"));
}

#[test]
fn collection_link_names_bad_entry_in_add_when_not_last() {
    let folder = Folder::with([empty("a"), empty("b")]);
    folder.batch([
        step("collection.create", json!({"id": "set"})),
        instance("self_inst", "set", [0.0; 3]),
    ]);
    // Missing entity in the middle of `add`.
    folder.fails(
        "collection.link",
        json!({"id": "set", "add": ["a", "missing", "b"]}),
        "entity.not_found",
        "/add/1",
    );
    // Cycle-creating instance in the middle of `add`.
    folder.fails(
        "collection.link",
        json!({"id": "set", "add": ["a", "self_inst", "b"]}),
        "scene.instance_cycle",
        "/add/1",
    );
    // Depth-exceeding instance at index 0 of 3.
    let mut steps = vec![step("collection.create", json!({"id": "d0"}))];
    for level in 1..=32 {
        let inst = format!("i{level}");
        let prev = format!("d{}", level - 1);
        steps.push(instance(&inst, &prev, [0.0; 3]));
        steps.push(step(
            "collection.create",
            json!({"id": format!("d{level}")}),
        ));
        if level < 32 {
            steps.push(step(
                "collection.link",
                json!({"id": format!("d{level}"), "add": [inst]}),
            ));
        }
    }
    steps.push(instance("i33", "d32", [0.0; 3]));
    folder.batch(steps);
    folder.fails(
        "collection.link",
        json!({"id": "d32", "add": ["i32", "a", "b"]}),
        "limit.exceeded",
        "/add/0",
    );
}

#[test]
fn usd_export_refuses_a_copy_id() {
    let folder = copied();
    let output = folder.0.join("copy_only.usda");
    folder.fails(
        "usd.export",
        json!({"output": output, "ids": ["copy/chair"]}),
        "entity.not_found",
        "/ids/0",
    );
}

#[test]
fn copy_with_non_finite_placement_fails_query_diagnose_and_usd() {
    let folder = Folder::with([cube("chair", [1e308, 0.0, 0.0])]);
    folder.batch(collection("set", &["chair"]));
    folder.batch([instance("copy", "set", [1e308, 0.0, 0.0])]);
    folder.fails(
        "scene.query",
        json!({"fields": ["world_bounds"]}),
        "scene.invalid",
        "",
    );
    let output = folder.0.join("bad.usda");
    folder.fails("usd.export", json!({"output": output}), "scene.invalid", "");
    let report = folder.diagnose();
    assert_eq!(report["passed"], false, "{report}");
    assert_eq!(
        report["checks"][4]["error"]["code"], "diagnose.geometry_range",
        "{report}"
    );
}

#[test]
fn duplicate_refuses_derived_mesh_and_material_ids_that_are_too_long() {
    let long_mesh = "m".repeat(120);
    let long_mat = "p".repeat(120);
    let folder = Folder::with([
        material(&long_mat, 0.5),
        step(
            "mesh.set_asset",
            json!({"mesh": long_mesh, "asset": triangle()}),
        ),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "mesh", "mesh": long_mesh, "material": long_mat}),
        ),
    ]);
    // 8 + 1 + 120 = 129 > 128 -> refused for unlinked mesh/material copy.
    folder.fails(
        "scene.duplicate",
        json!({"id": "chair", "new_id": "12345678", "linked": false}),
        "input.invalid",
        "/new_id",
    );
    // 7 + 1 + 120 = 128 -> allowed.
    folder.ok(
        "scene.duplicate",
        json!({"id": "chair", "new_id": "1234567", "linked": false}),
    );
    // Also test material alone (primitive cube with long material ID).
    let folder_mat = Folder::with([
        material(&long_mat, 0.5),
        step(
            "scene.create",
            json!({"id": "box", "kind": "cube", "material": long_mat}),
        ),
    ]);
    folder_mat.fails(
        "scene.duplicate",
        json!({"id": "box", "new_id": "12345678", "linked": false}),
        "input.invalid",
        "/new_id",
    );
}
