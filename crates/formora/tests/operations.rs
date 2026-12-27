//! Operations through the binary, as docs/operations.md describes them.
use formora::operation::{Effect, Operation, ProjectUse};
use formora::operations::{reference, registry};
use formora::scene::Scene;
use formora::schema::check;
use formora_core::files::FileLock;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// The result envelope, exit codes, dry runs, expected revisions, batches and aliases.
#[path = "operations/contract.rs"]
mod contract;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The project of [`Workspace::room`], and that of [`Workspace::empty`].
const ROOM: &str = "room.formora";
const NEW: &str = "new.formora";

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// A new copy of `tests/fixtures`, in which the binary runs.
struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-operations-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        copy(&Path::new(ROOT).join("tests/fixtures"), &path);
        Self(path)
    }

    /// With an empty project.
    fn empty() -> Self {
        let workspace = Self::new();
        workspace.store(NEW, &json!(Scene::default()));
        workspace
    }

    /// With the demo room as a project, and as the scene file `room.json` of the old commands.
    fn room() -> Self {
        let workspace = Self::new();
        let room = formora::scene::room_demo().unwrap();
        room.save(&workspace.path("room.json")).unwrap();
        workspace.store(ROOM, &json!(room));
        workspace
    }

    /// Makes or replaces a project. The scene has no mesh asset, and it can break a rule.
    /// The document is written here and not by `project.init`, so that these tests do not
    /// depend on it. This is all that a project needs.
    fn store(&self, project: &str, scene: &Value) {
        let mut document = scene.clone();
        assert!(document.get("mesh_assets").is_none());
        document["schema_version"] = json!(2);
        std::fs::create_dir_all(self.path(project)).unwrap();
        std::fs::write(self.document_path(project), document.to_string()).unwrap();
    }

    fn document_path(&self, project: &str) -> PathBuf {
        self.path(project).join("project.json")
    }

    /// The exact bytes of the document of a project.
    fn stored(&self, project: &str) -> Vec<u8> {
        std::fs::read(self.document_path(project)).unwrap()
    }

    /// Holds the lock of a project as another writer does.
    /// It ends with the value: closing the file is not enough while another test starts a
    /// process, which has the file open for a moment.
    fn lock(&self, project: &str) -> FileLock {
        FileLock::take(&self.path(project).join(".lock")).unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.path(name)).unwrap()
    }

    /// The scene of a project, with its meshes.
    #[track_caller]
    fn scene(&self, project: &str) -> Scene {
        let answer = self.run("scene.inspect", project, &json!({}));
        serde_json::from_value(answer["result"]["scene"].clone()).unwrap()
    }

    /// The scene of the old commands.
    fn old_scene(&self) -> Scene {
        Scene::load(&self.path("room.json")).unwrap()
    }

    fn formora(&self, arguments: &[&str], input: &[u8]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(arguments)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // The binary may stop reading, and it may write before it has read everything.
        std::thread::scope(|scope| {
            scope.spawn(move || stdin.write_all(input));
            child.wait_with_output().unwrap()
        })
    }

    /// The one JSON document on standard output.
    #[track_caller]
    fn answer(&self, arguments: &[&str], input: &[u8], exit: i32) -> Value {
        let output = self.formora(arguments, input);
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{arguments:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("standard output is one JSON document")
    }

    #[track_caller]
    fn ok(&self, arguments: &[&str]) -> Value {
        let answer = self.answer(arguments, b"", 0);
        assert_eq!(answer["ok"], true, "{answer}");
        answer
    }

    /// `ops run` with an input that succeeds.
    #[track_caller]
    fn run(&self, name: &str, project: &str, input: &Value) -> Value {
        let arguments = ["ops", "run", name, "--project", project, "--input", "-"];
        self.answer(&arguments, input.to_string().as_bytes(), 0)
    }

    /// The error of a call, after a check that the call changed no file.
    #[track_caller]
    fn error(&self, arguments: &[&str], input: &[u8]) -> Value {
        let before = self.files();
        let answer = self.answer(arguments, input, 1);
        assert_eq!(answer["ok"], false, "{answer}");
        assert!(answer.get("result").is_none(), "{answer}");
        assert!(!answer["error"]["message"].as_str().unwrap().is_empty());
        for field in ["path", "hint"] {
            assert!(answer["error"][field].is_string(), "{answer}");
        }
        assert!(self.files() == before, "{arguments:?} changed a file");
        answer["error"].clone()
    }

    #[track_caller]
    fn run_error(&self, name: &str, project: &str, input: &Value, code: &str, path: &str) -> Value {
        let arguments = ["ops", "run", name, "--project", project, "--input", "-"];
        let error = self.error(&arguments, input.to_string().as_bytes());
        assert_eq!(error["code"], code, "{input}: {error}");
        assert_eq!(error["path"], path, "{input}: {error}");
        error
    }

    /// A command line that is wrong: `cli.usage` on standard output, and the reason
    /// on standard error.
    #[track_caller]
    fn usage(&self, arguments: &[&str]) -> String {
        let output = self.formora(arguments, b"");
        assert_eq!(output.status.code(), Some(64), "{arguments:?}: {output:?}");
        let answer: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{arguments:?}: {error}: {output:?}"));
        assert_eq!(answer["ok"], false, "{answer}");
        assert_eq!(answer["error"]["code"], "cli.usage", "{answer}");
        assert_eq!(answer["error"]["path"], "", "{answer}");
        assert!(answer.get("operation").is_some(), "{answer}");
        assert!(!answer["error"]["message"].as_str().unwrap().is_empty());
        String::from_utf8(output.stderr).unwrap()
    }

    /// Every file but the locks, with its content.
    fn files(&self) -> BTreeSet<(PathBuf, Vec<u8>)> {
        fn collect(folder: &Path, files: &mut BTreeSet<(PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(&path, files);
                } else if !path.to_str().unwrap().ends_with("lock") {
                    let content = std::fs::read(&path).unwrap();
                    files.insert((path, content));
                }
            }
        }
        let mut files = BTreeSet::new();
        collect(&self.0, &mut files);
        files
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn repository_file(path: &str) -> String {
    let path = Path::new(ROOT).join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn sorted_names() -> Vec<String> {
    let registry = registry().unwrap();
    registry.iter().map(|o| o.name().to_owned()).collect()
}

// ---- the registry of the binary ----

#[test]
fn the_registry_has_no_mistakes() {
    assert_eq!(registry().unwrap().audit(), Vec::<String>::new());
}

/// The steps of one example. Returns false if this machine or build cannot draw.
fn run_example(operation: &Operation, index: usize) -> bool {
    let name = operation.name();
    let example = &operation.examples()[index];
    if name == "play.window" || name == "view.open" {
        assert_eq!(check(&operation.input_schema(), &example.input), Ok(()));
        return false;
    }
    let workspace = Workspace::empty();
    for step in &example.after {
        workspace.run(&step.operation, NEW, &step.input);
    }
    if name == "merge.resolve" {
        workspace.run("scene.create", NEW, &json!({"id": "box", "kind": "cube"}));
        let mut doc: Value = serde_json::from_slice(&workspace.stored(NEW)).unwrap();
        doc["conflicts"] = json!({
            "/entities/box/transform/translation": {
                "path": "/entities/box/transform/translation",
                "kind": "modify_modify",
                "base": [0.0, 0.0, 0.0],
                "ours": [1.0, 0.0, 0.0],
                "theirs": [2.0, 0.0, 0.0]
            }
        });
        std::fs::write(
            workspace.document_path(NEW),
            serde_json::to_vec_pretty(&doc).unwrap(),
        )
        .unwrap();
    }
    if matches!(name, "package.verify" | "package.run") {
        let target = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "macos-aarch64"
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            "macos-x86_64"
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            "windows-x86_64"
        } else {
            "linux-x86_64"
        };
        workspace.run(
            "package.build",
            NEW,
            &json!({"target": target, "output": "pkg"}),
        );
    }
    if name == "profile.compare" {
        workspace.run(
            "profile.run",
            NEW,
            &json!({"ticks": 0, "frames": 0, "output": "a.json", "overwrite": true}),
        );
        workspace.run(
            "profile.run",
            NEW,
            &json!({"ticks": 0, "frames": 0, "output": "b.json", "overwrite": true}),
        );
    }
    if name == "bench.compare" {
        let out = workspace.formora(
            &["ops", "run", "bench.run", "--input", "-"],
            json!({"suite": "quick", "samples": 1, "output": "old.json", "overwrite": true})
                .to_string()
                .as_bytes(),
        );
        assert_eq!(out.status.code(), Some(0), "fixture bench.run: {out:?}");
        std::fs::copy(workspace.path("old.json"), workspace.path("bench.json")).unwrap();
    }
    assert_eq!(check(&operation.input_schema(), &example.input), Ok(()));
    let mut example_input = example.input.clone();
    if name == "package.build" {
        let target = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "macos-aarch64"
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            "macos-x86_64"
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            "windows-x86_64"
        } else {
            "linux-x86_64"
        };
        if let Some(obj) = example_input.as_object_mut() {
            obj.insert("target".into(), json!(target));
        }
    }
    let mut arguments = vec!["ops", "run", name, "--input", "-"];
    let makes_project = json!(operation.project()) == "new";
    if makes_project {
        arguments.extend(["--project", "made.formora"]);
    } else if operation.project() != ProjectUse::None {
        arguments.extend(["--project", NEW]);
    }
    let before = workspace.stored(NEW);
    let output = workspace.formora(&arguments, example_input.to_string().as_bytes());
    if name == "serve.run" {
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
        assert!(output.stdout.is_empty(), "{name}: {output:?}");
        assert!(
            workspace.stored(NEW) == before,
            "{name} changed the project"
        );
        return true;
    }
    let answer: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{name}: {error}: {output:?}"));
    let code = answer["error"]["code"].as_str().unwrap_or_default();
    if ["render.no_adapter", "render.unavailable"].contains(&code)
        || (["net.serve", "net.join"].contains(&name) && code == "net.timeout")
    {
        if ["render.no_adapter", "render.unavailable"].contains(&code)
            && formora::adapter::require_gpu_enabled()
            && (code == "render.no_adapter" || cfg!(feature = "preview"))
        {
            panic!("render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping {name}: {code}");
        }
        eprintln!("skipped an example of {name}: {code}");
        return false;
    }
    assert_eq!(output.status.code(), Some(0), "{name}: {answer}");
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["operation"], name);
    assert!(answer["warnings"].is_array());
    assert_eq!(check(&operation.output_schema(), &answer["result"]), Ok(()));
    if makes_project {
        let made = workspace.scene("made.formora");
        assert_eq!(answer["revision"], made.revision);
    } else if operation.effect() == Effect::Edit {
        let revision = serde_json::from_slice::<Value>(&before).unwrap()["revision"].clone();
        let expected = revision.as_u64().unwrap() + 1;
        assert_eq!(answer["revision"], expected);
        assert_eq!(workspace.scene(NEW).revision, expected);
    } else {
        assert!(
            workspace.stored(NEW) == before,
            "{name} changed the project"
        );
    }
    assert_eq!(
        answer.get("revision").is_some(),
        operation.project() != ProjectUse::None
    );
    true
}

