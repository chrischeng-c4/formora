//! The contract of a call: the result envelope, exit codes, changes, dry runs, expected
//! revisions, batches and aliases. See `docs/operations.md`.
use super::{NEW, ROOM as PROJECT, Workspace, repository_file};
use formora::call::Options;
use formora::changes::between;
use formora::error::Code;
use formora::operation::{
    Operation, Project, QueryContext, RegistrationError, Registry, Result as OperationResult,
};
use formora::operations::{reference, registry};
use formora::scene::Scene;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// The length of the large note below.
const MIB: usize = 1024 * 1024;

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Workspace {
    /// The SHA-256 of every file, also of the locks.
    fn hashes(&self) -> BTreeMap<PathBuf, String> {
        fn collect(folder: &std::path::Path, files: &mut BTreeMap<PathBuf, String>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(&path, files);
                } else {
                    let content = std::fs::read(&path).unwrap();
                    files.insert(path, sha256(&content));
                }
            }
        }
        let mut files = BTreeMap::new();
        collect(&self.0, &mut files);
        files
    }

    fn revision(&self) -> u64 {
        self.scene(PROJECT).revision
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.path(name), content).unwrap();
    }

    /// `ops run` on the project with more options, and the answer at this exit code.
    #[track_caller]
    fn call(&self, name: &str, input: &Value, options: &[&str], exit: i32) -> Value {
        let arguments = [
            &["ops", "run", name, "--project", PROJECT, "--input", "-"],
            options,
        ]
        .concat();
        self.answer(&arguments, input.to_string().as_bytes(), exit)
    }

    #[track_caller]
    fn batch(&self, steps: Value) -> Value {
        self.call("batch.run", &json!({"operations": steps}), &[], 0)
    }

    /// The error of a batch that changed nothing.
    #[track_caller]
    fn batch_error(&self, steps: Value, code: &str, path: &str) -> Value {
        let input = json!({"operations": steps});
        self.run_error("batch.run", PROJECT, &input, code, path)
    }
}

fn step(operation: &str, input: Value) -> Value {
    json!({"operation": operation, "input": input})
}

fn create(id: &str) -> Value {
    step("scene.create", json!({"id": id, "kind": "empty"}))
}

fn reference_to(pointer: &str) -> Value {
    json!({"$ref": pointer})
}

// ---- the envelope ----

#[test]
fn a_success_has_exactly_these_fields() {
    let workspace = Workspace::room();
    let answer = workspace.call("scene.create", &json!({"id": "a", "kind": "empty"}), &[], 0);
    let revision = workspace.revision();
    assert_eq!(
        answer,
        json!({
            "ok": true, "operation": "scene.create", "revision": revision,
            "changes": {"entities": {"added": ["a"]}}, "result": {"id": "a"}, "warnings": []
        })
    );
    // A query changes nothing.
    let answer = workspace.call("scene.inspect", &json!({"id": "a"}), &[], 0);
    assert_eq!(answer["changes"], json!({}));
    assert_eq!(answer["revision"], revision);
    assert!(answer.get("dry_run").is_none(), "{answer}");
    let answer = workspace.call("usd.export", &json!({"output": "a.usda"}), &[], 0);
    assert_eq!(answer["changes"], json!({}));
    // Without a project there is nothing that could change.
    let answer = workspace.ok(&["ops", "list", "--limit", "1"]);
    assert!(answer.get("changes").is_none(), "{answer}");
    assert!(answer.get("revision").is_none(), "{answer}");
}

#[test]
fn success_failure_and_usage_each_write_one_document() {
    let workspace = Workspace::room();
    for (arguments, exit) in [
        (&["scene", "inspect", "--project", PROJECT][..], 0),
        (
            &["scene", "delete", "--project", PROJECT, "--id", "ghost"],
            1,
        ),
        (&["scene", "delete", "--id", "floor"], 64),
    ] {
        let output = workspace.formora(arguments, b"");
        assert_eq!(output.status.code(), Some(exit), "{arguments:?}");
        // `from_slice` refuses a second value behind the first one.
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(answer["ok"], exit == 0, "{answer}");
        assert_eq!(output.stdout.last(), Some(&b'\n'));
    }
}

#[test]
fn a_check_that_finds_problems_exits_with_2_and_changes_nothing() {
    let workspace = Workspace::room();
    let mut broken = json!(workspace.scene(PROJECT));
    broken["active_camera"] = json!("ghost");
    workspace.store(PROJECT, &broken);
    let before = workspace.hashes();
    let answer = workspace.call("scene.diagnose", &json!({}), &[], 2);
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["passed"], false);
    assert_eq!(answer["changes"], json!({}));
    assert_eq!(workspace.hashes(), before);
}

#[test]
fn a_usage_error_names_the_operation_if_the_command_line_does() {
    let workspace = Workspace::room();
    let before = workspace.hashes();
    for (arguments, operation) in [
        (&["scene", "create", "--id", "a"][..], json!("scene.create")),
        (&["ops", "run", "scene.create"], json!("scene.create")),
        (
            &["scene", "delete", "--project", PROJECT, "--colour", "1"],
            json!("scene.delete"),
        ),
        (
            &[
                "scene",
                "delete",
                "--project",
                PROJECT,
                "--expect-revision",
                "x",
            ],
            json!("scene.delete"),
        ),
        (
            &[
                "scene",
                "delete",
                "--project",
                PROJECT,
                "--expect-revision",
                "-1",
            ],
            json!("scene.delete"),
        ),
        (
            &["scene", "delete", "--project", PROJECT, "--expect-revision"],
            json!("scene.delete"),
        ),
        (
            &[
                "scene",
                "delete",
                "--project",
                PROJECT,
                "--dry-run",
                "--dry-run",
            ],
            json!("scene.delete"),
        ),
        (
            &["ops", "list", "--expect-revision", "1"],
            json!("ops.list"),
        ),
        (&["scenes", "create"], Value::Null),
        (&["mesh", "explode"], Value::Null),
        (&["ops"], Value::Null),
        (&["undo"], json!("history.undo")),
    ] {
        workspace.usage(arguments);
        let answer = workspace.answer(arguments, b"", 64);
        assert_eq!(answer["operation"], operation, "{arguments:?}");
    }
    assert_eq!(workspace.hashes(), before);
}

#[test]
fn a_failed_import_has_its_stage_and_hashes_in_details() {
    let workspace = Workspace::new();
    let manifest = workspace.read("model/manifest.json");
    let mut input = json!({
        "manifest": "model/manifest.json", "expected_manifest_sha256": "0".repeat(64),
        "output": "imported"
    });
    let arguments = ["ops", "run", "model.import", "--input", "-"];
    let run = |input: &Value| workspace.error(&arguments, input.to_string().as_bytes());
    assert_eq!(
        run(&input)["details"],
        json!({"stage": "manifest_hash", "observed_manifest_sha256": sha256(&manifest)})
    );
    input["expected_manifest_sha256"] = json!(sha256(&manifest));
    workspace.write("model/model.scene.json", "[]");
    assert_eq!(
        run(&input)["details"],
        json!({
            "stage": "scene_hash", "observed_manifest_sha256": sha256(&manifest),
            "observed_scene_sha256": sha256(b"[]")
        })
    );
    input["manifest"] = json!("absent.json");
    assert_eq!(run(&input)["details"], json!({"stage": "read_manifest"}));
    // Other errors have none.
    let error = workspace.error(&["ops", "describe", "no.such"], b"");
    assert!(error.get("details").is_none(), "{error}");
}

// ---- changes ----

#[test]
fn changes_compare_documents_without_knowing_their_fields() {
    let before = json!({
        "revision": 1, "name": "a", "gone": {"x": 1}, "list": [1, 2, 3], "none": null,
        "later": {"keep": 1, "edit": 1, "drop": 1}
    });
    let after = json!({
        "revision": 2, "name": "b", "list": [1, 9], "empty": {}, "nothing": [],
        "later": {"keep": 1, "edit": 2, "b": 1, "a": 1}
    });
    assert_eq!(
        between(&before, &after),
        json!({
            "fields": {"changed": ["name"]},
            "gone": {"removed": ["x"]},
            "later": {"added": ["a", "b"], "changed": ["edit"], "removed": ["drop"]},
            "list": {"changed": [1], "removed": [2]}
        })
    );
    assert_eq!(between(&before, &before), json!({}));
    // Indices are numbers, so 2 stands before 10.
    let longer = json!({"list": (0..12).collect::<Vec<_>>()});
    assert_eq!(
        between(&json!({}), &longer),
        json!({"list": {"added": (0..12).collect::<Vec<_>>()}})
    );
}

/// Every kind of part of the scene, each with the changes of one edit.
fn edits() -> Vec<(&'static str, Value, Value)> {
    let asset = json!({"vertices": {}, "triangles": {}, "material_slots": []});
    vec![
        (
            "scene.create",
            json!({"id": "a", "kind": "empty"}),
            json!({"entities": {"added": ["a"]}}),
        ),
        (
            "scene.set_transform",
            json!({"id": "a", "translation": [1, 0, 0]}),
            json!({"entities": {"changed": ["a"]}}),
        ),
        (
            "scene.set_transform",
            json!({"id": "a", "translation": [1, 0, 0]}),
            json!({}),
        ),
        (
            "material.set",
            json!({"id": "m", "base_color": [1, 0, 0, 1], "roughness": 1, "metallic": 0}),
            json!({"materials": {"added": ["m"]}}),
        ),
        // The scene has no field for mesh assets before the first one and after the last.
        (
            "mesh.set_asset",
            json!({"mesh": "s", "asset": asset}),
            json!({"mesh_assets": {"added": ["s"]}}),
        ),
        (
            "mesh.delete_asset",
            json!({"mesh": "s"}),
            json!({"mesh_assets": {"removed": ["s"]}}),
        ),
        (
            "door.create",
            json!({"id": "d", "entity": "a", "closed_rotation": [0, 0, 1, 0], "open_rotation": [0, 0, 0, 1], "duration_seconds": 1}),
            json!({"doors": {"added": ["d"]}, "entities": {"changed": ["a"]}}),
        ),
        (
            "annotation.add",
            json!({"text": "note"}),
            json!({"annotations": {"added": [0]}}),
        ),
        (
            "scene.set_active_camera",
            json!({}),
            json!({"fields": {"changed": ["active_camera"]}}),
        ),
        (
            "scene.advance",
            json!({"seconds": 0.5}),
            json!({"fields": {"changed": ["time_seconds"]}}),
        ),
        (
            "scene.create",
            json!({"id": "b", "kind": "empty"}),
            json!({"entities": {"added": ["b"]}}),
        ),
        (
            "scene.delete",
            json!({"id": "b"}),
            json!({"entities": {"removed": ["b"]}}),
        ),
    ]
}

#[test]
fn a_dry_run_reports_the_changes_of_the_real_call_and_writes_nothing() {
    let workspace = Workspace::room();
    for (name, input, changes) in edits() {
        let before = workspace.hashes();
        let revision = workspace.revision();
        let dry = workspace.call(name, &input, &["--dry-run"], 0);
        assert_eq!(workspace.hashes(), before, "{name}");
        assert_eq!(dry["dry_run"], true, "{dry}");
        assert_eq!(dry["revision"], revision, "{name}");
        assert_eq!(dry["changes"], changes, "{name} {input}");
        let real = workspace.call(name, &input, &[], 0);
        assert_eq!(real["changes"], dry["changes"], "{name}");
        assert_eq!(real["result"], dry["result"], "{name}");
        assert_eq!(real["warnings"], dry["warnings"], "{name}");
        assert_eq!(real["revision"], revision + 1, "{name}");
    }
}

#[test]
fn a_dry_run_needs_no_lock_and_fails_like_the_real_call() {
    let workspace = Workspace::room();
    let before = workspace.files();
    let lock = workspace.lock(PROJECT);
    let input = json!({"seconds": 1});
    let answer = workspace.call("scene.advance", &input, &["--dry-run"], 0);
    assert_eq!(answer["dry_run"], true);
    drop(lock);
    let ghost = json!({"id": "ghost"});
    let dry = workspace.call("scene.delete", &ghost, &["--dry-run"], 1);
    assert_eq!(dry, workspace.call("scene.delete", &ghost, &[], 1));
    // The real call takes the lock, but no file with content changes.
    assert!(workspace.files() == before);
    // With `false` it is a normal call.
    let revision = workspace.revision();
    let answer = workspace.call("scene.advance", &input, &["--dry-run", "false"], 0);
    assert!(answer.get("dry_run").is_none(), "{answer}");
    assert_eq!(workspace.revision(), revision + 1);
}

#[test]
fn an_external_operation_has_no_dry_run() {
    let workspace = Workspace::room();
    let before = workspace.hashes();
    for (name, input) in [
        ("usd.export", json!({"output": "a.usda"})),
        ("render.image", json!({"output": "a.png"})),
    ] {
        let answer = workspace.call(name, &input, &["--dry-run"], 1);
        assert_eq!(answer["error"]["code"], "input.unsupported", "{answer}");
    }
    let manifest = sha256(&workspace.read("model/manifest.json"));
    let answer = workspace.answer(
        &[
            "model",
            "import",
            "--manifest",
            "model/manifest.json",
            "--expected-manifest-sha256",
            &manifest,
            "--output",
            "imported",
            "--dry-run",
        ],
        b"",
        1,
    );
    assert_eq!(answer["error"]["code"], "input.unsupported", "{answer}");
    assert_eq!(workspace.hashes(), before);
}

// ---- the expected revision ----

#[test]
fn another_revision_than_the_expected_one_is_a_conflict() {
    // The demo room is at revision 1.
    let workspace = Workspace::room();
    for _ in 0..2 {
        workspace.call("scene.advance", &json!({"seconds": 1}), &[], 0);
    }
    assert_eq!(workspace.revision(), 3);
    let advance = json!({"seconds": 1});
    let batch = json!({"operations": [create("a")]});
    for (name, input, options) in [
        ("scene.advance", &advance, &["--expect-revision", "2"][..]),
        ("scene.advance", &advance, &["--expect-revision", "9"]),
        (
            "scene.advance",
            &advance,
            &["--expect-revision", "2", "--dry-run"],
        ),
        ("scene.inspect", &json!({}), &["--expect-revision", "2"]),
        ("batch.run", &batch, &["--expect-revision", "2"]),
    ] {
        let before = workspace.files();
        let answer = workspace.call(name, input, options, 1);
        assert_eq!(answer["error"]["code"], "revision.conflict", "{answer}");
        assert_eq!(answer["error"]["path"], "", "{answer}");
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(message.contains('3'), "{message}");
        assert!(workspace.files() == before, "{name} changed a file");
    }
    let answer = workspace.call("scene.advance", &advance, &["--expect-revision", "3"], 0);
    assert_eq!(answer["revision"], 4);
    let answer = workspace.call("batch.run", &batch, &["--expect-revision", "4"], 0);
    assert_eq!(answer["revision"], 5);
}

#[test]
fn the_help_of_an_edit_has_the_options_of_a_call() {
    let workspace = Workspace::new();
    let help = |arguments: &[&str]| {
        let output = workspace.formora(arguments, b"");
        assert_eq!(output.status.code(), Some(0), "{arguments:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    for arguments in [&["scene", "delete", "--help"][..], &["batch", "--help"]] {
        let text = help(arguments);
        assert!(text.contains("--dry-run"), "{text}");
        assert!(text.contains("--expect-revision"), "{text}");
    }
    assert!(!help(&["usd", "export", "--help"]).contains("--dry-run"));
    assert!(!help(&["ops", "list", "--help"]).contains("--expect-revision"));
}

#[test]
fn a_field_cannot_have_the_name_of_an_option_of_a_call() {
    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Taken {
        /// Taken.
        #[allow(dead_code)]
        dry_run: Option<bool>,
        /// Taken.
        #[allow(dead_code)]
        expect_revision: Option<u64>,
    }
    fn run(_: &mut QueryContext, _: Taken) -> OperationResult<u64> {
        Ok(0)
    }
    let mut registry = Registry::new();
    let operation = Operation::query("test.taken", "Take the names", run).example(json!({}));
    registry.add(operation).unwrap();
    let found = registry.audit().join("\n");
    assert!(found.contains("dry_run is reserved"), "{found}");
    assert!(found.contains("expect_revision is reserved"), "{found}");
}

// ---- the call that every frontend makes ----

#[test]
fn the_library_gives_nothing_to_save_after_a_dry_run() {
    let registry = registry().unwrap();
    let scene = Scene {
        revision: 7,
        ..Scene::default()
    };
    let project = Some(Project::of(&scene));
    let input = json!({"id": "a", "kind": "empty"});
    let options = |dry_run, expect_revision| Options {
        dry_run,
        expect_revision,
    };
    let dry = registry
        .call(
            "scene.create",
            input.clone(),
            project,
            options(true, Some(7)),
        )
        .unwrap();
    assert!(dry.scene.is_none());
    assert_eq!(dry.revision, Some(7));
    let real = registry
        .call("scene.create", input.clone(), project, Options::default())
        .unwrap();
    assert_eq!(real.scene.as_ref().unwrap().revision, 8);
    assert_eq!(real.revision, Some(8));
    assert_eq!(real.changes, dry.changes);
    assert_eq!(real.changes, Some(json!({"entities": {"added": ["a"]}})));
    let query = registry
        .call("scene.inspect", json!({}), project, Options::default())
        .unwrap();
    assert!(query.scene.is_none());
    assert_eq!(query.changes, Some(json!({})));
    let without = registry
        .call("ops.list", json!({}), project, Options::default())
        .unwrap();
    assert_eq!((without.revision, without.changes), (None, None));
    for (name, input, options, code) in [
        (
            "scene.create",
            input,
            options(false, Some(6)),
            "revision.conflict",
        ),
        (
            "ops.list",
            json!({}),
            options(false, Some(7)),
            "input.unsupported",
        ),
        (
            "usd.export",
            json!({"output": "never.usda"}),
            options(true, None),
            "input.unsupported",
        ),
    ] {
        let error = registry.call(name, input, project, options).unwrap_err();
        assert_eq!(error.code.as_str(), code, "{name}");
    }
}

// ---- batch ----

#[test]
fn a_batch_of_three_edits_is_one_revision() {
    let workspace = Workspace::room();
    let revision = workspace.revision();
    let answer = workspace.batch(json!([create("b"), create("c"), create("a")]));
    assert_eq!(answer["operation"], "batch.run");
    assert_eq!(answer["revision"], revision + 1);
    assert_eq!(workspace.revision(), revision + 1);
    assert_eq!(
        answer["result"],
        json!({"results": [{"id": "b"}, {"id": "c"}, {"id": "a"}]})
    );
    assert_eq!(
        answer["changes"],
        json!({"entities": {"added": ["a", "b", "c"]}})
    );
}

#[test]
fn a_batch_that_fails_at_the_seventh_step_changes_nothing() {
    let workspace = Workspace::room();
    let revision = workspace.revision();
    let mut steps: Vec<_> = (0..10).map(|i| create(&format!("e{i}"))).collect();
    steps[6] = step("scene.delete", json!({"id": "ghost"}));
    let error = workspace.batch_error(json!(steps), "entity.not_found", "/operations/6/input/id");
    assert!(error["message"].as_str().unwrap().contains("ghost"));
    assert_eq!(workspace.revision(), revision);
}

#[test]
fn a_batch_saves_and_reports_only_the_difference() {
    let workspace = Workspace::room();
    let answer = workspace.batch(json!([
        create("a"),
        step("scene.delete", json!({"id": "a"}))
    ]));
    assert_eq!(answer["changes"], json!({}));
    assert_eq!(answer["revision"], 2);
    // Queries see the scene of the step before, and the revision that the batch will save.
    let inspect = step("scene.inspect", json!({}));
    let answer = workspace.batch(json!([inspect, create("b"), inspect]));
    let results = &answer["result"]["results"];
    assert_eq!(results[0]["revision"], 2);
    assert!(results[0]["scene"]["entities"].get("b").is_none());
    assert_eq!(results[2]["revision"], 3);
    assert!(results[2]["scene"]["entities"].get("b").is_some());
}

#[test]
fn a_batch_of_queries_saves_nothing() {
    let workspace = Workspace::room();
    let before = workspace.stored(PROJECT);
    // A step without an input, and an operation without a project.
    let answer = workspace.batch(json!([
        {"operation": "scene.inspect"},
        step("ops.describe", json!({"name": "scene.create"}))
    ]));
    assert_eq!(answer["revision"], 1);
    assert_eq!(answer["changes"], json!({}));
    assert_eq!(answer["result"]["results"][1]["name"], "scene.create");
    assert_eq!(workspace.stored(PROJECT), before);
}

#[test]
fn a_batch_has_the_warnings_of_its_steps() {
    let workspace = Workspace::room();
    let asset = json!({
        "vertices": {"a": [0, 0, 0], "b": [1, 1, 0], "c": [1, 0, 0], "d": [0, 1, 0]},
        "triangles": {},
        "edges": {"ab": ["a", "b"], "bc": ["b", "c"], "cd": ["c", "d"], "da": ["d", "a"]},
        "polygons": {"face": {
            "vertices": ["a", "b", "c", "d"], "uv_layers": {}, "corner_normals": null,
            "normal": null, "smooth": false, "material_slot": null
        }},
        "material_slots": []
    });
    let answer = workspace.batch(json!([
        step("mesh.set_asset", json!({"mesh": "bow", "asset": asset})),
        create("a")
    ]));
    let warnings = answer["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{answer}");
    assert_eq!(warnings[0]["code"], "mesh.self_intersecting_polygon");
}

#[test]
fn a_dry_run_of_a_batch_has_the_changes_of_the_batch() {
    let workspace = Workspace::room();
    let input = json!({"operations": [
        create("a"),
        step("annotation.add", json!({"text": "n", "entity": reference_to("/results/0/id")}))
    ]});
    let before = workspace.hashes();
    let dry = workspace.call("batch.run", &input, &["--dry-run"], 0);
    assert_eq!(workspace.hashes(), before);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["revision"], 1);
    let real = workspace.call("batch.run", &input, &[], 0);
    assert_eq!(dry["changes"], real["changes"]);
    assert_eq!(dry["result"], real["result"]);
}

