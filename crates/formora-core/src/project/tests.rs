//! What only this crate can test: a save that stops in the middle, and small limits of the
//! history. The other tests of a project are in `tests/project.rs` of the binary's crate.
use super::faults::{Step, crash_at, fail_at, trace};
use super::history::MAX_STEP_BYTES;
use super::{HistoryLimits, call_with};
use crate::call::{Completed, Options};
use crate::mesh::MeshAsset;
use crate::operation::{EditContext, Operation, Registry, Result};
use crate::scene::Command;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A temporary folder that contains the project.
struct Temporary(PathBuf);

impl Temporary {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-project-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn project(&self) -> PathBuf {
        self.0.join("a.formora")
    }

    fn copy(&self) -> Self {
        fn copy(from: &Path, to: &Path) {
            for entry in fs::read_dir(from).unwrap() {
                let from = entry.unwrap().path();
                let to = to.join(from.file_name().unwrap());
                if from.is_dir() {
                    fs::create_dir(&to).unwrap();
                    copy(&from, &to);
                } else {
                    fs::copy(&from, to).unwrap();
                }
            }
        }
        let new = Self::new();
        copy(&self.0, &new.0);
        new
    }

    fn call(&self, name: &str, input: &Value) -> Result<Completed> {
        self.limited(name, input, HistoryLimits::default())
    }

    fn limited(&self, name: &str, input: &Value, limits: HistoryLimits) -> Result<Completed> {
        let path = self.project();
        let options = Options::default();
        call_with(
            &registry(),
            name,
            input.clone(),
            Some(&path),
            options,
            limits,
        )
    }

    #[track_caller]
    fn ok(&self, name: &str, input: Value) -> Value {
        match self.call(name, &input) {
            Ok(completed) => completed.result,
            Err(error) => panic!("{name}: {error}"),
        }
    }

