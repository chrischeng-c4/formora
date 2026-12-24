//! Operations: what an agent can do, registered once. See `docs/operations.md`.
// Signatures only. The implementation of #125 makes this attribute a warning.
#![expect(unused_variables, reason = "not implemented")]
use crate::error::{Code, Error};
use crate::scene::Scene;
use schemars::JsonSchema;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::fmt;
use std::path::Path;

pub type Result<T> = std::result::Result<T, Error>;

/// The most bytes of one input document.
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
/// The most characters of a summary.
pub const MAX_SUMMARY: usize = 120;
/// Field names that the frontends use themselves.
pub const RESERVED_FIELDS: [&str; 2] = ["input", "project"];

/// What a call can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Nothing
    Query,
    /// The project
    Edit,
    /// Files outside the project, or it uses the GPU. The project does not change.
    External,
}

/// Whether a call gets a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectUse {
    Required,
    /// Required, but its scene can break the rules of the format.
    Unchecked,
    None,
}

/// Something that the caller should know although the call succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: Code,
    pub message: String,
    /// JSON Pointer into the scene document. Empty for the whole document.
    pub path: String,
}

/// What a query receives. It gives no way to change the project:
///
/// ```
/// # use formora_core::operation::{QueryContext, Result};
/// fn count(cx: &mut QueryContext) -> Result<usize> {
///     Ok(cx.scene()?.annotations.len())
/// }
/// ```
///
/// ```compile_fail
/// # use formora_core::operation::{QueryContext, Result};
/// fn clear(cx: &mut QueryContext) -> Result<usize> {
///     cx.scene()?.annotations.clear();
///     Ok(0)
/// }
/// ```
pub struct QueryContext<'a> {
    _unwritten: &'a (),
}

impl<'a> QueryContext<'a> {
    /// `project.required` if the operation was registered with [`Operation::without_project`].
    pub fn scene(&self) -> Result<&'a Scene> {
        todo!("#125: query context")
    }

    /// The registry that runs this call, for operations about operations.
    pub fn registry(&self) -> &'a Registry {
        todo!("#125: query context")
    }

    pub fn warn(&mut self, warning: Warning) {
        todo!("#125: query context")
    }
}

/// What an edit receives: a copy of the scene that replaces the project if the call succeeds.
pub struct EditContext<'a> {
    _unwritten: &'a (),
}

impl EditContext<'_> {
    pub fn scene(&self) -> &Scene {
        todo!("#125: edit context")
    }

    /// The registry sets `revision` after the handler, so a change to it has no effect.
    pub fn scene_mut(&mut self) -> &mut Scene {
        todo!("#125: edit context")
    }

    pub fn warn(&mut self, warning: Warning) {
        todo!("#125: edit context")
    }
}

/// What an external operation receives. Like a query it cannot change the project.
///
/// ```compile_fail
/// # use formora_core::operation::{ExternalContext, Result};
/// fn clear(cx: &mut ExternalContext) -> Result<usize> {
///     cx.scene()?.annotations.clear();
///     Ok(0)
/// }
/// ```
pub struct ExternalContext<'a> {
    _unwritten: &'a (),
}

impl<'a> ExternalContext<'a> {
    /// `project.required` if the operation was registered with [`Operation::without_project`].
    pub fn scene(&self) -> Result<&'a Scene> {
        todo!("#125: external context")
    }

    /// Where the project is saved, so that the operation can refuse to write over it.
    pub fn project_path(&self) -> Option<&'a Path> {
        todo!("#125: external context")
    }

    pub fn warn(&mut self, warning: Warning) {
        todo!("#125: external context")
    }
}

/// One capability: a name, a summary, two types, examples and a function.
pub struct Operation {
    _unwritten: (),
}

/// A complete input, and the edits that a new project needs before it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Example {
    pub after: Vec<Step>,
    pub input: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    pub operation: String,
    pub input: Value,
}

impl Operation {
    /// Reads the project, or a file that the input names.
    pub fn query<I, O>(
        name: &str,
        summary: &str,
        run: fn(&mut QueryContext, I) -> Result<O>,
    ) -> Self
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
    {
        todo!("#125: registration of {name}")
    }

    /// Changes the project.
    pub fn edit<I, O>(name: &str, summary: &str, run: fn(&mut EditContext, I) -> Result<O>) -> Self
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
    {
        todo!("#125: registration of {name}")
    }

