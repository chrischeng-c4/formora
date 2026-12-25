//! Headless CLI tests for `play.window` and the `play` alias (#210).
//! Never opens an OS window.
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-play-window-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    fn create_project(&self, name: &str) -> PathBuf {
        let out = self.run(&[
            "game",
            "template",
            "--name",
            "robot_course",
            "--project",
            name,
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        self.path(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn parse_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON stdout ({e}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn play_window_alias_and_error_paths_are_headless() {
    let dir = TempDir::new();
    let project = dir.create_project("game.formora");
    let before = std::fs::read(project.join("project.json")).unwrap();

    // Alias help works via `formora play --help`.
    let help = dir.run(&["play", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("--window"), "{help_text}");
    assert!(help_text.contains("--record"), "{help_text}");

    // Domain command `formora play run` still routes to `play.run`.
    let run_out = dir.run(&[
        "play",
        "run",
        "--project",
        "game.formora",
        "--ticks",
        "5",
        "--seed",
        "1",
    ]);
    assert_eq!(run_out.status.code(), Some(0));
    let run_json = parse_json(&run_out);
    assert_eq!(run_json["operation"], "play.run");

    // Missing `--window` fails with input.invalid (exit 1).
    let missing = dir.run(&["play", "--project", "game.formora"]);
    assert_eq!(missing.status.code(), Some(1));
    let missing_json = parse_json(&missing);
    assert_eq!(missing_json["operation"], "play.window");
    assert_eq!(missing_json["error"]["code"], "input.invalid");

    // `--window false` fails with input.invalid (exit 1).
    let false_flag = dir.run(&["play", "--project", "game.formora", "--window", "false"]);
    assert_eq!(false_flag.status.code(), Some(1));
    let false_json = parse_json(&false_flag);
    assert_eq!(false_json["error"]["code"], "input.invalid");

    // `--dry-run` on external `play.window` fails with input.unsupported.
    let dry = dir.run(&["play", "--project", "game.formora", "--window", "--dry-run"]);
    assert_eq!(dry.status.code(), Some(1));
    let dry_json = parse_json(&dry);
    assert_eq!(dry_json["operation"], "play.window");
    assert_eq!(dry_json["error"]["code"], "input.unsupported");

    // `--record` inside project folder fails with input.invalid.
    let inside = dir.run(&[
        "play",
        "--project",
        "game.formora",
        "--window",
        "--record",
        "game.formora/run.inputs.json",
    ]);
    assert_eq!(inside.status.code(), Some(1));
    let inside_json = parse_json(&inside);
    assert_eq!(inside_json["error"]["code"], "input.invalid");
    assert_eq!(inside_json["error"]["path"], "/record");

    // Nonexistent project fails with project.not_found.
    let no_proj = dir.run(&["play", "--project", "absent.formora", "--window"]);
    assert_eq!(no_proj.status.code(), Some(1));
    let no_proj_json = parse_json(&no_proj);
    assert_eq!(no_proj_json["error"]["code"], "project.not_found");

    // Existing `--record` file without `--overwrite` fails with input.invalid.
    std::fs::write(dir.path("existing.inputs.json"), "{}\n").unwrap();
    let exists = dir.run(&[
        "play",
        "--project",
        "game.formora",
        "--window",
        "--record",
        "existing.inputs.json",
    ]);
    assert_eq!(exists.status.code(), Some(1));
    let exists_json = parse_json(&exists);
    assert_eq!(exists_json["error"]["code"], "input.invalid");
    assert_eq!(exists_json["error"]["path"], "/record");

    // Regression #189-2: existing directory (even with --overwrite), root path, and dangling symlink
    // without --overwrite are rejected upfront with input.invalid at /record.
    std::fs::create_dir_all(dir.path("record_dir")).unwrap();
    let dir_out = dir.run(&[
        "play",
        "--project",
        "game.formora",
        "--window",
        "--record",
        "record_dir",
        "--overwrite",
    ]);
    assert_eq!(dir_out.status.code(), Some(1));
    let dir_json = parse_json(&dir_out);
    assert_eq!(dir_json["error"]["code"], "input.invalid");
    assert_eq!(dir_json["error"]["path"], "/record");

    let root_out = dir.run(&[
        "play",
        "--project",
        "game.formora",
        "--window",
        "--record",
        "/",
    ]);
    assert_eq!(root_out.status.code(), Some(1));
    let root_json = parse_json(&root_out);
    assert_eq!(root_json["error"]["code"], "input.invalid");
    assert_eq!(root_json["error"]["path"], "/record");

    #[cfg(unix)]
    {
        let link = dir.path("dangling.inputs.json");
        std::os::unix::fs::symlink(dir.path("does-not-exist.json"), &link).unwrap();
        let link_out = dir.run(&[
            "play",
            "--project",
            "game.formora",
            "--window",
            "--record",
            "dangling.inputs.json",
        ]);
        assert_eq!(link_out.status.code(), Some(1));
        let link_json = parse_json(&link_out);
        assert_eq!(link_json["error"]["code"], "input.invalid");
        assert_eq!(link_json["error"]["path"], "/record");
    }

    // Without `--features preview`, `play.window` returns `render.unavailable` (exit 1).
    // With `--features preview`, an invalid `--tick-rate` fails before opening any OS window.
    if !cfg!(feature = "preview") {
        let unavail = dir.run(&["play", "--project", "game.formora", "--window"]);
        assert_eq!(unavail.status.code(), Some(1));
        let unavail_json = parse_json(&unavail);
        assert_eq!(unavail_json["operation"], "play.window");
        assert_eq!(unavail_json["error"]["code"], "render.unavailable");
        assert_eq!(unavail_json["ok"], false);
    } else {
        let bad_rate = dir.run(&[
            "play",
            "--project",
            "game.formora",
            "--window",
            "--tick-rate",
            "999",
        ]);
        assert_eq!(bad_rate.status.code(), Some(1));
        let bad_rate_json = parse_json(&bad_rate);
        assert_eq!(bad_rate_json["operation"], "play.window");
        assert_eq!(bad_rate_json["error"]["code"], "play.invalid_tick_rate");
        assert_eq!(bad_rate_json["ok"], false);
    }

    // `ops describe play.window` exposes the single registered schema.
    let desc = dir.run(&["ops", "describe", "play.window"]);
    assert_eq!(desc.status.code(), Some(0));
    let desc_json = parse_json(&desc);
    assert_eq!(desc_json["result"]["name"], "play.window");
    assert_eq!(desc_json["result"]["effect"], "external");
    assert_eq!(desc_json["result"]["input"]["required"], json!(["window"]));

    // Project file was never modified by any play.window call.
    let after = std::fs::read(project.join("project.json")).unwrap();
    assert_eq!(before, after, "play.window modified project.json");
}

#[test]
fn finish_session_propagates_failure_writes_log_and_remaps_record_path() {
    use formora::play_window::{finish_session, validate_record_path};
    use formora_core::error::{Code, Error};
    use formora_game::play_window::{PlaySession, PlayWindowConfig};
    use formora_game::template::build_template;
    use std::collections::BTreeMap;

    let dir = TempDir::new();
    let scene = build_template("robot_course").unwrap().scene;
    let session =
        PlaySession::from_scene(&scene, &BTreeMap::new(), PlayWindowConfig::default()).unwrap();

    // Empty path is rejected.
    let empty_err = validate_record_path(std::path::Path::new(""), false, true).unwrap_err();
    assert_eq!(empty_err.code, Code::InputInvalid);
    assert_eq!(empty_err.path, "/record");

    // Existing failure takes priority.
    let fail = Error::new(Code::RenderNoAdapter, "", "no gpu");
    let err = finish_session(&session, Some(fail), None, false).unwrap_err();
    assert_eq!(err.code, Code::RenderNoAdapter);

    // Valid record write succeeds.
    let out = dir.path("recorded.inputs.json");
    let summary = finish_session(&session, None, Some(&out), false).unwrap();
    assert_eq!(summary.recorded_to.as_deref(), out.to_str());
    assert!(out.exists());

    // Write failure (existing file without overwrite) remaps error path to "/record".
    let write_err = finish_session(&session, None, Some(&out), false).unwrap_err();
    assert_eq!(write_err.code, Code::InputInvalid);
    assert_eq!(write_err.path, "/record");
}
