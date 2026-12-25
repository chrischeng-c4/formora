//! Project folders, undo and migration, as docs/project.md describes them. What a crash
//! leaves is tested in `crates/formora-core/src/project/tests.rs`.
use formora::call::{Completed, Options};
use formora::error::Error;
use formora::mesh::{MeshAsset, from_bytes, to_bytes};
use formora::operation::{
    EditContext, ExternalContext, Operation, Project, QueryContext, Registry, Result,
};
use formora::operations::registry;
use formora::project::{AssetId, call};
use formora::scene::{Annotation, Command as SceneCommand, Scene};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Barrier, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// The project of most tests.
const ROOM: &str = "room.formora";
const MIB: u64 = 1024 * 1024;

/// A temporary folder in which the binary runs.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn operations() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| registry().unwrap())
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-folder-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    /// With the empty project [`ROOM`].
    fn empty() -> Self {
        let folder = Self::new();
        folder.ok("project.init", json!({}));
        folder
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A file of [`ROOM`].
    fn inside(&self, name: &str) -> PathBuf {
        self.path(ROOM).join(name)
    }

    /// The call of a frontend in this process, which is much faster than the binary.
    fn try_on(&self, project: &str, name: &str, input: Value) -> Result<Completed> {
        let path = self.path(project);
        call(operations(), name, input, Some(&path), Options::default())
    }

    #[track_caller]
    fn on(&self, project: &str, name: &str, input: Value) -> Completed {
        self.try_on(project, name, input)
            .unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    #[track_caller]
    fn ok(&self, name: &str, input: Value) -> Completed {
        self.on(ROOM, name, input)
    }

    /// The code and the path of a failure that changed no file.
    #[track_caller]
    fn fails(&self, project: &str, name: &str, input: Value) -> (String, String) {
        let before = self.files();
        let error = match self.try_on(project, name, input) {
            Ok(done) => panic!("{name} did not fail: {}", done.result),
            Err(error) => error,
        };
        assert!(self.files() == before, "{name} changed a file");
        (error.code.to_string(), error.path)
    }

    /// The exit code and the one document that the binary writes.
    fn cli(&self, arguments: &[&str]) -> (i32, Value) {
        let output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(arguments)
            .current_dir(&self.0)
            .output()
            .unwrap();
        let answer = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{arguments:?}: {error}: {output:?}"));
        (output.status.code().unwrap(), answer)
    }

    #[track_caller]
    fn cli_ok(&self, arguments: &[&str]) -> Value {
        let (exit, answer) = self.cli(arguments);
        assert_eq!((exit, &answer["ok"]), (0, &json!(true)), "{answer}");
        answer
    }

    /// The error of the binary at exit code 1, after a check that no file changed.
    #[track_caller]
    fn cli_fails(&self, arguments: &[&str]) -> Value {
        let before = self.files();
        let (exit, answer) = self.cli(arguments);
        assert_eq!((exit, &answer["ok"]), (1, &json!(false)), "{answer}");
        assert!(self.files() == before, "{arguments:?} changed a file");
        answer["error"].clone()
    }

    /// The text of `project.json`.
    fn text(&self, project: &str) -> String {
        fs::read_to_string(self.path(project).join("project.json")).unwrap()
    }

    /// The document of [`ROOM`].
    fn document(&self) -> Value {
        serde_json::from_str(&self.text(ROOM)).unwrap()
    }

    /// The scene of [`ROOM`] with its meshes.
    #[track_caller]
    fn scene(&self) -> Value {
        self.ok("scene.inspect", json!({})).result["scene"].clone()
    }

    fn info(&self) -> Value {
        self.ok("project.info", json!({})).result
    }

    /// The names in `assets/`.
    fn assets(&self, project: &str) -> BTreeSet<String> {
        let folder = self.path(project).join("assets");
        // The folder can be absent as long as there is no asset.
        let entries = fs::read_dir(folder).into_iter().flatten();
        entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// The file of the mesh asset `id` of [`ROOM`].
    #[track_caller]
    fn asset_file(&self, id: &str) -> PathBuf {
        let name = self.document()["mesh_assets"][id]["asset"].clone();
        self.inside("assets").join(name.as_str().unwrap())
    }

    /// Every file and folder but the lock, with a digest of the content.
    fn files(&self) -> BTreeMap<PathBuf, String> {
        fn collect(folder: &Path, files: &mut BTreeMap<PathBuf, String>) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(&path, files);
                    files.insert(path, "a folder".into());
                } else if !path.ends_with(".lock") {
                    let content = match fs::metadata(&path) {
                        // Only the tests of the limits have these.
                        Ok(found) if found.len() > MIB => found.len().to_string(),
                        Ok(_) => sha256(&fs::read(&path).unwrap()),
                        Err(_) => "a broken link".into(),
                    };
                    files.insert(path, content);
                }
            }
        }
        let mut files = BTreeMap::new();
        collect(&self.0, &mut files);
        files
    }
}

fn triangle(size: f64) -> Value {
    json!({
        "vertices": {"a": [0, 0, 0], "b": [size, 0, 0], "c": [0, size, 0]},
        "triangles": {"t": {
            "vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": null, "material_slot": null
        }},
        "material_slots": []
    })
}

fn put(mesh: &str, size: f64) -> Value {
    json!({"mesh": mesh, "asset": triangle(size)})
}

fn cube(id: &str) -> Value {
    json!({"id": id, "kind": "cube"})
}

fn note(text: &str) -> Value {
    json!({"text": text})
}

/// `project.json` without the line of its revision. Two spaces are the top level.
fn without_revision(text: &str) -> String {
    let lines = text
        .lines()
        .filter(|line| !line.starts_with("  \"revision\": "));
    lines.fold(String::new(), |all, line| all + line + "\n")
}

fn pair(code: &str, path: &str) -> (String, String) {
    (code.into(), path.into())
}

// ---- a new project ----

#[test]
fn init_makes_an_empty_project() {
    let folder = Folder::new();
    let answer = folder.cli_ok(&["project", "init", "--project", ROOM]);
    let expected = json!({
        "ok": true, "operation": "project.init", "revision": 0, "changes": {},
        "result": {"schema_version": 2}, "warnings": []
    });
    assert_eq!(answer, expected);
    let text = r#"{
  "active_camera": null,
  "annotations": [],
  "doors": {},
  "entities": {},
  "materials": {},
  "revision": 0,
  "schema_version": 2,
  "time_seconds": 0.0
}
"#;
    assert_eq!(folder.text(ROOM), text);
    let info = folder.cli_ok(&["project", "info", "--project", ROOM]);
    let result = &info["result"];
    for (field, value) in [
        ("schema_version", 2),
        ("revision", 0),
        ("document_bytes", text.len()),
        ("assets", 0),
        ("asset_bytes", 0),
        ("undo_steps", 0),
        ("redo_steps", 0),
    ] {
        assert_eq!(result[field], value, "{field}: {info}");
    }
    assert!(result["history_bytes"].is_u64(), "{info}");
    // Nothing else is beside the project.
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
    folder.ok("scene.create", cube("a"));
}