#[test]
fn a_reference_takes_a_value_of_an_earlier_result() {
    let workspace = Workspace::room();
    let time = reference_to("/results/1/time_seconds");
    let answer = workspace.batch(json!([
        create("a"),
        step("scene.advance", json!({"seconds": 2})),
        // As a number, inside a list, and as text.
        step("scene.advance", json!({"seconds": time})),
        step(
            "scene.create",
            json!({"id": "b", "kind": "empty", "parent": reference_to("/results/0/id"), "translation": [0, 0, time]})
        ),
        // As the whole input.
        step("scene.delete", reference_to("/results/3"))
    ]));
    assert_eq!(answer["result"]["results"][2]["time_seconds"], 4.0);
    assert_eq!(answer["changes"]["entities"], json!({"added": ["a"]}));
}

#[test]
fn a_bad_reference_has_its_own_code_and_path() {
    let workspace = Workspace::room();
    for pointer in [
        json!("/results/1/id"),
        json!("/results/2/id"),
        json!("/results/0/nothing"),
        json!("/results/0/id/0"),
        json!("/results/x/id"),
        json!("/results/-1/id"),
        json!("/results/99999999999999999999/id"),
        json!("/results"),
        json!("/other/0/id"),
        json!("results/0/id"),
        json!(""),
        json!(0),
        json!(null),
    ] {
        let parent = json!({"$ref": pointer});
        let second = json!({"id": "b", "kind": "empty", "parent": parent});
        workspace.batch_error(
            json!([create("a"), step("scene.create", second)]),
            "input.bad_reference",
            "/operations/1/input/parent",
        );
    }
    // With a second key it is an ordinary object, which this field does not take.
    let parent = json!({"$ref": "/results/0/id", "x": 1});
    workspace.batch_error(
        json!([
            create("a"),
            step(
                "scene.create",
                json!({"id": "b", "kind": "empty", "parent": parent})
            )
        ]),
        "input.invalid",
        "/operations/1/input/parent",
    );
}

#[test]
fn an_error_of_a_step_names_the_step() {
    let workspace = Workspace::room();
    let good = create("a");
    for (second, code, path) in [
        (
            step("scene.creat", json!({})),
            "op.not_found",
            "/operations/1/operation",
        ),
        (
            step("usd.export", json!({"output": "a.usda"})),
            "input.unsupported",
            "/operations/1/operation",
        ),
        (
            step("batch.run", json!({"operations": [create("z")]})),
            "input.unsupported",
            "/operations/1/operation",
        ),
        (
            step(
                "scene.create",
                json!({"id": "b", "kind": "cube", "size": [0, 1, 1]}),
            ),
            "input.invalid",
            "/operations/1/input/size/0",
        ),
        (
            step(
                "scene.create",
                json!({"id": "b", "kind": "empty", "colour": 1}),
            ),
            "input.unknown_field",
            "/operations/1/input/colour",
        ),
        (
            step("ops.describe", json!({"name": "no.such"})),
            "op.not_found",
            "/operations/1/input/name",
        ),
        (create("a"), "entity.exists", "/operations/1/input/id"),
        // The path of the single call is empty.
        (
            step("scene.delete", json!({"id": "camera"})),
            "scene.in_use",
            "/operations/1/input/id",
        ),
        // The step itself is wrong.
        (
            json!({"input": {}}),
            "input.invalid",
            "/operations/1/operation",
        ),
        (
            json!({"operation": "scene.inspect", "extra": 1}),
            "input.unknown_field",
            "/operations/1/extra",
        ),
        (
            json!({"operation": "scene.inspect", "input": []}),
            "input.invalid",
            "/operations/1/input",
        ),
        (json!(1), "input.invalid", "/operations/1"),
    ] {
        workspace.batch_error(json!([good, second]), code, path);
    }
    workspace.batch_error(json!([]), "input.invalid", "/operations");
    // Each step is checked, so a later one cannot repair what an earlier one breaks.
    workspace.batch_error(
        json!([
            step("scene.delete", json!({"id": "camera"})),
            step("scene.set_active_camera", json!({}))
        ]),
        "scene.in_use",
        "/operations/0/input/id",
    );
}

#[test]
fn a_batch_has_at_most_1000_steps() {
    let workspace = Workspace::room();
    let advance = step("scene.advance", json!({"seconds": 1}));
    workspace.batch_error(
        json!(vec![advance.clone(); 1001]),
        "limit.exceeded",
        "/operations",
    );
    let answer = workspace.batch(json!(vec![advance; 1000]));
    assert_eq!(answer["revision"], 2);
    assert_eq!(workspace.scene(PROJECT).time_seconds, 1000.0);
}

/// A room with one note of 1 MiB, so that a few steps reach a limit.
fn large_room() -> Workspace {
    let workspace = Workspace::room();
    let mut scene = json!(workspace.scene(PROJECT));
    scene["annotations"] =
        json!([{"entity": null, "position": [0, 0, 0], "text": "x".repeat(MIB)}]);
    workspace.store(PROJECT, &scene);
    workspace
}

#[test]
fn the_results_of_a_batch_are_bounded() {
    let workspace = large_room();
    let inspect = step("scene.inspect", json!({}));
    // Each result is a little over 1 MiB, so the sixteenth is one too many.
    workspace.batch_error(json!(vec![inspect; 20]), "limit.exceeded", "/operations/15");
}

#[test]
fn the_warnings_of_a_batch_are_bounded() {
    let workspace = Workspace::room();
    // A bow tie many times over. Long IDs make each warning large, so that few steps reach
    // the limit.
    let polygon = json!({
        "vertices": ["a", "b", "c", "d"], "uv_layers": {}, "corner_normals": null,
        "normal": null, "smooth": false, "material_slot": null
    });
    let polygons: serde_json::Map<_, _> = (0..2000)
        .map(|i| (format!("{i:0>128}"), polygon.clone()))
        .collect();
    let asset = json!({
        "vertices": {"a": [0, 0, 0], "b": [1, 1, 0], "c": [1, 0, 0], "d": [0, 1, 0]},
        "triangles": {},
        "edges": {"ab": ["a", "b"], "bc": ["b", "c"], "cd": ["c", "d"], "da": ["d", "a"]},
        "polygons": polygons,
        "material_slots": []
    });
    let input = json!({"mesh": "bow", "asset": asset});
    let single = workspace.call("mesh.set_asset", &input, &[], 0);
    let warnings = single["warnings"].as_array().unwrap();
    let bytes: usize = warnings.iter().map(|w| w.to_string().len()).sum();
    // Every change of a vertex warns about all of these polygons again.
    let change = step(
        "mesh.set_vertices",
        json!({"mesh": "bow", "positions": {"a": [0, 0, 0]}}),
    );
    let over = 16 * MIB / bytes;
    let path = format!("/operations/{over}");
    workspace.batch_error(json!(vec![change; over + 1]), "limit.exceeded", &path);
}

#[test]
fn references_cannot_make_the_inputs_larger_than_the_limit() {
    let workspace = large_room();
    let inspect = step("scene.inspect", json!({}));
    let note = reference_to("/results/0/scene/annotations/0/text");
    let add = step("ops.list", json!({"search": note}));
    let mut steps = vec![inspect.clone()];
    steps.resize(21, add);
    // The inputs of the steps 1 to 16 are over 16 MiB together.
    workspace.batch_error(json!(steps), "limit.exceeded", "/operations/16/input");
    // Also in one input, which the schema would refuse later.
    let many = step("ops.list", json!({"search": vec![note; 2000]}));
    workspace.batch_error(
        json!([inspect, many]),
        "limit.exceeded",
        "/operations/1/input",
    );
}

#[test]
fn random_bytes_as_a_batch_are_always_an_error_with_a_code() {
    let workspace = Workspace::room();
    let arguments = ["batch", "--project", PROJECT, "--input", "-"];
    let before = workspace.files();
    for seed in 0..100_u64 {
        // SplitMix64.
        let mut state = seed;
        let mut next = move || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        let bytes: Vec<u8> = (0..next() % 256).map(|_| next() as u8).collect();
        let output = workspace.formora(&arguments, &bytes);
        assert_eq!(output.status.code(), Some(1), "seed {seed}: {output:?}");
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        let code = answer["error"]["code"].as_str().unwrap();
        assert!(Code::from_name(code).is_some(), "seed {seed}: {code}");
    }
    assert!(workspace.files() == before);
}

#[test]
fn the_example_of_the_page_does_what_it_says() {
    let page = repository_file("docs/operations.md");
    let block = |mark: &str| {
        let after = page.split_once(mark).expect("the page has the mark").1;
        let block = after.split_once("```json\n").unwrap().1;
        block.split_once("```").unwrap().0.to_owned()
    };
    let workspace = Workspace::empty();
    workspace.write("batch.json", block("<!-- batch example -->"));
    let answer = workspace.ok(&["batch", "--project", NEW, "--input", "batch.json"]);
    let expected: Value = serde_json::from_str(&block("<!-- batch answer -->")).unwrap();
    assert_eq!(answer, expected);
}

// ---- aliases ----

#[test]
fn an_alias_appears_when_its_target_is_registered() {
    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Nothing {}
    fn run(_: &mut QueryContext, _: Nothing) -> OperationResult<u64> {
        Ok(0)
    }
    let mut registry = Registry::new();
    registry.alias("stop", "test.stop").unwrap();
    // Declared before its target.
    registry.alias("go", "test.go").unwrap();
    assert!(registry.aliases().is_empty());
    let operation = Operation::query("test.go", "Go", run).example(json!({}));
    registry.add(operation).unwrap();
    assert_eq!(registry.aliases(), [("go", "test.go")]);
    assert_eq!(
        registry.alias("go", "test.other"),
        Err(RegistrationError::DuplicateName("go".into()))
    );
    for name in ["", "Go", "two words", "test.go", "--go", "ops"] {
        assert_eq!(
            registry.alias(name, "test.go"),
            Err(RegistrationError::InvalidName(name.into())),
            "{name:?}"
        );
    }
}

#[test]
fn these_aliases_have_a_target() {
    let registry = registry().unwrap();
    let expected = [
        ("batch", "batch.run"),
        ("play", "play.window"),
        ("query", "scene.query"),
        ("redo", "history.redo"),
        ("serve", "serve.run"),
        ("undo", "history.undo"),
        ("validate", "validate.run"),
    ];
    assert_eq!(registry.aliases(), expected);
    let text = reference(&registry);
    let aliases = text.split_once("## Aliases").expect("a section").1;
    for (alias, target) in expected {
        let line = format!("| `{alias}` | `{target}` |");
        assert!(aliases.contains(&line), "{aliases}");
    }
}

#[test]
fn the_alias_and_the_domain_command_are_the_same() {
    let steps = json!([create("a")]).to_string();
    let (alias, domain) = (Workspace::room(), Workspace::room());
    let options = ["--project", PROJECT, "--operations", &steps];
    let first = alias.ok(&[&["batch"], &options[..]].concat());
    let second = domain.ok(&[&["batch", "run"], &options[..]].concat());
    assert_eq!(first, second);
    assert_eq!(first["operation"], "batch.run");
    assert!(alias.stored(PROJECT) == domain.stored(PROJECT));
}

// ---- every error code ----

/// Codes that only warnings have: no call can fail with them.
const WARNINGS: [&str; 25] = [
    "alembic.ignored",
    "anim.ik_unreachable",
    "asset.source_changed",
    "audio.clipped",
    "bake.missed_texels",
    "budget.exceeded",
    "fbx.ignored",
    "io.baked",
    "io.baked",
    "mesh.boolean_empty",
    "mesh.collapsed_polygon_corners",
    "mesh.degenerate_polygon",
    "mesh.not_closed",
    "mesh.selection_empty",
    "mesh.self_intersecting_polygon",
    "mesh.snap_out_of_range",
    "ragdoll.short_bone_merged",
    "render.gpu_culling_unsupported",
    "render.non_finite_sample",
    "rig.weights_fallback",
    "sculpt.no_effect",
    "ui.missing_glyph",
    "tracking.high_reprojection_error",
    "usd.corner_colors_not_shaded",
    "usd.ignored",
];

/// Codes that the table of this build does not run.
const NOT_RUN: [&str; 20] = [
    // Tested directly via unit test on mux_avi without allocating a 2 GiB file.
    "video.too_large",
    // Only a machine without a graphics adapter has it.
    "render.no_adapter",
    // Requires a file larger than MAX_FILE_BYTES (512 MiB); unit-tested in formora-io::read_file_bounded_with_limit.
    "io.limit_exceeded",
    // A build has one of these two, by its features. scripts/verify.sh runs the table with
    // every feature and with none.
    if cfg!(feature = "preview") {
        "render.unavailable"
    } else {
        "render.input_invalid"
    },
    // Emitted inside a running serve.run session (tested in serve::tests and tests/serve.rs).
    "serve.busy",
    // Library-only topology codes not yet exposed by a single operation call.
    "mesh.attribute_exists",
    "mesh.element_in_use",
    "mesh.invalid_asset",
    "mesh.invalid_edit",
    "mesh.invalid_encoding",
    "mesh.unsupported_version",
    // Library-only physics codes (covered by crates/formora-physics/tests/).
    "physics.body_exists",
    "physics.snapshot_invalid",
    "physics.snapshot_unsupported",
    "physics.wrong_kind",
    // Upfront 20M triangle limit exceeds project topology MAX_FACES (tested in formora_mesh::lod::tests).
    "lod.triangle_limit",
    // 1,000,000 visible cluster limit exceeds fixture size (tested in formora_render::lod::gpu::tests).
    "lod.cluster_limit",
    // Handshake rejection codes require two peers over DatagramIo (covered by
    // formora_game::net::transport::tests and tests/multiplayer.rs AC7 on CI).
    "net.project_mismatch",
    "net.version_mismatch",
    // Finding code emitted inside world.precision_check result.issues (exit 2; tested in tests/large_world_coords.rs).
    "world.local_extent",
];

#[derive(Default)]
struct Table(BTreeSet<String>);

impl Table {
    /// One failure: its code, exit code 1 and no file of the workspace changed.
    #[track_caller]
    fn run(&mut self, code: &str, workspace: &Workspace, name: &str, input: &Value) {
        let mut arguments = vec!["ops", "run", name, "--input", "-"];
        let registry = registry().unwrap();
        if registry
            .find(name)
            .is_ok_and(|operation| operation.project() != formora::operation::ProjectUse::None)
        {
            arguments.extend(["--project", PROJECT]);
        }
        let error = workspace.error(&arguments, input.to_string().as_bytes());
        assert_eq!(error["code"], code, "{name} {input:.300}: {error}");
        self.0.insert(code.into());
    }
}

/// A material project whose `project.json` and scene are changed, and the input for it.
fn material(
    edit_project: impl FnOnce(&mut Value),
    edit_scene: Option<fn(&mut Value)>,
) -> (Workspace, Value) {
    let workspace = Workspace::room();
    let mut project: Value =
        serde_json::from_slice(&workspace.read("texture/project.json")).unwrap();
    if let Some(edit) = edit_scene {
        let mut scene: Value =
            serde_json::from_slice(&workspace.read("texture/uv_panel.scene.json")).unwrap();
        edit(&mut scene);
        workspace.write("texture/uv_panel.scene.json", scene.to_string());
        project["scene"]["sha256"] = json!(sha256(&workspace.read("texture/uv_panel.scene.json")));
    }
    edit_project(&mut project);
    workspace.write("texture/project.json", project.to_string());
    let input = json!({
        "file": "texture/project.json",
        "expected_project_sha256": sha256(&workspace.read("texture/project.json"))
    });
    (workspace, input)
}

/// A model package whose manifest and scene are changed, and the input to import it.
fn model(edit_manifest: impl FnOnce(&mut Value), scene: Option<String>) -> (Workspace, Value) {
    let workspace = Workspace::room();
    let mut manifest: Value =
        serde_json::from_slice(&workspace.read("model/manifest.json")).unwrap();
    if let Some(scene) = scene {
        manifest["scene_sha256"] = json!(sha256(scene.as_bytes()));
        workspace.write("model/model.scene.json", scene);
    }
    edit_manifest(&mut manifest);
    workspace.write("model/manifest.json", manifest.to_string());
    let input = json!({
        "manifest": "model/manifest.json",
        "expected_manifest_sha256": sha256(&workspace.read("model/manifest.json")),
        "output": "imported"
    });
    (workspace, input)
}

fn model_scene(edit: impl FnOnce(&mut Value)) -> String {
    let mut scene: Value =
        serde_json::from_str(&repository_file("tests/fixtures/model/model.scene.json")).unwrap();
    edit(&mut scene);
    scene.to_string()
}

fn with(input: &Value, field: &str, value: Value) -> Value {
    let mut input = input.clone();
    input[field] = value;
    input
}

