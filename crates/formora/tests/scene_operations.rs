//! Structure operations, collections, instances and `scene.query`, as docs/scene.md describes them.
use formora::call::{Completed, Options};
use formora::error::Error;
use formora::operation::{Effect, ProjectUse, Registry};
use formora::operations::registry;
use formora::project::call;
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
            let folder = Folder::new();
            for before in &example.after {
                folder.ok(&before.operation, before.input.clone());
            }
            let before = folder.content();
            folder.ok(operation.name(), example.input.clone());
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
        assert_ne!(folder.content(), before, "{name}");
        folder.ok("history.undo", json!({}));
        assert_eq!(folder.content(), before, "{name}");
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
    folder.fails("collection.link", json!({"id": "set"}), "input.invalid", "");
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
    document["object_context"] = json!({"states": {"b": {"parent_inverse": inverse}}});
    folder.write(&document);
    let before = folder.world("b");
    folder.ok("scene.rename", json!({"id": "b", "new_id": "moved"}));
    same_matrix(&before, &folder.world("moved"));
    folder.ok("scene.reparent", json!({"id": "moved"}));
    same_matrix(&before, &folder.world("moved"));
    assert!(
        folder.document()["object_context"]["states"]
            .get("moved")
            .is_none()
    );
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
    // An entity that keeps its ID keeps its name, and the new ID does not change it.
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

// ---- delete ----

#[test]
fn delete_of_a_parent_needs_recursive() {
    let folder = furnished();
    folder.ok("scene.delete", json!({"id": "copy"}));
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
    folder.ok("scene.delete", json!({"id": "a", "recursive": true}));
    assert_eq!(folder.document()["entities"], json!({}));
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
fn query_reads_an_asset_only_when_it_needs_it() {
    let folder = Folder::with([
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

// ---- the command line ----

#[test]
fn the_commands_of_the_issue_run() {
    let folder = Folder::new();
    let run = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(arguments)
            .arg("--project")
            .arg(Path::new("p.formora"))
            .current_dir(&folder.0)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{arguments:?}: {output:?}");
    };
    run(&[
        "scene",
        "create",
        "--id",
        "wall_north",
        "--kind",
        "cube",
        "--size",
        "4,3,0.1",
        "--translation",
        "0,0,-0.05",
    ]);
    run(&["scene", "create", "--id", "wall_south", "--kind", "cube"]);
    run(&["collection", "create", "--id", "walls"]);
    run(&[
        "collection",
        "link",
        "--id",
        "walls",
        "--add",
        "wall_north,wall_south",
    ]);
    run(&[
        "scene",
        "set-transform",
        "--id",
        "wall_north",
        "--relative",
        "true",
        "--translation",
        "0,1,0",
    ]);
    run(&["scene", "rename", "--id", "wall_south", "--new-id", "south"]);
    run(&[
        "scene",
        "reparent",
        "--id",
        "south",
        "--parent",
        "wall_north",
    ]);
    run(&[
        "scene",
        "duplicate",
        "--id",
        "wall_north",
        "--new-id",
        "two",
        "--linked",
        "true",
        "--offset",
        "1,0,0",
    ]);
    run(&[
        "scene",
        "query",
        "--where",
        r#"{"kind":"mesh","collection":"walls"}"#,
        "--fields",
        "id,world_bounds",
        "--limit",
        "50",
    ]);
    run(&["query", "--limit", "1"]);
    run(&["scene", "delete", "--id", "two", "--recursive", "true"]);
    run(&["collection", "delete", "--id", "walls"]);
}