#[test]
fn a_new_project_never_replaces_anything() {
    let folder = Folder::empty();
    let v1 = fixture();
    fs::create_dir(folder.path("folder")).unwrap();
    fs::write(folder.path("file"), "mine").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("nowhere", folder.path("link")).unwrap();
    for project in [ROOM, "folder", "file", "."] {
        for (name, input) in [
            ("project.init", json!({})),
            ("project.migrate", json!({"file": v1})),
        ] {
            let error = folder.fails(project, name, input);
            assert_eq!(error, pair("project.exists", ""), "{name} {project}");
        }
    }
    #[cfg(unix)]
    assert_eq!(
        folder.fails("link", "project.init", json!({})),
        pair("project.exists", "")
    );
    // The folder above has to be there.
    let error = folder.fails("absent/new.formora", "project.init", json!({}));
    assert_eq!(error, pair("project.io", ""));
    let dry = ["project", "init", "--dry-run", "--project"];
    let error = folder.cli_fails(&[&dry[..], &[ROOM]].concat());
    assert_eq!(error["code"], "project.exists");
    let before = folder.files();
    let answer = folder.cli_ok(&[&dry[..], &["new.formora"]].concat());
    assert_eq!(answer["dry_run"], true);
    assert_eq!(answer["revision"], 0);
    assert!(folder.files() == before);
}

#[test]
fn a_new_project_needs_the_option_and_expects_no_revision() {
    let folder = Folder::new();
    for arguments in [
        &["project", "init"][..],
        &["project", "migrate", "--file", "a.json"],
        &[
            "project",
            "init",
            "--project",
            ROOM,
            "--expect-revision",
            "0",
        ],
    ] {
        let (exit, answer) = folder.cli(arguments);
        assert_eq!(exit, 64, "{answer}");
        assert_eq!(answer["error"]["code"], "cli.usage");
        // The command exists, and only its options are wrong.
        assert!(answer["operation"].is_string(), "{answer}");
    }
    assert!(folder.files().is_empty());
    let options = Options {
        expect_revision: Some(0),
        ..Options::default()
    };
    let path = folder.path(ROOM);
    let error = call(
        operations(),
        "project.init",
        json!({}),
        Some(&path),
        options,
    )
    .unwrap_err();
    assert_eq!(error.code.as_str(), "input.unsupported");
    let error = call(
        operations(),
        "project.init",
        json!({}),
        None,
        Options::default(),
    );
    assert_eq!(error.unwrap_err().code.as_str(), "project.required");
}

#[test]
fn the_example_of_the_page_does_what_it_says() {
    let page = fs::read_to_string(Path::new(ROOT).join("docs/project.md")).unwrap();
    let block = |text: &str, language: &str| {
        let start = text.split_once(&format!("```{language}\n")).unwrap().1;
        start.split_once("```").unwrap().0.to_owned()
    };
    let folder = Folder::new();
    let commands = block(&page, "sh");
    assert_eq!(commands.lines().count(), 7);
    for command in commands.lines() {
        let command = command.split('#').next().unwrap();
        let words: Vec<_> = command.split_whitespace().collect();
        assert_eq!(words[0], "formora");
        let answer = folder.cli_ok(&words[1..]);
        if words[1..3] == ["history", "list"] {
            let example = page.split_once("<!-- history example -->").unwrap().1;
            let expected: Value = serde_json::from_str(&block(example, "json")).unwrap();
            assert_eq!(answer, expected);
        }
    }
}

// ---- the document ----

/// The one form in which Formora writes a document.
fn canonical(value: &Value) -> String {
    fn write(value: &Value, indent: usize, out: &mut String) {
        let line = |out: &mut String, indent: usize| {
            out.push('\n');
            out.push_str(&"  ".repeat(indent));
        };
        match value {
            Value::Object(fields) if !fields.is_empty() => {
                let fields: BTreeMap<_, _> = fields.iter().collect();
                out.push('{');
                for (i, (name, value)) in fields.into_iter().enumerate() {
                    out.push_str(if i == 0 { "" } else { "," });
                    line(out, indent + 1);
                    out.push_str(&format!("{}: ", json!(name)));
                    write(value, indent + 1, out);
                }
                line(out, indent);
                out.push('}');
            }
            Value::Array(items) if !items.is_empty() => {
                out.push('[');
                for (i, value) in items.iter().enumerate() {
                    out.push_str(if i == 0 { "" } else { "," });
                    line(out, indent + 1);
                    write(value, indent + 1, out);
                }
                line(out, indent);
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out);
    out + "\n"
}

#[test]
fn the_document_has_one_form_and_keeps_every_number() {
    let folder = Folder::empty();
    let numbers = [
        0.1,
        1.0 / 3.0,
        5e-324,
        -0.0,
        1e300,
        -9_007_199_254_740_992.0,
        f64::MIN_POSITIVE,
        1.0,
        0.012_345_678_9,
    ];
    for (i, three) in numbers.chunks(3).enumerate() {
        // Names out of order, and text that JSON has to escape.
        let id = ["zebra", "Apple", "mango-1"][i];
        let input = json!({"id": id, "kind": "cube", "name": "\"門\"\n", "translation": three});
        folder.ok("scene.create", input);
    }
    folder.ok("mesh.set_asset", put("seat", 1.0));
    folder.ok("annotation.add", note("a"));
    let text = folder.text(ROOM);
    assert_eq!(text, canonical(&folder.document()));
    let scene = folder.scene();
    for (i, three) in numbers.chunks(3).enumerate() {
        let id = ["zebra", "Apple", "mango-1"][i];
        for (axis, number) in three.iter().enumerate() {
            let read = &scene["entities"][id]["transform"]["translation"][axis];
            assert_eq!(
                read.as_f64().unwrap().to_bits(),
                number.to_bits(),
                "{number}"
            );
        }
    }
    // Nothing of this machine is in it.
    let temporary = folder.0.file_name().unwrap().to_str().unwrap();
    assert!(!text.contains(temporary));
    // Another form of the same JSON is read, and the next edit writes the one form again.
    let compact = folder.document().to_string();
    fs::write(folder.inside("project.json"), compact).unwrap();
    assert_eq!(folder.scene(), scene);
    folder.ok("scene.create", cube("b"));
    assert_eq!(folder.text(ROOM), canonical(&folder.document()));
}

#[test]
fn a_mesh_is_an_asset_with_the_name_of_its_content() {
    let folder = Folder::empty();
    folder.ok("mesh.set_asset", put("seat", 1.5));
    folder.ok("mesh.set_asset", put("again", 1.5));
    folder.ok("mesh.set_asset", put("other", 2.0));
    let text = folder.text(ROOM);
    assert!(!text.contains("vertices"), "{text}");
    let mesh = |size| serde_json::from_value::<MeshAsset>(triangle(size)).unwrap();
    let [first, second] = [1.5, 2.0].map(|size| to_bytes(&mesh(size)));
    let expected = json!({
        "seat": {"asset": sha256(&first)}, "again": {"asset": sha256(&first)},
        "other": {"asset": sha256(&second)}
    });
    assert_eq!(folder.document()["mesh_assets"], expected);
    let names = [&first, &second].map(|bytes| sha256(bytes));
    assert_eq!(folder.assets(ROOM), BTreeSet::from(names));
    assert!(fs::read(folder.asset_file("seat")).unwrap() == first);
    let info = folder.info();
    assert_eq!(info["assets"], 2);
    assert_eq!(info["asset_bytes"], first.len() + second.len());
    // The answer of an operation has the mesh itself, in the form of version 1.
    let scene = folder.scene();
    assert_eq!(scene["schema_version"], 1);
    let read: MeshAsset = serde_json::from_value(scene["mesh_assets"]["seat"].clone()).unwrap();
    assert!(read == mesh(1.5));
}

#[test]
fn a_mesh_has_one_form_as_bytes() {
    let polygons = fs::read(Path::new(ROOT).join("tests/fixtures/polygon-asset.json")).unwrap();
    let mesh: MeshAsset = serde_json::from_slice(&polygons).unwrap();
    let bytes = to_bytes(&mesh);
    assert!(from_bytes(&bytes).unwrap() == mesh);
    assert!(to_bytes(&from_bytes(&bytes).unwrap()) == bytes);
    for wrong in [
        &b""[..],
        b"{}",
        b"not a mesh",
        &bytes[..bytes.len() - 1],
        &[&bytes[..], b"x"].concat(),
    ] {
        assert!(from_bytes(wrong).is_err());
    }
}

#[test]
fn an_asset_is_written_once() {
    let folder = Folder::empty();
    folder.ok("mesh.set_asset", put("seat", 1.0));
    let file = folder.asset_file("seat");
    let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let open = File::options().write(true).open(&file).unwrap();
    open.set_modified(long_ago).unwrap();
    drop(open);
    folder.ok("scene.create", cube("a"));
    folder.ok("mesh.set_asset", put("again", 1.0));
    folder.ok(
        "mesh.set_vertices",
        json!({"mesh": "again", "positions": {"a": [0, 0, 1]}}),
    );
    folder.ok(
        "mesh.set_vertices",
        json!({"mesh": "again", "positions": {"a": [0, 0, 0]}}),
    );
    folder.ok("mesh.delete_asset", json!({"mesh": "again"}));
    folder.ok("history.undo", json!({"steps": 3}));
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), long_ago);
    // The history needs the asset of a mesh that is gone.
    folder.ok("mesh.delete_asset", json!({"mesh": "seat"}));
    assert!(file.exists());
}