fn scene_failures(table: &mut Table) {
    let room = Workspace::room();
    let turn = json!([0, 0, 0, 1]);
    let door = json!({"id": "front_door", "entity": "floor", "closed_rotation": turn, "open_rotation": turn, "duration_seconds": 1});
    for (code, name, input) in [
        ("door.exists", "door.create", door),
        (
            "door.not_found",
            "door.trigger",
            json!({"id": "ghost", "open": true}),
        ),
        (
            "entity.exists",
            "scene.create",
            json!({"id": "floor", "kind": "empty"}),
        ),
        ("entity.not_found", "scene.delete", json!({"id": "ghost"})),
        ("input.invalid", "scene.advance", json!({"seconds": -1})),
        ("input.unknown_field", "scene.advance", json!({"second": 1})),
        (
            "material.exists",
            "scene.rename",
            json!({"of": "materials", "id": "floor_material", "new_id": "wall_material"}),
        ),
        (
            "material.not_found",
            "scene.create",
            json!({"id": "a", "kind": "cube", "material": "ghost"}),
        ),
        (
            "mesh.not_found",
            "mesh.delete_asset",
            json!({"mesh": "ghost"}),
        ),
        ("op.not_found", "no.such", json!({})),
        (
            "scene.invalid",
            "scene.set_active_camera",
            json!({"id": "floor"}),
        ),
        ("scene.in_use", "scene.delete", json!({"id": "camera"})),
        (
            "scene.has_children",
            "scene.delete",
            json!({"id": "door_hinge"}),
        ),
        (
            "scene.parent_cycle",
            "scene.reparent",
            json!({"id": "door_hinge", "parent": "door_panel"}),
        ),
        (
            "collection.not_found",
            "collection.delete",
            json!({"id": "ghost"}),
        ),
    ] {
        table.run(code, &room, name, &input);
    }
    // These need something that the room does not have, so a batch makes it first.
    let collection = step("collection.create", json!({"id": "a"}));
    let tri = step(
        "mesh.create",
        json!({"mesh": "tri", "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]], "faces": [[0, 1, 2]]}),
    );
    let weight = step(
        "mesh.attribute_set",
        json!({"mesh": "tri", "name": "weight", "domain": "vertex", "type": "f64", "values": {"v0": 0.5}}),
    );
    for (code, steps) in [
        (
            "mesh.boolean_not_closed",
            vec![tri.clone(), step("mesh.self_union", json!({"mesh": "tri"}))],
        ),
        (
            "transform.singular",
            vec![
                step(
                    "scene.create",
                    json!({"id": "flat", "kind": "cube", "scale": [1, 0, 1]}),
                ),
                step(
                    "scene.set_transform",
                    json!({"id": "flat", "translation": [1, 0, 0], "space": "local"}),
                ),
            ],
        ),
        (
            "mesh.invalid_face",
            vec![step(
                "mesh.create",
                json!({"mesh": "f2", "positions": [[0, 0, 0], [1, 0, 0]], "faces": [[0, 1]]}),
            )],
        ),
        (
            "mesh.invalid_reference",
            vec![step(
                "mesh.create",
                json!({"mesh": "bad", "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]], "faces": [[0, 1, 9]]}),
            )],
        ),
        (
            "mesh.limit_exceeded",
            vec![step(
                "mesh.create",
                json!({
                    "mesh": "ngon",
                    "positions": (0..1025).map(|i| [f64::from(i), 0.0, 0.0]).collect::<Vec<_>>(),
                    "faces": [(0..1025_u32).collect::<Vec<_>>()],
                }),
            )],
        ),
        (
            "mesh.invalid_value",
            vec![
                tri.clone(),
                step(
                    "mesh.attribute_set",
                    json!({"mesh": "tri", "name": "", "domain": "vertex", "type": "f64", "values": {}}),
                ),
            ],
        ),
        (
            "mesh.attribute_not_found",
            vec![
                tri.clone(),
                step(
                    "mesh.attribute_remove",
                    json!({"mesh": "tri", "name": "missing"}),
                ),
            ],
        ),
        (
            "mesh.attribute_mismatch",
            vec![
                tri.clone(),
                weight.clone(),
                step(
                    "mesh.attribute_set",
                    json!({"mesh": "tri", "name": "weight", "domain": "face", "type": "f64", "values": {}}),
                ),
            ],
        ),
        (
            "mesh.invalid_selector",
            vec![
                tri.clone(),
                step(
                    "mesh.select",
                    json!({"mesh": "tri", "domain": "face", "where": {"unknown_pred": true}}),
                ),
            ],
        ),
        (
            "mesh.selection_not_found",
            vec![
                tri.clone(),
                step(
                    "mesh.selection_grow",
                    json!({"mesh": "tri", "selection": "missing"}),
                ),
            ],
        ),
        (
            "mesh.not_representable",
            vec![tri, weight, step("scene.inspect", json!({"mesh": "tri"}))],
        ),
        (
            "mesh.already_exists",
            vec![
                step("mesh.primitive_cube", json!({"mesh": "dup"})),
                step("mesh.primitive_cube", json!({"mesh": "dup"})),
            ],
        ),
        (
            "mesh.invalid_parameter",
            vec![step(
                "mesh.primitive_cylinder",
                json!({"mesh": "bad_cyl", "segments": 2}),
            )],
        ),
        (
            "mesh.bevel_overlap",
            vec![
                step(
                    "mesh.primitive_cube",
                    json!({"mesh": "bcube", "size": [1, 1, 1]}),
                ),
                step(
                    "mesh.bevel",
                    json!({"mesh": "bcube", "select": "all", "width": 0.6}),
                ),
            ],
        ),
        (
            "mesh.loop_mismatch",
            vec![
                step(
                    "mesh.create",
                    json!({
                        "mesh": "lm",
                        "positions": [[0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0], [0, 0, 1], [1, 0, 1], [0.5, 1, 1]],
                        "faces": [[0, 1, 2, 3], [4, 5, 6]]
                    }),
                ),
                step(
                    "mesh.bridge",
                    json!({
                        "mesh": "lm",
                        "loop_a": {"domain": "edge", "where": {"box": {"min": [-1, -1, -0.1], "max": [2, 2, 0.1]}}},
                        "loop_b": {"domain": "edge", "where": {"box": {"min": [-1, -1, 0.9], "max": [2, 2, 1.1]}}}
                    }),
                ),
            ],
        ),
        (
            "mesh.not_a_loop",
            vec![
                step(
                    "mesh.primitive_plane",
                    json!({"mesh": "nl", "size": [1, 1]}),
                ),
                step("mesh.fill", json!({"mesh": "nl", "select": ["e0"]})),
            ],
        ),
        (
            "mesh.non_manifold",
            vec![
                step(
                    "mesh.create",
                    json!({
                        "mesh": "nm_mod",
                        "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0], [0, -1, 0], [0, 0, 1]],
                        "faces": [[0, 1, 2], [1, 0, 3], [0, 1, 4]]
                    }),
                ),
                step(
                    "mesh.bevel",
                    json!({"mesh": "nm_mod", "select": ["e0"], "width": 0.1}),
                ),
            ],
        ),
        (
            "uv.island_not_found",
            vec![
                step("mesh.primitive_plane", json!({"mesh": "pl"})),
                step("uv.transform", json!({"mesh": "pl", "island": 99})),
            ],
        ),
        (
            "uv.layer_not_found",
            vec![
                step("mesh.primitive_plane", json!({"mesh": "pl2"})),
                step("uv.check", json!({"mesh": "pl2", "layer": "missing"})),
            ],
        ),
        (
            "uv.needs_seam",
            vec![
                step(
                    "mesh.primitive_ico_sphere",
                    json!({"mesh": "ball", "level": 1}),
                ),
                step("uv.unwrap", json!({"mesh": "ball"})),
            ],
        ),
        (
            "uv.non_manifold",
            vec![
                step(
                    "mesh.create",
                    json!({
                        "mesh": "nm",
                        "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0], [0, -1, 0], [0, 0, 1]],
                        "faces": [[0, 1, 2], [0, 1, 3], [0, 1, 4]]
                    }),
                ),
                step("uv.unwrap", json!({"mesh": "nm"})),
            ],
        ),
        (
            "paint.image_exists",
            vec![
                step(
                    "paint.image_create",
                    json!({"image": "dup_img", "width": 4, "height": 4}),
                ),
                step(
                    "paint.image_create",
                    json!({"image": "dup_img", "width": 4, "height": 4}),
                ),
            ],
        ),
        (
            "paint.image_not_found",
            vec![
                step("mesh.primitive_plane", json!({"mesh": "pt_pl"})),
                step(
                    "paint.texture",
                    json!({"mesh": "pt_pl", "image": "missing_img", "color": [1, 0, 0, 1]}),
                ),
            ],
        ),
        (
            "paint.invalid_value",
            vec![step(
                "paint.image_create",
                json!({"image": "zero_img", "width": 0, "height": 4}),
            )],
        ),
        (
            "paint.limit_exceeded",
            vec![step(
                "paint.image_create",
                json!({"image": "huge_img", "width": 100000, "height": 4}),
            )],
        ),
        (
            "collection.exists",
            vec![collection.clone(), collection.clone()],
        ),
        (
            "mesh.exists",
            vec![
                step(
                    "mesh.set_asset",
                    json!({"mesh": "m1", "asset": {"vertices": {"a": [0, 0, 0]}, "triangles": {}, "material_slots": []}}),
                ),
                step(
                    "mesh.set_asset",
                    json!({"mesh": "m2", "asset": {"vertices": {"a": [0, 0, 0]}, "triangles": {}, "material_slots": []}}),
                ),
                step(
                    "scene.rename",
                    json!({"of": "meshes", "id": "m1", "new_id": "m2"}),
                ),
            ],
        ),
        (
            "scene.instance_cycle",
            vec![
                collection,
                step(
                    "scene.create",
                    json!({"id": "of_a", "kind": "instance", "collection": "a"}),
                ),
                step("collection.link", json!({"id": "a", "add": ["of_a"]})),
            ],
        ),
        (
            "scene.unrepresentable_transform",
            vec![
                step(
                    "scene.create",
                    json!({"id": "wide", "kind": "empty", "scale": [2, 1, 1]}),
                ),
                step(
                    "scene.create",
                    json!({"id": "turned", "kind": "empty", "rotation_euler_degrees": [0, 0, 45]}),
                ),
                step("scene.reparent", json!({"id": "turned", "parent": "wide"})),
            ],
        ),
    ] {
        let input = json!({ "operations": steps });
        table.run(code, &room, "batch.run", &input);
    }
}

fn project_failures(table: &mut Table) {
    let room = Workspace::room();
    let lock = room.lock(PROJECT);
    table.run(
        "project.locked",
        &room,
        "scene.advance",
        &json!({"seconds": 1}),
    );
    drop(lock);
    table.run("project.exists", &room, "project.init", &json!({}));
    table.run("history.empty", &room, "history.undo", &json!({}));
    let document = room.document_path(PROJECT);
    std::fs::remove_file(&document).unwrap();
    table.run("project.not_found", &room, "scene.inspect", &json!({}));
    std::fs::write(&document, "not JSON").unwrap();
    table.run("project.corrupt", &room, "scene.inspect", &json!({}));
    std::fs::write(&document, r#"{"schema_version": 3}"#).unwrap();
    let version = "schema.unsupported_version";
    table.run(version, &room, "scene.inspect", &json!({}));
    std::fs::remove_file(&document).unwrap();
    std::fs::create_dir(&document).unwrap();
    table.run("project.io", &room, "scene.inspect", &json!({}));
    // The command line asks for --project first, so only a Rust caller gets this one.
    let error = registry()
        .unwrap()
        .run("scene.inspect", json!({}), None)
        .unwrap_err();
    assert_eq!(error.code.as_str(), "project.required");
    table.0.insert("project.required".into());
}

fn usd_failures(table: &mut Table) {
    let room = Workspace::room();
    room.write("taken.usda", "x");
    for (code, input) in [
        (
            "usd.invalid_request",
            json!({"output": "a.usda", "ids": []}),
        ),
        ("usd.output_exists", json!({"output": "taken.usda"})),
        ("usd.unsupported_format", json!({"output": "a.usdc"})),
        ("usd.write_failed", json!({"output": "absent/a.usda"})),
    ] {
        table.run(code, &room, "usd.export", &input);
    }
    room.call(
        "scene.create",
        &json!({"id": "huge", "kind": "cube", "size": [1e39, 1, 1]}),
        &[],
        0,
    );
    let input = json!({"output": "a.usda"});
    table.run("usd.value_out_of_range", &room, "usd.export", &input);
    // A project can have any name, also that of an export.
    std::fs::rename(room.path(PROJECT), room.path("scene.usda")).unwrap();
    let arguments = [
        "usd",
        "export",
        "--project",
        "scene.usda",
        "--output",
        "scene.usda",
    ];
    let error = room.error(&arguments, b"");
    assert_eq!(error["code"], "usd.output_is_source", "{error}");
    table.0.insert("usd.output_is_source".into());
    // Import failure codes.
    let imp_room = Workspace::room();
    imp_room.write("bad.usda", "#usda\n");
    table.run(
        "usd.parse_error",
        &imp_room,
        "usd.import",
        &json!({"file": imp_room.path("bad.usda")}),
    );
    imp_room.write("unsupported.usda", "#usda 1.0\ndef BasisCurves \"H\" {}\n");
    table.run(
        "usd.unsupported_feature",
        &imp_room,
        "usd.import",
        &json!({"file": imp_room.path("unsupported.usda"), "strict": true}),
    );
    // Minimal uncompressed ZIP containing member `../x` with valid CRC.
    let payload = b"#usda 1.0\n";
    let mut crc = !0u32;
    for &b in payload {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    let crc = !crc;
    let name = b"../x";
    let mut zip = Vec::new();
    zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    zip.extend_from_slice(&20u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&crc.to_le_bytes());
    zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(name);
    zip.extend_from_slice(payload);
    let cd_off = zip.len() as u32;
    let mut cd = Vec::new();
    cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    cd.extend_from_slice(&20u16.to_le_bytes());
    cd.extend_from_slice(&20u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&crc.to_le_bytes());
    cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(name);
    let cd_len = cd.len() as u32;
    zip.extend_from_slice(&cd);
    zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&1u16.to_le_bytes());
    zip.extend_from_slice(&1u16.to_le_bytes());
    zip.extend_from_slice(&cd_len.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    imp_room.write("unsafe.usdz", zip);
    table.run(
        "usd.unsafe_path",
        &imp_room,
        "usd.import",
        &json!({"file": imp_room.path("unsafe.usdz")}),
    );
}

fn render_failures(table: &mut Table) {
    let room = Workspace::room();
    room.write("taken.png", "x");
    let size = json!({"output": "a.png", "width": 1});
    table.run("render.size_limit", &room, "render.image", &size);
    let bad_taa = json!({"taa": {"samples": 0}});
    table.run("render.invalid_setting", &room, "render.settings", &bad_taa);
    let taken = json!({"output": "taken.png"});
    table.run("render.output_exists", &room, "render.image", &taken);
    let folder = json!({"output": "absent/a.png"});
    table.run("render.failed", &room, "render.image", &folder);
    let multi = json!({"output": "a.png", "passes": ["color", "depth"]});
    table.run("render.pass_unsupported", &room, "render.image", &multi);
    let missing_cam = json!({"output": "a.png", "view": "camera:missing", "engine": "cpu"});
    table.run("camera.not_found", &room, "render.image", &missing_cam);
    let bad_spp = json!({"output": "a.exr", "engine": "path", "spp": 0});
    table.run("render.invalid_setting", &room, "render.image", &bad_spp);
    let too_many_probes = json!({"gi": {"enabled": true, "grid_dims": [33, 32, 32]}});
    table.run(
        "render.probe_limit",
        &room,
        "render.settings",
        &too_many_probes,
    );
    let timeout = json!({"output": "a.exr", "engine": "path", "width": 64, "height": 64, "spp": 65536, "time_limit": 0.000001});
    table.run("render.time_limit", &room, "render.image", &timeout);
    let bad_fmt = json!({"output": "a.bmp", "engine": "cpu"});
    table.run("render.unsupported_format", &room, "render.image", &bad_fmt);
    let empty = Workspace::new();
    empty.ok(&["project", "init", "--project", "empty.formora"]);
    let empty_input = json!({"output": "empty.png", "engine": "cpu"});
    let empty_error = empty.run_error(
        "render.image",
        "empty.formora",
        &empty_input,
        "render.empty_scene",
        "",
    );
    assert_eq!(empty_error["code"], "render.empty_scene");
    table.0.insert("render.empty_scene".into());
    if cfg!(feature = "preview") {
        let input = json!({"file": "absent.glb", "output": "a.png"});
        table.run("render.input_invalid", &room, "render.glb", &input);
    } else {
        let input = json!({"file": "triangle.glb", "output": "a.png"});
        table.run("render.unavailable", &room, "render.glb", &input);
    }
}

fn material_failures(table: &mut Table) {
    let inspect = "material.inspect";
    let import = "material.import";
    let code = |name: &str| format!("material.{name}");
    let (workspace, input) = material(|_| {}, None);
    let absent = with(&input, "file", json!("absent.json"));
    table.run(&code("project_missing"), &workspace, inspect, &absent);
    let hex = with(&input, "expected_project_sha256", json!("z".repeat(64)));
    table.run(&code("invalid_request"), &workspace, inspect, &hex);
    let other = with(&input, "expected_project_sha256", json!("0".repeat(64)));
    table.run(&code("hash_mismatch"), &workspace, inspect, &other);
    let exists = with(&input, "output", json!("texture"));
    table.run(&code("output_exists"), &workspace, import, &exists);
    let no_folder = with(&input, "output", json!("absent/out"));
    table.run(&code("io_error"), &workspace, import, &no_folder);
    let mut sample = input.clone();
    sample["samples"] =
        json!([{"entity": "ghost", "face": {"kind": "polygon", "id": "p0001"}, "uv": [0, 0]}]);
    table.run(
        &code("invalid_sample"),
        &workspace,
        "material.sample",
        &sample,
    );
    for (file, name) in [
        ("texture/uv_panel.scene.json", "scene_missing"),
        ("texture/four-colors.png", "image_missing"),
    ] {
        let (workspace, input) = material(|_| {}, None);
        std::fs::remove_file(workspace.path(file)).unwrap();
        table.run(&code(name), &workspace, inspect, &input);
    }
    type Edit = fn(&mut Value);
    let projects: [(&str, Edit); 7] = [
        ("invalid_project", |p| p["surprise"] = json!(1)),
        ("unsupported_profile", |p| {
            p["project_profile"] = json!("other")
        }),
        ("unsupported_producer", |p| {
            p["producer_commit"] = json!("other")
        }),
        ("invalid_path", |p| p["scene"]["path"] = json!("../a.json")),
        ("invalid_binding", |p| {
            p["bindings"]["fixture_white"]["filter"] = json!("linear")
        }),
        (
            "closure_mismatch",
            |p| {
                p["images"]["two"] =
                    json!({"path": "two.png", "sha256": "0".repeat(64), "color_space": "srgb"})
            },
        ),
        ("invalid_roots", |p| p["roots"] = json!(["ghost"])),
    ];
    for (name, edit) in projects {
        let (workspace, input) = material(edit, None);
        table.run(&code(name), &workspace, inspect, &input);
    }
    let scenes: [(&str, Edit); 3] = [
        ("invalid_scene", |s| s["surprise"] = json!(1)),
        ("missing_uv", |s| {
            s["mesh_assets"]["mesh_mesh"]["polygons"]["p0001"]["uv_layers"] = json!({})
        }),
        ("unsupported_scene_state", |s| s["time_seconds"] = json!(1)),
    ];
    for (name, edit) in scenes {
        let (workspace, input) = material(|_| {}, Some(edit));
        table.run(&code(name), &workspace, inspect, &input);
    }
    // A PNG with transparency, and no PNG at all.
    let mut rgba = Vec::new();
    let mut encoder = png::Encoder::new(&mut rgba, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0; 4]).unwrap();
    writer.finish().unwrap();
    for (name, bytes) in [
        ("unsupported_image", rgba),
        ("invalid_image", b"not PNG".to_vec()),
    ] {
        let hash = sha256(&bytes);
        let (workspace, input) = material(|p| p["images"]["four"]["sha256"] = json!(hash), None);
        workspace.write("texture/four-colors.png", bytes);
        table.run(&code(name), &workspace, inspect, &input);
    }

    // Material node graph error codes (#148).
    let mg = Workspace::room();
    mg.ok(&[
        "ops",
        "run",
        "material.create",
        "--project",
        PROJECT,
        "--input",
        &json!({"id": "mg_paint", "model": "layered"}).to_string(),
    ]);
    mg.ok(&[
        "ops",
        "run",
        "material.set_graph",
        "--project",
        PROJECT,
        "--input",
        &json!({
            "id": "mg_paint",
            "nodes": {
                "tint": {"type": "param", "params": {"name": "tint", "default": [0.2, 0.4, 0.8]}}
            },
            "outputs": {"base_color": "tint"}
        })
        .to_string(),
    ]);
    table.run(
        "material.graph_cycle",
        &mg,
        "material.set_graph",
        &json!({
            "id": "mg_paint",
            "nodes": {
                "a": {"type": "add", "inputs": {"a": "b", "b": "b"}},
                "b": {"type": "add", "inputs": {"a": "a", "b": "a"}}
            },
            "outputs": {"roughness": "a"}
        }),
    );
    table.run(
        "material.type_mismatch",
        &mg,
        "material.set_graph",
        &json!({
            "id": "mg_paint",
            "nodes": {
                "v2": {"type": "constant", "params": {"value": [1.0, 2.0]}},
                "v3": {"type": "constant", "params": {"value": [1.0, 2.0, 3.0]}},
                "bad": {"type": "add", "inputs": {"a": "v2", "b": "v3"}}
            },
            "outputs": {"base_color": "bad"}
        }),
    );
    table.run(
        "material.unknown_node",
        &mg,
        "material.set_graph",
        &json!({
            "id": "mg_paint",
            "nodes": {"bogus": {"type": "unknown_op"}},
            "outputs": {"roughness": "bogus"}
        }),
    );
    table.run(
        "material.missing_input",
        &mg,
        "material.set_graph",
        &json!({
            "id": "mg_paint",
            "nodes": {
                "c": {"type": "constant", "params": {"value": 0.5}},
                "inc": {"type": "add", "inputs": {"a": "c"}}
            },
            "outputs": {"roughness": "inc"}
        }),
    );
    let mut too_many = serde_json::Map::new();
    for i in 0..257 {
        too_many.insert(
            format!("n{i:03}"),
            json!({"type": "constant", "params": {"value": 0.5}}),
        );
    }
    table.run(
        "material.limit_exceeded",
        &mg,
        "material.set_graph",
        &json!({
            "id": "mg_paint",
            "nodes": too_many,
            "outputs": {"roughness": "n000"}
        }),
    );
    table.run(
        "material.unknown_parameter",
        &mg,
        "material.instance",
        &json!({
            "id": "mg_child",
            "parent": "mg_paint",
            "params": {"missing_param": 0.5}
        }),
    );

    // Texture error codes (#149).
    let bad_tex = mg.path("bad.png");
    std::fs::write(&bad_tex, b"corrupt bytes").unwrap();
    mg.ok(&[
        "ops",
        "run",
        "texture.generate",
        "--project",
        PROJECT,
        "--input",
        &json!({"id": "t_ok", "type": "checker", "size": [4, 4], "scale": 2.0}).to_string(),
    ]);
    table.run(
        "texture.exists",
        &mg,
        "texture.generate",
        &json!({"id": "t_ok", "type": "checker", "size": [4, 4], "scale": 2.0}),
    );
    table.run(
        "texture.not_found",
        &mg,
        "texture.info",
        &json!({"id": "no_such_tex"}),
    );
    table.run(
        "texture.invalid_value",
        &mg,
        "texture.generate",
        &json!({"id": "t_bad_scale", "type": "noise", "size": [4, 4], "scale": -1.0}),
    );
    table.run(
        "texture.size_limit",
        &mg,
        "texture.generate",
        &json!({"id": "t_big", "type": "checker", "size": [20000, 20000], "scale": 2.0}),
    );
    table.run(
        "texture.decode_failed",
        &mg,
        "texture.import",
        &json!({"id": "t_corrupt", "file": bad_tex.to_str().unwrap()}),
    );
    let udim_missing = mg.path("missing_{udim}.png");
    table.run(
        "texture.udim_missing",
        &mg,
        "texture.import",
        &json!({"id": "t_udim", "file": udim_missing.to_str().unwrap()}),
    );
}

fn model_failures(table: &mut Table) {
    let import = "model.import";
    let code = |name: &str| format!("model.{name}");
    let (workspace, input) = model(|_| {}, None);
    for (name, field, value) in [
        ("manifest_missing", "manifest", json!("absent.json")),
        (
            "invalid_request",
            "expected_manifest_sha256",
            json!("z".repeat(64)),
        ),
        (
            "hash_mismatch",
            "expected_manifest_sha256",
            json!("0".repeat(64)),
        ),
        ("output_exists", "output", json!("model")),
        ("io_error", "output", json!("absent/out")),
    ] {
        table.run(&code(name), &workspace, import, &with(&input, field, value));
    }
    std::fs::remove_file(workspace.path("model/model.scene.json")).unwrap();
    table.run(&code("scene_missing"), &workspace, import, &input);
    type Edit = fn(&mut Value);
    let manifests: [(&str, Edit); 7] = [
        ("invalid_manifest", |m| m["surprise"] = json!(1)),
        ("unsupported_schema", |m| {
            m["manifest_schema_version"] = json!(2)
        }),
        ("unsupported_profile", |m| {
            m["scene_profile"] = json!("other")
        }),
        ("unsupported_producer", |m| {
            m["producer_commit"] = json!("other")
        }),
        ("unsupported_units", |m| m["up_axis"] = json!("Y")),
        ("unsupported_feature", |m| m["capabilities"] = json!([])),
        ("invalid_roots", |m| m["roots"] = json!(["ghost"])),
    ];
    for (name, edit) in manifests {
        let (workspace, input) = model(edit, None);
        table.run(&code(name), &workspace, import, &input);
    }
    for (name, scene) in [
        ("invalid_scene", "[]".to_owned()),
        (
            "unsupported_scene_state",
            model_scene(|s| s["time_seconds"] = json!(1)),
        ),
        (
            "closure_mismatch",
            model_scene(|s| {
                s["mesh_assets"]["extra"] = s["mesh_assets"]["plate"].clone();
            }),
        ),
    ] {
        let (workspace, input) = model(|_| {}, Some(scene));
        table.run(&code(name), &workspace, import, &input);
    }
}

/// The cloth codes that operations return.
fn cloth_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "scene.create",
        &json!({"id": "sheet", "kind": "plane", "size": [1.0, 1.0]}),
        &[],
        0,
    );
    table.run(
        "cloth.group_not_found",
        &ws,
        "cloth.set",
        &json!({"entity": "sheet", "pins": {"vertex_group": "missing"}}),
    );
    table.run(
        "cloth.invalid_value",
        &ws,
        "cloth.set",
        &json!({"entity": "sheet", "thickness": 0.0}),
    );
    table.run(
        "cloth.not_found",
        &ws,
        "cloth.inspect",
        &json!({"entity": "sheet", "frame": 0}),
    );
    // Mesh exceeding MAX_CLOTH_VERTICES (100,000) returns cloth.limit_exceeded without changing any file.
    let mut big = formora::mesh::MeshAsset::default();
    for i in 0..=100_000 {
        big.vertices.insert(format!("v{i}"), [0.0, 0.0, 0.0]);
    }
    let big_bytes = formora::mesh::to_bytes(&big);
    let big_hash = formora::project::AssetId::of(&big_bytes).to_string();
    let big_ws = Workspace::room();
    let asset_dir = big_ws.path(&format!("{}/assets", crate::ROOM));
    std::fs::create_dir_all(&asset_dir).unwrap();
    big_ws.write(&format!("{}/assets/{big_hash}", crate::ROOM), &big_bytes);
    let doc_rel = format!("{}/project.json", crate::ROOM);
    let mut doc: serde_json::Value = serde_json::from_slice(&big_ws.read(&doc_rel)).unwrap();
    if !doc.get("mesh_assets").is_some_and(Value::is_object) {
        doc["mesh_assets"] = json!({});
    }
    doc["mesh_assets"]["big_mesh"] = json!({"asset": big_hash});
    doc["entities"]["big_cloth"] = json!({
        "name": "big_cloth",
        "parent": null,
        "transform": {"translation": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0]},
        "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "big_mesh"}, "material": null}
    });
    big_ws.write(&doc_rel, serde_json::to_vec_pretty(&doc).unwrap());
    table.run(
        "cloth.limit_exceeded",
        &big_ws,
        "cloth.set",
        &json!({"entity": "big_cloth"}),
    );
}

/// The soft-body codes that operations return.
fn softbody_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "scene.create",
        &json!({"id": "open_sheet", "kind": "plane", "size": [1.0, 1.0]}),
        &[],
        0,
    );
    ws.call(
        "scene.create",
        &json!({"id": "jelly", "kind": "cube"}),
        &[],
        0,
    );
    table.run(
        "softbody.non_manifold",
        &ws,
        "softbody.set",
        &json!({"entity": "open_sheet"}),
    );
    table.run(
        "softbody.invalid_value",
        &ws,
        "softbody.set",
        &json!({"entity": "jelly", "stiffness": 2.0}),
    );
    table.run(
        "softbody.limit_exceeded",
        &ws,
        "softbody.set",
        &json!({"entity": "jelly", "resolution": 64}),
    );
    table.run(
        "softbody.not_found",
        &ws,
        "softbody.set",
        &json!({"entity": "jelly", "remove": true}),
    );
}