#[test]
fn every_example_runs_in_a_new_project() {
    let registry = registry().unwrap();
    let operations: Vec<_> = registry.iter().collect();
    let next = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(operation) =
                    operations.get(next.fetch_add(1, Ordering::Relaxed) as usize)
                {
                    for index in 0..operation.examples().len() {
                        let ran = run_example(operation, index);
                        assert!(
                            ran || operation.domain() == "render"
                                || matches!(
                                    operation.name(),
                                    "play.window" | "view.open" | "net.serve" | "net.join"
                                )
                        );
                    }
                }
            });
        }
    });
}

#[test]
fn the_reference_is_the_generated_text() {
    let text = reference(&registry().unwrap());
    assert!(
        text == repository_file("docs/reference/operations.md"),
        "run: cargo run --locked -- ops reference > docs/reference/operations.md"
    );
    for name in sorted_names() {
        assert!(text.contains(&format!("\n### {name}\n")), "{name}");
    }
    for code in formora::error::Code::ALL {
        assert!(text.contains(&format!("`{code}`")), "{code}");
    }
    let output = Workspace::new().formora(&["ops", "reference"], b"");
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout == text.as_bytes());
}

// ---- discovery ----

#[test]
fn ops_list_has_every_operation_and_each_one_has_help() {
    let workspace = Workspace::new();
    let answer = workspace.ok(&["ops", "list"]);
    assert_eq!(answer["operation"], "ops.list");
    assert!(answer.get("revision").is_none());
    let listed = answer["result"]["operations"].as_array().unwrap();
    let registry = registry().unwrap();
    assert!(!registry.is_empty());
    assert_eq!(answer["result"]["total"], registry.len());
    let names: Vec<_> = listed.iter().map(|o| o["name"].as_str().unwrap()).collect();
    assert_eq!(names, sorted_names());
    for (operation, listed) in registry.iter().zip(listed) {
        assert_eq!(listed["summary"], operation.summary());
        assert_eq!(listed["effect"], json!(operation.effect()));
        let hyphens = operation.verb().replace('_', "-");
        let output = workspace.formora(&[operation.domain(), &hyphens, "--help"], b"");
        assert_eq!(output.status.code(), Some(0), "{}", operation.name());
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(help.contains(operation.summary()), "{help}");
        assert!(help.contains("--input"), "{help}");
        assert_eq!(
            help.contains("--project"),
            operation.project() != ProjectUse::None,
            "{help}"
        );
        let schema = operation.input_schema();
        for field in schema["properties"].as_object().into_iter().flatten() {
            let flag = format!("--{}", field.0.replace('_', "-"));
            assert!(help.contains(&flag), "{flag}: {help}");
        }
    }
}

#[test]
fn a_domain_has_help_with_its_verbs() {
    let output = Workspace::new().formora(&["mesh", "--help"], b"");
    assert_eq!(output.status.code(), Some(0));
    let help = String::from_utf8(output.stdout).unwrap();
    for verb in ["delete-asset", "set-asset", "set-vertices"] {
        assert!(help.contains(verb), "{help}");
    }
    assert!(!help.contains("set-transform"), "{help}");
}

#[test]
fn ops_list_repeats_every_byte() {
    let workspace = Workspace::new();
    for arguments in [
        &["ops", "list"][..],
        &["ops", "list", "--search", "scene"],
        &["ops", "describe", "scene.create"],
    ] {
        let first = workspace.formora(arguments, b"").stdout;
        assert!(!first.is_empty());
        assert!(first == workspace.formora(arguments, b"").stdout);
    }
}

#[test]
fn ops_list_filters_and_limits() {
    let workspace = Workspace::new();
    let names = |arguments: &[&str]| -> (u64, Vec<String>) {
        let result = workspace.ok(&[&["ops", "list"], arguments].concat())["result"].clone();
        let listed = result["operations"].as_array().unwrap();
        let names = listed.iter().map(|o| o["name"].as_str().unwrap().into());
        (result["total"].as_u64().unwrap(), names.collect())
    };
    let doors = ["door.create", "door.set_duration", "door.trigger"];
    assert_eq!(
        names(&["--domain", "door"]),
        (3, doors.map(String::from).to_vec())
    );
    assert_eq!(names(&["--domain", "doors"]), (0, vec![]));
    let (total, listed) = names(&["--domain", "door", "--limit", "2"]);
    assert_eq!((total, listed.len()), (3, 2));
    let (_, listed) = names(&["--search", "Set Transform"]);
    assert_eq!(listed[0], "scene.set_transform");
    // `parent` is a field of scene.create.
    let (_, listed) = names(&["--domain", "scene", "--search", "parent"]);
    assert!(listed.contains(&"scene.create".into()), "{listed:?}");
    // Each name has an "e" or its summary has one, so only the default limit cuts the list.
    let (total, listed) = names(&["--search", "e"]);
    assert!(total > 20, "{total}");
    assert_eq!(listed.len(), 20);
    for limit in ["0", "1001"] {
        let error = workspace.error(&["ops", "list", "--limit", limit], b"");
        assert_eq!(
            (&error["code"], &error["path"]),
            (&json!("input.invalid"), &json!("/limit"))
        );
    }
}

