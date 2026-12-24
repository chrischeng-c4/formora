//! Operations: what an agent can do, registered once. See `docs/operations.md`.
use crate::batch;
use crate::error::{Code, Error, did_you_mean, quoted, shortened_message};
use crate::files::same_file;
use crate::project::{AssetId, not_implemented};
use crate::scene::{Scene, SceneError};
use crate::schema;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

pub type Result<T> = std::result::Result<T, Error>;

/// The most bytes of one input document.
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
/// The most characters of a summary.
pub const MAX_SUMMARY: usize = 120;
/// Field names whose flags the command line reads itself. `glb`, `request` and `scene`
/// mark a command from the time before operations.
pub const RESERVED_FIELDS: [&str; 8] = [
    "dry_run",
    "expect_revision",
    "glb",
    "help",
    "input",
    "project",
    "request",
    "scene",
];

/// What a call can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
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
    scene: Option<&'a Scene>,
    registry: &'a Registry,
    warnings: &'a mut Vec<Warning>,
}

impl<'a> QueryContext<'a> {
    /// `project.required` if the operation was registered with [`Operation::without_project`].
    pub fn scene(&self) -> Result<&'a Scene> {
        self.scene.ok_or_else(project_required)
    }

    /// The content of an asset of the project. It is checked against its name.
    pub fn asset(&self, _: &AssetId) -> Result<Arc<[u8]>> {
        not_implemented()
    }

    /// The registry that runs this call, for operations about operations.
    pub fn registry(&self) -> &'a Registry {
        self.registry
    }

    pub fn warn(&mut self, warning: Warning) {
        self.warnings.push(warning);
    }
}

/// What an edit receives: a copy of the scene that replaces the project if the call succeeds.
pub struct EditContext<'a> {
    scene: &'a mut Scene,
    warnings: &'a mut Vec<Warning>,
}

impl EditContext<'_> {
    pub fn scene(&self) -> &Scene {
        self.scene
    }

    /// The content of an asset of the project, or of one that this call added. It is checked
    /// against its name.
    pub fn asset(&self, _: &AssetId) -> Result<Arc<[u8]>> {
        not_implemented()
    }

    /// Keeps large data as an asset. Put the ID into the document. The file is written if the
    /// call succeeds and is no dry run.
    pub fn add_asset(&mut self, _: Vec<u8>) -> Result<AssetId> {
        not_implemented()
    }

    /// The registry sets `revision` after the handler, so a change to it has no effect.
    pub fn scene_mut(&mut self) -> &mut Scene {
        self.scene
    }

    pub fn warn(&mut self, warning: Warning) {
        self.warnings.push(warning);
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
    project: Option<Project<'a>>,
    warnings: &'a mut Vec<Warning>,
}

impl<'a> ExternalContext<'a> {
    /// `project.required` if the operation was registered with [`Operation::without_project`].
    pub fn scene(&self) -> Result<&'a Scene> {
        self.project
            .map(|project| project.scene)
            .ok_or_else(project_required)
    }

    /// The content of an asset of the project. It is checked against its name.
    pub fn asset(&self, _: &AssetId) -> Result<Arc<[u8]>> {
        not_implemented()
    }

    /// Where the project is saved, so that the operation can refuse to write over it.
    pub fn project_path(&self) -> Option<&'a Path> {
        self.project?.path
    }

    /// Whether `path` leads to the file of the project, by any name.
    pub fn is_project_file(&self, path: &Path) -> bool {
        self.project_path()
            .is_some_and(|project| same_file(project, path))
    }

    pub fn warn(&mut self, warning: Warning) {
        self.warnings.push(warning);
    }
}

pub(crate) fn project_required() -> Error {
    Error::new(Code::ProjectRequired, "", "the operation needs a project")
}