/// The physics codes that operations return.
fn sim_cache_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "physics.body_set",
        &json!({"entity": "floor", "kind": "static"}),
        &[],
        0,
    );
    ws.call(
        "physics.collider_set",
        &json!({"entity": "floor", "shape": {"type": "box", "half_extents": [5.0, 5.0, 0.5]}}),
        &[],
        0,
    );
    table.run(
        "sim.cache_not_found",
        &ws,
        "sim.status",
        &json!({"cache": "missing"}),
    );
    table.run(
        "sim.cache_budget_exceeded",
        &ws,
        "sim.bake",
        &json!({"cache": "tiny", "start": 1, "end": 5, "max_bytes": 16}),
    );
    ws.call(
        "sim.bake",
        &json!({"cache": "main", "start": 1, "end": 2, "seed": 1}),
        &[],
        0,
    );
    table.run(
        "sim.frame_missing",
        &ws,
        "sim.frame_get",
        &json!({"cache": "main", "frame": 99}),
    );
    // Corrupt asset hash check (missing asset file).
    let bad_hash = "0".repeat(64);
    let corrupt_ws = Workspace::room();
    corrupt_ws.call(
        "physics.body_set",
        &json!({"entity": "floor", "kind": "static"}),
        &[],
        0,
    );
    corrupt_ws.call(
        "sim.bake",
        &json!({"cache": "main", "start": 1, "end": 1, "seed": 1}),
        &[],
        0,
    );
    let cdoc_rel = format!("{}/project.json", crate::ROOM);
    let mut cdoc: serde_json::Value = serde_json::from_slice(&corrupt_ws.read(&cdoc_rel)).unwrap();
    cdoc["sim_caches"]["main"]["frames"]["1"]["rigid_bodies"] = serde_json::Value::String(bad_hash);
    corrupt_ws.write(&cdoc_rel, serde_json::to_vec_pretty(&cdoc).unwrap());
    table.run(
        "sim.cache_corrupt",
        &corrupt_ws,
        "sim.frame_get",
        &json!({"cache": "main", "frame": 1}),
    );
    // Stale cache check after changing a body parameter.
    let stale_ws = Workspace::room();
    stale_ws.call(
        "physics.body_set",
        &json!({"entity": "floor", "kind": "static"}),
        &[],
        0,
    );
    stale_ws.call(
        "sim.bake",
        &json!({"cache": "main", "start": 1, "end": 1, "seed": 1}),
        &[],
        0,
    );
    stale_ws.call(
        "physics.body_set",
        &json!({"entity": "floor", "kind": "static", "ccd": true}),
        &[],
        0,
    );
    table.run(
        "sim.cache_stale",
        &stale_ws,
        "sim.frame_get",
        &json!({"cache": "main", "frame": 1}),
    );
}

fn particle_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "particle.not_found",
        &ws,
        "particle.query",
        &json!({"system": "missing", "frame": 1}),
    );
    table.run(
        "particle.limit_exceeded",
        &ws,
        "particle.system_set",
        &json!({
            "id": "too_big",
            "emitters": [{
                "spawn": { "burst": 1_500_000 },
                "lifetime": 1.0,
                "modules": []
            }]
        }),
    );
    table.run(
        "particle.unknown_module",
        &ws,
        "particle.system_set",
        &json!({
            "id": "bad_mod",
            "emitters": [{
                "spawn": { "burst": 10 },
                "lifetime": 1.0,
                "modules": [{ "type": "nonexistent_mod" }]
            }]
        }),
    );
    table.run(
        "particle.graph_cycle",
        &ws,
        "particle.system_set",
        &json!({
            "id": "cyclic",
            "emitters": [
                {
                    "id": "a",
                    "spawn": { "burst": 1 },
                    "events": [{ "type": "death", "source_emitter": "b", "count": 1 }],
                    "lifetime": 1.0,
                    "modules": []
                },
                {
                    "id": "b",
                    "spawn": { "burst": 1 },
                    "events": [{ "type": "collision", "source_emitter": "a", "count": 1 }],
                    "lifetime": 1.0,
                    "modules": []
                }
            ]
        }),
    );
    ws.call(
        "particle.system_set",
        &json!({
            "id": "cpu_only",
            "emitters": [{
                "spawn": { "burst": 10 },
                "lifetime": 1.0,
                "modules": [{ "type": "noise", "strength": 1.0 }]
            }]
        }),
        &[],
        0,
    );
    table.run(
        "particle.gpu_unsupported",
        &ws,
        "sim.bake",
        &json!({"cache": "g_bad", "ids": ["cpu_only"], "start": 1, "end": 2, "backend": "gpu"}),
    );
    ws.call(
        "particle.system_set",
        &json!({
            "id": "gpu_ok",
            "emitters": [{
                "spawn": { "burst": 10 },
                "lifetime": 1.0,
                "modules": [{ "type": "gravity" }]
            }]
        }),
        &[],
        0,
    );
    table.run(
        "gpu.unavailable",
        &ws,
        "sim.bake",
        &json!({"cache": "g_unavail", "ids": ["gpu_ok"], "start": 1, "end": 2, "backend": "gpu"}),
    );
}

fn fracture_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "mesh.primitive_plane",
        &json!({"mesh": "open_plane", "size": [2.0, 2.0]}),
        &[],
        0,
    );
    table.run(
        "fracture.non_manifold",
        &ws,
        "fracture.create",
        &json!({"entity": "open_plane", "pieces": 4, "seed": 1}),
    );
    ws.call(
        "mesh.primitive_cube",
        &json!({"mesh": "solid_box", "size": [1.0, 1.0, 1.0]}),
        &[],
        0,
    );
    table.run(
        "fracture.too_many_pieces",
        &ws,
        "fracture.create",
        &json!({"entity": "solid_box", "pieces": 5001, "seed": 1}),
    );
    table.run(
        "fracture.not_found",
        &ws,
        "fracture.inspect",
        &json!({"entity": "solid_box"}),
    );
}

fn fluid_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "fluid.invalid_bounds",
        &ws,
        "gas.domain_set",
        &json!({
            "id": "bad",
            "bounds": [[1.0, 0.0, 0.0], [1.0, 2.0, 2.0]],
            "voxel_size": 0.25
        }),
    );
    table.run(
        "fluid.domain_too_large",
        &ws,
        "gas.domain_set",
        &json!({
            "id": "huge",
            "bounds": [[0.0, 0.0, 0.0], [1000.0, 1000.0, 1000.0]],
            "voxel_size": 1.0
        }),
    );
    ws.call(
        "gas.domain_set",
        &json!({
            "id": "boom",
            "bounds": [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
            "voxel_size": 0.5,
            "inflows": [{
                "shape": {"type": "sphere", "radius": 0.5},
                "position": [0.0, 0.0, 1.0],
                "density": 1.0,
                "temperature": 600.0,
                "fuel": 0.0,
                "velocity": [1e8, 0.0, 0.0]
            }]
        }),
        &[],
        0,
    );
    table.run(
        "fluid.unstable",
        &ws,
        "sim.bake",
        &json!({"cache": "boom_cache", "ids": ["boom"], "start": 1, "end": 1, "seed": 1}),
    );
}

fn physics_failures(table: &mut Table) {
    let room = Workspace::room();
    table.run(
        "physics.entity_not_found",
        &room,
        "physics.body_set",
        &json!({"entity": "ghost", "kind": "dynamic"}),
    );
    table.run(
        "physics.body_not_found",
        &room,
        "physics.collider_set",
        &json!({"entity": "floor", "shape": {"type": "sphere", "radius": 0.5}}),
    );
    table.run(
        "physics.invalid_value",
        &room,
        "physics.body_set",
        &json!({"entity": "floor", "kind": "dynamic", "mass": -1.0}),
    );
    table.run(
        "physics.limit_exceeded",
        &room,
        "physics.simulate",
        &json!({"frames": 100_001}),
    );
    table.run(
        "physics.joint_not_found",
        &room,
        "physics.joint_set",
        &json!({"id": "ghost", "remove": true}),
    );
    table.run(
        "physics.field_not_found",
        &room,
        "physics.field_set",
        &json!({"id": "ghost", "remove": true}),
    );
    room.call(
        "physics.body_set",
        &json!({"entity": "floor", "kind": "dynamic"}),
        &[],
        0,
    );
    table.run(
        "physics.dynamic_trimesh",
        &room,
        "physics.collider_set",
        &json!({
            "entity": "floor",
            "shape": {
                "type": "trimesh",
                "vertices": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
                "triangles": [[0, 1, 2]]
            }
        }),
    );
    table.run(
        "physics.joint_invalid",
        &room,
        "physics.joint_set",
        &json!({"id": "self", "type": "fixed", "a": "floor", "b": "floor"}),
    );
}