    /// Everything of the project that a caller can see.
    #[track_caller]
    fn view(&self) -> View {
        let document = fs::read(self.project().join("project.json")).unwrap();
        let value: Value = serde_json::from_slice(&document).unwrap();
        let meshes = value["mesh_assets"].as_object().into_iter().flatten();
        let assets = meshes.map(|(_, mesh)| {
            let name = mesh["asset"].as_str().unwrap().to_owned();
            let bytes = fs::read(self.project().join("assets").join(&name)).unwrap();
            (name, bytes)
        });
        View {
            assets: assets.collect(),
            history: self.ok("history.list", json!({"limit": 1000})),
            document,
        }
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(PartialEq)]
struct View {
    document: Vec<u8>,
    history: Value,
    assets: BTreeMap<String, Vec<u8>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Triangle {
    /// The mesh asset.
    mesh: String,
    /// The length of two sides in metres.
    size: f64,
}

fn put_triangle(cx: &mut EditContext, input: Triangle) -> Result<()> {
    let asset: MeshAsset = serde_json::from_value(json!({
        "vertices": {"a": [0, 0, 0], "b": [input.size, 0, 0], "c": [0, input.size, 0]},
        "triangles": {"t": {
            "vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": null, "material_slot": null
        }},
        "material_slots": []
    }))
    .unwrap();
    let id = input.mesh;
    Command::SetMeshAsset { id, asset }.apply(cx.scene_mut())
}

/// The operations of this crate, and one that stores a mesh.
fn registry() -> Registry {
    let mut registry = Registry::new();
    crate::operations::register(&mut registry).unwrap();
    let example = json!({"mesh": "m", "size": 1});
    let put = Operation::edit("mesh.put", "Store a triangle", put_triangle).example(example);
    registry.add(put).unwrap();
    registry
}

fn triangle(mesh: &str, size: f64) -> Value {
    json!({"mesh": mesh, "size": size})
}

fn note(text: &str) -> Value {
    json!({"text": text})
}

/// A project at revision 5 with three steps to undo and one to do again.
fn prepared() -> Temporary {
    let folder = Temporary::new();
    folder.ok("project.init", json!({}));
    folder.ok("mesh.put", triangle("a", 1.0));
    folder.ok("annotation.add", note("first"));
    folder.ok("annotation.add", note("second"));
    folder.ok("mesh.put", triangle("b", 2.0));
    folder.ok("history.undo", json!({}));
    folder
}

/// One call of each kind that saves.
fn saves() -> Vec<(&'static str, Value)> {
    vec![
        // A new asset, and the end of what could be done again.
        ("mesh.put", triangle("c", 3.0)),
        ("annotation.add", note("third")),
        (
            "batch.run",
            json!({"operations": [
                {"operation": "mesh.put", "input": triangle("d", 4.0)},
                {"operation": "mesh.put", "input": triangle("a", 5.0)}
            ]}),
        ),
        ("history.undo", json!({"steps": 2})),
        ("history.redo", json!({})),
    ]
}

#[test]
fn a_crash_at_any_step_of_a_save_leaves_the_old_or_the_new_project() {
    let base = prepared();
    let old = base.view();
    for (name, input) in saves() {
        let control = base.copy();
        control.ok(name, input.clone());
        let new = control.view();
        assert!(new != old, "{name}");
        let (mut left_old, mut left_new) = (false, false);
        for number in 0.. {
            let folder = base.copy();
            let (result, crashed) = crash_at(number, || folder.call(name, &input));
            if !crashed {
                assert!(result.is_ok(), "{name}");
                assert!(folder.view() == new, "{name}");
                assert!(number >= 6, "{name} reports only {number} steps");
                break;
            }
            let found = folder.view();
            if found == old {
                left_old = true;
                assert!(!left_new, "{name}: the change is one moment, at {number}");
                assert!(
                    result.is_err(),
                    "{name}: not saved at {number}, and no error"
                );
                // What the crash left does not disturb the next call.
                folder.ok(name, input.clone());
                assert!(folder.view() == new, "{name} again after {number}");
            } else {
                left_new = true;
                assert!(found == new, "{name}: a mixture after a crash at {number}");
            }
            folder.ok("history.undo", json!({}));
        }
        assert!(left_old && left_new, "{name}: {left_old} {left_new}");
    }
}

#[test]
fn a_disk_that_fails_once_gives_an_error_only_if_nothing_changed() {
    let base = prepared();
    let old = base.view();
    for (name, input) in saves() {
        let control = base.copy();
        control.ok(name, input.clone());
        let new = control.view();
        for number in 0.. {
            let folder = base.copy();
            let (result, failed) = fail_at(number, || folder.call(name, &input));
            if !failed {
                assert!(number >= 6, "{name} reports only {number} steps");
                break;
            }
            match result {
                Ok(_) => assert!(folder.view() == new, "{name} at {number}"),
                Err(error) => {
                    assert_eq!(error.code.as_str(), "project.io", "{error}");
                    assert!(folder.view() == old, "{name} at {number}");
                }
            }
        }
    }
}

#[test]
fn a_crash_leaves_no_new_project_or_a_complete_one() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let file = root.join("tests/fixtures/v1/demo-room.scene.json");
    for (name, input) in [
        ("project.init", json!({})),
        ("project.migrate", json!({"file": file})),
    ] {
        let control = Temporary::new();
        control.ok(name, input.clone());
        let complete = control.view();
        for number in 0.. {
            let folder = Temporary::new();
            let (result, crashed) = crash_at(number, || folder.call(name, &input));
            if !crashed {
                assert!(result.is_ok(), "{name}");
                assert!(number >= 6, "{name} reports only {number} steps");
                break;
            }
            if folder.project().exists() {
                let error = folder.call(name, &input).unwrap_err();
                assert_eq!(error.code.as_str(), "project.exists", "{name} at {number}");
            } else {
                assert!(
                    result.is_err(),
                    "{name}: not saved at {number}, and no error"
                );
                folder.ok(name, input.clone());
            }
            assert!(folder.view() == complete, "{name} at {number}");
        }
    }
}

/// A test cannot take the power away, so this one checks what makes a save survive that:
/// everything is on the disk before the document names it.
#[test]
fn everything_is_synced_before_the_document_is_replaced() {
    let base = prepared();
    for (name, input) in saves() {
        let folder = base.copy();
        let (result, steps) = trace(|| folder.call(name, &input));
        assert!(result.is_ok(), "{name}: {result:?}");
        // The project can have been opened by its resolved path.
        let ends = |path: &Path, name: &str| path.ends_with(Path::new("a.formora").join(name));
        let replaced: Vec<_> = (0..steps.len())
            .filter(|i| steps[*i].0 == Step::Rename && ends(&steps[*i].1, "project.json"))
            .collect();
        let [replaced] = replaced[..] else {
            panic!("{name} replaces the document {} times", replaced.len());
        };
        let (before, after) = steps.split_at(replaced);
        for (i, (step, path)) in before.iter().enumerate() {
            let later = &before[i + 1..];
            match step {
                Step::Write => assert!(
                    later.contains(&(Step::SyncFile, path.clone())),
                    "{name}: {path:?} is not synced"
                ),
                Step::Rename | Step::CreateFolder => {
                    let parent = path.parent().unwrap().to_path_buf();
                    assert!(
                        later.contains(&(Step::SyncFolder, parent)),
                        "{name}: the folder of {path:?} is not synced"
                    );
                }
                // Until then the old document needs what it names.
                Step::Remove => assert!(
                    path.extension().is_some_and(|extension| extension == "tmp"),
                    "{name}: {path:?} is removed too early"
                ),
                Step::SyncFile | Step::SyncFolder => {}
            }
        }
        let synced = |(step, path): &(Step, PathBuf)| {
            *step == Step::SyncFolder && path.ends_with("a.formora")
        };
        assert!(
            after.iter().any(synced),
            "{name}: the new name is not synced"
        );
    }
}

#[test]
fn a_read_and_a_dry_run_write_nothing() {
    let folder = prepared();
    let path = folder.project();
    let dry = Options {
        dry_run: true,
        ..Options::default()
    };
    for (name, input, options) in [
        ("project.info", json!({}), Options::default()),
        ("history.list", json!({}), Options::default()),
        ("mesh.put", triangle("c", 3.0), dry),
        ("history.undo", json!({}), dry),
    ] {
        let limits = HistoryLimits::default();
        let call = || call_with(&registry(), name, input, Some(&path), options, limits);
        let (result, steps) = trace(call);
        assert!(result.is_ok(), "{name}: {result:?}");
        assert_eq!(steps, [], "{name}");
    }
}

// ---- damage ----

/// The size of the files stays the same, so only reading them shows the damage.
#[test]
fn a_damaged_step_ends_the_history_there_in_both_directions() {
    let folder = Temporary::new();
    folder.ok("project.init", json!({}));
    for text in ["1", "2", "3", "4"] {
        folder.ok("annotation.add", note(text));
    }
    folder.ok("history.undo", json!({"steps": 2}));
    let mut damaged = 0;
    for entry in fs::read_dir(folder.project().join("history")).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        for step in ["{\"revision\":1,", "{\"revision\":4,"] {
            if text.starts_with(step) {
                fs::write(&path, text.replace("annotation.add", "annotation.odd")).unwrap();
                damaged += 1;
            }
        }
    }
    assert_eq!(damaged, 2);
    let list = folder.ok("history.list", json!({}));
    let steps = list["steps"].as_array().unwrap().iter();
    let steps: Vec<_> = steps
        .map(|step| (step["revision"].as_u64().unwrap(), &step["undone"]))
        .collect();
    assert_eq!(steps, [(3, &json!(true)), (2, &json!(false))]);
    assert_eq!(
        (&list["undo_steps"], &list["redo_steps"]),
        (&json!(1), &json!(1))
    );
    let before = folder.view().document;
    for name in ["history.undo", "history.redo"] {
        let error = folder.call(name, &json!({"steps": 2})).unwrap_err();
        assert_eq!(error.code.as_str(), "history.empty", "{name}");
    }
    assert!(folder.view().document == before);
    folder.ok("history.redo", json!({}));
    folder.ok("history.undo", json!({"steps": 2}));
}