#[test]
fn the_same_operations_make_the_same_files() {
    let (a, b) = (Folder::empty(), Folder::empty());
    for folder in [&a, &b] {
        let mut random = Random(7);
        for _ in 0..30 {
            random.edit(folder);
        }
        folder.ok("history.undo", json!({"steps": 3}));
        folder.ok("scene.advance", json!({"seconds": 0.1}));
    }
    assert!(a.text(ROOM) == b.text(ROOM));
    assert_eq!(a.assets(ROOM), b.assets(ROOM));
    assert!(a.assets(ROOM).len() > 1);
}

/// `project.json` must not depend on the sine of the system. The numbers were calculated
/// with libm 0.2.16; the system functions of macOS give another last digit here.
#[test]
fn a_saved_rotation_is_the_same_on_every_platform() {
    let folder = Folder::empty();
    for (id, degrees) in [("a", [4, 28, 52]), ("b", [18, 126, 234])] {
        let input = json!({"id": id, "kind": "empty", "rotation_euler_degrees": degrees});
        folder.ok("scene.create", input);
    }
    let document = folder.document();
    let rotation = |id: &str| document["entities"][id]["transform"]["rotation"].clone();
    assert_eq!(
        rotation("a"),
        json!([
            -0.07555126280953776,
            0.23214999082086446,
            0.4175020633894996,
            0.8752659113179646
        ])
    );
    assert_eq!(
        rotation("b"),
        json!([
            -0.8163607872987528,
            -0.3362492559819786,
            0.4628073967054791,
            -0.07937768179547479
        ])
    );
}

// ---- the old scene file ----

/// A scene file that the binary wrote before there were project folders: the demo room with a
/// window that is a mesh asset, a door that is opening, and two notes. Never write it again:
/// it shows that old files stay readable.
fn fixture() -> PathBuf {
    Path::new(ROOT).join("tests/fixtures/v1/demo-room.scene.json")
}

#[test]
fn a_migrated_room_is_exactly_the_old_one() {
    let folder = Folder::new();
    fs::copy(fixture(), folder.path("old-scene.json")).unwrap();
    let before = fs::read(fixture()).unwrap();
    let old: Value = serde_json::from_slice(&before).unwrap();
    let arguments = ["--file", "old-scene.json", "--project", ROOM];
    let answer = folder.cli_ok(&[&["project", "migrate"], &arguments[..]].concat());
    let counts = json!({
        "schema_version": 2, "from_schema_version": 1, "entities": 12, "materials": 3,
        "mesh_assets": 1, "doors": 1, "annotations": 2
    });
    assert_eq!(answer["result"], counts);
    assert_eq!(answer["revision"], 2);
    let added = &answer["changes"]["entities"]["added"];
    assert_eq!(added.as_array().unwrap().len(), 12);
    assert!(fs::read(folder.path("old-scene.json")).unwrap() == before);
    // Every transform, and everything else.
    let scene = folder.scene();
    assert_eq!(scene["entities"].as_object().unwrap().len(), 12);
    for (id, entity) in old["entities"].as_object().unwrap() {
        assert_eq!(
            scene["entities"][id]["transform"], entity["transform"],
            "{id}"
        );
    }
    assert_eq!(scene, old);
    let document = folder.document();
    assert_eq!(document["schema_version"], 2);
    for part in ["entities", "materials", "doors", "annotations"] {
        assert_eq!(document[part], old[part], "{part}");
    }
    // The history starts here, and the revision goes on.
    let error = folder.fails(ROOM, "history.undo", json!({}));
    assert_eq!(error, pair("history.empty", "/steps"));
    let advanced = folder.ok("scene.advance", json!({"seconds": 1}));
    assert_eq!(advanced.revision, Some(3));
}

#[test]
fn contexts_of_the_source_program_survive_the_migration() {
    let folder = Folder::new();
    let mut old: Value = serde_json::from_slice(&fs::read(fixture()).unwrap()).unwrap();
    old["authoring_context"] = json!({"z": [1, 2.5, null], "a": {"深": "x"}});
    old["object_context"] = json!({"states": {"floor": {"hidden": true}}});
    old["revision"] = json!(u64::MAX - 1);
    fs::write(folder.path("old.json"), old.to_string()).unwrap();
    let input = json!({"file": folder.path("old.json")});
    folder.ok("project.migrate", input);
    assert_eq!(folder.scene(), old);
    assert_eq!(folder.text(ROOM), canonical(&folder.document()));
    folder.ok("scene.advance", json!({"seconds": 1}));
    // There is no revision after the last one, so undo is refused like every other edit.
    for name in ["scene.advance", "history.undo"] {
        let input = if name == "scene.advance" {
            json!({"seconds": 1})
        } else {
            json!({})
        };
        let error = folder.fails(ROOM, name, input);
        assert_eq!(error, pair("scene.invalid", ""), "{name}");
    }
}

#[test]
fn a_file_that_cannot_be_migrated_makes_no_project() {
    let folder = Folder::new();
    let old: Value = serde_json::from_slice(&fs::read(fixture()).unwrap()).unwrap();
    let changed = |change: fn(&mut Value)| {
        let mut scene = old.clone();
        change(&mut scene);
        scene.to_string()
    };
    let empty = r#"{"name":"a","parent":null,"transform":{"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},"content":{"kind":"empty"}}"#;
    let twice = format!(
        r#"{{"schema_version":1,"revision":0,"time_seconds":0,"entities":{{"a":{empty},"a":{empty}}},"materials":{{}},"doors":{{}},"active_camera":null,"annotations":[]}}"#
    );
    let corrupt = "project.corrupt";
    let version = "schema.unsupported_version";
    for (text, code) in [
        (String::new(), corrupt),
        ("not JSON".into(), corrupt),
        ("[]".into(), corrupt),
        ("{}".into(), corrupt),
        (twice, corrupt),
        (changed(|scene| scene["surprise"] = json!(1)), corrupt),
        (
            changed(|scene| scene["schema_version"] = json!("1")),
            corrupt,
        ),
        (
            changed(|scene| scene["schema_version"] = json!(1.5)),
            corrupt,
        ),
        (changed(|scene| scene["schema_version"] = json!(0)), version),
        (changed(|scene| scene["schema_version"] = json!(2)), version),
        (
            changed(|scene| scene["active_camera"] = json!("ghost")),
            "scene.invalid",
        ),
    ] {
        fs::write(folder.path("old.json"), &text).unwrap();
        let input = json!({"file": folder.path("old.json")});
        let error = folder.fails(ROOM, "project.migrate", input);
        assert_eq!(error, pair(code, "/file"), "{text:.60}");
    }
    let input = json!({"file": folder.path("absent.json")});
    let error = folder.fails(ROOM, "project.migrate", input);
    assert_eq!(error, pair("project.not_found", "/file"));
    let input = json!({"file": folder.0});
    let error = folder.fails(ROOM, "project.migrate", input);
    assert_eq!(error, pair("project.io", "/file"));
}