#[test]
fn ops_describe_has_the_schemas_the_units_the_defaults_and_the_examples() {
    let workspace = Workspace::new();
    let answer = workspace.ok(&["ops", "describe", "scene.create"]);
    assert_eq!(answer["operation"], "ops.describe");
    let result = &answer["result"];
    assert_eq!(result["name"], "scene.create");
    assert_eq!(result["effect"], "edit");
    assert_eq!(result["project"], "required");
    assert!(!result["summary"].as_str().unwrap().is_empty());
    let input = &result["input"];
    assert_eq!(input["additionalProperties"], false);
    assert_eq!(input["required"], json!(["id", "kind"]));
    for (field, unit) in [("size", "metres"), ("vertical_fov_degrees", "degrees")] {
        let description = input["properties"][field]["description"].as_str().unwrap();
        assert!(description.to_lowercase().contains(unit), "{description}");
    }
    assert!(result["output"].is_object());
    let example = &result["examples"][0];
    assert_eq!(check(input, &example["input"]), Ok(()));
    assert!(example["after"].is_array());
    let same = workspace.ok(&[
        "ops",
        "run",
        "ops.describe",
        "--input",
        r#"{"name":"scene.create"}"#,
    ]);
    assert_eq!(same, answer);
    let same = workspace.ok(&["ops", "describe", "--name", "scene.create"]);
    assert_eq!(same, answer);
    let without = workspace.ok(&["ops", "describe", "model.schema"]);
    assert_eq!(without["result"]["project"], "none");
}

