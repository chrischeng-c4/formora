//! What an agent reads from `formora scene`, byte for byte, with the exit codes.
//!
//! The fixtures were recorded from the binary before the workspace was split. After an
//! intended change, record them again and review the difference:
//! `FORMORA_RECORD_GOLDEN=1 cargo test --test cli_golden`
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const POLYGON_ASSET: &str = include_str!("../../../tests/fixtures/polygon-asset.json");

#[track_caller]
fn check(name: &str, actual: &str) {
    let file = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .join("tests/fixtures/cli")
        .join(name);
    if std::env::var_os("FORMORA_RECORD_GOLDEN").is_some() {
        std::fs::write(&file, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&file).unwrap();
    // The demo room places its camera and door with sine and cosine. Their last digit
    // depends on the system library, so only the recording platform repeats every byte.
    let same = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        actual == expected
    } else {
        same_but_for_the_last_digit(actual, &expected)
    };
    if !same {
        let line = expected
            .lines()
            .zip(actual.lines())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| expected.lines().count().min(actual.lines().count()));
        panic!(
            "{} differs at line {}:\nrecorded: {:?}\n     now: {:?}",
            file.display(),
            line + 1,
            expected.lines().nth(line),
            actual.lines().nth(line)
        );
    }
}

fn same_but_for_the_last_digit(a: &str, b: &str) -> bool {
    fn parts(text: &str) -> Vec<&str> {
        text.split_inclusive([',', '[', ']', '{', '}', ':', ' ', '\n'])
            .collect()
    }
    let (a, b) = (parts(a), parts(b));
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            let number = |part: &str| {
                part.trim_end_matches([',', ']', '}', '\n'])
                    .parse::<f64>()
                    .ok()
            };
            // Whole numbers are written without a point. They have to be equal.
            *a == b
                || a.contains('.')
                    && matches!((number(a), number(b)), (Some(a), Some(b)) if (a - b).abs() <= 4. * f64::EPSILON)
        })
}