#[test]
fn a_scene_file_is_not_a_project_and_the_hint_says_what_to_do() {
    let folder = Folder::new();
    fs::copy(fixture(), folder.path("room.json")).unwrap();
    for name in ["scene.inspect", "project.info", "scene.advance"] {
        let input = if name == "scene.advance" {
            r#"{"seconds":1}"#
        } else {
            "{}"
        };
        let arguments = [
            "ops",
            "run",
            name,
            "--project",
            "room.json",
            "--input",
            input,
        ];
        let error = folder.cli_fails(&arguments);
        assert_eq!(error["code"], "project.not_found", "{error}");
        assert!(
            error["hint"].as_str().unwrap().contains("project.migrate"),
            "{error}"
        );
    }
    // The old commands still take it.
    let (exit, answer) = folder.cli(&["scene", "inspect", "--scene", "room.json"]);
    assert_eq!((exit, &answer["revision"]), (0, &json!(2)));
}

#[test]
fn another_schema_version_is_named_before_anything_else() {
    let folder = Folder::empty();
    let document = folder.document();
    for (version, code) in [
        (json!(3), "schema.unsupported_version"),
        (json!(4_000_000_000_000_u64), "schema.unsupported_version"),
        (json!(1), "schema.unsupported_version"),
        (json!("2"), "project.corrupt"),
        (json!(2.5), "project.corrupt"),
        (json!(-2), "project.corrupt"),
        (json!(null), "project.corrupt"),
    ] {
        let mut other = document.clone();
        other["schema_version"] = version.clone();
        // A later version can have fields that this one does not know, or lack some.
        other["entities"] = json!("elsewhere");
        fs::write(folder.inside("project.json"), other.to_string()).unwrap();
        for (name, input) in [
            ("scene.inspect", json!({})),
            ("project.info", json!({})),
            ("scene.create", cube("a")),
        ] {
            let error = folder.fails(ROOM, name, input);
            assert_eq!(error, pair(code, ""), "{version} {name}");
        }
    }
}

// ---- undo and redo ----

/// SplitMix64, and edits made from it.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn number(&mut self) -> f64 {
        (self.next() % 2_000_001) as f64 / 7.0 - 100_000.0
    }

    /// One operation of a random kind. It can fail, for example for an ID that is not there.
    fn operation(&mut self) -> (&'static str, Value) {
        let id = format!("e{}", self.next() % 12);
        let mesh = format!("m{}", self.next() % 4);
        let position = [self.number(), self.number(), self.number()];
        let turn = json!([0, 0, 0, 1]);
        match self.next() % 13 {
            0 | 1 => (
                "scene.create",
                json!({"id": id, "kind": "cube", "translation": position}),
            ),
            2 => (
                "scene.create",
                json!({"id": id, "kind": "mesh", "mesh": mesh}),
            ),
            3 => ("scene.create", json!({"id": id, "kind": "camera"})),
            4 => (
                "scene.set_transform",
                json!({"id": id, "translation": position}),
            ),
            5 => ("scene.delete", json!({"id": id})),
            6 => ("scene.set_active_camera", json!({"id": id})),
            7 => {
                let roughness = (self.next() % 101) as f64 / 100.0;
                let input = json!({
                    "id": mesh, "base_color": [roughness, 0, 1, 1], "roughness": roughness, "metallic": 0
                });
                ("material.set", input)
            }
            8 => ("mesh.set_asset", put(&mesh, (self.next() % 5 + 1) as f64)),
            9 => (
                "mesh.set_vertices",
                json!({"mesh": mesh, "positions": {"a": position}}),
            ),
            10 => ("annotation.add", json!({"text": id, "position": position})),
            11 => {
                let input = json!({
                    "id": mesh, "entity": id, "closed_rotation": turn,
                    "open_rotation": [0, 0, 1, 0], "duration_seconds": 2
                });
                ("door.create", input)
            }
            _ => ("scene.advance", json!({"seconds": 0.1})),
        }
    }

    /// One edit that succeeds. Sometimes it is a batch.
    fn edit(&mut self, folder: &Folder) {
        for _ in 0..1000 {
            let steps: Vec<_> = (0..self.next() % 3).map(|_| self.operation()).collect();
            let (name, input) = if steps.len() < 2 {
                self.operation()
            } else {
                let step = |(name, input)| json!({"operation": name, "input": input});
                let steps: Vec<_> = steps.into_iter().map(step).collect();
                ("batch.run", json!({ "operations": steps }))
            };
            match folder.try_on(ROOM, name, input) {
                Ok(_) => return,
                Err(error) => {
                    let code = error.code.as_str();
                    let expected = ["entity.", "mesh.", "door.", "scene.in_use", "scene.invalid"];
                    assert!(
                        expected.iter().any(|start| code.starts_with(start)),
                        "{error}"
                    );
                }
            }
        }
        panic!("no edit succeeds");
    }
}

#[test]
fn fifty_random_edits_are_undone_and_done_again_by_new_processes() {
    let folder = Folder::empty();
    let mut random = Random(127);
    // Not empty at the start, so that an undo to nothing would be found.
    for _ in 0..5 {
        random.edit(&folder);
    }
    let mut texts = vec![without_revision(&folder.text(ROOM))];
    for _ in 0..50 {
        random.edit(&folder);
        texts.push(without_revision(&folder.text(ROOM)));
    }
    assert!(folder.assets(ROOM).len() > 2, "the edits need meshes");
    let last = folder.scene();
    let mut revision = 55;
    for expected in texts[..50].iter().rev() {
        let answer = folder.cli_ok(&["history", "undo", "--project", ROOM]);
        revision += 1;
        assert_eq!(answer["revision"], revision);
        assert!(
            without_revision(&folder.text(ROOM)) == *expected,
            "{revision}"
        );
    }
    for expected in &texts[1..] {
        let answer = folder.cli_ok(&["history", "redo", "--project", ROOM]);
        revision += 1;
        assert_eq!(answer["revision"], revision);
        assert!(
            without_revision(&folder.text(ROOM)) == *expected,
            "{revision}"
        );
    }
    let mut scene = folder.scene();
    assert_eq!(scene["revision"], 155);
    scene["revision"] = last["revision"].clone();
    // Also the content of every mesh.
    assert!(scene == last);
}

