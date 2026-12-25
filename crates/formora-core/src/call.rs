//! One call as every frontend makes it. What surrounds [`Registry::run`] stands here once,
//! for the command line, MCP and `serve`.
use crate::changes;
use crate::error::{Code, Error};
use crate::operation::{Effect, Project, ProjectUse, Registry, Result, Warning};
use crate::project::{NewAssets, document, history::History};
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
    /// The assets that go with the scene, besides its meshes.
    pub assets: NewAssets,
    /// The documents before and after a change. A big one takes time to make.
    pub(crate) documents: Option<[Value; 2]>,
    /// What can be undone after an undo or redo. Any other edit adds a step.
    pub(crate) history: Option<History>,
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

impl Registry {
    /// Runs an operation with the options of the caller. Nothing is saved.
    pub fn call(
        &self,
        name: &str,
        input: Value,
        project: Option<Project>,
        options: Options,
    ) -> Result<Completed> {
        let mut completed = self.complete(name, input, project, options)?;
        if options.dry_run {
            completed.scene = None;
            completed.assets = NewAssets::new();
            completed.documents = None;
            completed.history = None;
        }
        Ok(completed)
    }

    /// [`Registry::call`] that also gives the scene of a dry run, for the checks of a save.
    pub(crate) fn complete(
        &self,
        name: &str,
        input: Value,
        project: Option<Project>,
        options: Options,
    ) -> Result<Completed> {
        let operation = self.find(name)?;
        let is_new = operation.project() == ProjectUse::New;
        let without_project = is_new || operation.project() == ProjectUse::None;
        let project = project.filter(|_| !without_project);
        if options.dry_run && operation.effect() == Effect::External {
            let message = format!("{name} writes files by its nature and has no dry run");
            return Err(unsupported(message));
        }
        if let Some(expected) = options.expect_revision {
            if is_new {
                let message = format!("{name} makes a project, so there is no revision before it");
                return Err(unsupported(message));
            }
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
        let outcome = self.run_with_dry_run(name, input, project, options.dry_run)?;
        let nothing = Scene::default();
        // A new project is compared with an empty one.
        let before = project.map(|project| project.scene);
        let before = before.or(is_new.then_some(&nothing));
        let documents = before.zip(outcome.scene.as_ref());
        // A document has the names of its meshes, so their content is not compared.
        let documents = documents.map(|(before, after)| [before, after].map(document::of));
        let changes = before.map(|_| match &documents {
            Some([before, after]) => changes::between(before, after),
            None => json!({}),
        });
        let after = outcome.scene.as_ref();
        // A dry run leaves the project at its revision.
        let after = after.filter(|_| is_new || !options.dry_run);
        let revision = after.or(before).map(|scene| scene.revision);
        Ok(Completed {
            assets: outcome.assets,
            documents,
            history: outcome.history,
            scene: outcome.scene,
            revision,
            changes,
            result: outcome.result,
            warnings: outcome.warnings,
        })
    }
}