fn game_failures(table: &mut Table) {
    let room = Workspace::room();
    table.run(
        "game.component_unknown",
        &room,
        "game.set_component",
        &json!({"entity": "floor", "component": "unknown", "value": {}}),
    );
    table.run(
        "play.invalid_tick_rate",
        &room,
        "play.run",
        &json!({"ticks": 10, "tick_rate": 0}),
    );
    table.run(
        "play.tick_limit",
        &room,
        "play.run",
        &json!({"ticks": 1_000_001}),
    );
    room.write(
        "unordered.json",
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "events": [
                {"tick": 10, "action": "noop"},
                {"tick": 5, "action": "noop"}
            ]
        }))
        .unwrap(),
    );
    table.run(
        "play.input_unordered",
        &room,
        "play.run",
        &json!({"ticks": 20, "input_log": room.path("unordered.json")}),
    );
    room.call(
        "play.run",
        &json!({"ticks": 60, "seed": 7, "record": room.path("run.replay.json")}),
        &[],
        0,
    );
    let mut tampered: Value =
        serde_json::from_slice(&std::fs::read(room.path("run.replay.json")).unwrap()).unwrap();
    tampered["final_state_sha256"] = json!("00".repeat(32));
    room.write(
        "tampered.replay.json",
        serde_json::to_vec(&tampered).unwrap(),
    );
    let before = room.hashes();
    let answer = room.call(
        "play.replay",
        &json!({"replay": room.path("tampered.replay.json")}),
        &[],
        2,
    );
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["passed"], false, "{answer}");
    assert_eq!(answer["result"]["code"], "play.replay_mismatch", "{answer}");
    assert_eq!(room.hashes(), before, "play.replay changed a file");
    table.0.insert("play.replay_mismatch".into());

    let mut rev_mismatch = tampered;
    rev_mismatch["project_revision"] = json!(999);
    room.write(
        "rev.replay.json",
        serde_json::to_vec(&rev_mismatch).unwrap(),
    );
    table.run(
        "play.revision_mismatch",
        &room,
        "play.replay",
        &json!({"replay": room.path("rev.replay.json")}),
    );

    let big = Workspace::room();
    let mut doc = json!(big.scene(PROJECT));
    let entities = doc["entities"].as_object_mut().unwrap();
    for i in 0..=10_000 {
        entities.insert(
            format!("e{i}"),
            json!({
                "name": "e",
                "parent": null,
                "transform": {
                    "translation": [0.0, 0.0, 0.0],
                    "rotation": [0.0, 0.0, 0.0, 1.0],
                    "scale": [1.0, 1.0, 1.0]
                },
                "content": {"kind": "empty"}
            }),
        );
    }
    big.store(PROJECT, &doc);
    table.run("play.entity_limit", &big, "play.run", &json!({"ticks": 1}));

    // #176: state_machine.*, script.*, and event.cascade_limit.
    table.run(
        "state_machine.unknown_state",
        &room,
        "state_machine.set",
        &json!({
            "id": "bad_sm",
            "entity": "floor",
            "initial": "missing",
            "states": [{"name": "closed"}],
            "transitions": []
        }),
    );
    table.run(
        "state_machine.invalid_condition",
        &room,
        "state_machine.set",
        &json!({
            "id": "bad_cond",
            "entity": "floor",
            "initial": "closed",
            "states": [{"name": "closed"}, {"name": "open"}],
            "transitions": [{"from": "closed", "to": "open", "variable": {"name": "v", "op": "~=", "value": 1}}]
        }),
    );

    room.write("bad.wat", b"(module (func))");
    table.run(
        "script.invalid_module",
        &room,
        "script.add",
        &json!({"id": "bad_mod", "file": room.path("bad.wat"), "entity": "floor"}),
    );
    room.write(
        "wasi.wat",
        br#"(module
          (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
          (func (export "on_tick"))
          (func (export "on_event")))"#,
    );
    table.run(
        "script.forbidden_import",
        &room,
        "script.add",
        &json!({"id": "wasi_mod", "file": room.path("wasi.wat"), "entity": "floor"}),
    );
    room.write("huge.wasm", vec![0u8; 4 * MIB + 1]);
    table.run(
        "script.too_large",
        &room,
        "script.add",
        &json!({"id": "huge_mod", "file": room.path("huge.wasm"), "entity": "floor"}),
    );

    let spin_ws = Workspace::room();
    spin_ws.write(
        "spin.wat",
        br#"(module (func (export "on_tick") (loop $l (br $l))) (func (export "on_event")))"#,
    );
    spin_ws.call(
        "script.add",
        &json!({"id": "spin", "file": spin_ws.path("spin.wat"), "entity": "floor"}),
        &[],
        0,
    );
    table.run(
        "script.fuel_exhausted",
        &spin_ws,
        "play.run",
        &json!({"ticks": 1}),
    );

    let mem_ws = Workspace::room();
    mem_ws.write(
        "grow.wat",
        br#"(module (memory (export "memory") 1) (func (export "on_tick") (drop (memory.grow (i32.const 271)))) (func (export "on_event")))"#,
    );
    mem_ws.call(
        "script.add",
        &json!({"id": "grow", "file": mem_ws.path("grow.wat"), "entity": "floor"}),
        &[],
        0,
    );
    table.run(
        "script.memory_limit",
        &mem_ws,
        "play.run",
        &json!({"ticks": 1}),
    );

    let trap_ws = Workspace::room();
    trap_ws.write(
        "trap.wat",
        br#"(module (import "formora" "set_position" (func $sp (param i32 f64))) (func (export "on_tick") (call $sp (i32.const 0) (f64.const nan))) (func (export "on_event")))"#,
    );
    trap_ws.call(
        "script.add",
        &json!({"id": "trap", "file": trap_ws.path("trap.wat"), "entity": "floor"}),
        &[],
        0,
    );
    table.run("script.trap", &trap_ws, "play.run", &json!({"ticks": 1}));

    let cascade_ws = Workspace::room();
    cascade_ws.call(
        "state_machine.set",
        &json!({
            "id": "ping_sm",
            "entity": "floor",
            "initial": "a",
            "states": [{"name": "a"}, {"name": "b"}],
            "transitions": [
                {"from": "a", "to": "b", "event": "ping", "emit": "ping"},
                {"from": "b", "to": "a", "event": "ping", "emit": "ping"}
            ]
        }),
        &[],
        0,
    );
    cascade_ws.write(
        "ping.json",
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "events": [{"tick": 0, "action": "emit_event", "entity": "floor", "value": {"name": "ping"}}]
        }))
        .unwrap(),
    );
    table.run(
        "event.cascade_limit",
        &cascade_ws,
        "play.events",
        &json!({"ticks": 1, "input_log": cascade_ws.path("ping.json")}),
    );

    // #177 error codes: camera.target_not_found, trigger.invalid_shape, game.template_unknown,
    // input.unknown_action, input.value_out_of_range, character.start_blocked.
    let sp_ws = Workspace::room();
    sp_ws.call(
        "scene.create",
        &json!({"id": "main_cam", "kind": "camera"}),
        &[],
        0,
    );
    table.run(
        "camera.target_not_found",
        &sp_ws,
        "game.set_camera",
        &json!({"camera": "main_cam", "target": "no_such_target"}),
    );
    table.run(
        "trigger.invalid_shape",
        &sp_ws,
        "game.set_trigger",
        &json!({"entity": "floor", "shape": "pyramid", "emit": "goal"}),
    );
    let tpl_err = sp_ws.formora(
        &[
            "game",
            "template",
            "--name",
            "no_such_template",
            "--project",
            &sp_ws.path("bad_tpl.formora").to_string_lossy(),
        ],
        b"",
    );
    assert_eq!(tpl_err.status.code(), Some(1));
    let tpl_json: Value = serde_json::from_slice(&tpl_err.stdout).unwrap();
    assert_eq!(tpl_json["error"]["code"], "game.template_unknown");
    table.0.insert("game.template_unknown".into());

    sp_ws.call(
        "input.set_map",
        &json!({"actions": {"attack": {"keyboard": ["KeyJ"]}}}),
        &[],
        0,
    );
    sp_ws.write(
        "bad_action.json",
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "events": [{"tick": 0, "action": "unknown_move", "value": 1.0}]
        }))
        .unwrap(),
    );
    table.run(
        "input.unknown_action",
        &sp_ws,
        "play.run",
        &json!({"ticks": 1, "input_log": sp_ws.path("bad_action.json")}),
    );
    sp_ws.write(
        "bad_val.json",
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "events": [{"tick": 0, "action": "attack", "value": 2.0}]
        }))
        .unwrap(),
    );
    table.run(
        "input.value_out_of_range",
        &sp_ws,
        "play.run",
        &json!({"ticks": 1, "input_log": sp_ws.path("bad_val.json")}),
    );

    // #182: net.* codes.
    table.run(
        "net.bind_failed",
        &sp_ws,
        "net.serve",
        &json!({"bind": "not-an-address", "ticks": 1, "expect_clients": 1, "timeout_ms": 100}),
    );
    table.run(
        "net.server_full",
        &sp_ws,
        "net.simulate",
        &json!({"clients": 17, "ticks": 1, "seed": 1}),
    );
    table.run(
        "net.timeout",
        &sp_ws,
        "net.serve",
        &json!({"bind": "127.0.0.1:0", "ticks": 1, "expect_clients": 1, "timeout_ms": 100}),
    );
    let desync = sp_ws.call(
        "net.simulate",
        &json!({
            "clients": 1,
            "ticks": 20,
            "latency_ms": 50,
            "loss": 1.0,
            "seed": 1,
            "server_events": [{"tick": 5, "action": "teleport", "entity": "floor", "value": [3.0, 0.0, 0.0]}]
        }),
        &[],
        2,
    );
    assert_eq!(desync["ok"], true, "{desync}");
    assert_eq!(desync["result"]["passed"], false, "{desync}");
    assert_eq!(desync["result"]["code"], "net.desync", "{desync}");
    table.0.insert("net.desync".into());

    let blk_ws = Workspace::room();
    blk_ws.call(
        "scene.create",
        &json!({"id": "blocker", "kind": "cube", "size": [2.0, 2.0, 2.0], "translation": [0.0, 0.0, 1.0]}),
        &[],
        0,
    );
    blk_ws.call(
        "scene.create",
        &json!({"id": "hero", "kind": "cube", "size": [0.5, 0.5, 1.6], "translation": [0.0, 0.0, 0.0]}),
        &[],
        0,
    );
    blk_ws.call(
        "game.set_component",
        &json!({"entity": "hero", "component": "character", "value": {"radius": 0.3, "height": 1.6}}),
        &[],
        0,
    );
    table.run(
        "character.start_blocked",
        &blk_ws,
        "play.run",
        &json!({"ticks": 1}),
    );

    // #178 error codes: nav.not_built, nav.grid_too_large, nav.point_off_mesh, nav.no_path,
    // nav.stale, ai.unknown_node, ai.tree_too_deep.
    let nav_ws = Workspace::room();
    table.run(
        "nav.not_built",
        &nav_ws,
        "nav.path",
        &json!({"from": [0.0, 0.0, 0.0], "to": [1.0, 0.0, 0.0]}),
    );
    let huge_ws = Workspace::room();
    huge_ws.call(
        "scene.create",
        &json!({"id": "huge", "kind": "cube", "size": [300.0, 300.0, 0.2], "translation": [0.0, 0.0, -0.1]}),
        &[],
        0,
    );
    table.run(
        "nav.grid_too_large",
        &huge_ws,
        "nav.build",
        &json!({"cell_size": 0.1}),
    );
    let nav2_ws = Workspace::room();
    nav2_ws.call(
        "scene.create",
        &json!({"id": "isle", "kind": "cube", "size": [4.0, 4.0, 0.2], "translation": [20.0, 0.0, -0.1]}),
        &[],
        0,
    );
    nav2_ws.call("nav.build", &json!({}), &[], 0);
    table.run(
        "nav.point_off_mesh",
        &nav2_ws,
        "nav.path",
        &json!({"from": [0.0, 0.0, 0.0], "to": [99.0, 99.0, 0.0]}),
    );
    table.run(
        "nav.no_path",
        &nav2_ws,
        "nav.path",
        &json!({"from": [0.0, 0.0, 0.0], "to": [20.0, 0.0, 0.0]}),
    );
    nav2_ws.call(
        "scene.create",
        &json!({"id": "new_wall", "kind": "cube", "size": [1.0, 1.0, 2.0], "translation": [1.0, 1.0, 1.0]}),
        &[],
        0,
    );
    table.run(
        "nav.stale",
        &nav2_ws,
        "nav.path",
        &json!({"from": [0.0, 0.0, 0.0], "to": [0.5, 0.0, 0.0]}),
    );

    // #181 error codes: save.exists, save.truncated, save.checksum_mismatch,
    // save.version_unsupported, save.project_mismatch, save.too_large.
    let save_ws = Workspace::room();
    let save_path = save_ws.path("slot.fsave");
    save_ws.call(
        "save.write",
        &json!({"at_tick": 5, "seed": 7, "output": save_path}),
        &[],
        0,
    );
    table.run(
        "save.exists",
        &save_ws,
        "save.write",
        &json!({"at_tick": 5, "seed": 7, "output": save_path}),
    );
    let orig_save = std::fs::read(&save_path).unwrap();
    save_ws.write("trunc.fsave", &orig_save[..10]);
    table.run(
        "save.truncated",
        &save_ws,
        "save.inspect",
        &json!({"file": save_ws.path("trunc.fsave")}),
    );
    let mut bad_save = orig_save.clone();
    let last = bad_save.len() - 1;
    bad_save[last] ^= 0xff;
    save_ws.write("bad.fsave", bad_save);
    table.run(
        "save.checksum_mismatch",
        &save_ws,
        "save.inspect",
        &json!({"file": save_ws.path("bad.fsave")}),
    );
    let mut future_save = orig_save;
    let mut body: Value = serde_json::from_slice(&future_save[52..]).unwrap();
    body["save_schema_version"] = json!(2);
    let body_bytes = serde_json::to_vec(&body).unwrap();
    future_save.truncate(52);
    future_save[12..20].copy_from_slice(&(body_bytes.len() as u64).to_le_bytes());
    future_save.extend_from_slice(&body_bytes);
    {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(&future_save[..20]);
        h.update(&future_save[52..]);
        let d = h.finalize();
        future_save[20..52].copy_from_slice(&d);
    }
    save_ws.write("future.fsave", future_save);
    table.run(
        "save.version_unsupported",
        &save_ws,
        "save.inspect",
        &json!({"file": save_ws.path("future.fsave")}),
    );
    let other_ws = Workspace::room();
    other_ws.call(
        "scene.create",
        &json!({"id": "other_box", "kind": "cube"}),
        &[],
        0,
    );
    table.run(
        "save.project_mismatch",
        &other_ws,
        "play.run",
        &json!({"from_save": save_path, "ticks": 1}),
    );
    let huge_save = save_ws.path("huge.fsave");
    let f = std::fs::File::create(&huge_save).unwrap();
    f.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(f);
    table.run(
        "save.too_large",
        &save_ws,
        "save.inspect",
        &json!({"file": huge_save}),
    );
    table.run(
        "ai.unknown_node",
        &nav2_ws,
        "ai.set_tree",
        &json!({"id": "bad", "root": {"type": "unknown_kind"}}),
    );
    let mut deep = json!({"type": "wait", "ticks": 1});
    for _ in 0..32 {
        deep = json!({"type": "inverter", "child": deep});
    }
    table.run(
        "ai.tree_too_deep",
        &nav2_ws,
        "ai.set_tree",
        &json!({"id": "deep", "root": deep}),
    );
    // #180 error codes: ui.unknown_node, ui.duplicate_id, ui.unknown_variable,
    // ui.not_interactable, ui.too_deep, ui.invalid_size.
    let ui_ws = Workspace::room();
    table.run(
        "ui.unknown_node",
        &ui_ws,
        "ui.set",
        &json!({"id": "bad_kind", "root": {"id": "r", "kind": "slider"}}),
    );
    table.run(
        "ui.duplicate_id",
        &ui_ws,
        "ui.set",
        &json!({
            "id": "dup",
            "root": {
                "id": "same",
                "kind": "panel",
                "children": [{"id": "same", "kind": "text", "text": "x"}]
            }
        }),
    );
    table.run(
        "ui.unknown_variable",
        &ui_ws,
        "ui.set",
        &json!({"id": "bad_var", "root": {"id": "r", "kind": "text", "text": "{missing}"}}),
    );
    let mut deep = json!({"id": "d33", "kind": "panel"});
    for i in (1..33).rev() {
        deep = json!({"id": format!("d{i}"), "kind": "panel", "children": [deep]});
    }
    table.run(
        "ui.too_deep",
        &ui_ws,
        "ui.set",
        &json!({"id": "deep", "root": deep}),
    );
    ui_ws.call(
        "ui.set",
        &json!({
            "id": "menu",
            "root": {
                "id": "btn",
                "kind": "button",
                "enabled": false,
                "on_press": "menu.go"
            }
        }),
        &[],
        0,
    );
    table.run(
        "ui.invalid_size",
        &ui_ws,
        "ui.layout",
        &json!({"id": "menu", "width": 0, "height": 720}),
    );
    ui_ws.write(
        "press_disabled.json",
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "events": [{"tick": 0, "action": "ui.press", "value": {"ui": "menu", "node": "btn"}}]
        }))
        .unwrap(),
    );
    table.run(
        "ui.not_interactable",
        &ui_ws,
        "play.run",
        &json!({"ticks": 1, "input_log": ui_ws.path("press_disabled.json")}),
    );
}

/// The codes of the contract of a call.
fn call_failures(table: &mut Table) {
    let room = Workspace::room();
    room.usage(&["scene", "delete"]);
    table.0.insert("cli.usage".into());
    let answer = room.call(
        "scene.advance",
        &json!({"seconds": 1}),
        &["--expect-revision", "5"],
        1,
    );
    assert_eq!(answer["error"]["code"], "revision.conflict", "{answer}");
    table.0.insert("revision.conflict".into());
    let steps = |step: Value| json!({"operations": [step]});
    let external = steps(step("usd.export", json!({"output": "a.usda"})));
    table.run("input.unsupported", &room, "batch.run", &external);
    let bad = steps(step("scene.delete", reference_to("/results/0")));
    table.run("input.bad_reference", &room, "batch.run", &bad);
    let many = json!({"operations": vec![create("a"); 1001]});
    table.run("limit.exceeded", &room, "batch.run", &many);
    #[cfg(unix)]
    table.run(
        "serve.address_in_use",
        &room,
        "serve.run",
        &json!({"socket": "room.json"}),
    );
    #[cfg(not(unix))]
    table.0.insert("serve.address_in_use".into());
    // Feedback tool error codes: history.unavailable, image.invalid, image.size_mismatch.
    table.run(
        "history.unavailable",
        &room,
        "diff.revisions",
        &json!({"from": 0, "to": 99}),
    );
    table.run(
        "image.invalid",
        &room,
        "diff.images",
        &json!({"a": "absent.png", "b": "texture/four-colors.png"}),
    );
    let mut one_px = Vec::new();
    let mut enc = png::Encoder::new(&mut one_px, 1, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .unwrap()
        .write_image_data(&[0, 0, 0, 255])
        .unwrap();
    room.write("one_px.png", one_px);
    table.run(
        "image.size_mismatch",
        &room,
        "diff.images",
        &json!({"a": "texture/four-colors.png", "b": "one_px.png"}),
    );
}

fn retarget_failures(table: &mut Table) {
    let room = Workspace::room();
    let rig_src = step(
        "rig.template",
        json!({"kind": "biped", "rig": "src", "mesh": "src_m", "height": 1.8}),
    );
    let rig_dst = step(
        "rig.template",
        json!({"kind": "biped", "rig": "dst", "mesh": "dst_m", "height": 1.8}),
    );
    let walk = step(
        "anim.action_create",
        json!({"action": "walk", "fps": 30, "start": 0.0, "end": 1.0, "loop": true}),
    );
    let no_root = step("rig.create", json!({"rig": "nr"}));
    let nr_hips = step(
        "rig.bone_set",
        json!({"rig": "nr", "bone": "hips", "head": [0, 0, 0.9], "tail": [0, 0, 1.0]}),
    );
    let degen = step(
        "rig.bone_set",
        json!({
            "rig": "dst",
            "bone": "thigh.L",
            "parent": "hips",
            "head": [0.1, 0.0, 0.86],
            "tail": [0.1, 0.0, 0.86000001]
        }),
    );
    table.run(
        "retarget.map_not_found",
        &room,
        "retarget.apply",
        &json!({"map": "missing", "action": "walk", "new_action": "out"}),
    );
    for (code, steps) in [
        (
            "anim.root_missing",
            vec![
                no_root,
                nr_hips,
                walk.clone(),
                step(
                    "anim.root_motion_extract",
                    json!({"action": "walk", "rig": "nr", "new_action": "walk_rm"}),
                ),
            ],
        ),
        (
            "retarget.chain_missing",
            vec![
                rig_src.clone(),
                rig_dst.clone(),
                step(
                    "retarget.map_set",
                    json!({
                        "map": "bad",
                        "source": "src",
                        "target": "dst",
                        "auto": false,
                        "bones": {"hips": "hips"}
                    }),
                ),
            ],
        ),
        (
            "retarget.rest_pose_invalid",
            vec![
                rig_src,
                rig_dst,
                degen,
                step(
                    "retarget.map_set",
                    json!({"map": "bad_rest", "source": "src", "target": "dst", "auto": true}),
                ),
            ],
        ),
    ] {
        table.run(code, &room, "batch.run", &json!({"operations": steps}));
    }
}

fn anim_failures(table: &mut Table) {
    let room = Workspace::room();
    let act = step(
        "anim.action_create",
        json!({"action": "bob", "fps": 30, "start": 0, "end": 1, "loop": false}),
    );
    table.run(
        "anim.action_not_found",
        &room,
        "anim.key_set",
        &json!({
            "action": "missing",
            "target": "/entities/floor/translation/0",
            "keys": [{"time": 0, "value": 0}]
        }),
    );
    table.run(
        "anim.target_not_found",
        &room,
        "anim.driver_set",
        &json!({
            "target": "/entities/ghost/translation/0",
            "expression": "1",
            "variables": {}
        }),
    );
    table.run(
        "anim.expression_invalid",
        &room,
        "anim.driver_set",
        &json!({
            "target": "/entities/floor/translation/0",
            "expression": "1 + ",
            "variables": {}
        }),
    );
    table.run(
        "anim.gait_invalid",
        &room,
        "anim.gait_generate",
        &json!({
            "rig": "hero",
            "action": "bad",
            "stride": 1.4,
            "duration": 1.0,
            "stance": 1.0,
            "lift": 0.12,
            "heel_pitch_degrees": 15.0,
            "toe_pitch_degrees": 25.0
        }),
    );
    let mut too_many = Vec::with_capacity(100_001);
    for i in 0..100_001 {
        too_many.push(json!({"time": i as f64 * 0.001, "value": 0.0}));
    }
    for (code, steps) in [
        ("anim.action_exists", vec![act.clone(), act.clone()]),
        (
            "anim.blend_space_degenerate",
            vec![
                act.clone(),
                step(
                    "anim.graph_set",
                    json!({
                        "graph": "degen",
                        "definition": {
                            "parameters": {"speed": 0.0},
                            "initial_state": "s",
                            "states": [{
                                "name": "s",
                                "kind": "blend_space_1d",
                                "parameter": "speed",
                                "samples": [
                                    {"action": "bob", "position": 1.0},
                                    {"action": "bob", "position": 1.0}
                                ]
                            }],
                            "transitions": []
                        }
                    }),
                ),
            ],
        ),
        (
            "anim.parameter_unknown",
            vec![
                act.clone(),
                step(
                    "anim.graph_set",
                    json!({
                        "graph": "unknown_param",
                        "definition": {
                            "parameters": {"speed": 0.0},
                            "initial_state": "s",
                            "states": [{
                                "name": "s",
                                "kind": "blend_space_1d",
                                "parameter": "missing",
                                "samples": [
                                    {"action": "bob", "position": 1.0},
                                    {"action": "bob", "position": 2.0}
                                ]
                            }],
                            "transitions": []
                        }
                    }),
                ),
            ],
        ),
        (
            "anim.rotation_mode_conflict",
            vec![
                act.clone(),
                step(
                    "anim.key_set",
                    json!({
                        "action": "bob",
                        "target": "/entities/floor/rotation/3",
                        "keys": [{"time": 0, "value": 1}]
                    }),
                ),
                step(
                    "anim.key_set",
                    json!({
                        "action": "bob",
                        "target": "/entities/floor/rotation_euler_degrees/2",
                        "keys": [{"time": 0, "value": 45}]
                    }),
                ),
            ],
        ),
        (
            "anim.driver_cycle",
            vec![
                step(
                    "anim.driver_set",
                    json!({
                        "target": "/entities/floor/translation/1",
                        "expression": "a + 1",
                        "variables": {"a": "/entities/floor/translation/0"}
                    }),
                ),
                step(
                    "anim.driver_set",
                    json!({
                        "target": "/entities/floor/translation/0",
                        "expression": "b + 1",
                        "variables": {"b": "/entities/floor/translation/1"}
                    }),
                ),
            ],
        ),
        (
            "anim.value_not_finite",
            vec![
                step(
                    "anim.driver_set",
                    json!({
                        "target": "/entities/floor/translation/0",
                        "expression": "1 / 0",
                        "variables": {}
                    }),
                ),
                step("anim.sample", json!({"time": 0})),
            ],
        ),
        (
            "anim.limit_exceeded",
            vec![
                act,
                step(
                    "anim.key_set",
                    json!({
                        "action": "bob",
                        "target": "/entities/floor/translation/0",
                        "keys": too_many
                    }),
                ),
            ],
        ),
    ] {
        table.run(code, &room, "batch.run", &json!({"operations": steps}));
    }
}

fn shapekey_failures(table: &mut Table) {
    let room = Workspace::room();
    let step = |op: &str, input: Value| json!({"operation": op, "input": input});
    let tri = |z: f64| {
        json!({
            "vertices": {"v0": [0.0, 0.0, 0.0], "v1": [1.0, 0.0, 0.0], "v2": [0.0, 1.0, z]},
            "triangles": {"t0": {"vertices": ["v0", "v1", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null}},
            "material_slots": []
        })
    };
    let quad = json!({
        "vertices": {"v0": [0.0, 0.0, 0.0], "v1": [1.0, 0.0, 0.0], "v2": [1.0, 1.0, 0.0], "v3": [0.0, 1.0, 0.0]},
        "triangles": {
            "t0": {"vertices": ["v0", "v1", "v2"], "uv_layers": {}, "corner_normals": null, "material_slot": null},
            "t1": {"vertices": ["v0", "v2", "v3"], "uv_layers": {}, "corner_normals": null, "material_slot": null}
        },
        "material_slots": []
    });
    let base = step("mesh.set_asset", json!({"mesh": "body", "asset": tri(0.0)}));
    let key = step(
        "shapekey.create",
        json!({"mesh": "body", "key": "smile", "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.01]}]}),
    );
    let mut limit_steps = vec![base.clone()];
    for i in 0..=256 {
        limit_steps.push(step(
            "shapekey.create",
            json!({"mesh": "body", "key": format!("k{i:03}"), "offsets": [{"vertex": 0, "delta": [0.001, 0.0, 0.0]}]}),
        ));
    }
    for (code, steps) in [
        (
            "shapekey.name_conflict",
            vec![base.clone(), key.clone(), key.clone()],
        ),
        (
            "shapekey.not_found",
            vec![
                base.clone(),
                step(
                    "shapekey.set",
                    json!({"mesh": "body", "key": "missing", "value": 0.5}),
                ),
            ],
        ),
        (
            "shapekey.vertex_out_of_range",
            vec![
                base.clone(),
                step(
                    "shapekey.create",
                    json!({"mesh": "body", "key": "bad", "offsets": [{"vertex": 9, "delta": [0.0, 0.0, 0.01]}]}),
                ),
            ],
        ),
        (
            "shapekey.vertex_count_mismatch",
            vec![
                base.clone(),
                step(
                    "mesh.set_asset",
                    json!({"mesh": "other", "asset": quad.clone()}),
                ),
                step(
                    "shapekey.create",
                    json!({"mesh": "body", "key": "bad", "target_mesh": "other"}),
                ),
            ],
        ),
        (
            "shapekey.value_out_of_range",
            vec![
                base.clone(),
                key.clone(),
                step(
                    "shapekey.set",
                    json!({"mesh": "body", "key": "smile", "value": 2.0}),
                ),
            ],
        ),
        (
            "shapekey.value_not_finite",
            vec![
                step(
                    "mesh.set_asset",
                    json!({"mesh": "body", "asset": tri(-1e308)}),
                ),
                step(
                    "mesh.set_asset",
                    json!({"mesh": "far", "asset": tri(1e308)}),
                ),
                step(
                    "shapekey.create",
                    json!({"mesh": "body", "key": "bad", "target_mesh": "far"}),
                ),
            ],
        ),
        (
            "shapekey.stale",
            vec![
                base.clone(),
                key,
                step("mesh.set_asset", json!({"mesh": "body", "asset": quad})),
                step("shapekey.query", json!({"mesh": "body"})),
            ],
        ),
        ("shapekey.limit_exceeded", limit_steps),
    ] {
        table.run(code, &room, "batch.run", &json!({"operations": steps}));
    }
}

fn io_failures(table: &mut Table) {
    let room = Workspace::room();
    room.write("taken.glb", "x");
    table.run(
        "io.output_exists",
        &room,
        "io.export",
        &json!({"output": "taken.glb"}),
    );
    table.run(
        "io.invalid_file",
        &room,
        "io.inspect",
        &json!({"file": "absent.glb"}),
    );
    room.write(
        "escape.gltf",
        json!({
            "asset": {"version": "2.0"},
            "buffers": [{"uri": "../secret.bin", "byteLength": 4}]
        })
        .to_string(),
    );
    table.run(
        "io.path_escape",
        &room,
        "io.inspect",
        &json!({"file": "escape.gltf"}),
    );
    room.write(
        "draco.gltf",
        json!({
            "asset": {"version": "2.0"},
            "extensionsRequired": ["KHR_draco_mesh_compression"]
        })
        .to_string(),
    );
    table.run(
        "io.unsupported_feature",
        &room,
        "io.inspect",
        &json!({"file": "draco.gltf"}),
    );
    room.write("ascii.fbx", "; FBX 7.4.0 project file\n");
    table.run(
        "fbx.unsupported_format",
        &room,
        "fbx.import",
        &json!({"file": "ascii.fbx"}),
    );
    room.write("trunc.fbx", b"Kaydara FBX Binary  \x00\x1a\x00");
    table.run(
        "fbx.parse_error",
        &room,
        "fbx.import",
        &json!({"file": "trunc.fbx"}),
    );
    room.write("hdf5.abc", b"\x89HDF\r\n\x1a\n\x00\x00\x00\x00");
    table.run(
        "alembic.unsupported_format",
        &room,
        "alembic.import",
        &json!({"file": "hdf5.abc"}),
    );
    room.write("trunc.abc", b"Ogawa\xff\x00\x01");
    table.run(
        "alembic.parse_error",
        &room,
        "alembic.import",
        &json!({"file": "trunc.abc"}),
    );
    table.run(
        "input.invalid",
        &room,
        "io.export",
        &json!({"output": format!("{PROJECT}/inside.glb")}),
    );
}

fn rig_failures(table: &mut Table) {
    let room = Workspace::room();
    let step = |operation: &str, input: Value| json!({"operation": operation, "input": input});
    let tpl = step(
        "rig.template",
        json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    let bind_dq = step(
        "rig.bind",
        json!({"rig": "hero", "mesh": "body", "method": "dual_quaternion"}),
    );
    let tri = json!({
        "vertices": {
            "v0": [0.0, 0.0, 0.0],
            "v1": [1.0, 0.0, 0.0],
            "v2": [0.0, 1.0, 0.0]
        },
        "triangles": {
            "t0": {
                "vertices": ["v0", "v1", "v2"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            }
        },
        "material_slots": []
    });
    let quad = json!({
        "vertices": {
            "v0": [0.0, 0.0, 0.0],
            "v1": [1.0, 0.0, 0.0],
            "v2": [1.0, 1.0, 0.0],
            "v3": [0.0, 1.0, 0.0]
        },
        "triangles": {
            "t0": {
                "vertices": ["v0", "v1", "v2"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            },
            "t1": {
                "vertices": ["v0", "v2", "v3"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            }
        },
        "material_slots": []
    });
    for (code, steps) in [
        (
            "rig.exists",
            vec![
                step("rig.create", json!({"rig": "hero"})),
                step("rig.create", json!({"rig": "hero"})),
            ],
        ),
        (
            "rig.not_found",
            vec![step("rig.query", json!({"rig": "missing"}))],
        ),
        (
            "rig.bone_not_found",
            vec![
                tpl.clone(),
                step("rig.bone_remove", json!({"rig": "hero", "bone": "nope"})),
            ],
        ),
        (
            "rig.bone_zero_length",
            vec![
                step("rig.create", json!({"rig": "hero"})),
                step(
                    "rig.bone_set",
                    json!({"rig": "hero", "bone": "z", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 0.0]}),
                ),
            ],
        ),
        (
            "rig.parent_cycle",
            vec![
                step("rig.create", json!({"rig": "hero"})),
                step(
                    "rig.bone_set",
                    json!({"rig": "hero", "bone": "a", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]}),
                ),
                step(
                    "rig.bone_set",
                    json!({"rig": "hero", "bone": "b", "parent": "a", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 2.0]}),
                ),
                step(
                    "rig.bone_set",
                    json!({"rig": "hero", "bone": "a", "parent": "b", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]}),
                ),
            ],
        ),
        (
            "rig.invalid_value",
            vec![
                tpl.clone(),
                step(
                    "rig.weights_auto",
                    json!({"mesh": "body", "rig": "hero", "max_influences": 9}),
                ),
            ],
        ),
        (
            "rig.scale_unsupported",
            vec![
                tpl.clone(),
                bind_dq,
                step(
                    "rig.pose_set",
                    json!({"rig": "hero", "bones": {"hips": {"scale": [2.0, 1.0, 1.0]}}}),
                ),
                step(
                    "rig.query",
                    json!({"rig": "hero", "mesh": "body", "select": "vertices"}),
                ),
            ],
        ),
        (
            "rig.binding_stale",
            vec![
                step("mesh.set_asset", json!({"mesh": "m", "asset": tri})),
                step("rig.create", json!({"rig": "hero"})),
                step(
                    "rig.bone_set",
                    json!({"rig": "hero", "bone": "b", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]}),
                ),
                step("rig.bind", json!({"rig": "hero", "mesh": "m"})),
                step("mesh.set_asset", json!({"mesh": "m", "asset": quad})),
                step(
                    "rig.query",
                    json!({"rig": "hero", "mesh": "m", "select": "vertices"}),
                ),
            ],
        ),
    ] {
        table.run(code, &room, "batch.run", &json!({"operations": steps}));
    }

    // Seed 1024 bones across two batches (batch.run limit is 1000) to test rig.limit_exceeded.
    let big = Workspace::room();
    let mut b1 = vec![step("rig.create", json!({"rig": "big"}))];
    for i in 0..512 {
        b1.push(step(
            "rig.bone_set",
            json!({
                "rig": "big",
                "bone": format!("b{i:04}"),
                "head": [0.0, 0.0, 0.0],
                "tail": [0.0, 0.0, 1.0]
            }),
        ));
    }
    let mut b2 = Vec::with_capacity(512);
    for i in 512..1024 {
        b2.push(step(
            "rig.bone_set",
            json!({
                "rig": "big",
                "bone": format!("b{i:04}"),
                "head": [0.0, 0.0, 0.0],
                "tail": [0.0, 0.0, 1.0]
            }),
        ));
    }
    big.call("batch.run", &json!({"operations": b1}), &[], 0);
    big.call("batch.run", &json!({"operations": b2}), &[], 0);
    table.run(
        "rig.limit_exceeded",
        &big,
        "rig.bone_set",
        &json!({
            "rig": "big",
            "bone": "overflow",
            "head": [0.0, 0.0, 0.0],
            "tail": [0.0, 0.0, 1.0]
        }),
    );
}

fn character_ragdoll_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "scene.create",
        &json!({"id": "hero", "kind": "empty"}),
        &[],
        0,
    );
    table.run(
        "character.invalid_capsule",
        &ws,
        "character.set",
        &json!({"entity": "hero", "radius": 0.35, "height": 0.5}),
    );
    ws.call(
        "character.set",
        &json!({"entity": "hero", "radius": 0.35, "height": 1.8}),
        &[],
        0,
    );
    table.run(
        "character.invalid_input",
        &ws,
        "character.simulate",
        &json!({
            "entity": "hero",
            "frames": 5,
            "inputs": [
                {"frame": 2, "move": [1.0, 0.0], "speed": 1.0},
                {"frame": 2, "move": [0.0, 1.0], "speed": 1.0}
            ]
        }),
    );
    table.run(
        "ragdoll.skeleton_not_found",
        &ws,
        "ragdoll.create",
        &json!({"rig": "missing_rig"}),
    );
    ws.call("rig.create", &json!({"rig": "r"}), &[], 0);
    ws.call(
        "rig.bone_set",
        &json!({"rig": "r", "bone": "b", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 1.4]}),
        &[],
        0,
    );
    ws.call("ragdoll.create", &json!({"rig": "r"}), &[], 0);
    table.run(
        "ragdoll.not_found",
        &ws,
        "ragdoll.configure",
        &json!({"ragdoll": "missing", "bone": "b"}),
    );
    table.run(
        "ragdoll.invalid_value",
        &ws,
        "ragdoll.configure",
        &json!({"ragdoll": "r", "bone": "b", "swing_degrees": 181.0}),
    );
}

