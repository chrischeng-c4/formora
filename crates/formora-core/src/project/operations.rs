//! `project.*` and `history.*`. See `docs/project.md`.
use super::disk::{self, Failure};
use super::document::check_version;
use super::history::Direction;
use super::{MAX_ASSET_BYTES, SCHEMA_VERSION};
use crate::error::{Code, Error, shortened_message};
use crate::operation::{Operation, QueryContext, Result};
use crate::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

pub(crate) fn operations() -> [Operation; 6] {
    let cube = || ("scene.create", json!({"id": "box", "kind": "cube"}));
    [
        Operation::create("project.init", "Make a new project without entities", init)
            .example(json!({})),
        Operation::create(
            "project.migrate",
            "Make a new project from a scene file of version 1, which stays as it is",
            migrate,
        )
        .example(json!({"file": "v1/demo-room.scene.json"})),
        Operation::query(
            "project.info",
            "Show the version, revision and sizes of a project, also of a damaged one",
            info,
        )
        .unchecked()
        .example(json!({})),
        Operation::travel::<Travel, Traveled>(
            "history.undo",
            "Undo the last edits. Each edit and each batch is one step",
            Direction::Undo,
        )
        .example_after([cube()], json!({})),
        Operation::travel::<Travel, Traveled>(
            "history.redo",
            "Do edits again that were undone",
            Direction::Redo,
        )
        .example_after([cube(), ("history.undo", json!({}))], json!({"steps": 1})),
        Operation::query(
            "history.list",
            "List the steps that can be undone or done again, the newest first",
            list,
        )
        .example_after([cube()], json!({"limit": 5})),
    ]
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

// ---- project ----

#[derive(Serialize, JsonSchema)]
struct Made {
    /// The schema version of project.json.
    schema_version: u32,
}

fn init(_: &mut QueryContext, _: Nothing) -> Result<(Scene, Made)> {
    let made = Made {
        schema_version: SCHEMA_VERSION,
    };
    Ok((Scene::default(), made))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Migrate {
    /// The scene file of schema version 1, for example from formora scene init.
    #[schemars(length(min = 1))]
    file: PathBuf,
}

/// What was taken over.
#[derive(Serialize, JsonSchema)]
struct Migrated {
    /// The schema version of project.json.
    schema_version: u32,
    /// The schema version of the file.
    from_schema_version: u32,
    entities: usize,
    materials: usize,
    mesh_assets: usize,
    doors: usize,
    annotations: usize,
}

/// Only the version, whatever else the file contains.
#[derive(Deserialize)]
struct Version {
    schema_version: Option<Value>,
}

fn migrate(_: &mut QueryContext, input: Migrate) -> Result<(Scene, Migrated)> {
    const FILE: &str = "/file";
    let name = input.file.display();
    let bytes = disk::read(&input.file, MAX_ASSET_BYTES).map_err(|failure| match failure {
        Failure::TooLarge => {
            let message = format!("a scene file has at most {MAX_ASSET_BYTES} bytes");
            Error::new(Code::LimitExceeded, FILE, message)
        }
        Failure::NotAFile => Error::new(
            Code::ProjectIo,
            FILE,
            format!("{name} is not a regular file"),
        ),
        Failure::Io(error) if disk::is_absent(&error) => Error::new(
            Code::ProjectNotFound,
            FILE,
            format!("there is no file {name}"),
        ),
        Failure::Io(error) => Error::new(
            Code::ProjectIo,
            FILE,
            format!("cannot read {name}: {error}"),
        ),
    })?;
    let corrupt = |error: serde_json::Error| {
        let message = format!("{name} is not a scene document: {error}");
        Error::new(Code::ProjectCorrupt, FILE, message)
    };
    let version: Version = serde_json::from_slice(&bytes).map_err(corrupt)?;
    let known = Scene::default().schema_version;
    check_version(version.schema_version.as_ref(), known, FILE)?;
    let mut scene: Scene = serde_json::from_slice(&bytes).map_err(corrupt)?;
    scene.validate().map_err(|error| {
        Error::new(Code::SceneInvalid, FILE, shortened_message(&error.0))
            .hint("formora scene diagnose --scene FILE checks the file")
    })?;
    crate::lighting::migrate_legacy_lights_in_scene(&mut scene);
    let migrated = Migrated {
        schema_version: SCHEMA_VERSION,
        from_schema_version: known,
        entities: scene.entities.len(),
        materials: scene.materials.len(),
        mesh_assets: scene.mesh_assets.len(),
        doors: scene.doors.len(),
        annotations: scene.annotations.len(),
    };
    Ok((scene, migrated))
}

#[derive(Serialize, JsonSchema)]
struct Info {
    /// The schema version of project.json.
    schema_version: u32,
    revision: u64,
    /// The size of project.json.
    document_bytes: u64,
    /// The number of files in assets, also of those that only the history uses.
    assets: u64,
    asset_bytes: u64,
    /// The sizes of the files in history together.
    history_bytes: u64,
    /// How many steps history.undo can go.
    undo_steps: usize,
    /// How many steps history.redo can go.
    redo_steps: usize,
}

fn info(cx: &mut QueryContext, _: Nothing) -> Result<Info> {
    let folder = cx.folder()?;
    let history = folder.history();
    let (assets, asset_bytes) = folder.asset_sizes()?;
    Ok(Info {
        schema_version: SCHEMA_VERSION,
        revision: folder.scene().revision,
        document_bytes: folder.document_bytes(),
        assets,
        asset_bytes,
        history_bytes: folder.history_bytes()?,
        undo_steps: history.undo.len(),
        redo_steps: history.redo.len(),
    })
}

// ---- history ----

fn one() -> usize {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Travel {
    /// How many steps, from 1 to 1000. All of them are done, or none.
    #[serde(default = "one")]
    #[schemars(range(min = 1, max = 1000))]
    pub steps: usize,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct Traveled {
    /// The names of the steps in the order in which they were undone or done again.
    pub operations: Vec<String>,
    /// How many steps can still be undone.
    pub undo_steps: usize,
    /// How many steps can still be done again.
    pub redo_steps: usize,
}

fn twenty() -> usize {
    20
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct List {
    /// The most steps to show, from 1 to 1000.
    #[serde(default = "twenty")]
    #[schemars(range(min = 1, max = 1000))]
    limit: usize,
}

#[derive(Serialize, JsonSchema)]
struct Listed {
    /// How many steps history.undo can go.
    undo_steps: usize,
    /// How many steps history.redo can go.
    redo_steps: usize,
    /// The newest first. The next step to undo is the first one that is not undone.
    steps: Vec<Shown>,
}

#[derive(Serialize, JsonSchema)]
struct Shown {
    /// The revision that the step made at first.
    revision: u64,
    /// Its name, and batch.run for a batch.
    operation: String,
    /// The changes that its answer had.
    changes: Value,
    /// Whether it was undone, so that history.redo can do it again.
    undone: bool,
}

fn list(cx: &mut QueryContext, input: List) -> Result<Listed> {
    let folder = cx.folder()?;
    let mut history = folder.history();
    let mut steps = Vec::new();
    // The step that was undone last stands at the end of its list, and it is the oldest one.
    let mut position = 0;
    while steps.len() < input.limit {
        let undone = position < history.redo.len();
        let entry = if undone {
            &history.redo[position]
        } else {
            let from_the_end = position - history.redo.len();
            match history.undo.iter().nth_back(from_the_end) {
                Some(entry) => entry,
                None => break,
            }
        };
        if let Some(step) = folder.step(entry) {
            steps.push(Shown {
                revision: step.revision,
                operation: step.operation,
                changes: step.changes,
                undone,
            });
            position += 1;
        } else if undone {
            // Redo cannot pass this step, so those that are newer do not count either.
            history.redo.drain(..=position);
            steps.clear();
            position = 0;
        } else {
            let older = history.undo.len() - (position - history.redo.len());
            history.undo.drain(..older);
        }
    }
    Ok(Listed {
        undo_steps: history.undo.len(),
        redo_steps: history.redo.len(),
        steps,
    })
}