#[test]
fn an_unknown_operation_gets_the_closest_name() {
    let workspace = Workspace::room();
    let answer = workspace.answer(&["ops", "describe", "scene.creat"], b"", 1);
    assert_eq!(answer["operation"], "ops.describe");
    assert_eq!(answer["error"]["code"], "op.not_found");
    assert_eq!(answer["error"]["path"], "/name");
    assert!(
        answer["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("scene.create")
    );
    let answer = workspace.answer(&["ops", "run", "scene.creat", "--project", ROOM], b"", 1);
    assert_eq!(answer["operation"], "scene.creat");
    assert_eq!(answer["error"]["code"], "op.not_found");
    assert_eq!(answer["error"]["path"], "/operation");
    assert!(
        answer["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("scene.create")
    );
}

// ---- one operation, two command lines ----

#[test]
fn flags_and_json_make_the_same_project() {
    let vertices = r#"{"a":[0,0,0],"b":[1,0,0],"c":[0,1,0]}"#;
    let triangle = r#"{"t":{"vertices":["a","b","c"],"uv_layers":{},"corner_normals":null,"material_slot":null}}"#;
    let asset = format!(r#"{{"vertices":{vertices},"triangles":{triangle},"material_slots":[]}}"#);
    let red = json!({"id": "red", "base_color": [1, 0, 0, 1], "roughness": 0.5, "metallic": 0});
    let steps: Vec<(&str, Value, Vec<&str>)> = vec![
        (
            "material.set",
            red,
            vec![
                "--id",
                "red",
                "--base-color",
                "1,0,0,1",
                "--roughness",
                "0.5",
                "--metallic",
                "0",
            ],
        ),
        (
            "scene.create",
            json!({"id": "floor", "kind": "cube", "size": [4, 3, 0.1], "translation": [0, 0, -0.05], "material": "red"}),
            vec![
                "--id",
                "floor",
                "--kind",
                "cube",
                "--size",
                "4,3,0.1",
                "--translation",
                "0,0,-0.05",
                "--material",
                "red",
            ],
        ),
        (
            "scene.set_transform",
            json!({"id": "floor", "translation": [-1, 0, 1e-3], "rotation_euler_degrees": [0, 0, 90]}),
            vec![
                "--id",
                "floor",
                "--translation",
                "-1,0,1e-3",
                "--rotation-euler-degrees",
                "0,0,90",
            ],
        ),
        (
            "mesh.set_asset",
            json!({"mesh": "tri", "asset": serde_json::from_str::<Value>(&asset).unwrap()}),
            vec!["--mesh", "tri", "--asset", &asset],
        ),
        (
            "mesh.set_vertices",
            json!({"mesh": "tri", "positions": {"b": [2, 0, 0]}}),
            vec!["--mesh", "tri", "--positions", r#"{"b":[2,0,0]}"#],
        ),
        (
            "door.create",
            json!({"id": "door", "entity": "floor", "closed_rotation": [0, 0, 0, 1], "open_rotation": [0, 0, 1, 0], "duration_seconds": 2}),
            vec![
                "--id",
                "door",
                "--entity",
                "floor",
                "--closed-rotation",
                "0,0,0,1",
                "--open-rotation",
                "[0,0,1,0]",
                "--duration-seconds",
                "2",
            ],
        ),
        (
            "door.trigger",
            json!({"id": "door", "open": true}),
            // A flag alone means true, also before another flag.
            vec!["--open", "--id", "door"],
        ),
        (
            "door.trigger",
            json!({"id": "door", "open": false}),
            vec!["--open", "false", "--id", "door"],
        ),
        (
            "annotation.add",
            // Text stays text, also when it looks like something else.
            json!({"text": "12,5 {x}", "entity": "floor", "position": [0, 0, 1]}),
            vec![
                "--text",
                "12,5 {x}",
                "--entity",
                "floor",
                "--position",
                "0,0,1",
            ],
        ),
    ];
    let (flags, input) = (Workspace::empty(), Workspace::empty());
    for (name, value, arguments) in &steps {
        let (domain, verb) = name.split_once('.').unwrap();
        let verb = verb.replace('_', "-");
        let command = [&[domain, &verb, "--project", NEW], &arguments[..]].concat();
        let answer = flags.ok(&command);
        assert_eq!(answer, input.run(name, NEW, value), "{name}");
        assert_eq!(answer["operation"], *name);
        assert!(flags.stored(NEW) == input.stored(NEW), "{name}");
    }
    let scene = flags.scene(NEW);
    assert_eq!(scene.revision, steps.len() as u64);
    assert_eq!(scene.annotations[0].text, "12,5 {x}");
    assert!(!scene.doors["door"].target_open);
}

#[test]
fn a_list_of_texts_is_separated_by_commas() {
    let workspace = Workspace::room();
    for (file, ids) in [
        ("a.usda", "floor,camera"),
        ("b.usda", r#"["floor","camera"]"#),
    ] {
        let answer = workspace.ok(&[
            "usd",
            "export",
            "--project",
            ROOM,
            "--output",
            file,
            "--ids",
            ids,
        ]);
        assert_eq!(answer["result"]["entities"], 2, "{answer}");
    }
    assert!(workspace.read("a.usda") == workspace.read("b.usda"));
}

#[test]
fn input_comes_from_the_argument_a_file_or_standard_input_and_flags_replace_fields() {
    let workspace = Workspace::empty();
    let input = r#"{"id":"a","kind":"cube","size":[4,3,0.1]}"#;
    std::fs::write(workspace.path("input.json"), input).unwrap();
    for (id, source, stdin) in [
        ("a", input, ""),
        ("b", "input.json", ""),
        ("c", "@input.json", ""),
        ("d", "-", input),
    ] {
        let arguments = [
            "scene",
            "create",
            "--project",
            NEW,
            "--input",
            source,
            "--id",
            id,
            "--size",
            "1,2,3",
        ];
        let answer = workspace.answer(&arguments, stdin.as_bytes(), 0);
        assert_eq!(answer["result"], json!({"id": id}));
        // A flag replaces the whole field.
        let entity = json!(workspace.scene(NEW).entities[id]);
        assert_eq!(
            entity["content"]["geometry"]["size"],
            json!([1.0, 2.0, 3.0])
        );
    }
}

// ---- wrong calls ----

#[test]
fn a_field_too_many_changes_nothing() {
    let workspace = Workspace::room();
    let unknown = "input.unknown_field";
    let input = json!({"id": "a", "kind": "empty", "colour": 1});
    workspace.run_error("scene.create", ROOM, &input, unknown, "/colour");
    let input = json!({"id": "a", "knid": "empty"});
    let error = workspace.run_error("scene.create", ROOM, &input, unknown, "/knid");
    assert!(error["hint"].as_str().unwrap().contains("kind"), "{error}");
    let transform = json!({"translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scal": [1, 1, 1]});
    let input = json!({"id": "floor", "transform": transform});
    let path = "/transform/scal";
    workspace.run_error("scene.set_transform", ROOM, &input, unknown, path);
    let input = json!({"seconds": 1, "a/b": 1});
    workspace.run_error("scene.advance", ROOM, &input, unknown, "/a~1b");
}

#[test]
fn a_wrong_value_names_its_field() {
    let workspace = Workspace::room();
    let invalid = "input.invalid";
    for (name, input, path) in [
        ("scene.create", json!({"kind": "cube"}), "/id"),
        (
            "scene.create",
            json!({"id": "a", "kind": "sphere"}),
            "/kind",
        ),
        ("scene.create", json!({"id": "a b", "kind": "empty"}), "/id"),
        ("scene.create", json!({"id": "", "kind": "empty"}), "/id"),
        (
            "scene.create",
            json!({"id": "a".repeat(129), "kind": "empty"}),
            "/id",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "cube", "size": [1, 1]}),
            "/size",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "plane", "size": [1, 1, 1]}),
            "/size",
        ),
        ("scene.create", json!({"id": "a", "kind": "mesh"}), "/mesh"),
        // Fields of another kind.
        (
            "scene.create",
            json!({"id": "a", "kind": "empty", "size": [1, 1, 1]}),
            "/size",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "cube", "near": 1}),
            "/near",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "camera", "color": [1, 1, 1]}),
            "/color",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "light", "material": "x"}),
            "/material",
        ),
        (
            "scene.set_transform",
            json!({"id": "floor", "rotation": [0, 0, 0, 1], "rotation_euler_degrees": [0, 0, 0]}),
            "/rotation_euler_degrees",
        ),
        (
            "scene.set_transform",
            json!({"id": "floor", "rotation": [0, 0, 0, 2]}),
            "/rotation",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "empty", "rotation": [0, 0, 0, 0]}),
            "/rotation",
        ),
        (
            "door.create",
            json!({"id": "a", "entity": "floor", "closed_rotation": [0, 0, 0, 0], "open_rotation": [0, 0, 1, 0], "duration_seconds": 1}),
            "/closed_rotation",
        ),
        (
            "door.create",
            json!({"id": "a", "entity": "floor", "closed_rotation": [0, 0, 0, 1], "open_rotation": [0, 0, 1, 1], "duration_seconds": 1}),
            "/open_rotation",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "camera", "near": 10, "far": 1}),
            "/far",
        ),
        // The default of far is 1000.
        (
            "scene.create",
            json!({"id": "a", "kind": "camera", "near": 1000}),
            "/near",
        ),
        (
            "door.trigger",
            json!({"id": "front_door", "open": "yes"}),
            "/open",
        ),
        ("scene.advance", json!({"seconds": null}), "/seconds"),
    ] {
        workspace.run_error(name, ROOM, &input, invalid, path);
    }
    let full = json!({"translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1]});
    let input = json!({"id": "floor", "scale": [1, 1, 1], "transform": full});
    workspace.run_error("scene.set_transform", ROOM, &input, invalid, "/transform");
    // The same through a flag.
    for (flag, value, path) in [
        ("--size", "1,x,1", "/size/1"),
        ("--size", "1,,1", "/size/1"),
        ("--transform", "{", "/transform"),
    ] {
        let arguments = [
            "scene",
            "create",
            "--project",
            ROOM,
            "--id",
            "a",
            "--kind",
            "cube",
            flag,
            value,
        ];
        let error = workspace.error(&arguments, b"");
        assert_eq!(
            (&error["code"], &error["path"]),
            (&json!(invalid), &json!(path)),
            "{value}"
        );
    }
}

#[test]
fn an_unknown_target_names_its_field() {
    let workspace = Workspace::room();
    for (name, input, code, path) in [
        (
            "scene.delete",
            json!({"id": "ghost"}),
            "entity.not_found",
            "/id",
        ),
        (
            "scene.inspect",
            json!({"id": "ghost"}),
            "entity.not_found",
            "/id",
        ),
        (
            "scene.inspect",
            json!({"mesh": "ghost"}),
            "mesh.not_found",
            "/mesh",
        ),
        (
            "scene.set_transform",
            json!({"id": "ghost"}),
            "entity.not_found",
            "/id",
        ),
        (
            "scene.set_active_camera",
            json!({"id": "ghost"}),
            "entity.not_found",
            "/id",
        ),
        (
            "scene.create",
            json!({"id": "floor", "kind": "empty"}),
            "entity.exists",
            "/id",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "empty", "parent": "ghost"}),
            "entity.not_found",
            "/parent",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "mesh", "mesh": "ghost"}),
            "mesh.not_found",
            "/mesh",
        ),
        (
            "mesh.delete_asset",
            json!({"mesh": "ghost"}),
            "mesh.not_found",
            "/mesh",
        ),
        (
            "mesh.set_vertices",
            json!({"mesh": "ghost", "positions": {"a": [0, 0, 0]}}),
            "mesh.not_found",
            "/mesh",
        ),
        (
            "door.trigger",
            json!({"id": "ghost", "open": true}),
            "door.not_found",
            "/id",
        ),
        (
            "door.set_duration",
            json!({"id": "ghost", "duration_seconds": 1}),
            "door.not_found",
            "/id",
        ),
        (
            "door.create",
            json!({"id": "front_door", "entity": "floor", "closed_rotation": [0, 0, 0, 1], "open_rotation": [0, 0, 1, 0], "duration_seconds": 1}),
            "door.exists",
            "/id",
        ),
        (
            "annotation.add",
            json!({"text": "a", "entity": "ghost"}),
            "entity.not_found",
            "/entity",
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "cube", "material": "ghost"}),
            "material.not_found",
            "/material",
        ),
        (
            "scene.delete",
            json!({"id": "camera"}),
            "scene.in_use",
            "/id",
        ),
        (
            "scene.delete",
            json!({"id": "door_hinge"}),
            "scene.has_children",
            "/id",
        ),
        // The scene format refuses a camera that is not one.
        (
            "scene.set_active_camera",
            json!({"id": "floor"}),
            "scene.invalid",
            "",
        ),
    ] {
        workspace.run_error(name, ROOM, &input, code, path);
    }
}