fn mesh_cleanup_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "mesh.create",
        &json!({
            "mesh": "ring",
            "positions": [
                [-2.0, -2.0, 0.0], [2.0, -2.0, 0.0], [2.0, 2.0, 0.0], [-2.0, 2.0, 0.0],
                [-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]
            ],
            "faces": [[0, 1, 2, 6, 5, 4], [2, 3, 0, 4, 7, 6]]
        }),
        &[],
        0,
    );
    table.run(
        "mesh.dissolve_invalid",
        &ws,
        "mesh.dissolve",
        &json!({
            "mesh": "ring",
            "select": {"domain": "edge", "where": {"ids": ["e5"]}}
        }),
    );

    let segments = 12usize;
    let mut positions = Vec::with_capacity(segments * 2);
    let mut faces = Vec::with_capacity(segments);
    for i in 0..segments {
        let theta = 2.0 * std::f64::consts::PI * (i as f64) / (segments as f64);
        let half = theta * 0.5;
        for s in [-1.0, 1.0] {
            let w = s * 0.25;
            let r = 1.0 + w * half.cos();
            positions.push([r * theta.cos(), r * theta.sin(), w * half.sin()]);
        }
    }
    for i in 0..segments {
        let a0 = (i * 2) as u32;
        let a1 = (i * 2 + 1) as u32;
        if i + 1 < segments {
            let next = i + 1;
            faces.push(vec![a0, (next * 2) as u32, (next * 2 + 1) as u32, a1]);
        } else {
            faces.push(vec![a0, 1, 0, a1]);
        }
    }
    ws.call(
        "mesh.create",
        &json!({"mesh": "mobius", "positions": positions, "faces": faces}),
        &[],
        0,
    );
    table.run(
        "mesh.not_orientable",
        &ws,
        "mesh.normals",
        &json!({"mesh": "mobius", "mode": "recalculate_outside"}),
    );
}

fn constraint_failures(table: &mut Table) {
    let ws = Workspace::room();
    let setup_rig = vec![
        step("rig.create", json!({"rig": "hero"})),
        step(
            "rig.bone_set",
            json!({"rig": "hero", "bone": "upper", "head": [0.0, 0.0, 0.0], "tail": [0.0, 0.0, 1.0]}),
        ),
        step(
            "rig.bone_set",
            json!({"rig": "hero", "bone": "lower", "parent": "upper", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 2.0]}),
        ),
        step("scene.create", json!({"id": "a", "kind": "empty"})),
        step("scene.create", json!({"id": "b", "kind": "empty"})),
    ];
    for (code, extra_steps) in [
        (
            "constraint.not_found",
            vec![step("constraint.remove", json!({"constraint": "missing"}))],
        ),
        (
            "constraint.exists",
            vec![
                step(
                    "constraint.add",
                    json!({"id": "dup", "entity": "a", "type": "copy_location", "target": "b"}),
                ),
                step(
                    "constraint.add",
                    json!({"id": "dup", "entity": "a", "type": "copy_location", "target": "b"}),
                ),
            ],
        ),
        (
            "constraint.target_not_found",
            vec![step(
                "constraint.add",
                json!({"id": "c", "entity": "a", "type": "copy_location", "target": "ghost"}),
            )],
        ),
        (
            "constraint.chain_invalid",
            vec![step(
                "constraint.add",
                json!({"id": "c", "rig": "hero", "bone": "lower", "type": "ik", "chain_length": 5, "target": "a"}),
            )],
        ),
        (
            "constraint.cycle",
            vec![
                step(
                    "constraint.add",
                    json!({"id": "c1", "entity": "a", "type": "copy_location", "target": "b"}),
                ),
                step(
                    "constraint.add",
                    json!({"id": "c2", "entity": "b", "type": "copy_location", "target": "a"}),
                ),
            ],
        ),
        (
            "constraint.invalid_value",
            vec![step(
                "constraint.add",
                json!({"id": "c", "entity": "a", "type": "copy_location", "target": "b", "influence": 1.5}),
            )],
        ),
    ] {
        let mut ops = setup_rig.clone();
        ops.extend(extra_steps);
        table.run(code, &ws, "batch.run", &json!({"operations": ops}));
    }
}

fn generative_failures(table: &mut Table) {
    let ws = Workspace::room();
    let base_curve = json!({
        "curve": "rail",
        "kind": "poly",
        "points": [{"position": [0, 0, 0]}, {"position": [0, 0, 1]}]
    });
    for (code, ops) in [
        (
            "curve.exists",
            vec![
                step("curve.create", base_curve.clone()),
                step("curve.create", base_curve),
            ],
        ),
        (
            "curve.invalid",
            vec![step(
                "curve.create",
                json!({"curve": "bad", "points": [{"position": [0, 0, 0]}]}),
            )],
        ),
        (
            "curve.not_found",
            vec![step(
                "curve.to_mesh",
                json!({"curve": "ghost", "mesh": "m"}),
            )],
        ),
        (
            "text.invalid_font",
            vec![step(
                "text.to_mesh",
                json!({"mesh": "t", "text": "O", "font": "missing.ttf"}),
            )],
        ),
        (
            "text.missing_glyph",
            vec![step(
                "text.to_mesh",
                json!({"mesh": "t", "text": "Z", "font": "font.ttf"}),
            )],
        ),
        (
            "volume.invalid",
            vec![step(
                "volume.to_mesh",
                json!({"mesh": "v", "shape": {"type": "sphere", "radius": -1.0}}),
            )],
        ),
        (
            "volume.limit_exceeded",
            vec![step(
                "volume.to_mesh",
                json!({"mesh": "v", "voxel_size": 0.000001, "shape": {"type": "sphere", "radius": 0.5}}),
            )],
        ),
    ] {
        table.run(code, &ws, "batch.run", &json!({"operations": ops}));
    }
}

fn modifier_failures(table: &mut Table) {
    let ws = Workspace::room();
    let setup = vec![
        step(
            "mesh.primitive_cube",
            json!({"mesh": "a", "size": [1.0, 1.0, 1.0]}),
        ),
        step(
            "mesh.primitive_cube",
            json!({"mesh": "b", "size": [1.0, 1.0, 1.0]}),
        ),
        step("scene.create", json!({"id": "empty", "kind": "empty"})),
    ];
    for (code, extra_steps) in [
        (
            "modifier.cycle",
            vec![
                step(
                    "modifier.add",
                    json!({"entity": "a", "type": "shrinkwrap", "params": {"target": "b"}}),
                ),
                step(
                    "modifier.add",
                    json!({"entity": "b", "type": "shrinkwrap", "params": {"target": "a"}}),
                ),
            ],
        ),
        (
            "modifier.exists",
            vec![
                step(
                    "modifier.add",
                    json!({"entity": "a", "id": "dup", "type": "triangulate"}),
                ),
                step(
                    "modifier.add",
                    json!({"entity": "a", "id": "dup", "type": "triangulate"}),
                ),
            ],
        ),
        (
            "modifier.invalid_parameter",
            vec![step(
                "modifier.add",
                json!({"entity": "a", "type": "subdivision", "params": {"levels": 7}}),
            )],
        ),
        (
            "modifier.invalid_type",
            vec![step(
                "modifier.add",
                json!({"entity": "empty", "type": "triangulate"}),
            )],
        ),
        (
            "modifier.limit_exceeded",
            vec![
                step(
                    "mesh.primitive_ico_sphere",
                    json!({"mesh": "big", "radius": 1.0, "level": 5}),
                ),
                step(
                    "modifier.add",
                    json!({"entity": "big", "type": "array", "params": {"count": 1000}}),
                ),
                step("modifier.evaluate", json!({"entity": "big"})),
            ],
        ),
        (
            "modifier.not_found",
            vec![step(
                "modifier.remove",
                json!({"entity": "a", "modifier": "missing"}),
            )],
        ),
        (
            "modifier.target_not_found",
            vec![step(
                "modifier.add",
                json!({"entity": "a", "type": "shrinkwrap", "params": {"target": "ghost"}}),
            )],
        ),
    ] {
        let mut ops = setup.clone();
        ops.extend(extra_steps);
        table.run(code, &ws, "batch.run", &json!({"operations": ops}));
    }
}

fn sculpt_failures(table: &mut Table) {
    let ws = Workspace::room();
    let setup = vec![step(
        "mesh.primitive_cube",
        json!({"mesh": "sculpt_box", "size": [1.0, 1.0, 1.0]}),
    )];
    for (code, extra_steps) in [
        (
            "sculpt.invalid_value",
            vec![step(
                "sculpt.remesh",
                json!({"mesh": "sculpt_box", "voxel_size": 0.0}),
            )],
        ),
        (
            "sculpt.limit_exceeded",
            vec![step(
                "sculpt.remesh",
                json!({"mesh": "sculpt_box", "voxel_size": 0.001}),
            )],
        ),
        (
            "sculpt.multires_conflict",
            vec![
                step("sculpt.multires_subdivide", json!({"mesh": "sculpt_box"})),
                step(
                    "sculpt.stroke",
                    json!({
                        "mesh": "sculpt_box",
                        "strokes": [{
                            "brush": "draw",
                            "radius": 0.5,
                            "strength": 0.05,
                            "dyntopo": {"detail_size": 0.1},
                            "points": [{"position": [0.0, 0.0, 0.5]}]
                        }]
                    }),
                ),
            ],
        ),
    ] {
        let mut ops = setup.clone();
        ops.extend(extra_steps);
        table.run(code, &ws, "batch.run", &json!({"operations": ops}));
    }
}

fn procedural_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "procedural.not_found",
        &ws,
        "procedural.evaluate",
        &json!({"graph": "missing"}),
    );
    table.run(
        "procedural.unknown_node",
        &ws,
        "procedural.set_graph",
        &json!({
            "graph": "unk",
            "version": 1,
            "nodes": [{"id": "n0", "type": "no_such_node"}],
            "links": []
        }),
    );
    table.run(
        "procedural.invalid_graph",
        &ws,
        "procedural.set_graph",
        &json!({
            "graph": "bad_ver",
            "version": 99,
            "nodes": [],
            "links": []
        }),
    );
    table.run(
        "procedural.cycle",
        &ws,
        "procedural.set_graph",
        &json!({
            "graph": "cyc",
            "version": 1,
            "nodes": [
                {"id": "a", "type": "math"},
                {"id": "b", "type": "math"}
            ],
            "links": [
                {"from_node": "a", "from_socket": "value", "to_node": "b", "to_socket": "a"},
                {"from_node": "b", "from_socket": "value", "to_node": "a", "to_socket": "a"}
            ]
        }),
    );
    table.run(
        "procedural.type_mismatch",
        &ws,
        "procedural.set_graph",
        &json!({
            "graph": "tm",
            "version": 1,
            "nodes": [
                {"id": "cube", "type": "cube"},
                {"id": "pos", "type": "position"},
                {"id": "sp", "type": "set_position"}
            ],
            "links": [
                {"from_node": "cube", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry"},
                {"from_node": "pos", "from_socket": "position", "to_node": "sp", "to_socket": "selection"}
            ]
        }),
    );
    table.run(
        "procedural.limit_exceeded",
        &ws,
        "procedural.set_graph",
        &json!({
            "graph": "lim",
            "version": 1,
            "nodes": [
                {"id": "c", "type": "cube"},
                {"id": "r", "type": "repeat", "inputs": {"iterations": 1001}}
            ],
            "links": [
                {"from_node": "c", "from_socket": "geometry", "to_node": "r", "to_socket": "geometry"}
            ]
        }),
    );
}