#[test]
fn undo_goes_several_steps_and_a_new_edit_ends_what_could_be_done_again() {
    let folder = Folder::empty();
    for id in ["a", "b", "c"] {
        folder.ok("scene.create", cube(id));
    }
    folder.ok("scene.delete", json!({"id": "a"}));
    let undone = folder.ok("history.undo", json!({"steps": 2}));
    assert_eq!(undone.revision, Some(5));
    let expected = json!({
        "operations": ["scene.delete", "scene.create"], "undo_steps": 2, "redo_steps": 2
    });
    assert_eq!(undone.result, expected);
    let changes = json!({"entities": {"added": ["a"], "removed": ["c"]}});
    assert_eq!(undone.changes, Some(changes));
    // More steps than there are change nothing.
    for (name, steps) in [
        ("history.undo", 3),
        ("history.redo", 3),
        ("history.undo", 1000),
    ] {
        let error = folder.fails(ROOM, name, json!({"steps": steps}));
        assert_eq!(error, pair("history.empty", "/steps"), "{name} {steps}");
    }
    let redone = folder.ok("history.redo", json!({}));
    assert_eq!(redone.revision, Some(6));
    let expected = json!({"operations": ["scene.create"], "undo_steps": 3, "redo_steps": 1});
    assert_eq!(redone.result, expected);
    assert_eq!(redone.changes, Some(json!({"entities": {"added": ["c"]}})));
    folder.ok("annotation.add", note("another way"));
    let error = folder.fails(ROOM, "history.redo", json!({}));
    assert_eq!(error, pair("history.empty", "/steps"));
    let undone = folder.ok("history.undo", json!({"steps": 4}));
    assert_eq!(undone.revision, Some(8));
    assert_eq!(folder.document()["entities"], json!({}));
    for (name, steps) in [
        ("history.undo", json!(0)),
        ("history.undo", json!(1001)),
        ("history.redo", json!(-1)),
        ("history.redo", json!(1.5)),
    ] {
        let error = folder.fails(ROOM, name, json!({"steps": steps}));
        assert_eq!(error, pair("input.invalid", "/steps"), "{name} {steps}");
    }
}

#[test]
fn undo_has_the_options_of_an_edit() {
    let folder = Folder::empty();
    folder.ok("scene.create", cube("a"));
    let undo = ["undo", "--project", ROOM];
    let before = folder.files();
    let dry = folder.cli_ok(&[&undo[..], &["--dry-run"]].concat());
    assert_eq!(dry["operation"], "history.undo");
    assert_eq!(
        (&dry["dry_run"], &dry["revision"]),
        (&json!(true), &json!(1))
    );
    assert!(folder.files() == before);
    let error = folder.cli_fails(&[&undo[..], &["--expect-revision", "7"]].concat());
    assert_eq!(error["code"], "revision.conflict");
    let lock = File::create(folder.inside(".lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    let error = folder.cli_fails(&undo);
    assert_eq!(error["code"], "project.locked");
    // Closing the file is not enough while another test starts a process.
    fs2::FileExt::unlock(&lock).unwrap();
    let real = folder.cli_ok(&[&undo[..], &["--expect-revision", "1"]].concat());
    assert_eq!(real["revision"], 2);
    for field in ["changes", "result", "warnings"] {
        assert_eq!(real[field], dry[field], "{field}");
    }
    let again = folder.cli_ok(&["redo", "--project", ROOM]);
    assert_eq!(again["operation"], "history.redo");
    assert_eq!(again["changes"], json!({"entities": {"added": ["a"]}}));
}

#[test]
fn a_batch_is_one_step_and_contains_none_of_these_operations() {
    let folder = Folder::empty();
    let step = |name: &str, input: Value| json!({"operation": name, "input": input});
    let steps = json!([
        step("scene.create", cube("a")),
        step("scene.create", cube("b"))
    ]);
    folder.ok("batch.run", json!({ "operations": steps }));
    let undone = folder.ok("history.undo", json!({}));
    assert_eq!(undone.result["operations"], json!(["batch.run"]));
    assert_eq!(folder.document()["entities"], json!({}));
    for (name, input) in [
        ("history.undo", json!({})),
        ("history.redo", json!({})),
        ("project.init", json!({})),
        ("project.migrate", json!({"file": fixture()})),
    ] {
        let steps = json!([step("scene.create", cube("a")), step(name, input)]);
        let error = folder.fails(ROOM, "batch.run", json!({ "operations": steps }));
        let expected = pair("input.unsupported", "/operations/1/operation");
        assert_eq!(error, expected, "{name}");
    }
    // A query about the folder tells of the saved project.
    let steps = json!([
        step("scene.create", cube("a")),
        step("project.info", json!({}))
    ]);
    let done = folder.ok("batch.run", json!({ "operations": steps }));
    let info = &done.result["results"][1];
    assert_eq!(
        (&info["revision"], &info["redo_steps"]),
        (&json!(2), &json!(1))
    );
}

#[test]
fn the_list_has_the_newest_step_first() {
    let folder = Folder::empty();
    folder.ok("scene.create", cube("a"));
    folder.ok("mesh.set_asset", put("seat", 1.0));
    folder.ok("scene.advance", json!({"seconds": 0}));
    folder.ok("history.undo", json!({"steps": 2}));
    let step = |revision: u64, operation: &str, changes: Value, undone: bool| json!({"revision": revision, "operation": operation, "changes": changes, "undone": undone});
    let steps = [
        step(3, "scene.advance", json!({}), true),
        step(
            2,
            "mesh.set_asset",
            json!({"mesh_assets": {"added": ["seat"]}}),
            true,
        ),
        step(
            1,
            "scene.create",
            json!({"entities": {"added": ["a"]}}),
            false,
        ),
    ];
    let list = folder.ok("history.list", json!({}));
    assert_eq!(list.revision, Some(4));
    let expected = json!({"undo_steps": 1, "redo_steps": 2, "steps": steps});
    assert_eq!(list.result, expected);
    let short = folder.cli_ok(&["history", "list", "--project", ROOM, "--limit", "2"]);
    let expected = json!({"undo_steps": 1, "redo_steps": 2, "steps": steps[..2]});
    assert_eq!(short["result"], expected);
    for limit in [0, 1001] {
        let error = folder.fails(ROOM, "history.list", json!({"limit": limit}));
        assert_eq!(error, pair("input.invalid", "/limit"));
    }
    for _ in 0..25 {
        folder.ok("scene.advance", json!({"seconds": 1}));
    }
    let list = folder.ok("history.list", json!({})).result;
    assert_eq!(list["steps"].as_array().unwrap().len(), 20);
    assert_eq!(list["undo_steps"], 26);
}

#[test]
fn a_project_works_without_its_history() {
    let empty = json!({"undo_steps": 0, "redo_steps": 0, "steps": []});
    type Damage = fn(&Folder);
    let damage: [(&str, Damage); 4] = [
        ("deleted", |folder| {
            fs::remove_dir_all(folder.inside("history")).unwrap();
        }),
        ("a file", |folder| {
            fs::remove_dir_all(folder.inside("history")).unwrap();
            fs::write(folder.inside("history"), "x").unwrap();
        }),
        ("damaged", |folder| {
            let files = folder.files().into_keys();
            let history = folder.inside("history");
            for file in files.filter(|file| file.starts_with(&history) && file.is_file()) {
                fs::write(file, "\u{0}not a step").unwrap();
            }
        }),
        ("of another document", |folder| {
            let text = folder.text(ROOM).replace("\"a\": {", "\"z\": {");
            fs::write(folder.inside("project.json"), text).unwrap();
        }),
    ];
    for (what, damage) in damage {
        let folder = Folder::empty();
        for id in ["a", "b"] {
            folder.ok("scene.create", cube(id));
        }
        folder.ok("history.undo", json!({}));
        damage(&folder);
        assert_eq!(
            folder.scene()["entities"].as_object().unwrap().len(),
            1,
            "{what}"
        );
        assert_eq!(folder.ok("history.list", json!({})).result, empty, "{what}");
        assert_eq!(folder.info()["undo_steps"], 0, "{what}");
        for name in ["history.undo", "history.redo"] {
            let error = folder.fails(ROOM, name, json!({}));
            assert_eq!(error, pair("history.empty", "/steps"), "{what}");
        }
        if what == "a file" {
            continue;
        }
        // The next edit starts a new history.
        let before = without_revision(&folder.text(ROOM));
        folder.ok("scene.create", cube("c"));
        let undone = folder.ok("history.undo", json!({}));
        assert_eq!(undone.result["undo_steps"], 0, "{what}");
        assert_eq!(without_revision(&folder.text(ROOM)), before, "{what}");
    }
}

#[test]
fn a_folder_with_only_the_document_and_the_assets_is_a_project() {
    let folder = Folder::empty();
    folder.ok("mesh.set_asset", put("seat", 1.0));
    let scene = folder.scene();
    // What a checkout from version control has.
    fs::remove_dir_all(folder.inside("history")).unwrap();
    fs::remove_file(folder.inside(".lock")).unwrap();
    assert_eq!(folder.scene(), scene);
    let entries = fs::read_dir(folder.path(ROOM)).unwrap().count();
    assert_eq!(entries, 2, "a read wrote something");
    folder.ok("scene.create", cube("a"));
    folder.ok("history.undo", json!({}));
}

#[test]
fn files_that_nobody_needs_are_ignored() {
    let folder = Folder::empty();
    folder.ok("mesh.set_asset", put("seat", 1.0));
    let info = folder.info();
    for name in [
        "project.json.1.tmp",
        "assets/x.tmp",
        "history/x.tmp",
        "notes.txt",
        "assets/README",
    ] {
        fs::write(folder.inside(name), "half a fi").unwrap();
    }
    fs::create_dir(folder.inside("assets/more")).unwrap();
    assert_eq!(folder.info(), info);
    folder.ok("mesh.set_asset", put("other", 2.0));
    folder.ok("history.undo", json!({"steps": 2}));
    folder.ok("history.redo", json!({"steps": 2}));
    assert_eq!(folder.scene()["mesh_assets"].as_object().unwrap().len(), 2);
    assert!(folder.inside("notes.txt").exists(), "only leftovers may go");
}

// ---- several processes ----

#[test]
fn two_writers_lose_no_edit() {
    const ROUNDS: usize = 50;
    let folder = Folder::empty();
    let start = Barrier::new(2);
    let write = |writer: usize| {
        let mut saved = 0;
        for round in 0..ROUNDS {
            let id = format!("w{writer}_{round}");
            start.wait();
            let arguments = ["--project", ROOM, "--kind", "empty", "--id", &id];
            let (exit, answer) = folder.cli(&[&["scene", "create"], &arguments[..]].concat());
            if exit == 0 {
                saved += 1;
            } else {
                assert_eq!(answer["error"]["code"], "project.locked", "{answer}");
            }
        }
        saved
    };
    let saved = std::thread::scope(|scope| {
        let other = scope.spawn(|| write(1));
        write(0) + other.join().unwrap()
    });
    // In each round at least one of the two gets the lock.
    assert!(saved >= ROUNDS, "{saved}");
    let document = folder.document();
    assert_eq!(document["revision"], saved);
    assert_eq!(document["entities"].as_object().unwrap().len(), saved);
    assert_eq!(folder.info()["undo_steps"], saved);
}

#[test]
fn a_reader_sees_the_project_before_or_after_a_save() {
    let folder = Folder::empty();
    let last = 60;
    let deadline = Instant::now() + Duration::from_secs(60);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut seen = BTreeSet::new();
            while !seen.contains(&last) && Instant::now() < deadline {
                let scene = folder.scene();
                let revision = scene["revision"].as_u64().unwrap();
                assert_eq!(
                    scene["annotations"].as_array().unwrap().len() as u64,
                    revision
                );
                if revision > 0 {
                    // The mesh of this very revision.
                    let corner = &scene["mesh_assets"]["seat"]["vertices"]["b"][0];
                    assert_eq!(corner.as_f64(), Some(revision as f64));
                }
                let list = folder.ok("history.list", json!({"limit": 1}));
                assert_eq!(list.result["undo_steps"], list.revision.unwrap());
                seen.insert(revision);
            }
            seen
        });
        for number in 1..=last {
            let steps = json!([
                {"operation": "mesh.set_asset", "input": put("seat", number as f64)},
                {"operation": "annotation.add", "input": note("one more")}
            ]);
            folder.ok("batch.run", json!({ "operations": steps }));
        }
        assert!(
            reader.join().unwrap().len() > 1,
            "the reader was too slow to test this"
        );
    });
}