/// Three notes, and the index of the history says that the second step has this many bytes.
fn with_a_step_of(bytes: u64) -> Temporary {
    let folder = Temporary::new();
    folder.ok("project.init", json!({}));
    for text in ["1", "2", "3"] {
        folder.ok("annotation.add", note(text));
    }
    let history = folder.project().join("history");
    let files = fs::read_dir(&history).unwrap();
    let index = files
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("index-")
        })
        .unwrap();
    let mut value: Value = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
    value["undo"][1]["bytes"] = json!(bytes);
    fs::write(&index, value.to_string()).unwrap();
    // The file agrees, so only the limit can end the history there.
    if bytes <= MAX_STEP_BYTES + 1 {
        let name = format!("step-{}.json", value["undo"][1]["step"].as_str().unwrap());
        let file = fs::File::options().write(true).open(history.join(name));
        file.unwrap().set_len(bytes).unwrap();
    }
    folder
}

/// The index is untrusted, so its sizes must not reach an allocation or a sum.
#[test]
fn a_step_above_the_limit_ends_the_history_there() {
    for bytes in [MAX_STEP_BYTES + 1, u64::MAX] {
        let folder = with_a_step_of(bytes);
        let info = folder.ok("project.info", json!({}));
        assert_eq!(info["undo_steps"], 1, "{bytes}");
        let list = folder.ok("history.list", json!({}));
        assert_eq!(list["undo_steps"], 1, "{bytes}");
        let error = folder.call("history.undo", &json!({"steps": 2}));
        assert_eq!(error.unwrap_err().code.as_str(), "history.empty", "{bytes}");
        // An edit adds its step to those that are left.
        folder.ok("annotation.add", note("4"));
        folder.ok("history.undo", json!({"steps": 2}));
        let info = folder.ok("project.info", json!({}));
        assert_eq!(
            (&info["undo_steps"], &info["redo_steps"]),
            (&json!(0), &json!(2)),
            "{bytes}"
        );
    }
}