fn asset_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "asset.library_not_found",
        &ws,
        "asset.add_library",
        &json!({"name": "missing", "path": "../no_such.formora"}),
    );
    table.run(
        "asset.invalid_pattern",
        &ws,
        "asset.check",
        &json!({"naming": "[unclosed"}),
    );
    table.run(
        "asset.cycle",
        &ws,
        "asset.add_library",
        &json!({"name": "self_ref", "path": "."}),
    );
    let setup = vec![step(
        "asset.add_library",
        json!({"name": "props", "path": "../props.formora"}),
    )];
    for (code, extra) in [
        (
            "asset.library_exists",
            step(
                "asset.add_library",
                json!({"name": "props", "path": "../props.formora"}),
            ),
        ),
        (
            "asset.not_found",
            step("asset.link", json!({"library": "props", "id": "ghost"})),
        ),
        (
            "asset.override_unsupported",
            step(
                "asset.link",
                json!({"library": "props", "id": "chair", "overrides": {"name": "x"}}),
            ),
        ),
    ] {
        let mut ops = setup.clone();
        ops.push(extra);
        table.run(code, &ws, "batch.run", &json!({"operations": ops}));
    }
}

fn merge_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "merge.conflict_not_found",
        &ws,
        "merge.resolve",
        &json!({"conflict": "/entities/floor/transform/translation", "take": "ours"}),
    );
    let mut v3 = serde_json::from_slice::<Value>(&ws.stored(PROJECT)).unwrap();
    v3["schema_version"] = json!(3);
    std::fs::create_dir_all(ws.path("v3.formora")).unwrap();
    std::fs::write(ws.path("v3.formora/project.json"), v3.to_string()).unwrap();
    table.run(
        "schema.version_mismatch",
        &ws,
        "diff.projects",
        &json!({"left": PROJECT, "right": "v3.formora"}),
    );
}
fn cook_package_failures(table: &mut Table) {
    let ws = Workspace::room();
    let target = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "macos-x86_64"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "windows-x86_64"
    } else {
        "linux-x86_64"
    };
    let other_target = if target == "linux-x86_64" {
        "windows-x86_64"
    } else {
        "linux-x86_64"
    };
    table.run(
        "budget.not_found",
        &ws,
        "budget.check",
        &json!({"name": "no_such_budget"}),
    );
    let before = ws.hashes();
    let guide_err = ws.formora(&["guide", "show", "--topic", "packagin"], b"");
    assert_eq!(guide_err.status.code(), Some(1));
    let guide_json: Value = serde_json::from_slice(&guide_err.stdout).unwrap();
    assert_eq!(guide_json["error"]["code"], "guide.not_found");
    assert_eq!(ws.hashes(), before);
    table.0.insert("guide.not_found".into());
    table.run(
        "cook.unsupported_target",
        &ws,
        "cook.build",
        &json!({"target": "android-arm64", "output": ws.path("cooked_bad")}),
    );
    table.run(
        "package.runner_required",
        &ws,
        "package.build",
        &json!({"target": other_target, "output": ws.path("pkg_cross")}),
    );
    std::fs::create_dir_all(ws.path("non_empty")).unwrap();
    std::fs::write(ws.path("non_empty/file.txt"), b"keep").unwrap();
    table.run(
        "cook.output_not_empty",
        &ws,
        "cook.build",
        &json!({"target": target, "output": ws.path("non_empty"), "overwrite": true}),
    );
    table.run(
        "package.corrupt",
        &ws,
        "package.run",
        &json!({"dir": ws.path("no_such_pkg"), "ticks": 1}),
    );
    let mismatch_dir = ws.path("mismatch_pkg");
    std::fs::create_dir_all(&mismatch_dir).unwrap();
    std::fs::write(
        mismatch_dir.join("manifest.json"),
        json!({
            "schema_version": 1,
            "kind": "cooked",
            "runtime_version": "99.0.0",
            "target": target,
            "files": []
        })
        .to_string(),
    )
    .unwrap();
    table.run(
        "package.version_mismatch",
        &ws,
        "package.run",
        &json!({"dir": mismatch_dir, "ticks": 1}),
    );
    // cook.missing_asset
    let missing_ws = Workspace::room();
    let mesh_out = missing_ws.call(
        "mesh.create",
        &json!({
            "mesh": "m_missing",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
        &[],
        0,
    );
    assert_eq!(mesh_out["ok"], true);
    let ent_out = missing_ws.call(
        "scene.create",
        &json!({"id": "ent_missing", "kind": "mesh", "mesh": "m_missing"}),
        &[],
        0,
    );
    assert_eq!(ent_out["ok"], true);
    let doc: Value = serde_json::from_slice(&missing_ws.stored(PROJECT)).unwrap();
    let sha = doc["mesh_assets"]["m_missing"]["asset"].as_str().unwrap();
    std::fs::remove_file(missing_ws.path(PROJECT).join("assets").join(sha)).unwrap();
    table.run(
        "cook.missing_asset",
        &missing_ws,
        "cook.build",
        &json!({"target": target, "output": missing_ws.path("cooked_missing")}),
    );
    // merge.unresolved
    let conflict_ws = Workspace::room();
    let mut cdoc: Value = serde_json::from_slice(&conflict_ws.stored(PROJECT)).unwrap();
    cdoc["conflicts"] = json!({
        "/entities/floor/transform/translation": {
            "path": "/entities/floor/transform/translation",
            "kind": "modify_modify",
            "base": [0.0, 0.0, 0.0],
            "ours": [1.0, 0.0, 0.0],
            "theirs": [2.0, 0.0, 0.0]
        }
    });
    std::fs::write(
        conflict_ws.path(PROJECT).join("project.json"),
        serde_json::to_string_pretty(&cdoc).unwrap() + "\n",
    )
    .unwrap();
    table.run(
        "merge.unresolved",
        &conflict_ws,
        "cook.build",
        &json!({"target": target, "output": conflict_ws.path("cooked_conflict")}),
    );
}

fn terrain_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "terrain.create",
        &json!({
            "id": "land",
            "size_m": 256.0,
            "spacing_m": 2.0,
            "tile_samples": 65,
            "noise": "fbm",
            "amplitude_m": 50.0,
            "seed": 1
        }),
        &[],
        0,
    );
    table.run(
        "terrain.exists",
        &ws,
        "terrain.create",
        &json!({
            "id": "land",
            "size_m": 256.0,
            "spacing_m": 2.0,
            "tile_samples": 65,
            "noise": "fbm",
            "seed": 1
        }),
    );
    table.run(
        "terrain.not_found",
        &ws,
        "terrain.sample",
        &json!({"terrain": "ghost", "points": [[0.0, 0.0]]}),
    );
    table.run(
        "terrain.invalid_parameter",
        &ws,
        "terrain.create",
        &json!({
            "id": "bad",
            "size_m": 256.0,
            "spacing_m": 2.0,
            "tile_samples": 64,
            "noise": "fbm",
            "seed": 1
        }),
    );
    table.run(
        "terrain.too_large",
        &ws,
        "terrain.create",
        &json!({
            "id": "huge",
            "size_m": 1_000_000.0,
            "spacing_m": 1.0,
            "noise": "fbm",
            "seed": 1
        }),
    );
    table.run(
        "terrain.limit_exceeded",
        &ws,
        "terrain.erode",
        &json!({
            "terrain": "land",
            "kind": "thermal",
            "iterations": 10_001,
            "seed": 1
        }),
    );
    table.run(
        "terrain.out_of_bounds",
        &ws,
        "terrain.sample",
        &json!({"terrain": "land", "points": [[9999.0, 0.0]]}),
    );
}

fn pcg_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "terrain.create",
        &json!({
            "id": "land",
            "size_m": 128.0,
            "spacing_m": 2.0,
            "tile_samples": 65,
            "noise": "fbm",
            "amplitude_m": 10.0,
            "seed": 1
        }),
        &[],
        0,
    );
    ws.call(
        "pcg.graph_set",
        &json!({
            "graph": "forest",
            "nodes": [
                {"id": "pts", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.1}},
                {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "tree", "weight": 1.0}]}}
            ],
            "edges": [{"from": "pts", "to": "sp"}]
        }),
        &[],
        0,
    );
    table.run(
        "pcg.cycle",
        &ws,
        "pcg.graph_set",
        &json!({
            "graph": "cyc",
            "nodes": [
                {"id": "a", "type": "filter_slope", "params": {}},
                {"id": "b", "type": "filter_height", "params": {}}
            ],
            "edges": [
                {"from": "a", "to": "b"},
                {"from": "b", "to": "a"}
            ]
        }),
    );
    table.run(
        "pcg.unknown_node",
        &ws,
        "pcg.graph_set",
        &json!({
            "graph": "unk",
            "nodes": [{"id": "n1", "type": "nope", "params": {}}],
            "edges": []
        }),
    );
    table.run(
        "pcg.type_mismatch",
        &ws,
        "pcg.graph_set",
        &json!({
            "graph": "badty",
            "nodes": [
                {"id": "pts", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.1}},
                {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "tree", "weight": 1.0}]}},
                {"id": "sl", "type": "filter_slope", "params": {}}
            ],
            "edges": [
                {"from": "pts", "to": "sp"},
                {"from": "sp", "to": "sl"}
            ]
        }),
    );
    table.run(
        "pcg.invalid_parameter",
        &ws,
        "pcg.generate",
        &json!({
            "graph": "forest",
            "terrain": "land",
            "threads": 0
        }),
    );
    table.run(
        "pcg.not_found",
        &ws,
        "pcg.query",
        &json!({"graph": "ghost"}),
    );
    table.run(
        "pcg.instance_limit",
        &ws,
        "pcg.generate",
        &json!({
            "graph": "forest",
            "terrain": "land",
            "seed": 1,
            "instance_limit": 10
        }),
    );
}

fn world_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "world.not_partitioned",
        &ws,
        "world.cells",
        &json!({"at": [0.0, 0.0, 0.0], "radius_m": 256.0}),
    );
    table.run(
        "world.out_of_bounds",
        &ws,
        "world.locate",
        &json!({"position": [200_000_000.0, 0.0, 0.0]}),
    );
    table.run(
        "world.invalid_parameter",
        &ws,
        "world.partition",
        &json!({"cell_m": 8.0}),
    );
    ws.call(
        "terrain.create",
        &json!({
            "id": "land",
            "size_m": 256.0,
            "spacing_m": 2.0,
            "tile_samples": 65,
            "noise": "fbm",
            "amplitude_m": 10.0,
            "seed": 1
        }),
        &[],
        0,
    );
    ws.call("world.partition", &json!({"cell_m": 256.0}), &[], 0);
    let flight = ws.path("flight.json");
    ws.write("flight.json", r#"[[0.0, 0.0, 10.0]]"#);
    table.run(
        "world.budget_too_small",
        &ws,
        "world.traverse",
        &json!({
            "path": flight.to_str().unwrap(),
            "budget_mib": 0.1,
            "load_radius_m": 256.0
        }),
    );
    ws.call(
        "scene.create",
        &json!({"id": "new_box", "kind": "cube", "translation": [5.0, 5.0, 0.0]}),
        &[],
        0,
    );
    table.run(
        "world.partition_stale",
        &ws,
        "world.traverse",
        &json!({
            "path": flight.to_str().unwrap(),
            "budget_mib": 64.0,
            "load_radius_m": 256.0
        }),
    );
}

fn bench_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "bench.unknown_suite",
        &ws,
        "bench.run",
        &json!({"suite": "ultra"}),
    );
    let left = ws.path("bench-left.json");
    let right = ws.path("bench-right.json");
    let base = json!({
        "schema_version": 1,
        "version": env!("CARGO_PKG_VERSION"),
        "suite": "quick",
        "samples": 1,
        "warmup": 1,
        "hardware": {
            "os": "linux",
            "arch": "x86_64",
            "cpu_brand_or_model": "CPU A",
            "logical_cpus": 4
        },
        "total_elapsed_ms": 10.0,
        "benchmarks": []
    });
    let mut other = base.clone();
    other["hardware"]["cpu_brand_or_model"] = json!("CPU B");
    std::fs::write(&left, serde_json::to_vec(&base).unwrap()).unwrap();
    std::fs::write(&right, serde_json::to_vec(&other).unwrap()).unwrap();
    table.run(
        "bench.hardware_mismatch",
        &ws,
        "bench.compare",
        &json!({"left": left, "right": right}),
    );
}

fn light_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "light.invalid_value",
        &ws,
        "light.add",
        &json!({"id": "bad", "type": "point", "power": -10.0}),
    );
    table.run(
        "light.not_found",
        &ws,
        "light.set",
        &json!({"id": "missing", "power": 10.0}),
    );
    let mut ops = Vec::new();
    for i in 0..17 {
        ops.push(step(
            "light.add",
            json!({"id": format!("sh_{i}"), "type": "point", "power": 10.0, "cast_shadows": true}),
        ));
    }
    table.run(
        "light.limit_exceeded",
        &ws,
        "batch.run",
        &json!({"operations": ops}),
    );
}

fn bake_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "bake.invalid_value",
        &ws,
        "bake.run",
        &json!({"target": "missing", "type": "normal", "size": 8, "output_texture": "bad"}),
    );
    table.run(
        "bake.target_not_found",
        &ws,
        "bake.run",
        &json!({"target": "missing", "type": "normal", "size": 16, "output_texture": "bad"}),
    );
    // Mesh without UV -> bake.missing_uv
    let no_uv_ops = vec![
        step(
            "mesh.create",
            json!({
                "mesh": "p",
                "positions": [[0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0]],
                "faces": [[0, 1, 2, 3]]
            }),
        ),
        step(
            "scene.create",
            json!({"id": "p", "kind": "mesh", "mesh": "p"}),
        ),
        step(
            "bake.run",
            json!({"target": "p", "type": "normal", "size": 16, "output_texture": "bad"}),
        ),
    ];
    table.run(
        "bake.missing_uv",
        &ws,
        "batch.run",
        &json!({"operations": no_uv_ops}),
    );
    // Overlapping UV triangles -> bake.overlapping_uv
    let ov_ops = vec![
        step(
            "mesh.create",
            json!({
                "mesh": "ov",
                "positions": [
                    [0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0],
                    [0, 0, 1], [1, 0, 1], [1, 1, 1], [0, 1, 1]
                ],
                "faces": [[0, 1, 2, 3], [4, 5, 6, 7]]
            }),
        ),
        step(
            "uv.project",
            json!({"mesh": "ov", "method": "planar", "axis": "z", "layer": "uv"}),
        ),
        step(
            "scene.create",
            json!({"id": "ov", "kind": "mesh", "mesh": "ov"}),
        ),
        step(
            "bake.run",
            json!({"target": "ov", "type": "normal", "size": 16, "output_texture": "bad"}),
        ),
    ];
    table.run(
        "bake.overlapping_uv",
        &ws,
        "batch.run",
        &json!({"operations": ov_ops}),
    );
}

fn lod_failures(table: &mut Table) {
    let ws = Workspace::room();
    let step = |op: &str, input: Value| json!({"operation": op, "input": input});
    let ico = step(
        "mesh.primitive_ico_sphere",
        json!({"mesh": "ico", "radius": 1.0, "level": 3}),
    );
    let build = step("lod.build", json!({"mesh": "ico", "cluster_triangles": 64}));
    let replace = step(
        "mesh.create",
        json!({
            "mesh": "ico",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            "faces": [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]]
        }),
    );
    let empty = step(
        "mesh.create",
        json!({"mesh": "empty", "positions": [], "faces": []}),
    );
    for (code, steps) in [
        (
            "lod.not_found",
            vec![ico.clone(), step("lod.info", json!({"mesh": "ico"}))],
        ),
        (
            "lod.stale",
            vec![
                ico,
                build,
                replace,
                step("lod.info", json!({"mesh": "ico"})),
            ],
        ),
        (
            "lod.unsupported_mesh",
            vec![empty, step("lod.build", json!({"mesh": "empty"}))],
        ),
    ] {
        table.run(code, &ws, "batch.run", &json!({"operations": steps}));
    }
}

fn sequence_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "sequence.create",
        &json!({"id": "main", "fps_num": 24, "fps_den": 1, "frames": 96}),
        &[],
        0,
    );
    ws.call(
        "sequence.create",
        &json!({"id": "child", "fps_num": 24, "fps_den": 1, "frames": 48}),
        &[],
        0,
    );
    ws.call(
        "scene.create",
        &json!({"id": "cam_a", "kind": "camera"}),
        &[],
        0,
    );
    table.run(
        "sequence.already_exists",
        &ws,
        "sequence.create",
        &json!({"id": "main", "fps_num": 24, "fps_den": 1, "frames": 96}),
    );
    table.run(
        "sequence.not_found",
        &ws,
        "sequence.evaluate",
        &json!({"sequence": "missing", "frame": 0}),
    );
    table.run(
        "sequence.invalid_range",
        &ws,
        "sequence.create",
        &json!({"id": "too_fast", "fps_num": 2000, "fps_den": 1, "frames": 10}),
    );
    table.run(
        "sequence.duplicate_cut",
        &ws,
        "sequence.set_cuts",
        &json!({"sequence": "main", "cuts": [{"frame": 0, "camera": "cam_a"}, {"frame": 0, "camera": "cam_a"}]}),
    );
    table.run(
        "sequence.nesting_too_deep",
        &ws,
        "sequence.add_shot",
        &json!({"sequence": "child", "source": "child", "at": 0, "source_start": 0, "frames": 10}),
    );
}

fn audio_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.write("bad.ogg", b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00");
    ws.write("trunc.wav", b"RIFF\x24\x00\x00\x00WAVEfmt ");
    let big = ws.path("big.wav");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(256 * 1024 * 1024 + 1).unwrap();
    drop(f);
    table.run(
        "audio.unsupported_format",
        &ws,
        "audio.import",
        &json!({"id": "bad", "file": "bad.ogg"}),
    );
    table.run(
        "audio.truncated",
        &ws,
        "audio.import",
        &json!({"id": "trunc", "file": "trunc.wav"}),
    );
    table.run(
        "audio.too_large",
        &ws,
        "audio.import",
        &json!({"id": "big", "file": "big.wav"}),
    );
    table.run(
        "audio.unknown_sound",
        &ws,
        "audio.set_event",
        &json!({"on": "door.opened", "sound": "missing"}),
    );
    table.run(
        "audio.bus_cycle",
        &ws,
        "batch.run",
        &json!({"operations": [
            step("audio.set_bus", json!({"id": "a", "parent": "b", "gain_db": 0.0})),
            step("audio.set_bus", json!({"id": "b", "parent": "a", "gain_db": 0.0}))
        ]}),
    );
}

fn sky_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "sky.invalid_parameter",
        &ws,
        "sky.time",
        &json!({
            "latitude_degrees": 91.0,
            "longitude_degrees": 0.0,
            "utc": "2026-06-21T12:00:00Z"
        }),
    );
}

fn water_road_building_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "terrain.create",
        &json!({
            "id": "land",
            "size_m": 128.0,
            "spacing_m": 2.0,
            "tile_samples": 65,
            "noise": "fbm",
            "amplitude_m": 10.0,
            "seed": 7
        }),
        &[],
        0,
    );
    table.run(
        "water.invalid_parameter",
        &ws,
        "water.create",
        &json!({
            "id": "bad_id!",
            "kind": "ocean",
            "level_m": 0.0
        }),
    );
    table.run(
        "water.not_found",
        &ws,
        "water.sample",
        &json!({
            "water": "missing",
            "points": [[0.0, 0.0]]
        }),
    );
    table.run(
        "water.uphill",
        &ws,
        "water.create",
        &json!({
            "id": "up",
            "kind": "river",
            "points": [[0.0, 0.0, 5.0], [50.0, 0.0, 10.0]],
            "width_m": 4.0
        }),
    );
    table.run(
        "water.wave_too_steep",
        &ws,
        "water.create",
        &json!({
            "id": "steep",
            "kind": "ocean",
            "waves": [{"length_m": 10.0, "amplitude_m": 2.0}]
        }),
    );
    table.run(
        "road.invalid_parameter",
        &ws,
        "road.create",
        &json!({
            "id": "r1",
            "terrain": "land",
            "points": [[0.0, 0.0]],
            "width_m": 8.0
        }),
    );
    table.run(
        "road.not_found",
        &ws,
        "road.remove",
        &json!({"id": "missing"}),
    );
    table.run(
        "building.invalid_footprint",
        &ws,
        "building.create",
        &json!({
            "id": "b1",
            "footprint": [[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]],
            "floors": 2,
            "floor_height_m": 3.0
        }),
    );
    table.run(
        "building.invalid_parameter",
        &ws,
        "building.create",
        &json!({
            "id": "b2",
            "footprint": [[0.0, 0.0], [10.0, 0.0], [10.0, 8.0], [0.0, 8.0]],
            "floors": 0,
            "floor_height_m": 3.0
        }),
    );
}