// ---- assets that are damaged or not needed ----

/// A project with the meshes `seat`, which an entity uses, and `other`.
fn with_meshes() -> Folder {
    let folder = Folder::empty();
    folder.ok("mesh.set_asset", put("seat", 1.0));
    folder.ok("mesh.set_asset", put("other", 2.0));
    folder.ok(
        "scene.create",
        json!({"id": "chair", "kind": "mesh", "mesh": "seat"}),
    );
    folder
}

#[test]
fn a_changed_byte_in_an_asset_is_found() {
    let folder = with_meshes();
    let file = folder.asset_file("seat");
    let good = fs::read(&file).unwrap();
    let place = format!("/assets/{}", file.file_name().unwrap().to_str().unwrap());
    let corrupt = pair("project.corrupt", &place);
    let reads = [
        ("scene.inspect", json!({})),
        ("scene.inspect", json!({"mesh": "seat"})),
        ("scene.inspect", json!({"id": "chair", "world": true})),
        ("scene.diagnose", json!({})),
        ("usd.export", json!({"output": folder.path("a.usda")})),
        (
            "mesh.set_vertices",
            json!({"mesh": "seat", "positions": {"a": [0, 0, 1]}}),
        ),
        // The path is that of the asset also in a batch.
        (
            "batch.run",
            json!({"operations": [{"operation": "scene.inspect", "input": {"mesh": "seat"}}]}),
        ),
    ];
    for at in [0, good.len() / 2, good.len() - 1] {
        let mut bad = good.clone();
        bad[at] ^= 1;
        fs::write(&file, bad).unwrap();
        for (name, input) in &reads {
            assert_eq!(
                folder.fails(ROOM, name, input.clone()),
                corrupt,
                "{name} {at}"
            );
        }
    }
    let error = folder.cli_fails(&["scene", "inspect", "--project", ROOM]);
    assert_eq!(
        (&error["code"], &error["path"]),
        (&json!("project.corrupt"), &json!(place))
    );
    // Also if the file is short, empty, a folder or not there.
    fs::write(&file, &good[..good.len() - 1]).unwrap();
    assert_eq!(folder.fails(ROOM, "scene.inspect", json!({})), corrupt);
    fs::write(&file, "").unwrap();
    assert_eq!(folder.fails(ROOM, "scene.inspect", json!({})), corrupt);
    fs::remove_file(&file).unwrap();
    assert_eq!(folder.fails(ROOM, "scene.inspect", json!({})), corrupt);
    fs::create_dir(&file).unwrap();
    assert_eq!(folder.fails(ROOM, "scene.inspect", json!({})), corrupt);
}

/// The names fit the content, so only the rules of the scene show what is wrong.
#[test]
fn a_mesh_that_breaks_a_rule_is_refused_by_every_reader() {
    let mut unknown_vertex = triangle(1.0);
    unknown_vertex["triangles"]["t"]["vertices"][2] = json!("zz");
    let mut unknown_material = triangle(1.0);
    unknown_material["material_slots"] = json!(["zz"]);
    for bad in [unknown_vertex, unknown_material] {
        let folder = with_meshes();
        let good = folder.asset_file("seat");
        let good = good.file_name().unwrap().to_str().unwrap();
        let bad = to_bytes(&serde_json::from_value(bad).unwrap());
        let name = sha256(&bad);
        fs::write(folder.inside("assets").join(&name), bad).unwrap();
        let document = folder.text(ROOM).replace(good, &name);
        fs::write(folder.inside("project.json"), document).unwrap();
        for (name, input) in [
            ("scene.inspect", json!({})),
            ("scene.inspect", json!({"mesh": "seat"})),
            ("scene.inspect", json!({"id": "chair", "world": true})),
            ("usd.export", json!({"output": folder.path("a.usda")})),
        ] {
            let error = folder.fails(ROOM, name, input.clone());
            assert_eq!(error, pair("scene.invalid", ""), "{name} {input}");
        }
    }
}