/// The input and output types of an operation end here. Behind these pointers every
/// operation has the same type, so the dispatch code exists once.
#[expect(
    clippy::type_complexity,
    reason = "three aliases would only repeat these lines"
)]
enum Run {
    Query(Box<dyn Fn(&mut QueryContext, Value) -> Result<Value> + Send + Sync>),
    Edit(Box<dyn Fn(&mut EditContext, Value) -> Result<Value> + Send + Sync>),
    External(Box<dyn Fn(&mut ExternalContext, Value) -> Result<Value> + Send + Sync>),
    /// `batch.run`, the only operation that runs operations.
    Batch,
}

pub(crate) fn decode<I: DeserializeOwned>(input: Value) -> Result<I> {
    serde_json::from_value(input)
        .map_err(|error| Error::new(Code::InputInvalid, "", error.to_string()))
}

fn encode<O: Serialize>(output: O) -> Value {
    // Only a map with keys that are not text fails, and such a type has no JSON Schema.
    serde_json::to_value(output).expect("an output type is JSON")
}

fn input_schema<I: JsonSchema>() -> Value {
    let settings = SchemaSettings::draft2020_12();
    settings.into_generator().into_root_schema_for::<I>().into()
}

fn output_schema<O: JsonSchema>() -> Value {
    let settings = SchemaSettings::draft2020_12().for_serialize();
    settings.into_generator().into_root_schema_for::<O>().into()
}

/// One capability: a name, a summary, two types, examples and a function.
pub struct Operation {
    name: String,
    summary: String,
    project: ProjectUse,
    examples: Vec<Example>,
    input: fn() -> Value,
    output: fn() -> Value,
    run: Run,
}

/// A complete input, and the edits that a new project needs before it.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Example {
    pub after: Vec<Step>,
    pub input: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Step {
    pub operation: String,
    pub input: Value,
}

impl Operation {
    fn new(
        name: &str,
        summary: &str,
        input: fn() -> Value,
        output: fn() -> Value,
        run: Run,
    ) -> Self {
        Self {
            name: name.into(),
            summary: summary.into(),
            project: ProjectUse::Required,
            examples: Vec::new(),
            input,
            output,
            run,
        }
    }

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
        let run = Run::Query(Box::new(move |cx, input| {
            run(cx, decode(input)?).map(encode)
        }));
        Self::new(name, summary, input_schema::<I>, output_schema::<O>, run)
    }

    /// Changes the project.
    pub fn edit<I, O>(name: &str, summary: &str, run: fn(&mut EditContext, I) -> Result<O>) -> Self
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
    {
        let run = Run::Edit(Box::new(move |cx, input| {
            run(cx, decode(input)?).map(encode)
        }));
        Self::new(name, summary, input_schema::<I>, output_schema::<O>, run)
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
        let run = Run::External(Box::new(move |cx, input| {
            run(cx, decode(input)?).map(encode)
        }));
        Self::new(name, summary, input_schema::<I>, output_schema::<O>, run)
    }

    /// `batch.run`. It changes the project through the operations that it runs.
    pub(crate) fn batch<I: JsonSchema, O: JsonSchema>(name: &str, summary: &str) -> Self {
        Self::new(
            name,
            summary,
            input_schema::<I>,
            output_schema::<O>,
            Run::Batch,
        )
    }

    /// The query or external operation works without a project and refuses one.
    #[must_use]
    pub fn without_project(mut self) -> Self {
        self.project = ProjectUse::None;
        self
    }

    /// The query also gets a scene that breaks a rule, because it reports broken rules.
    #[must_use]
    pub fn unchecked(mut self) -> Self {
        self.project = ProjectUse::Unchecked;
        self
    }

    /// An input that succeeds in a new, empty project. Paths are relative to `tests/fixtures`.
    #[must_use]
    pub fn example(self, input: Value) -> Self {
        self.example_after([], input)
    }

    /// An input that succeeds after some edits of a new, empty project.
    #[must_use]
    pub fn example_after<const N: usize>(
        mut self,
        after: [(&str, Value); N],
        input: Value,
    ) -> Self {
        let after = after.map(|(operation, input)| Step {
            operation: operation.into(),
            input,
        });
        self.examples.push(Example {
            after: after.into(),
            input,
        });
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The part of the name before the dot.
    pub fn domain(&self) -> &str {
        self.name.split_once('.').map_or("", |(domain, _)| domain)
    }

    /// The part of the name after the dot.
    pub fn verb(&self) -> &str {
        self.name.split_once('.').map_or("", |(_, verb)| verb)
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn effect(&self) -> Effect {
        match self.run {
            Run::Query(_) => Effect::Query,
            Run::Edit(_) | Run::Batch => Effect::Edit,
            Run::External(_) => Effect::External,
        }
    }

    /// Only queries and edits: a batch saves nothing but the project.
    pub(crate) fn runs_in_batch(&self) -> bool {
        matches!(self.run, Run::Query(_) | Run::Edit(_))
    }

    pub fn project(&self) -> ProjectUse {
        self.project
    }

    pub fn examples(&self) -> &[Example] {
        &self.examples
    }

    /// Generated on each call: a process uses few of the schemas.
    pub fn input_schema(&self) -> Value {
        (self.input)()
    }

    pub fn output_schema(&self) -> Value {
        (self.output)()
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
        match self {
            Self::InvalidName(name) => {
                write!(
                    f,
                    "{name:?} is not domain.verb, or for an alias one word, in snake case without digits"
                )
            }
            Self::DuplicateName(name) => write!(f, "{name} is registered twice"),
            Self::InvalidSummary(name) => {
                write!(
                    f,
                    "the summary of {name} is not one line of 1 to {MAX_SUMMARY} characters"
                )
            }
            Self::MissingExample(name) => write!(f, "{name} has no example"),
            Self::InvalidProjectUse(name) => {
                write!(f, "{name} is an edit, which needs a project that is valid")
            }
        }
    }
}

impl std::error::Error for RegistrationError {}

/// The project that one call reads. A failed call cannot have changed it.
#[derive(Debug, Clone, Copy)]
pub struct Project<'a> {
    pub scene: &'a Scene,
    pub path: Option<&'a Path>,
}