fn render_queue_video_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "sequence.create",
        &json!({"id": "main", "fps_num": 24, "fps_den": 1, "frames": 4}),
        &[],
        0,
    );
    table.run(
        "render_queue.invalid_setting",
        &ws,
        "render_queue.create",
        &json!({"sequence": "main", "output": "bad_job", "width": 0, "height": 16}),
    );
    table.run(
        "render_queue.unsupported_pass_format",
        &ws,
        "render_queue.create",
        &json!({"sequence": "main", "output": "bad_fmt", "width": 16, "height": 16, "passes": ["color", "depth"], "format": "png"}),
    );
    let out_rq = ws.formora(
        &[
            "render-queue",
            "status",
            "--job",
            ws.path("missing_job").to_str().unwrap(),
        ],
        b"",
    );
    let parsed_rq: Value = serde_json::from_slice(&out_rq.stdout).unwrap();
    assert_eq!(parsed_rq["error"]["code"], "render_queue.not_found");
    table.0.insert("render_queue.not_found".into());

    ws.write("trunc.avi", b"RIFF\x10\x00\x00\x00AVI ");
    let out_vid = ws.formora(
        &[
            "video",
            "probe",
            "--file",
            ws.path("trunc.avi").to_str().unwrap(),
        ],
        b"",
    );
    let parsed_vid: Value = serde_json::from_slice(&out_vid.stdout).unwrap();
    assert_eq!(parsed_vid["error"]["code"], "video.corrupt");
    table.0.insert("video.corrupt".into());

    let out_codec = ws.formora(
        &[
            "video",
            "encode",
            "--dir",
            ws.path("frames").to_str().unwrap(),
            "--fps-num",
            "24",
            "--fps-den",
            "1",
            "--codec",
            "h264",
            "--output",
            ws.path("out.avi").to_str().unwrap(),
        ],
        b"",
    );
    let parsed_codec: Value = serde_json::from_slice(&out_codec.stdout).unwrap();
    assert_eq!(parsed_codec["error"]["code"], "video.unsupported_codec");
    table.0.insert("video.unsupported_codec".into());
}

fn composite_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "composite.cycle",
        &ws,
        "composite.set_graph",
        &json!({
            "id": "cyc",
            "nodes": {
                "a": {"type": "exposure"},
                "b": {"type": "exposure"},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "a", "from_socket": "image", "to_node": "b", "to_socket": "image"},
                {"from_node": "b", "from_socket": "image", "to_node": "a", "to_socket": "image"},
                {"from_node": "b", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    table.run(
        "composite.invalid_parameter",
        &ws,
        "composite.set_graph",
        &json!({
            "id": "bad_p",
            "nodes": {
                "s": {"type": "solid_color", "params": {"width": 4, "height": 4}},
                "b": {"type": "gaussian_blur", "params": {"radius": 900.0}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "s", "from_socket": "image", "to_node": "b", "to_socket": "image"},
                {"from_node": "b", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    table.run(
        "composite.missing_input",
        &ws,
        "composite.set_graph",
        &json!({"id": "miss", "nodes": {"out": {"type": "output"}}, "links": []}),
    );
    table.run(
        "composite.not_found",
        &ws,
        "composite.validate",
        &json!({"graph": "missing"}),
    );
    table.run(
        "composite.size_mismatch",
        &ws,
        "composite.set_graph",
        &json!({
            "id": "sz",
            "nodes": {
                "fg": {"type": "solid_color", "params": {"width": 4, "height": 4}},
                "bg": {"type": "solid_color", "params": {"width": 8, "height": 8}},
                "over": {"type": "alpha_over"},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "fg", "from_socket": "image", "to_node": "over", "to_socket": "fg"},
                {"from_node": "bg", "from_socket": "image", "to_node": "over", "to_socket": "bg"},
                {"from_node": "over", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    table.run(
        "composite.type_mismatch",
        &ws,
        "composite.set_graph",
        &json!({
            "id": "tm",
            "nodes": {
                "m": {"type": "box_mask", "params": {"width": 4, "height": 4}},
                "out": {"type": "output"}
            },
            "links": [
                {"from_node": "m", "from_socket": "mask", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
    table.run(
        "composite.unknown_node",
        &ws,
        "composite.set_graph",
        &json!({
            "id": "unk",
            "nodes": {"x": {"type": "no_such_node"}, "out": {"type": "output"}},
            "links": [
                {"from_node": "x", "from_socket": "image", "to_node": "out", "to_socket": "image"}
            ]
        }),
    );
}

fn drawing_failures(table: &mut Table) {
    let ws = Workspace::room();
    ws.call(
        "drawing.create",
        &json!({"id": "sketch", "width": 320, "height": 240}),
        &[],
        0,
    );
    ws.call(
        "drawing.add_strokes",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 0,
            "strokes": [
                {"points": [[10, 10], [50, 10]], "width": 2.0, "color": [0, 0, 0, 1]},
                {"points": [[10, 20], [50, 20]], "width": 2.0, "color": [0, 0, 0, 1]}
            ]
        }),
        &[],
        0,
    );
    ws.call(
        "drawing.add_strokes",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 12,
            "strokes": [
                {"points": [[10, 100], [50, 100]], "width": 2.0, "color": [0, 0, 0, 1]},
                {"points": [[10, 110], [50, 110]], "width": 2.0, "color": [0, 0, 0, 1]},
                {"points": [[10, 120], [50, 120]], "width": 2.0, "color": [0, 0, 0, 1]}
            ]
        }),
        &[],
        0,
    );
    table.run(
        "drawing.already_exists",
        &ws,
        "drawing.create",
        &json!({"id": "sketch", "width": 320, "height": 240}),
    );
    table.run(
        "drawing.not_found",
        &ws,
        "drawing.query",
        &json!({"drawing": "missing", "frame": 0}),
    );
    table.run(
        "drawing.layer_not_found",
        &ws,
        "drawing.interpolate",
        &json!({"drawing": "sketch", "layer": "missing", "from": 0, "to": 12}),
    );
    table.run(
        "drawing.stroke_not_found",
        &ws,
        "drawing.edit_strokes",
        &json!({"drawing": "sketch", "strokes": ["missing"], "action": "delete"}),
    );
    table.run(
        "drawing.stroke_mismatch",
        &ws,
        "drawing.interpolate",
        &json!({"drawing": "sketch", "layer": "ink", "from": 0, "to": 12}),
    );
    table.run(
        "drawing.invalid_point",
        &ws,
        "drawing.add_strokes",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 1,
            "strokes": [{"points": [[10, 10, 1.5], [20, 20, 1.0]], "width": 2.0, "color": [0, 0, 0, 1]}]
        }),
    );
    let too_many_pts: Vec<[f64; 2]> = (0..100_001).map(|i| [i as f64 * 0.01, 0.0]).collect();
    table.run(
        "drawing.limit_exceeded",
        &ws,
        "drawing.add_strokes",
        &json!({
            "drawing": "sketch",
            "layer": "ink",
            "frame": 1,
            "strokes": [{"points": too_many_pts, "width": 2.0, "color": [0, 0, 0, 1]}]
        }),
    );
}

fn tracking_mask_failures(table: &mut Table) {
    let ws = Workspace::room();
    let sample_avi = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/video/sample.avi")
        .to_string_lossy()
        .into_owned();
    table.run(
        "mask.invalid_parameter",
        &ws,
        "mask.set",
        &json!({
            "id": "bad_m",
            "width": 64,
            "height": 64,
            "feather": 900.0,
            "splines": []
        }),
    );
    table.run(
        "mask.not_found",
        &ws,
        "mask.render",
        &json!({"mask": "missing", "start": 0, "end": 0, "output": ws.path("m_out")}),
    );
    table.run(
        "tracking.clip_not_found",
        &ws,
        "tracking.detect",
        &json!({"clip": "missing", "frame": 0}),
    );
    table.run(
        "tracking.invalid_parameter",
        &ws,
        "tracking.clip_add",
        &json!({"id": "bad", "file": ws.path("no_such.avi")}),
    );

    // Import valid fixture clip to test clip_exists, not_enough_tracks, degenerate_motion, not_solved.
    ws.call(
        "tracking.clip_add",
        &json!({"id": "plate", "file": sample_avi}),
        &[],
        0,
    );
    table.run(
        "tracking.clip_exists",
        &ws,
        "tracking.clip_add",
        &json!({"id": "plate", "file": sample_avi}),
    );
    ws.call(
        "sequence.create",
        &json!({"id": "seq", "fps_num": 24, "fps_den": 1, "frames": 10}),
        &[],
        0,
    );
    table.run(
        "tracking.not_solved",
        &ws,
        "tracking.apply",
        &json!({"clip": "plate", "sequence": "seq", "camera": "cam"}),
    );
    table.run(
        "tracking.not_enough_tracks",
        &ws,
        "tracking.solve",
        &json!({"clip": "plate", "focal_length_mm": 35.0, "sensor_width_mm": 36.0}),
    );

    let mut stationary = serde_json::Map::new();
    for i in 0..10 {
        stationary.insert(
            format!("t{}", i + 1),
            json!({"observations": {"0": [10.0 + i as f64 * 5.0, 20.0], "1": [10.0 + i as f64 * 5.0, 20.0]}}),
        );
    }
    ws.call(
        "tracking.set_tracks",
        &json!({"clip": "plate", "tracks": stationary}),
        &[],
        0,
    );
    table.run(
        "tracking.degenerate_motion",
        &ws,
        "tracking.solve",
        &json!({"clip": "plate", "focal_length_mm": 35.0, "sensor_width_mm": 36.0}),
    );
}

fn video_editing_failures(table: &mut Table) {
    let ws = Workspace::room();
    let bad = ws.path("bad.txt");
    std::fs::write(&bad, "nope").unwrap();
    table.run(
        "media.unsupported_format",
        &ws,
        "media.import",
        &json!({"file": bad, "id": "bad"}),
    );
    let frames_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/video/frames");
    ws.call(
        "media.import",
        &json!({"file": frames_dir, "id": "shot"}),
        &[],
        0,
    );
    table.run(
        "media.exists",
        &ws,
        "media.import",
        &json!({"file": frames_dir, "id": "shot"}),
    );
    ws.call(
        "edit.create",
        &json!({"id": "cut", "fps_num": 24, "fps_den": 1, "width": 16, "height": 16}),
        &[],
        0,
    );
    table.run(
        "edit.exists",
        &ws,
        "edit.create",
        &json!({"id": "cut", "fps_num": 24, "fps_den": 1, "width": 16, "height": 16}),
    );
    table.run(
        "edit.invalid_parameter",
        &ws,
        "edit.create",
        &json!({"id": "bad_edit", "width": 0}),
    );
    table.run(
        "edit.not_found",
        &ws,
        "edit.add_clip",
        &json!({"edit": "ghost", "track": "v1", "media": "shot", "at": 0, "frames": 1}),
    );
    table.run(
        "media.not_found",
        &ws,
        "edit.add_clip",
        &json!({"edit": "cut", "track": "v1", "media": "ghost", "at": 0, "frames": 1}),
    );
    table.run(
        "edit.source_out_of_range",
        &ws,
        "edit.add_clip",
        &json!({"edit": "cut", "track": "v1", "media": "shot", "at": 0, "frames": 2}),
    );
    ws.call(
        "edit.add_clip",
        &json!({"edit": "cut", "id": "c1", "track": "v1", "media": "shot", "at": 0, "frames": 1}),
        &[],
        0,
    );
    table.run(
        "edit.overlap",
        &ws,
        "edit.add_clip",
        &json!({"edit": "cut", "id": "c2", "track": "v1", "media": "shot", "at": 0, "frames": 1}),
    );
    table.run(
        "edit.clip_not_found",
        &ws,
        "edit.update_clip",
        &json!({"edit": "cut", "clip": "ghost", "gain_db": -3.0}),
    );
}

fn plugin_failures(table: &mut Table) {
    let ws = Workspace::room();
    let base_manifest = json!({
        "id": "demo",
        "version": "0.1.0",
        "abi": 1,
        "operations": [{
            "verb": "act",
            "summary": "Demo plugin operation",
            "effect": "edit",
            "input_schema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            },
            "output_schema": { "type": "object" },
            "examples": [{}]
        }]
    });
    let write_manifest = |name: &str, v: &Value| {
        let p = ws.path(name);
        std::fs::write(&p, serde_json::to_vec(v).unwrap()).unwrap();
        p.to_str().unwrap().to_owned()
    };
    let write_wasm = |name: &str, src: &str| {
        let bytes = wat::parse_str(src).unwrap();
        let p = ws.path(name);
        std::fs::write(&p, bytes).unwrap();
        p.to_str().unwrap().to_owned()
    };

    // plugin.invalid_manifest (domain collision)
    let mut colliding = base_manifest.clone();
    colliding["id"] = json!("scene");
    let colliding_path = write_manifest("collide.json", &colliding);
    let ok_wasm = write_wasm(
        "ok.wasm",
        r#"(module
          (memory (export "memory") 1 4)
          (func (export "alloc") (param i32) (result i32) (i32.const 1024))
          (func (export "run") (param i32 i32) (result i64) (unreachable))
        )"#,
    );
    table.run(
        "plugin.invalid_manifest",
        &ws,
        "plugin.install",
        &json!({"file": ok_wasm, "manifest": colliding_path}),
    );

    // plugin.invalid_module
    let bad_wasm = ws.path("bad.wasm");
    std::fs::write(&bad_wasm, b"not-wasm").unwrap();
    let ok_manifest = write_manifest("ok.json", &base_manifest);
    table.run(
        "plugin.invalid_module",
        &ws,
        "plugin.install",
        &json!({"file": bad_wasm.to_str().unwrap(), "manifest": ok_manifest}),
    );

    // plugin.forbidden_import
    let imp_wasm = write_wasm(
        "imp.wasm",
        r#"(module
          (import "wasi_snapshot_preview1" "path_open" (func (param i32) (result i32)))
          (memory (export "memory") 1 4)
          (func (export "alloc") (param i32) (result i32) (i32.const 1024))
          (func (export "run") (param i32 i32) (result i64) (i64.const 0))
        )"#,
    );
    table.run(
        "plugin.forbidden_import",
        &ws,
        "plugin.install",
        &json!({"file": imp_wasm, "manifest": ok_manifest}),
    );

    // plugin.too_large (manifest > 256 KiB)
    let big_manifest = ws.path("big.json");
    std::fs::write(&big_manifest, vec![b' '; 256 * 1024 + 1]).unwrap();
    table.run(
        "plugin.too_large",
        &ws,
        "plugin.install",
        &json!({"file": ok_wasm, "manifest": big_manifest.to_str().unwrap()}),
    );

    // plugin.memory_limit (static > 4096 pages)
    let mem_wasm = write_wasm(
        "mem.wasm",
        r#"(module
          (memory (export "memory") 5000)
          (func (export "alloc") (param i32) (result i32) (i32.const 1024))
          (func (export "run") (param i32 i32) (result i64) (i64.const 0))
        )"#,
    );
    table.run(
        "plugin.memory_limit",
        &ws,
        "plugin.install",
        &json!({"file": mem_wasm, "manifest": ok_manifest}),
    );

    // plugin.not_found
    table.run(
        "plugin.not_found",
        &ws,
        "plugin.remove",
        &json!({"id": "ghost"}),
    );

    // Install ok_wasm as `demo` to cover already_exists, trap, fuel_exhausted, output_limit, corrupt
    ws.run(
        "plugin.install",
        PROJECT,
        &json!({"file": ok_wasm, "manifest": ok_manifest}),
    );
    table.run(
        "plugin.already_exists",
        &ws,
        "plugin.install",
        &json!({"file": ok_wasm, "manifest": ok_manifest}),
    );
    let run_plugin_err = |table: &mut Table, code: &str, workspace: &Workspace, name: &str| {
        let error = workspace.error(
            &["ops", "run", name, "--project", PROJECT, "--input", "-"],
            b"{}",
        );
        assert_eq!(error["code"], code, "{name}: {error}");
        table.0.insert(code.into());
    };

    run_plugin_err(table, "plugin.trap", &ws, "demo.act");

    // plugin.output_limit
    let huge_len = (16u64 * 1024 * 1024 + 1) << 32;
    let out_wasm = write_wasm(
        "out.wasm",
        &format!(
            r#"(module
              (memory (export "memory") 1 4)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "run") (param i32 i32) (result i64) (i64.const {huge_len}))
            )"#
        ),
    );
    let mut out_manifest = base_manifest.clone();
    out_manifest["id"] = json!("outlim");
    let out_manifest_path = write_manifest("out.json", &out_manifest);
    ws.run(
        "plugin.install",
        PROJECT,
        &json!({"file": out_wasm, "manifest": out_manifest_path}),
    );
    run_plugin_err(table, "plugin.output_limit", &ws, "outlim.act");

    // plugin.fuel_exhausted
    let spin_wasm = write_wasm(
        "spin.wasm",
        r#"(module
          (memory (export "memory") 1 4)
          (func (export "alloc") (param i32) (result i32) (i32.const 1024))
          (func (export "run") (param i32 i32) (result i64)
            (loop $l (br $l))
            (i64.const 0)
          )
        )"#,
    );
    let mut spin_manifest = base_manifest.clone();
    spin_manifest["id"] = json!("spin");
    let spin_manifest_path = write_manifest("spin.json", &spin_manifest);
    ws.run(
        "plugin.install",
        PROJECT,
        &json!({"file": spin_wasm, "manifest": spin_manifest_path}),
    );
    run_plugin_err(table, "plugin.fuel_exhausted", &ws, "spin.act");

    // plugin.corrupt
    let corrupt_ws = Workspace::room();
    let installed = corrupt_ws.run(
        "plugin.install",
        PROJECT,
        &json!({"file": ok_wasm, "manifest": ok_manifest}),
    );
    let sha = installed["result"]["sha256"].as_str().unwrap();
    let asset = corrupt_ws.path(PROJECT).join("assets").join(sha);
    let mut bytes = std::fs::read(&asset).unwrap();
    bytes[0] ^= 0xFF;
    std::fs::write(&asset, bytes).unwrap();
    run_plugin_err(table, "plugin.corrupt", &corrupt_ws, "demo.act");
}

fn view_and_annotation_failures(table: &mut Table) {
    let ws = Workspace::room();
    table.run(
        "annotation.too_long",
        &ws,
        "annotation.add",
        &json!({"text": "x".repeat(2001)}),
    );
    let before = ws.hashes();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["view", "open", "--project"])
        .arg(ws.path(PROJECT))
        .env("FORMORA_NO_DISPLAY", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let j: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(j["error"]["code"], "view.no_display");
    assert_eq!(ws.hashes(), before, "view.no_display must change no file");
    table.0.insert("view.no_display".into());
}

#[test]
fn every_error_code_has_a_failure_that_changes_no_file() {
    let mut table = Table::default();
    scene_failures(&mut table);
    merge_failures(&mut table);
    cook_package_failures(&mut table);
    mesh_cleanup_failures(&mut table);
    anim_failures(&mut table);
    sequence_failures(&mut table);
    drawing_failures(&mut table);
    shapekey_failures(&mut table);
    rig_failures(&mut table);
    retarget_failures(&mut table);
    character_ragdoll_failures(&mut table);
    constraint_failures(&mut table);
    terrain_failures(&mut table);
    pcg_failures(&mut table);
    world_failures(&mut table);
    generative_failures(&mut table);
    modifier_failures(&mut table);
    procedural_failures(&mut table);
    asset_failures(&mut table);
    sculpt_failures(&mut table);
    lod_failures(&mut table);
    sky_failures(&mut table);
    water_road_building_failures(&mut table);
    project_failures(&mut table);
    usd_failures(&mut table);
    render_failures(&mut table);
    material_failures(&mut table);
    light_failures(&mut table);
    bake_failures(&mut table);
    model_failures(&mut table);
    physics_failures(&mut table);
    particle_failures(&mut table);
    fracture_failures(&mut table);
    fluid_failures(&mut table);
    cloth_failures(&mut table);
    softbody_failures(&mut table);
    sim_cache_failures(&mut table);
    fluid_failures(&mut table);
    plugin_failures(&mut table);
    game_failures(&mut table);
    audio_failures(&mut table);
    render_queue_video_failures(&mut table);
    composite_failures(&mut table);
    tracking_mask_failures(&mut table);
    video_editing_failures(&mut table);
    io_failures(&mut table);
    call_failures(&mut table);
    bench_failures(&mut table);
    view_and_annotation_failures(&mut table);
    let mut covered = table.0;
    covered.extend(WARNINGS.iter().chain(&NOT_RUN).map(ToString::to_string));
    let all: BTreeSet<_> = Code::ALL.iter().map(ToString::to_string).collect();
    assert_eq!(covered, all);
}

// ---- command lines at the edges ----

#[test]
fn a_command_that_does_not_exist_answers_like_an_operation() {
    let workspace = Workspace::new();
    for arguments in [
        &[][..],
        &["render", "--project", "a"],
        &["usd", "--project", "a"],
    ] {
        workspace.usage(arguments);
    }
    // A command that is not an operation keeps its output.
    let output = workspace.formora(&["baseline", "nothing"], b"");
    assert_eq!(output.status.code(), Some(64));
    assert_eq!(output.stdout, b"");
    // An alias is listed in the usage text.
    let output = workspace.formora(&["--help"], b"");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("formora batch [options]"), "{text}");
}

#[test]
fn a_batch_needs_a_valid_project_also_for_a_diagnosis() {
    let workspace = Workspace::room();
    let mut broken = json!(workspace.scene(PROJECT));
    broken["active_camera"] = json!("ghost");
    workspace.store(PROJECT, &broken);
    let steps = json!([step("scene.diagnose", json!({}))]);
    workspace.batch_error(steps, "scene.invalid", "");
}