#[test]
fn a_message_never_repeats_a_long_name() {
    let workspace = Workspace::room();
    let mesh = json!({"vertices": {"a": [0, 0, 0], "b": [1, 0, 0], "c": [0, 1, 0]},
        "triangles": {"f": {"vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": null,
            "material_slot": null}}, "material_slots": []});
    let seat = json!({"mesh": "seat", "asset": mesh});
    workspace.run("mesh.set_asset", ROOM, &seat);
    let long = "x".repeat(100_000);
    let turn = json!([0, 0, 0, 1]);
    for (name, input) in [
        ("scene.delete", json!({"id": long})),
        ("scene.inspect", json!({"id": long})),
        ("scene.inspect", json!({"mesh": long})),
        ("scene.set_transform", json!({"id": long})),
        ("scene.set_active_camera", json!({"id": long})),
        (
            "scene.create",
            json!({"id": "a", "kind": "empty", "parent": long}),
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "mesh", "mesh": long}),
        ),
        (
            "scene.create",
            json!({"id": "a", "kind": "cube", "material": long}),
        ),
        ("mesh.delete_asset", json!({"mesh": long})),
        (
            "mesh.set_vertices",
            json!({"mesh": "seat", "positions": {long.as_str(): [0, 0, 0]}}),
        ),
        ("door.trigger", json!({"id": long, "open": true})),
        (
            "door.create",
            json!({"id": "a", "entity": long, "closed_rotation": turn, "open_rotation": turn, "duration_seconds": 1}),
        ),
        ("annotation.add", json!({"text": "a", "entity": long})),
        ("usd.export", json!({"output": "a.usda", "ids": [long]})),
        ("scene.reparent", json!({"id": long})),
        ("scene.rename", json!({"id": long, "name": "a"})),
        ("scene.duplicate", json!({"id": long, "new_id": "a"})),
        (
            "scene.create",
            json!({"id": "a", "kind": "instance", "collection": long}),
        ),
        ("collection.delete", json!({"id": long})),
        (
            "collection.set_visible",
            json!({"id": long, "visible": true}),
        ),
        ("collection.link", json!({"id": long, "add": ["floor"]})),
        ("scene.query", json!({"where": {"collection": long}})),
        ("scene.query", json!({"where": {"parent": long}})),
        ("scene.query", json!({"where": {"material": long}})),
        (
            "scene.query",
            json!({"where": {"referenced_by": format!("entity/{long}")}}),
        ),
    ] {
        let arguments = ["ops", "run", name, "--project", ROOM, "--input", "-"];
        let error = workspace.error(&arguments, input.to_string().as_bytes());
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("xxx"), "{name}: {message}");
        assert!(
            message.len() < 300,
            "{name}: a message of {} bytes",
            message.len()
        );
    }
    // The scene format makes this message, and it can have several names.
    let asset = json!({"vertices": {"a": [0, 0, 0], "b": [1, 0, 0]}, "material_slots": [], "triangles": {"f": {
        "vertices": ["a", "b", long], "uv_layers": {}, "corner_normals": null, "material_slot": null
    }}});
    let input = json!({"mesh": "seat", "asset": asset});
    let error = workspace.run_error("mesh.set_asset", ROOM, &input, "scene.invalid", "");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("xxx") && message.len() < 1100, "{message}");
    let repeated = format!(r#"{{"{long}": 1, "{long}": 2}}"#);
    let arguments = ["ops", "run", "ops.list", "--input", "-"];
    let error = workspace.error(&arguments, repeated.as_bytes());
    assert!(error["message"].as_str().unwrap().len() < 300);
}

#[test]
fn a_wrong_command_line_exits_with_64() {
    let workspace = Workspace::room();
    let project = ["--project", ROOM];
    for (arguments, word) in [
        (vec!["ops"], "ops"),
        (vec!["ops", "explode"], "explode"),
        (vec!["ops", "run"], "operation"),
        (vec!["ops", "describe"], "name"),
        (vec!["scenes", "create"], "scenes"),
        (vec!["mesh"], "mesh"),
        (vec!["mesh", "explode"], "explode"),
        // Names on the command line have hyphens.
        (vec!["scene", "set_transform"], "set_transform"),
        (vec!["scene", "create", "--id", "a"], "--project"),
        (
            vec!["ops", "run", "scene.create", "--input", "{}"],
            "--project",
        ),
        (vec!["model", "schema", "--project", ROOM], "--project"),
        (
            vec!["ops", "run", "model.schema", "--project", ROOM],
            "--project",
        ),
        (vec!["ops", "run", "ops.list", "--limit", "1"], "--limit"),
        (
            [&["scene", "create"], &project[..], &["--colour", "red"]].concat(),
            "--colour",
        ),
        (
            [
                &["scene", "create"],
                &project[..],
                &["--id", "a", "--id", "b"],
            ]
            .concat(),
            "--id",
        ),
        (
            [&["scene", "create"], &project[..], &["--id"]].concat(),
            "--id",
        ),
        (
            [
                &["scene", "create"],
                &project[..],
                &["--id", "--kind", "empty"],
            ]
            .concat(),
            "--id",
        ),
        (
            [&["scene", "create"], &project[..], &project[..]].concat(),
            "--project",
        ),
        (
            [&["scene", "create"], &project[..], &["stray"]].concat(),
            "stray",
        ),
    ] {
        let before = workspace.files();
        let reason = workspace.usage(&arguments);
        let first = reason.lines().next().unwrap_or_default();
        assert!(first.contains(word), "{arguments:?}: {reason}");
        assert!(workspace.files() == before);
    }
}

#[test]
fn bad_input_documents_have_a_code() {
    let workspace = Workspace::room();
    let arguments = ["scene", "create", "--project", ROOM, "--input"];
    let with = |source: &str, stdin: &[u8]| {
        let error = workspace.error(&[&arguments[..], &[source]].concat(), stdin);
        (
            error["code"].as_str().unwrap().to_owned(),
            error["path"].as_str().unwrap().to_owned(),
        )
    };
    let invalid = ("input.invalid".to_owned(), String::new());
    let deep = "[".repeat(200_000);
    for text in [
        "",
        "{",
        "[]",
        "null",
        "{} {}",
        r#"{"id":"a","id":"b","kind":"empty"}"#,
        r#"{"id":"a","kind":"cube","size":[1e999,1,1]}"#,
        &deep,
    ] {
        assert_eq!(with("-", text.as_bytes()), invalid, "{:.40}", text);
    }
    assert_eq!(with("-", b"\xff\xfe"), invalid);
    assert_eq!(with("absent.json", b""), invalid);
    assert_eq!(with(".", b""), invalid);
    assert_eq!(with("{", b""), invalid);
}

#[test]
fn an_input_has_at_most_16_mib() {
    const LIMIT: usize = 16 * 1024 * 1024;
    let workspace = Workspace::empty();
    let arguments = ["scene", "create", "--project", NEW, "--input", "-"];
    let mut input = br#"{"id":"a","kind":"empty"}"#.to_vec();
    input.resize(LIMIT + 1, b' ');
    let error = workspace.error(&arguments, &input);
    assert_eq!(
        (&error["code"], &error["path"]),
        (&json!("limit.exceeded"), &json!(""))
    );
    workspace.answer(&arguments, &input[..LIMIT], 0);
}

#[test]
fn random_bytes_never_panic() {
    // SplitMix64 with a fixed seed.
    let mut state = 125_u64;
    let mut next = move || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let workspace = Workspace::room();
    let arguments = [
        "ops",
        "run",
        "scene.create",
        "--project",
        ROOM,
        "--input",
        "-",
    ];
    let template = br#"{"id":"a","kind":"cube","size":[1,2,3]}"#;
    for round in 0..40 {
        let mut bytes: Vec<u8> = if round % 2 == 0 {
            (0..next() % 64).map(|_| next() as u8).collect()
        } else {
            template.to_vec()
        };
        if round % 2 == 1 {
            let at = next() as usize % bytes.len();
            bytes[at] = next() as u8;
        }
        let output = workspace.formora(&arguments, &bytes);
        let answer: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("{bytes:?}: {output:?}"));
        match output.status.code() {
            // A changed digit or letter can still be valid.
            Some(0) => assert_eq!(answer["ok"], true),
            Some(1) => assert!(answer["error"]["code"].is_string(), "{answer}"),
            code => panic!("exit {code:?} for {bytes:?}"),
        }
    }
}

// ---- the project ----

