//! One call as every frontend makes it. What surrounds [`Registry::run`] stands here once,
//! for the command line, MCP and `serve`.
use crate::operation::{Project, Registry, Result, Warning};
use crate::scene::Scene;
use serde_json::Value;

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

impl Registry {
    /// Runs an operation with the options of the caller. Nothing is saved.
    pub fn call(
        &self,
        name: &str,
        input: Value,
        project: Option<Project>,
        options: Options,
    ) -> Result<Completed> {
        let _ = (name, input, project, options);
        todo!("#126: dry run, expected revision and changes")
    }
}
