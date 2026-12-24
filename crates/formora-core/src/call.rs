//! One call as every frontend makes it. What surrounds [`Registry::run`] stands here once,
//! for the command line, MCP and `serve`.
use crate::changes;
use crate::error::{Code, Error};
use crate::operation::{Effect, Project, ProjectUse, Registry, Result, Warning};
use crate::scene::Scene;
use serde_json::{Value, json};

/// What a caller can ask of any operation, besides its input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// Report the changes and give nothing to save.
    pub dry_run: bool,
    /// Fail with `revision.conflict` if the project has another revision.
    pub expect_revision: Option<u64>,
}

/// A call that succeeded.
#[derive(Debug, Clone, PartialEq)]
pub struct Completed {
    /// The scene to save. `None` if the call changes nothing or was a dry run.
    pub scene: Option<Scene>,
    /// The revision of the project after the call. `None` without a project.
    pub revision: Option<u64>,
    /// What [`crate::changes::between`] finds. `None` without a project.
    pub changes: Option<Value>,
    pub result: Value,
    pub warnings: Vec<Warning>,
}

fn unsupported(message: String) -> Error {
    Error::new(Code::InputUnsupported, "", message)
}

fn document(scene: &Scene) -> Value {
    // Every key of a scene is text.
    serde_json::to_value(scene).expect("a scene is JSON")
}

impl Registry {
    /// Runs an operation with the options of the caller. Nothing is saved.
    pub fn call(
        &self,
        name: &str,
        input: Value,
        project: Option<Project>,
        options: Options,
    ) -> Result<Completed> {
        let operation = self.find(name)?;
        let without_project = operation.project() == ProjectUse::None;
        let project = project.filter(|_| !without_project);
        if options.dry_run && operation.effect() == Effect::External {
            let message = format!("{name} writes files by its nature and has no dry run");
            return Err(unsupported(message));
        }
        if let Some(expected) = options.expect_revision {
            if without_project {
                let message = format!("{name} takes no project, so it expects no revision");
                return Err(unsupported(message));
            }
            let current = project.map(|project| project.scene.revision);
            if let Some(current) = current.filter(|current| *current != expected) {
                let message = format!("the project has the revision {current}, not {expected}");
                return Err(Error::new(Code::RevisionConflict, "", message)
                    .hint("read the project again before you repeat the call"));
            }
        }
        let outcome = self.run(name, input, project)?;
        let changes = project.map(|project| match &outcome.scene {
            Some(after) => changes::between(&document(project.scene), &document(after)),
            None => json!({}),
        });
        let scene = outcome.scene.filter(|_| !options.dry_run);
        let revision = project.map(|project| {
            scene
                .as_ref()
                .map_or(project.scene.revision, |scene| scene.revision)
        });
        Ok(Completed {
            scene,
            revision,
            changes,
            result: outcome.result,
            warnings: outcome.warnings,
        })
    }
}