#[test]
fn a_project_that_cannot_be_used_has_a_code() {
    let workspace = Workspace::room();
    let document: Value = serde_json::from_slice(&workspace.stored(ROOM)).unwrap();
    let changed = |field: &str, value: Value| {
        let mut document = document.clone();
        document[field] = value;
        document.to_string()
    };
    for (project, text) in [
        ("text", "not JSON".to_owned()),
        ("blank", String::new()),
        ("list", "[]".to_owned()),
        ("surprise", changed("surprise", json!(1))),
        ("later", changed("schema_version", json!(3))),
        ("broken", changed("active_camera", json!("ghost"))),
    ] {
        std::fs::create_dir(workspace.path(project)).unwrap();
        std::fs::write(workspace.document_path(project), text).unwrap();
    }
    for (project, code) in [
        ("absent", "project.not_found"),
        ("absent/room", "project.not_found"),
        // A folder without a document, a file, and something in a file.
        ("model", "project.not_found"),
        ("room.json", "project.not_found"),
        ("room.json/room", "project.not_found"),
        ("text", "project.corrupt"),
        ("blank", "project.corrupt"),
        ("list", "project.corrupt"),
        ("surprise", "project.corrupt"),
        ("later", "schema.unsupported_version"),
        ("broken", "scene.invalid"),
    ] {
        workspace.run_error("scene.inspect", project, &json!({}), code, "");
        workspace.run_error("scene.advance", project, &json!({"seconds": 1}), code, "");
    }
    // Nothing may make a lock where there is no project.
    assert!(!workspace.path("absent").exists());
    assert!(!workspace.path("model/.lock").exists());
    // This operation exists to say what is broken.
    let arguments = ["scene", "diagnose", "--project", "broken"];
    let answer = workspace.answer(&arguments, b"", 2);
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["passed"], false);
    let error = &answer["result"]["checks"][1]["error"];
    assert_eq!(error["code"], "diagnose.invalid_scene", "{answer}");
}

#[test]
fn an_edit_waits_for_no_lock_and_a_query_needs_none() {
    let workspace = Workspace::room();
    let lock = workspace.lock(ROOM);
    let input = json!({"seconds": 1});
    workspace.run_error("scene.advance", ROOM, &input, "project.locked", "");
    workspace.run("scene.inspect", ROOM, &json!({"id": "floor"}));
    drop(lock);
    workspace.run("scene.advance", ROOM, &input);
}

// ---- what exists became operations ----

/// Every command of `scene apply` and the operation that replaces it.
#[test]
fn each_scene_command_has_an_operation_with_the_same_effect() {
    let polygons: Value =
        serde_json::from_str(&repository_file("tests/fixtures/polygon-asset.json")).unwrap();
    let vertex = polygons["vertices"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let transform = json!({
        "translation": [1, 2, 3],
        "rotation": {"kind": "euler", "angles": [0.1, 0.2, 0.3], "order": "zyx"},
        "scale": [1, 2, 1],
        "delta": {"translation": [0, 0, 1], "euler": [0, 0, 0.5], "quaternion_wxyz": [1, 0, 0, 0], "scale": [1, 1, 3]}
    });
    let placed = json!({"translation": [1, 2, 3], "rotation": [0, 0, 1, 0], "scale": [2, 2, 2]});
    let entity = |content: Value| json!({"name": "New", "parent": "floor", "transform": placed, "content": content});
    let material = json!({"base_color": [0.1, 0.2, 0.3, 1], "roughness": 0.4, "metallic": 1});
    let steps = [
        (
            json!({"operation": "set_mesh_asset", "id": "plates", "asset": polygons}),
            "mesh.set_asset",
            json!({"mesh": "plates", "asset": polygons}),
        ),
        (
            json!({"operation": "set_mesh_vertices", "id": "plates", "positions": {&vertex: [9, 9, 9]}}),
            "mesh.set_vertices",
            json!({"mesh": "plates", "positions": {&vertex: [9, 9, 9]}}),
        ),
        (
            json!({"operation": "set_material", "id": "blue", "material": material}),
            "material.set",
            json!({"id": "blue", "base_color": [0.1, 0.2, 0.3, 1], "roughness": 0.4, "metallic": 1}),
        ),
        (
            json!({"operation": "create_entity", "id": "plate", "entity": entity(json!({
                "kind": "mesh", "geometry": {"kind": "asset", "id": "plates"}, "material": "blue"
            }))}),
            "scene.create",
            json!({
                "id": "plate", "kind": "mesh", "mesh": "plates", "material": "blue", "name": "New",
                "parent": "floor", "translation": [1, 2, 3], "rotation": [0, 0, 1, 0], "scale": [2, 2, 2]
            }),
        ),
        (
            json!({"operation": "create_entity", "id": "eye", "entity": entity(json!({
                "kind": "camera", "vertical_fov_degrees": 30, "near": 1, "far": 9
            }))}),
            "scene.create",
            json!({
                "id": "eye", "kind": "camera", "name": "New", "parent": "floor", "transform": placed,
                "vertical_fov_degrees": 30, "near": 1, "far": 9
            }),
        ),
        (
            json!({"operation": "set_active_camera", "id": "eye"}),
            "scene.set_active_camera",
            json!({"id": "eye"}),
        ),
        (
            json!({"operation": "set_active_camera", "id": null}),
            "scene.set_active_camera",
            json!({}),
        ),
        (
            json!({"operation": "set_transform", "id": "eye", "transform": transform}),
            "scene.set_transform",
            json!({"id": "eye", "transform": transform}),
        ),
        (
            json!({"operation": "delete_entity", "id": "plate"}),
            "scene.delete",
            json!({"id": "plate"}),
        ),
        (
            json!({"operation": "delete_mesh_asset", "id": "plates"}),
            "mesh.delete_asset",
            json!({"mesh": "plates"}),
        ),
        (
            json!({"operation": "create_door", "id": "hatch", "entity": "floor", "closed_rotation": [0, 0, 0, 1], "open_rotation": [0, 0, 1, 0], "duration_seconds": 2}),
            "door.create",
            json!({"id": "hatch", "entity": "floor", "closed_rotation": [0, 0, 0, 1], "open_rotation": [0, 0, 1, 0], "duration_seconds": 2}),
        ),
        (
            json!({"operation": "set_door_duration", "id": "hatch", "duration_seconds": 4}),
            "door.set_duration",
            json!({"id": "hatch", "duration_seconds": 4}),
        ),
        (
            json!({"operation": "trigger_door", "id": "hatch", "open": true}),
            "door.trigger",
            json!({"id": "hatch", "open": true}),
        ),
        (
            json!({"operation": "advance", "seconds": 1}),
            "scene.advance",
            json!({"seconds": 1}),
        ),
        (
            json!({"operation": "annotate", "annotation": {"entity": "floor", "position": [1, 2, 3], "text": "here"}}),
            "annotation.add",
            json!({"entity": "floor", "position": [1, 2, 3], "text": "here"}),
        ),
    ];
    let (old, new) = (Workspace::room(), Workspace::room());
    for (command, name, input) in &steps {
        let revision = new.scene(ROOM).revision;
        let request = json!({"expected_revision": revision, "commands": [command]}).to_string();
        let arguments = ["scene", "apply", "--scene", "room.json", "--request", "-"];
        old.answer(&arguments, request.as_bytes(), 0);
        let answer = new.run(name, ROOM, input);
        assert_eq!(answer["revision"], revision + 1);
        assert!(
            old.old_scene() == new.scene(ROOM),
            "{name} does not do the same as {command}"
        );
    }
    let commands: BTreeSet<_> = steps
        .iter()
        .map(|(command, ..)| command["operation"].as_str().unwrap())
        .collect();
    let schema = json!(schemars::schema_for!(formora::scene::Command));
    assert_eq!(commands.len(), schema["oneOf"].as_array().unwrap().len());
}

#[test]
fn a_new_entity_has_the_documented_defaults() {
    let workspace = Workspace::empty();
    let asset = json!({"vertices": {}, "triangles": {}, "material_slots": []});
    workspace.run(
        "mesh.set_asset",
        NEW,
        &json!({"mesh": "none", "asset": asset}),
    );
    for (kind, content) in [
        ("empty", json!({"kind": "empty"})),
        (
            "cube",
            json!({"kind": "mesh", "geometry": {"kind": "cube", "size": [1.0, 1.0, 1.0]}, "material": null}),
        ),
        (
            "plane",
            json!({"kind": "mesh", "geometry": {"kind": "plane", "size": [1.0, 1.0]}, "material": null}),
        ),
        (
            "mesh",
            json!({"kind": "mesh", "geometry": {"kind": "asset", "id": "none"}, "material": null}),
        ),
        (
            "camera",
            json!({"kind": "camera", "vertical_fov_degrees": 60.0, "near": 0.1, "far": 1000.0}),
        ),
        (
            "light",
            json!({"kind": "light", "color": [1.0, 1.0, 1.0], "intensity": 100.0}),
        ),
    ] {
        let mut input = json!({"id": format!("the_{kind}"), "kind": kind});
        if kind == "mesh" {
            input["mesh"] = json!("none");
        }
        let answer = workspace.run("scene.create", NEW, &input);
        assert_eq!(answer["result"], json!({"id": input["id"]}));
        assert_eq!(
            json!(workspace.scene(NEW).entities[input["id"].as_str().unwrap()]),
            json!({
                "name": input["id"], "parent": null, "content": content,
                "transform": {"translation": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0]}
            })
        );
    }
}