impl<'a> Project<'a> {
    /// A scene in memory that is saved nowhere.
    pub fn of(scene: &'a Scene) -> Self {
        Self { scene, path: None }
    }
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
    operations: BTreeMap<String, Operation>,
    aliases: BTreeMap<String, String>,
}

/// Lowercase words joined by `_`.
fn words(part: &str) -> bool {
    part.split('_')
        .all(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()))
}

fn is_name(name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(domain, verb)| words(domain) && words(verb))
}

/// Text as the search compares it.
fn searchable(text: &str) -> String {
    text.to_lowercase().replace(['-', '_', '.'], " ")
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cheap, so that a start with hundreds of operations stays fast. [`Registry::audit`]
    /// checks what needs a schema.
    pub fn add(&mut self, operation: Operation) -> std::result::Result<(), RegistrationError> {
        let name = operation.name.clone();
        let summary = &operation.summary;
        if !is_name(&name) {
            return Err(RegistrationError::InvalidName(name));
        }
        if summary.trim().is_empty()
            || summary.chars().count() > MAX_SUMMARY
            || summary.contains(char::is_control)
        {
            return Err(RegistrationError::InvalidSummary(name));
        }
        if operation.examples.is_empty() {
            return Err(RegistrationError::MissingExample(name));
        }
        if operation.effect() == Effect::Edit && operation.project != ProjectUse::Required {
            return Err(RegistrationError::InvalidProjectUse(name));
        }
        match self.operations.entry(name) {
            Entry::Vacant(entry) => {
                entry.insert(operation);
                Ok(())
            }
            Entry::Occupied(entry) => Err(RegistrationError::DuplicateName(entry.key().clone())),
        }
    }

    /// Another name for an operation on the command line: one word, for example `batch`.
    /// The target does not have to be registered.
    pub fn alias(
        &mut self,
        alias: &str,
        target: &str,
    ) -> std::result::Result<(), RegistrationError> {
        // `ops` is the command that runs operations by name.
        if !words(alias) || alias == "ops" {
            return Err(RegistrationError::InvalidName(alias.into()));
        }
        match self.aliases.entry(alias.into()) {
            Entry::Vacant(entry) => {
                entry.insert(target.into());
                Ok(())
            }
            Entry::Occupied(entry) => Err(RegistrationError::DuplicateName(entry.key().clone())),
        }
    }

    /// The aliases whose target is registered, each with it, in the order of the aliases.
    pub fn aliases(&self) -> Vec<(&str, &str)> {
        self.aliases
            .iter()
            .filter(|(_, target)| self.operations.contains_key(*target))
            .map(|(alias, target)| (alias.as_str(), target.as_str()))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.operations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.operations.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Operation> {
        self.operations.values()
    }

    /// `op.not_found` has the closest names in its hint.
    pub fn find(&self, name: &str) -> Result<&Operation> {
        self.operations.get(name).ok_or_else(|| {
            let mut hint = did_you_mean(name, self.operations.keys().map(String::as_str));
            if hint.is_empty() {
                hint = "find one with ops list --search".into();
            }
            let message = format!("there is no operation {}", quoted(name));
            Error::new(Code::OpNotFound, "/operation", message).hint(hint)
        })
    }

    /// The operations that have every word of `text`, best match first.
    pub fn search(&self, domain: Option<&str>, text: &str) -> Vec<&Operation> {
        let text = searchable(text);
        let words: Vec<_> = text.split_whitespace().collect();
        let mut found: Vec<_> = self
            .iter()
            .filter(|operation| domain.is_none_or(|domain| domain == operation.domain()))
            .filter_map(|operation| Some((score(operation, &words)?, operation)))
            .collect();
        // Stable, so that equal scores keep the order of the names.
        found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        found.into_iter().map(|(_, operation)| operation).collect()
    }

    /// Checks the input and runs the operation. Nothing is saved.
    /// An operation without a project does not get the one that the caller has.
    pub fn run(&self, name: &str, input: Value, project: Option<Project>) -> Result<Outcome> {
        let operation = self.find(name)?;
        let project = match operation.project {
            ProjectUse::None => None,
            _ => Some(project.ok_or_else(project_required)?),
        };
        schema::check(&operation.input_schema(), &input)?;
        if let (ProjectUse::Required, Some(project)) = (operation.project, project) {
            project.scene.validate().map_err(scene_invalid)?;
        }
        let mut warnings = Vec::new();
        let (result, scene) = match operation.run {
            Run::Batch => {
                let project = project.ok_or_else(project_required)?;
                batch::run(self, input, project, &mut warnings)?
            }
            _ => {
                let (result, mut scene) = self.apply(operation, input, project, &mut warnings)?;
                if let (Some(after), Some(project)) = (&mut scene, project) {
                    after.revision = next_revision(project.scene.revision)?;
                }
                (result, scene)
            }
        };
        Ok(Outcome {
            scene,
            result,
            warnings,
        })
    }

    /// Calls the handler. The input has passed the schema, and the scene of an edit is
    /// valid. The new scene still has the old revision.
    pub(crate) fn apply(
        &self,
        operation: &Operation,
        input: Value,
        project: Option<Project>,
        warnings: &mut Vec<Warning>,
    ) -> Result<(Value, Option<Scene>)> {
        let mut scene = None;
        let result = match &operation.run {
            Run::Query(run) => run(
                &mut QueryContext {
                    scene: project.map(|project| project.scene),
                    registry: self,
                    warnings,
                },
                input,
            )?,
            Run::External(run) => run(&mut ExternalContext { project, warnings }, input)?,
            Run::Edit(run) => {
                let before = project.ok_or_else(project_required)?.scene;
                let mut after = before.clone();
                let context = &mut EditContext {
                    scene: &mut after,
                    warnings,
                };
                let result = run(context, input)?;
                // An asset that the edit left alone is still valid. That keeps a long
                // batch from checking every mesh once for each step.
                after
                    .validate_with(|id, asset| match before.mesh_assets.get(id) {
                        Some(old) if old == asset => Ok(()),
                        _ => asset.validate(),
                    })
                    .map_err(scene_invalid)?;
                scene = Some(after);
                result
            }
            // `run` handles it, and a batch does not run it.
            Run::Batch => unreachable!("a batch is not a step"),
        };
        Ok((result, scene))
    }

    /// Mistakes in the schemas and examples of all operations, one sentence each.
    /// It generates every schema, so a test calls it and the binary does not.
    pub fn audit(&self) -> Vec<String> {
        let mut found = Vec::new();
        for operation in self.iter() {
            let input = operation.input_schema();
            let mut add = |mistake: String| found.push(format!("{}: {mistake}", operation.name));
            if input["type"] != "object" {
                add("the input is not an object".into());
            }
            if input["additionalProperties"] != false {
                add("the input accepts unknown fields; add serde(deny_unknown_fields)".into());
            }
            for (field, schema) in input["properties"].as_object().into_iter().flatten() {
                let words = |word: &str| {
                    !word.is_empty()
                        && word
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                };
                if !field.split('_').all(words) {
                    add(format!("the field {field} is not in snake case"));
                }
                if RESERVED_FIELDS.contains(&field.as_str()) {
                    add(format!("the field name {field} is reserved"));
                }
                if schema["description"].as_str().is_none_or(str::is_empty) {
                    add(format!("the field {field} has no description"));
                }
            }
            for (side, schema) in [("input", &input), ("output", &operation.output_schema())] {
                for keyword in schema::unknown_keywords(schema) {
                    add(format!(
                        "the {side} schema has the unknown keyword {keyword}"
                    ));
                }
            }
            for (i, example) in operation.examples.iter().enumerate() {
                if let Err(error) = schema::check(&input, &example.input) {
                    add(format!("example {i}: {}: {error}", error.path));
                }
                for step in &example.after {
                    let problem = match self.find(&step.operation) {
                        Err(error) => Some(error.to_string()),
                        Ok(edit) if edit.effect() != Effect::Edit => {
                            Some(format!("{} is not an edit", edit.name))
                        }
                        Ok(edit) => schema::check(&edit.input_schema(), &step.input)
                            .err()
                            .map(|error| format!("{} at {}: {error}", edit.name, error.path)),
                    };
                    if let Some(problem) = problem {
                        add(format!("the steps before example {i}: {problem}"));
                    }
                }
            }
        }
        found
    }
}

pub(crate) fn next_revision(revision: u64) -> Result<u64> {
    revision
        .checked_add(1)
        .ok_or_else(|| Error::new(Code::SceneInvalid, "", "the scene revision is exhausted"))
}

fn scene_invalid(error: SceneError) -> Error {
    Error::new(Code::SceneInvalid, "", shortened_message(&error.0))
        .hint("scene.diagnose checks a saved project")
}

/// The sum over all words, or `None` if one occurs nowhere.
fn score(operation: &Operation, words: &[&str]) -> Option<u32> {
    let name = searchable(&operation.name);
    let summary = searchable(&operation.summary);
    // Generated only for a word that is in neither text.
    let mut fields = None;
    words
        .iter()
        .map(|word| {
            if name.contains(word) {
                return Some(4);
            }
            if summary.contains(word) {
                return Some(2);
            }
            let fields: &String = fields.get_or_insert_with(|| {
                let schema = operation.input_schema();
                let properties = schema["properties"].as_object();
                let names: Vec<_> = properties.into_iter().flat_map(|p| p.keys()).collect();
                searchable(
                    &names
                        .into_iter()
                        .fold(String::new(), |all, name| all + name + "\n"),
                )
            });
            fields.contains(word).then_some(1)
        })
        .sum()
}