// ---- the limits of the history ----

#[test]
fn the_history_keeps_1000_steps_and_256_mib() {
    let limits = HistoryLimits::default();
    assert_eq!((limits.steps, limits.bytes), (1000, 268_435_456));
    // Every step that is kept can be read again.
    assert_eq!(MAX_STEP_BYTES, limits.bytes);
}

#[test]
fn the_oldest_step_goes_when_there_are_too_many() {
    let limits = HistoryLimits {
        steps: 3,
        ..HistoryLimits::default()
    };
    let folder = Temporary::new();
    folder.ok("project.init", json!({}));
    for number in 1..=5 {
        let input = note(&format!("note {number}"));
        folder.limited("annotation.add", &input, limits).unwrap();
        let info = folder.ok("project.info", json!({}));
        assert_eq!(info["undo_steps"], number.min(3));
    }
    let list = folder.ok("history.list", json!({}));
    let revisions: Vec<_> = list["steps"].as_array().unwrap().iter().collect();
    let revisions: Vec<_> = revisions.iter().map(|step| &step["revision"]).collect();
    assert_eq!(json!(revisions), json!([5, 4, 3]));
    let error = folder
        .limited("history.undo", &json!({"steps": 4}), limits)
        .unwrap_err();
    assert_eq!(error.code.as_str(), "history.empty");
    folder
        .limited("history.undo", &json!({"steps": 3}), limits)
        .unwrap();
    let document = folder.view().document;
    let document: Value = serde_json::from_slice(&document).unwrap();
    let notes = document["annotations"].as_array().unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[1]["text"], "note 2");
    // Steps that were undone count too, and none of them goes.
    let info = folder.ok("project.info", json!({}));
    assert_eq!(
        (&info["undo_steps"], &info["redo_steps"]),
        (&json!(0), &json!(3))
    );
}

#[test]
fn the_files_of_the_history_stay_below_the_limit() {
    let limits = HistoryLimits {
        bytes: 8_000,
        ..HistoryLimits::default()
    };
    let folder = Temporary::new();
    folder.ok("project.init", json!({}));
    let steps = |folder: &Temporary| {
        let info = folder.ok("project.info", json!({}));
        assert!(
            info["history_bytes"].as_u64().unwrap() <= limits.bytes,
            "{info}"
        );
        info["undo_steps"].as_u64().unwrap()
    };
    for _ in 0..8 {
        let input = note(&"x".repeat(1800));
        folder.limited("annotation.add", &input, limits).unwrap();
        assert!(steps(&folder) >= 1);
    }
    // Three notes of 1800 bytes fit with everything around them, and four do not.
    assert_eq!(steps(&folder), 3);
    folder.limited("history.undo", &json!({}), limits).unwrap();
    // A step over the limit is saved, and it cannot be undone. Neither can those before it.
    let big_batch = json!({
        "operations": (0..5).map(|_| json!({
            "operation": "annotation.add",
            "input": note(&"x".repeat(1800))
        })).collect::<Vec<_>>()
    });
    folder.limited("batch.run", &big_batch, limits).unwrap();
    assert_eq!(steps(&folder), 0);
    let error = folder
        .limited("history.undo", &json!({}), limits)
        .unwrap_err();
    assert_eq!(error.code.as_str(), "history.empty");
    folder
        .limited("annotation.add", &note("small"), limits)
        .unwrap();
    assert_eq!(steps(&folder), 1);
}