#[test]
fn set_transform_keeps_what_the_input_leaves_out() {
    let workspace = Workspace::empty();
    let create = json!({"id": "a", "kind": "empty", "translation": [1, 2, 3], "scale": [2, 2, 2]});
    workspace.run("scene.create", NEW, &create);
    // A quarter turn about X, then one about Y, each with s = c = sqrt(1/2):
    // (0,s,0,c) * (s,0,0,c) = (cs, sc, -ss, cc) = (0.5, 0.5, -0.5, 0.5).
    let input = json!({"id": "a", "rotation_euler_degrees": [90, 90, 0]});
    workspace.run("scene.set_transform", NEW, &input);
    let scene = workspace.scene(NEW);
    let transform = &scene.entities["a"].transform;
    assert_eq!(transform.translation, [1.0, 2.0, 3.0]);
    assert_eq!(transform.scale, [2.0; 3]);
    let stored = json!(transform.rotation);
    let stored: Vec<f64> = serde_json::from_value(stored).expect("a quaternion is stored");
    for (stored, expected) in stored.iter().zip([0.5, 0.5, -0.5, 0.5]) {
        assert!(
            (stored - expected).abs() < 1e-15,
            "{stored} is not {expected}"
        );
    }
    // Without a field to change it is still one step.
    let answer = workspace.run("scene.set_transform", NEW, &json!({"id": "a"}));
    assert_eq!(answer["revision"], 3);
}