    /// Writes files outside the project, or uses the GPU.
    pub fn external<I, O>(
        name: &str,
        summary: &str,
        run: fn(&mut ExternalContext, I) -> Result<O>,
    ) -> Self
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
    {
        todo!("#125: registration of {name}")
    }

    /// The query or external operation works without a project and refuses one.
    #[must_use]
    pub fn without_project(self) -> Self {
        todo!("#125: registration")
    }

    /// The query also gets a scene that breaks a rule, because it reports broken rules.
    #[must_use]
    pub fn unchecked(self) -> Self {
        todo!("#125: registration")
    }

    /// An input that succeeds in a new, empty project. Paths are relative to `tests/fixtures`.
    #[must_use]
    pub fn example(self, input: Value) -> Self {
        todo!("#125: registration")
    }

    /// An input that succeeds after some edits of a new, empty project.
    #[must_use]
    pub fn example_after<const N: usize>(self, after: [(&str, Value); N], input: Value) -> Self {
        todo!("#125: registration")
    }

    pub fn name(&self) -> &str {
        todo!("#125: operation")
    }

    /// The part of the name before the dot.
    pub fn domain(&self) -> &str {
        todo!("#125: operation")
    }

    /// The part of the name after the dot.
    pub fn verb(&self) -> &str {
        todo!("#125: operation")
    }

    pub fn summary(&self) -> &str {
        todo!("#125: operation")
    }

    pub fn effect(&self) -> Effect {
        todo!("#125: operation")
    }

    pub fn project(&self) -> ProjectUse {
        todo!("#125: operation")
    }

    pub fn examples(&self) -> &[Example] {
        todo!("#125: operation")
    }

    /// Generated on each call: a process uses few of the schemas.
    pub fn input_schema(&self) -> Value {
        todo!("#125: operation")
    }

    pub fn output_schema(&self) -> Value {
        todo!("#125: operation")
    }
}

/// A mistake of the author of an operation, not of its caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationError {
    /// Not `domain.verb` in snake case
    InvalidName(String),
    DuplicateName(String),
    /// Empty, over [`MAX_SUMMARY`] characters, or more than one line
    InvalidSummary(String),
    MissingExample(String),
    /// An edit without a project, or an edit that accepts a broken one
    InvalidProjectUse(String),
}

impl fmt::Display for RegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("#125: registration error")
    }
}

impl std::error::Error for RegistrationError {}

/// The project that one call reads. A failed call cannot have changed it.
#[derive(Debug, Clone, Copy)]
pub struct Project<'a> {
    pub scene: &'a Scene,
    pub path: Option<&'a Path>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// The new scene after an edit. The caller saves it, or drops it.
    pub scene: Option<Scene>,
    pub result: Value,
    pub warnings: Vec<Warning>,
}

/// Every operation of a program, in the order of their names.
#[derive(Default)]
pub struct Registry {
    _unwritten: (),
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cheap, so that a start with hundreds of operations stays fast. [`Registry::audit`]
    /// checks what needs a schema.
    pub fn add(&mut self, operation: Operation) -> std::result::Result<(), RegistrationError> {
        todo!("#125: registry")
    }

    pub fn len(&self) -> usize {
        todo!("#125: registry")
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &Operation> {
        todo!("#125: registry");
        #[expect(unreachable_code, reason = "gives the type")]
        std::iter::empty()
    }

    /// `op.not_found` has the closest names in its hint.
    pub fn find(&self, name: &str) -> Result<&Operation> {
        todo!("#125: registry")
    }

    /// The operations that have every word of `text`, best match first.
    pub fn search(&self, domain: Option<&str>, text: &str) -> Vec<&Operation> {
        todo!("#125: registry")
    }

    /// Checks the input and runs the operation. Nothing is saved.
    pub fn run(&self, name: &str, input: Value, project: Option<Project>) -> Result<Outcome> {
        todo!("#125: registry")
    }

    /// Mistakes in the schemas and examples of all operations, one sentence each.
    /// It generates every schema, so a test calls it and the binary does not.
    pub fn audit(&self) -> Vec<String> {
        todo!("#125: registry")
    }
}

/// Adds the operations that need only the scene, and `ops.list` and `ops.describe`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    todo!("#125: operations of formora-core")
}