#[test]
fn revision_document_covers_undo_redo_branch_and_errors() {
    let dir = Temporary::new();
    dir.ok("project.init", json!({}));
    dir.ok("annotation.add", note("one")); // rev 1
    dir.ok("annotation.add", note("two")); // rev 2
    dir.ok("history.undo", json!({})); // rev 3 (state=rev 1, redo=[rev 2])
    let opened = super::Folder::open(&dir.project(), false).unwrap();
    // Walk undo to rev 0, walk redo to rev 2, check current base rev 1, missing rev 99.
    assert_eq!(
        opened.revision_document(0, "/from").unwrap()["annotations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        opened.revision_document(1, "/from").unwrap()["annotations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        opened.revision_document(2, "/to").unwrap()["annotations"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        opened.revision_document(3, "/to").unwrap()["annotations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        opened.revision_document(99, "/to").unwrap_err().code,
        crate::error::Code::HistoryUnavailable
    );

    // Non-empty redo with empty undo (single edit undone).
    let single = Temporary::new();
    single.ok("project.init", json!({}));
    single.ok("annotation.add", note("only")); // rev 1
    single.ok("history.undo", json!({})); // rev 2 (undo=[], redo=[rev 1])
    let opened_single = super::Folder::open(&single.project(), false).unwrap();
    assert_eq!(
        opened_single.revision_document(0, "/from").unwrap()["annotations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        opened_single.revision_document(1, "/to").unwrap()["annotations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Folder::open on absent directory and non-regular project.json.
    assert_eq!(
        super::Folder::open(&dir.0.join("missing"), false)
            .unwrap_err()
            .code,
        crate::error::Code::ProjectNotFound
    );
    let bad = dir.0.join("bad.formora");
    fs::create_dir_all(bad.join("project.json")).unwrap();
    assert_eq!(
        super::Folder::open(&bad, false).unwrap_err().code,
        crate::error::Code::ProjectIo
    );
    let err = opened.unreadable(&std::io::Error::new(std::io::ErrorKind::Other, "disk"));
    assert_eq!(err.code, crate::error::Code::ProjectIo);
}

#[test]
fn read_retries_when_project_is_replaced_and_errors_after_max_reads() {
    let folder = Temporary::new();
    folder.ok("project.init", json!({}));
    let path = folder.project();

    // Succeeds on the 2nd attempt after a simulated concurrent replace.
    let calls = std::cell::Cell::new(0usize);
    let (rev, value) = super::read_with(
        &path,
        |scene| {
            let n = calls.get() + 1;
            calls.set(n);
            Ok(scene.revision + n as u64)
        },
        |_f| calls.get() == 1,
    )
    .unwrap();
    assert_eq!(rev, 0);
    assert_eq!(calls.get(), 2);
    assert_eq!(value, 2);

    // Exhausts MAX_READS and returns ProjectLocked.
    let mut attempts = 0usize;
    let err = super::read_with(
        &path,
        |_| {
            attempts += 1;
            Ok(())
        },
        |_| true,
    )
    .unwrap_err();
    assert_eq!(attempts, super::MAX_READS);
    assert_eq!(err.code.as_str(), "project.locked");

    let opened = super::Folder::open(&path, false).unwrap();
    let io_err = opened.unreadable(&std::io::Error::other("disk failure"));
    assert_eq!(io_err.code.as_str(), "project.io");
    assert!(io_err.message.contains("disk failure"));
}