/// A new directory that is also the working directory, so that no output has its path.
struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-golden-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn formora(&self, arguments: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(arguments)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that fails early closes the pipe without reading it.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }

    /// Run a command and add its arguments, exit code, stdout and stderr to the transcript.
    fn record(&self, transcript: &mut String, title: &str, arguments: &str, input: &str) {
        let output = self.formora(&arguments.split(' ').collect::<Vec<_>>(), input);
        writeln!(transcript, "# {title}\n$ formora {arguments}").unwrap();
        writeln!(transcript, "exit {}", output.status.code().unwrap()).unwrap();
        for (name, bytes) in [("stdout", output.stdout), ("stderr", output.stderr)] {
            let text = String::from_utf8(bytes).unwrap();
            if !text.is_empty() {
                assert!(text.ends_with('\n'), "{title}: {name} has no last newline");
                write!(transcript, "{name}: {text}").unwrap();
            }
        }
        transcript.push('\n');
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn apply_request() -> String {
    let polygons: Value = serde_json::from_str(POLYGON_ASSET).unwrap();
    // The sides ab and cd cross at (0.5, 0.5), so the reply has a diagnostic.
    let bowtie = json!({
        "vertices": {"a": [0, 0, 0], "b": [1, 1, 0], "c": [1, 0, 0], "d": [0, 1, 0]},
        "triangles": {},
        "edges": {"ab": ["a", "b"], "bc": ["b", "c"], "cd": ["c", "d"], "da": ["d", "a"]},
        "polygons": {"face": {
            "vertices": ["a", "b", "c", "d"], "uv_layers": {}, "corner_normals": null,
            "normal": null, "smooth": false, "material_slot": null
        }},
        "material_slots": []
    });
    json!({"expected_revision": 1, "commands": [
        {"operation": "set_mesh_asset", "id": "plates", "asset": polygons},
        {"operation": "set_mesh_asset", "id": "bowtie", "asset": bowtie},
        {"operation": "create_entity", "id": "plates_left", "entity": {
            "name": "Plates", "parent": "door_hinge",
            "transform": {"translation": [-2, 0.5, 1], "rotation": [0, 0, 0, 1], "scale": [0.5, 0.5, 2]},
            "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "plates"}, "material": null}
        }}
    ]})
    .to_string()
}

#[test]
fn scene_commands_answer_as_recorded() {
    let workspace = Workspace::new();
    let mut transcript = String::new();
    let mut run = |title: &str, arguments: &str, input: &str| {
        workspace.record(&mut transcript, title, arguments, input);
    };
    run("a new room", "scene init --scene room.json --demo-room", "");
    let room = std::fs::read_to_string(workspace.0.join("room.json")).unwrap();
    run("init never overwrites", "scene init --scene room.json", "");
    run("an empty scene", "scene init --scene empty.json", "");
    run("inspect everything", "scene inspect --scene room.json", "");
    run(
        "inspect the empty scene",
        "scene inspect --scene empty.json",
        "",
    );
    run(
        "inspect one entity",
        "scene inspect --scene room.json --entity door_panel --world",
        "",
    );
    run(
        "inspect an unknown entity",
        "scene inspect --scene room.json --entity ghost",
        "",
    );
    run(
        "inspect with world and no entity",
        "scene inspect --scene room.json --world",
        "",
    );
    let request = apply_request();
    run(
        "apply reports a crossing polygon",
        "scene apply --scene room.json --request -",
        &request,
    );
    run(
        "apply the same request again",
        "scene apply --scene room.json --request -",
        &request,
    );
    run(
        "apply an unknown operation",
        "scene apply --scene room.json --request -",
        r#"{"expected_revision":2,"commands":[{"operation":"explode"}]}"#,
    );
    run(
        "apply text that is not JSON",
        "scene apply --scene room.json --request -",
        "{",
    );
    run(
        "a failed command changes nothing",
        "scene apply --scene room.json --request -",
        r#"{"expected_revision":2,"commands":[{"operation":"delete_entity","id":"plates_left"},{"operation":"delete_entity","id":"ghost"}]}"#,
    );
    run(
        "inspect the new entity",
        "scene inspect --scene room.json --entity plates_left --world",
        "",
    );
    run(
        "triangulate a mesh",
        "scene inspect --scene room.json --mesh-asset plates --tessellate",
        "",
    );
    run(
        "triangulate the crossing polygon",
        "scene inspect --scene room.json --mesh-asset bowtie --tessellate",
        "",
    );
    check("scene.txt", &transcript);
    check("demo-room.scene.json", &room);
}

#[test]
fn schema_is_as_recorded() {
    let output = Workspace::new().formora(&["scene", "schema"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stderr, b"");
    check("schema.json", std::str::from_utf8(&output.stdout).unwrap());
}

/// The usage text grows with each new command, so only its first line is fixed.
#[test]
fn wrong_command_lines_exit_with_64() {
    let workspace = Workspace::new();
    for (arguments, message) in [
        ("scene schema --all", "unknown option: --all"),
        ("scene init", "--scene is required"),
        ("scene init --scene", "--scene requires a value"),
        (
            "scene init --scene a --scene b",
            "duplicate option: --scene",
        ),
        ("scene apply --scene a", "--request is required"),
        ("scene explode", "unknown scene action"),
    ] {
        let output = workspace.formora(&arguments.split(' ').collect::<Vec<_>>(), "");
        assert_eq!(output.status.code(), Some(64), "{arguments}");
        assert_eq!(output.stdout, b"", "{arguments}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().next(), Some(message), "{arguments}");
    }
    assert_eq!(std::fs::read_dir(&workspace.0).unwrap().count(), 0);
}

#[test]
fn golden_comparison_accepts_only_the_last_digit_of_a_fraction() {
    let recorded = r#"{"revision":12,"rotation":[0.7071067811865475,0.0]}"#;
    for (other, same) in [
        (
            r#"{"revision":12,"rotation":[0.7071067811865476,0.0]}"#,
            true,
        ),
        (
            r#"{"revision":12,"rotation":[0.7071067811865575,0.0]}"#,
            false,
        ),
        (
            r#"{"revision":13,"rotation":[0.7071067811865475,0.0]}"#,
            false,
        ),
        (r#"{"revision":12,"rotation":[0.7071067811865475]}"#, false),
        (
            r#"{"version":12,"rotation":[0.7071067811865475,0.0]}"#,
            false,
        ),
    ] {
        assert_eq!(
            same_but_for_the_last_digit(recorded, other),
            same,
            "{other}"
        );
    }
}