#[test]
fn a_damaged_asset_can_be_replaced_with_the_same_mesh() {
    let folder = with_meshes();
    let file = folder.asset_file("seat");
    let good = fs::read(&file).unwrap();
    for bad in [&b"damaged"[..], &good[1..], &[&good[..], b" "].concat()] {
        fs::write(&file, bad).unwrap();
        folder.ok("mesh.set_asset", put("seat", 1.0));
        assert!(fs::read(&file).unwrap() == good);
    }
}

#[test]
fn an_operation_reads_only_the_assets_that_it_needs() {
    let folder = with_meshes();
    // Whoever reads one of them fails.
    for name in folder.assets(ROOM) {
        fs::write(folder.inside("assets").join(name), "damaged").unwrap();
    }
    let turn = json!([0, 0, 0, 1]);
    for (name, input) in [
        ("project.info", json!({})),
        ("history.list", json!({})),
        ("scene.inspect", json!({"id": "chair"})),
        (
            "scene.create",
            json!({"id": "second", "kind": "mesh", "mesh": "seat"}),
        ),
        (
            "scene.set_transform",
            json!({"id": "chair", "translation": [1, 2, 3]}),
        ),
        ("scene.delete", json!({"id": "second"})),
        (
            "material.set",
            json!({"id": "paint", "base_color": [1, 1, 1, 1], "roughness": 1, "metallic": 0}),
        ),
        ("annotation.add", note("a")),
        ("scene.advance", json!({"seconds": 1})),
        (
            "door.create",
            json!({"id": "d", "entity": "chair", "closed_rotation": turn, "open_rotation": turn, "duration_seconds": 1}),
        ),
        ("mesh.delete_asset", json!({"mesh": "other"})),
        ("mesh.set_asset", put("new", 3.0)),
        ("history.undo", json!({"steps": 9})),
        ("history.redo", json!({"steps": 9})),
        ("scene.inspect", json!({"mesh": "new"})),
    ] {
        folder.ok(name, input);
    }
    // One mesh is good again, and only that one is read.
    folder.ok("mesh.set_asset", put("seat", 1.0));
    folder.ok("history.undo", json!({"steps": 2}));
    folder.ok("scene.inspect", json!({"mesh": "seat"}));
    folder.ok("scene.inspect", json!({"id": "chair", "world": true}));
    folder.ok(
        "mesh.set_vertices",
        json!({"mesh": "seat", "positions": {"a": [0, 0, 1]}}),
    );
}

#[test]
fn a_name_of_an_asset_is_a_hash_and_never_a_path() {
    let folder = with_meshes();
    let document = folder.document();
    let good = document["mesh_assets"]["seat"]["asset"].as_str().unwrap();
    fs::write(folder.path("secret"), "x").unwrap();
    for name in [
        json!("../../secret"),
        json!(folder.path("secret")),
        json!(good.to_uppercase()),
        json!(&good[1..]),
        json!(format!("{good}0")),
        json!(format!("../assets/{good}")),
        json!(""),
        json!(null),
        json!(7),
    ] {
        let mut other = document.clone();
        other["mesh_assets"]["seat"]["asset"] = name.clone();
        fs::write(folder.inside("project.json"), other.to_string()).unwrap();
        for (operation, input) in [("scene.create", cube("a")), ("scene.inspect", json!({}))] {
            let error = folder.fails(ROOM, operation, input);
            let expected = pair("project.corrupt", "/mesh_assets/seat/asset");
            assert_eq!(error, expected, "{name}");
        }
    }
    // An asset whose bytes fit its name, but which is not a mesh.
    let text = b"not a mesh";
    let mut other = document;
    other["mesh_assets"]["seat"]["asset"] = json!(sha256(text));
    fs::write(folder.inside("project.json"), other.to_string()).unwrap();
    fs::write(folder.inside("assets").join(sha256(text)), text).unwrap();
    let error = folder.fails(ROOM, "scene.inspect", json!({"mesh": "seat"}));
    let place = format!("/assets/{}", sha256(text));
    assert_eq!(error, pair("project.corrupt", &place));
}

// ---- large data of an operation ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Keep {
    /// What the asset contains.
    text: String,
    /// Fail after the asset was added.
    #[serde(default)]
    fail: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

fn keep(cx: &mut EditContext, input: Keep) -> Result<String> {
    let bytes = input.text.into_bytes();
    let id = cx.add_asset(bytes.clone())?;
    // It can be read at once.
    assert!(cx.asset(&id)?[..] == bytes[..]);
    cx.scene_mut().annotations.push(Annotation {
        entity: None,
        position: [0.0; 3],
        text: id.to_string(),
    });
    if input.fail {
        let code = formora::error::Code::InputInvalid;
        return Err(Error::new(code, "/fail", "told to fail"));
    }
    Ok(id.to_string())
}

/// The asset that the last note names.
fn last(scene: &Scene) -> AssetId {
    scene.annotations.last().unwrap().text.parse().unwrap()
}

fn show(cx: &mut QueryContext, _: Nothing) -> Result<String> {
    let bytes = cx.asset(&last(cx.scene()?))?;
    Ok(String::from_utf8_lossy(&bytes).into())
}

fn write_out(cx: &mut ExternalContext, _: Nothing) -> Result<usize> {
    Ok(cx.asset(&last(cx.scene()?))?.len())
}

#[test]
fn an_operation_can_store_large_data_beside_the_document() {
    let mut registry = registry().unwrap();
    for operation in [
        Operation::edit("test.keep", "Keep a text", keep).example(json!({"text": "a"})),
        Operation::query("test.show", "Show the last text", show).example(json!({})),
        Operation::external("test.write", "Write the last text", write_out).example(json!({})),
    ] {
        registry.add(operation).unwrap();
    }
    let folder = Folder::empty();
    let path = folder.path(ROOM);
    let run = |name: &str, input: Value, dry_run: bool| {
        let options = Options {
            dry_run,
            ..Options::default()
        };
        call(&registry, name, input, Some(&path), options)
    };
    let hello = json!({"text": "hello"});
    let before = folder.files();
    let dry = run("test.keep", hello.clone(), true).unwrap();
    assert_eq!(dry.result, sha256(b"hello"));
    let error = run("test.keep", json!({"text": "hello", "fail": true}), false).unwrap_err();
    assert_eq!(error.path, "/fail");
    assert!(folder.files() == before);
    // A later step of a batch reads what an earlier one added.
    let steps = json!([
        {"operation": "test.keep", "input": hello}, {"operation": "test.show", "input": {}}
    ]);
    let done = run("batch.run", json!({ "operations": steps }), false).unwrap();
    assert_eq!(done.result["results"][1], "hello");
    assert_eq!(folder.assets(ROOM), BTreeSet::from([sha256(b"hello")]));
    assert_eq!(run("test.show", json!({}), false).unwrap().result, "hello");
    assert_eq!(run("test.write", json!({}), false).unwrap().result, 5);
    fs::write(folder.inside("assets").join(sha256(b"hello")), "jello").unwrap();
    let error = run("test.show", json!({}), false).unwrap_err();
    assert_eq!(error.code.as_str(), "project.corrupt");
}