#[test]
fn a_mesh_with_a_crossing_polygon_is_saved_with_a_warning() {
    let workspace = Workspace::empty();
    // The sides ab and cd cross at (0.5, 0.5).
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
    let input = json!({"mesh": "bow", "asset": asset});
    let answer = workspace.run("mesh.set_asset", NEW, &input);
    assert_eq!(answer["result"], json!({"mesh": "bow"}));
    let warnings = answer["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["code"], "mesh.self_intersecting_polygon");
    assert_eq!(warnings[0]["path"], "/mesh_assets/bow/polygons/face");
    assert!(workspace.scene(NEW).mesh_assets.contains_key("bow"));
}

#[test]
fn old_and_new_command_lines_live_side_by_side() {
    let workspace = Workspace::room();
    let old = workspace.answer(
        &[
            "scene",
            "inspect",
            "--scene",
            "room.json",
            "--entity",
            "door_panel",
            "--world",
        ],
        b"",
        0,
    );
    let new = workspace.ok(&[
        "scene",
        "inspect",
        "--project",
        ROOM,
        "--id",
        "door_panel",
        "--world",
    ]);
    assert!(old.get("ok").is_none());
    assert_eq!(new["result"], old);
    assert_eq!(new["revision"], old["revision"]);
    let old = workspace.answer(&["scene", "diagnose", "--scene", "room.json"], b"", 0);
    let new = workspace.ok(&["scene", "diagnose", "--project", ROOM]);
    assert_eq!(new["result"], old);
    for (flag, source, output) in [
        ("--scene", "room.json", "old.usda"),
        ("--project", ROOM, "new.usda"),
    ] {
        workspace.ok(&["usd", "export", flag, source, "--output", output]);
    }
    assert!(workspace.read("old.usda") == workspace.read("new.usda"));
}

#[test]
fn an_export_never_replaces_the_project() {
    let workspace = Workspace::room();
    std::fs::rename(workspace.path(ROOM), workspace.path("room.usda")).unwrap();
    let input = json!({"output": "room.usda", "overwrite": true});
    workspace.run_error(
        "usd.export",
        "room.usda",
        &input,
        "usd.output_is_source",
        "/output",
    );
}

#[test]
fn material_projects_and_model_packages_answer_with_their_receipts() {
    let workspace = Workspace::new();
    let (material, zero) = ("texture/project.json", "0".repeat(64));
    let hash = |name: &str| formora::material_project::sha256(&workspace.read(name));
    let material_hash = hash(material);
    let digest = material_hash.as_str();
    let input = json!({"file": material, "expected_project_sha256": digest}).to_string();
    let answer = workspace.ok(&["ops", "run", "material.inspect", "--input", &input]);
    assert_eq!(answer["result"]["project_sha256"], digest);
    let answer = workspace.ok(&[
        "material",
        "sample",
        "--file",
        material,
        "--expected-project-sha256",
        digest,
        "--samples",
        r#"[{"entity":"mesh","face":{"kind":"polygon","id":"p0001"},"uv":[0.25,0.25]}]"#,
    ]);
    assert_eq!(
        answer["result"]["samples"][0]["rgba8"],
        json!([0, 0, 255, 255])
    );
    let manifest = "model/manifest.json";
    let answer = workspace.ok(&[
        "model",
        "import",
        "--manifest",
        manifest,
        "--expected-manifest-sha256",
        &hash(manifest),
        "--output",
        "imported",
    ]);
    assert_eq!(answer["result"]["counts"]["triangles"], 1);
    assert!(
        workspace.read("imported/model.scene.json") == workspace.read("model/model.scene.json")
    );
    for (arguments, code) in [
        (
            vec![
                "model",
                "import",
                "--manifest",
                manifest,
                "--expected-manifest-sha256",
                &zero,
                "--output",
                "b",
            ],
            "model.hash_mismatch",
        ),
        (
            vec![
                "model",
                "import",
                "--manifest",
                "absent",
                "--expected-manifest-sha256",
                &zero,
                "--output",
                "b",
            ],
            "model.manifest_missing",
        ),
        (
            vec![
                "material",
                "inspect",
                "--file",
                material,
                "--expected-project-sha256",
                &zero,
            ],
            "material.hash_mismatch",
        ),
        (
            vec![
                "material",
                "inspect",
                "--file",
                "absent",
                "--expected-project-sha256",
                &zero,
            ],
            "material.project_missing",
        ),
    ] {
        let error = workspace.error(&arguments, b"");
        assert_eq!(error["code"], code, "{error}");
        if code == "model.hash_mismatch" {
            let message = error["message"].as_str().unwrap();
            assert!(message.contains("manifest_hash"), "{message}");
            assert!(message.contains(&hash(manifest)), "{message}");
        }
    }
}

#[test]
fn a_picture_has_a_bounded_size_and_never_replaces_a_file_unasked() {
    let workspace = Workspace::room();
    let render = |name: &str, input: Value| {
        let input = input.to_string();
        let mut arguments = vec!["ops", "run", name, "--input", &input];
        if name == "render.image" {
            arguments.extend(["--project", ROOM]);
        }
        workspace.error(&arguments, b"")["code"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let glb = |output: &str| json!({"file": "triangle.glb", "output": output});
    if !cfg!(feature = "preview") {
        assert_eq!(render("render.glb", glb("a.png")), "render.unavailable");
        return;
    }
    for size in [15, 8193] {
        let input = json!({"output": "a.png", "width": size});
        assert_eq!(render("render.image", input), "render.size_limit");
    }
    for size in [0, 8193] {
        let mut input = glb("a.png");
        input["height"] = json!(size);
        assert_eq!(render("render.glb", input), "render.size_limit");
    }
    std::fs::write(workspace.path("a.png"), "mine").unwrap();
    assert_eq!(
        render("render.image", json!({"output": "a.png"})),
        "render.output_exists"
    );
    assert_eq!(render("render.glb", glb("a.png")), "render.output_exists");
    let missing = json!({"file": "absent.glb", "output": "b.png"});
    assert_eq!(render("render.glb", missing), "render.input_invalid");
}

#[test]
fn a_picture_needs_the_folder_of_its_output() {
    let workspace = Workspace::room();
    let input = json!({"output": "nowhere/a.png"});
    let error = workspace.run_error("render.image", ROOM, &input, "render.failed", "/output");
    assert!(error["message"].as_str().unwrap().contains("nowhere"));
    assert_ne!(error["hint"], "");
}

#[cfg(feature = "preview")]
#[test]
fn pictures_are_drawn_offscreen() {
    let workspace = Workspace::room();
    let size = ["--width", "64", "--height", "48", "--output"];
    for (command, output) in [
        (vec!["render", "image", "--project", ROOM], "image.png"),
        (vec!["render", "glb", "--file", "triangle.glb"], "glb.png"),
    ] {
        let arguments = [&command[..], &size, &[output]].concat();
        let run = workspace.formora(&arguments, b"");
        let answer: Value = serde_json::from_slice(&run.stdout).unwrap();
        if answer["error"]["code"] == "render.no_adapter" {
            if formora::adapter::require_gpu_enabled() {
                panic!("render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping GPU render");
            }
            eprintln!("skipped GPU render: no adapter");
            return;
        }
        assert_eq!(answer["ok"], true, "{answer}");
        assert_eq!(answer["result"]["width"], 64);
        assert_eq!(answer["result"]["height"], 48);
        let png = workspace.read(output);
        assert!(png.starts_with(b"\x89PNG"));
        // Width and height are the first fields of the first chunk.
        assert_eq!(png[16..24], [0, 0, 0, 64, 0, 0, 0, 48]);
    }
    // The old commands still draw, and still overwrite.
    let old = [
        &["render", "--scene", "room.json"],
        &size[..],
        &["image.png"],
    ]
    .concat();
    let answer = workspace.answer(&old, b"", 0);
    assert_eq!(answer["output"], "image.png");
}

#[test]
fn a_picture_never_replaces_its_source() {
    let workspace = Workspace::room();
    let overwrite = ["--overwrite", "--output"];
    for (command, output) in [
        (vec!["render", "image", "--project", ROOM], ROOM),
        (
            vec!["render", "image", "--project", ROOM],
            "./model/../room.formora/project.json",
        ),
        (
            vec!["render", "glb", "--file", "triangle.glb"],
            "triangle.glb",
        ),
        // A folder is not a file to replace either.
        (vec!["render", "glb", "--file", "triangle.glb"], "model"),
    ] {
        let arguments = [&command[..], &overwrite, &[output]].concat();
        let error = workspace.error(&arguments, b"");
        assert_eq!(
            (&error["code"], &error["path"]),
            (&json!("input.invalid"), &json!("/output")),
            "{arguments:?}"
        );
    }
}

#[test]
fn a_flag_accepts_the_forms_of_its_field() {
    let workspace = Workspace::empty();
    let create = ["scene", "create", "--project", NEW, "--kind", "cube"];
    let with = |id: &str, more: &[&str]| {
        workspace.ok(&[&create[..], &["--id", id], more].concat());
        json!(workspace.scene(NEW).entities[id])
    };
    let list = with("a", &["--size", "4,3,0.1", "--translation", "-1,0,2e-1"]);
    assert_eq!(list["content"]["geometry"]["size"], json!([4.0, 3.0, 0.1]));
    assert_eq!(list["transform"]["translation"], json!([-1.0, 0.0, 0.2]));
    let array = with(
        "b",
        &["--size", "[4, 3, 0.1]", "--translation", "[-1,0,0.2]"],
    );
    assert_eq!(array["content"], list["content"]);
    assert_eq!(array["transform"], list["transform"]);

    for (flag, text, path) in [
        ("--size", "1,x,1", "/size/1"),
        ("--size", "[1,", "/size"),
        ("--intensity", "bright", "/intensity"),
        ("--intensity", "true", "/intensity"),
        ("--transform", "4,3", "/transform"),
    ] {
        let arguments = [&create[..], &["--id", "c", flag, text]].concat();
        let error = workspace.error(&arguments, b"");
        assert_eq!(error["code"], "input.invalid", "{flag} {text}");
        assert_eq!(error["path"], path, "{flag} {text}");
    }

    // A flag alone is true, and it does not take the next flag as its value.
    let export = ["usd", "export", "--project", NEW, "--output", "a.usda"];
    workspace.ok(&export);
    workspace.ok(&[&export[..], &["--overwrite", "--ids", "a"]].concat());
    let refused = workspace.error(&[&export[..], &["--overwrite", "false"]].concat(), b"");
    assert_eq!(refused["code"], "usd.output_exists");
}

#[test]
fn help_is_text_on_every_level() {
    let workspace = Workspace::new();
    for (arguments, word) in [
        (vec!["--help"], "formora DOMAIN ACTION --help"),
        (vec!["ops", "--help"], "describe"),
        (vec!["ops", "list", "--help"], "--search"),
        (vec!["ops", "run", "--help"], "--input"),
        (vec!["ops", "reference", "--help"], "Markdown"),
    ] {
        let output = workspace.formora(&arguments, b"");
        assert_eq!(output.status.code(), Some(0), "{arguments:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(word), "{arguments:?}: {text}");
    }
    for (arguments, word) in [
        (vec!["ops", "reference", "stray"], "stray"),
        (vec!["ops", "describe", "scene.create", "stray"], "stray"),
        (
            vec!["scene", "set-transfrom", "--project", "a"],
            "scene action",
        ),
        (vec!["model", "imprt"], "did you mean import?"),
        (vec!["sceen"], "sceen"),
    ] {
        let reason = workspace.usage(&arguments);
        assert!(reason.lines().next().unwrap().contains(word), "{reason}");
    }
}

#[test]
fn the_export_warns_with_a_path_into_the_scene() {
    let workspace = Workspace::room();
    let answer = workspace.run("usd.export", ROOM, &json!({"output": "room.usda"}));
    let scene = json!(workspace.scene(ROOM));
    let warnings = answer["warnings"].as_array().unwrap();
    assert!(!warnings.is_empty());
    for warning in warnings {
        assert!(warning["code"].as_str().unwrap().starts_with("usd."));
        let path = warning["path"].as_str().unwrap();
        assert!(scene.pointer(path).is_some(), "{warning}");
    }
}

#[cfg(unix)]
#[test]
fn help_survives_a_reader_that_stops_early() {
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    for arguments in [&["--help"][..], &["help"], &["scene", "--help"]] {
        let (reader, writer) = UnixStream::pair().unwrap();
        drop(reader);
        let output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(arguments)
            .stdout(OwnedFd::from(writer))
            .output()
            .unwrap();
        let reason = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{arguments:?}: {reason}");
        assert!(reason.contains("cannot write the result"), "{reason}");
    }
}

#[cfg(unix)]
#[test]
fn an_argument_that_is_not_utf8_is_a_wrong_command_line() {
    use std::os::unix::ffi::OsStrExt;
    let output = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["ops", "list", "--domain"])
        .arg(std::ffi::OsStr::from_bytes(b"\xff"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64), "{output:?}");
}