#[test]
fn the_name_of_an_asset_is_64_lowercase_digits() {
    let text = sha256(b"hello");
    assert_eq!(text.parse::<AssetId>().unwrap().to_string(), text);
    for wrong in [
        "",
        "a",
        &text[1..],
        &text.to_uppercase(),
        &format!("{text}0"),
        &"g".repeat(64),
        &"é".repeat(32),
    ] {
        let error = wrong.parse::<AssetId>().unwrap_err();
        assert_eq!(error.code.as_str(), "project.corrupt", "{wrong}");
    }
}

/// A step of a batch must not copy, compare or check a mesh that it leaves alone.
#[test]
fn the_time_of_an_edit_does_not_grow_with_the_meshes() {
    let side = 60;
    let vertices: serde_json::Map<_, _> = (0..=side)
        .flat_map(|x| (0..=side).map(move |y| (format!("v{x}_{y}"), json!([x, y, 0]))))
        .collect();
    let triangles: serde_json::Map<_, _> = (0..side)
        .flat_map(|x| (0..side).map(move |y| (x, y)))
        .map(|(x, y)| {
            let corners = [(x, y), (x + 1, y), (x, y + 1)].map(|(x, y)| format!("v{x}_{y}"));
            let triangle = json!({
                "vertices": corners, "uv_layers": {}, "corner_normals": null, "material_slot": null
            });
            (format!("t{x}_{y}"), triangle)
        })
        .collect();
    let mesh = json!({"vertices": vertices, "triangles": triangles, "material_slots": []});
    let asset: MeshAsset = serde_json::from_value(mesh).unwrap();
    let small = Scene::default();
    let mut large = small.clone();
    for i in 0..4 {
        let (id, asset) = (format!("m{i}"), asset.clone());
        SceneCommand::SetMeshAsset { id, asset }
            .apply(&mut large)
            .unwrap();
    }
    let time = |scene: &Scene| {
        let step = json!({"operation": "scene.advance", "input": {"seconds": 0}});
        let input = json!({"operations": vec![step; 100]});
        let start = Instant::now();
        let project = Some(Project::of(scene));
        operations()
            .call("batch.run", input, project, Options::default())
            .unwrap();
        start.elapsed()
    };
    let (small, large) = (time(&small), time(&large));
    // The whole scene is checked once at the start, which takes most of the second.
    assert!(
        large < small * 3 + Duration::from_secs(1),
        "{small:?} {large:?}"
    );
}

// ---- limits ----

#[test]
fn the_document_has_at_most_64_mib() {
    let folder = Folder::empty();
    let file = folder.inside("project.json");
    let limit = 64 * MIB as usize;
    // A note that leaves 1000 bytes.
    let mut document = folder.document();
    document["annotations"] = json!([{"entity": null, "position": [0.0, 0.0, 0.0], "text": "@"}]);
    let text = canonical(&document);
    let filler = "x".repeat(limit - 1000 - text.len() + 1);
    let full = text.replace('@', &filler);
    assert_eq!(full.len(), limit - 1000);
    fs::write(&file, &full).unwrap();
    let error = folder.fails(ROOM, "annotation.add", note(&"y".repeat(1000)));
    assert_eq!(error, pair("limit.exceeded", ""));
    // Spaces are permitted, so the size alone decides here.
    fs::write(&file, format!("{full}{}", " ".repeat(1000))).unwrap();
    assert_eq!(folder.info()["document_bytes"], limit);
    fs::write(&file, format!("{full}{}", " ".repeat(1001))).unwrap();
    let error = folder.fails(ROOM, "project.info", json!({}));
    assert_eq!(error, pair("limit.exceeded", ""));
}

#[test]
fn an_asset_and_an_old_scene_file_have_at_most_1_gib() {
    let folder = with_meshes();
    let asset = folder.asset_file("seat");
    let old = folder.path("old.json");
    // Files without content take no space, and a reader would notice them by the size alone.
    for path in [&asset, &old] {
        let file = File::create(path).unwrap();
        file.set_len(1024 * MIB + 1).unwrap();
    }
    let start = Instant::now();
    let error = folder.fails(ROOM, "scene.inspect", json!({"mesh": "seat"}));
    let name = asset.file_name().unwrap().to_str().unwrap();
    assert_eq!(error, pair("limit.exceeded", &format!("/assets/{name}")));
    let error = folder.fails("new.formora", "project.migrate", json!({"file": old}));
    assert_eq!(error, pair("limit.exceeded", "/file"));
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "the content was read"
    );
}

// ---- outputs ----

#[test]
fn an_export_never_writes_into_the_project() {
    let folder = with_meshes();
    fs::create_dir(folder.path("beside")).unwrap();
    let mut inside = vec![
        format!("{ROOM}/a.usda"),
        format!("./beside/../{ROOM}/a.usda"),
        format!("{ROOM}/assets/a.usda"),
        format!("{ROOM}/absent/a.usda"),
        format!("{ROOM}/assets/../a.usda"),
    ];
    if cfg!(unix) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(folder.path(ROOM), folder.path("link")).unwrap();
        inside.push("link/a.usda".into());
    }
    for output in &inside {
        for overwrite in ["true", "false"] {
            let command = ["usd", "export", "--project", ROOM, "--overwrite", overwrite];
            let error = folder.cli_fails(&[&command[..], &["--output", output]].concat());
            let found = (&error["code"], &error["path"]);
            assert_eq!(
                found,
                (&json!("usd.output_is_source"), &json!("/output")),
                "{output}"
            );
        }
        let png = output.replace("usda", "png");
        let command = ["render", "image", "--project", ROOM, "--output", &png];
        let error = folder.cli_fails(&command);
        let found = (&error["code"], &error["path"]);
        assert_eq!(found, (&json!("input.invalid"), &json!("/output")), "{png}");
    }
    let error = folder.cli_fails(&["usd", "export", "--project", ROOM, "--output", ROOM]);
    assert_eq!(error["path"], "/output");
    // A folder whose name only starts the same is outside.
    fs::create_dir(folder.path("room.formora2")).unwrap();
    for output in ["room.formora2/a.usda", "beside/a.usda", "a.usda"] {
        folder.cli_ok(&["usd", "export", "--project", ROOM, "--output", output]);
    }
}

// ---- names ----

#[cfg(unix)]
#[test]
fn a_project_is_found_through_a_link_and_with_a_slash() {
    let folder = Folder::empty();
    std::os::unix::fs::symlink(ROOM, folder.path("link")).unwrap();
    folder.on("link", "scene.create", cube("a"));
    folder.on("room.formora/", "scene.create", cube("b"));
    assert_eq!(folder.document()["revision"], 2);
    // Both names have one lock.
    let lock = File::create(folder.inside(".lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    let error = folder.fails("link", "scene.create", cube("c"));
    assert_eq!(error, pair("project.locked", ""));
}

#[test]
fn the_help_and_the_reference_speak_of_a_folder() {
    let folder = Folder::new();
    let help = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(arguments)
            .current_dir(&folder.0)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    for arguments in [
        &["scene", "create", "--help"][..],
        &["project", "init", "--help"],
        &["undo", "--help"],
        &["ops", "run", "--help"],
        &["--help"],
    ] {
        let text = help(arguments);
        assert!(text.contains("--project FOLDER"), "{arguments:?}: {text}");
        assert!(!text.contains("--project FILE"), "{arguments:?}: {text}");
    }
    let reference = formora::operations::reference(operations());
    assert!(reference.contains("--project room.formora"));
    assert!(!reference.contains("--project room.json"));
    let described = folder.cli_ok(&["ops", "describe", "project.init"]);
    assert_eq!(described["result"]["project"], "new");
    assert_eq!(described["result"]["effect"], "edit");
}
