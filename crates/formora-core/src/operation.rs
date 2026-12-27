//! Operations: what an agent can do, registered once. See `docs/operations.md`.
use crate::batch;
use crate::delta::{self, SceneUndo};
use crate::error::{Code, Error, did_you_mean, quoted, shortened_message};
use crate::evaluated::{Run as Evaluate, Stage};
use crate::files::{is_inside, same_file};
use crate::project::history::{Direction, History};
use crate::project::operations::{Travel, Traveled};
use crate::project::{AssetId, Folder, NewAssets, assets, document, history_empty};
use crate::scene::{Scene, SceneError};
use crate::schema;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, OnceLock};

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
    /// The call makes the project, and nothing may be at its place.
    New,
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
    project: Option<Project<'a>>,
    assets: &'a NewAssets,
    registry: &'a Registry,
    warnings: &'a mut Vec<Warning>,
    dry_run: bool,
}

impl<'a> QueryContext<'a> {
    /// True when the caller asked for `--dry-run`.
    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    /// `project.required` if the operation was registered with [`Operation::without_project`].
    pub fn scene(&self) -> Result<&'a Scene> {
        let project = self.project.ok_or_else(project_required)?;
        Ok(project.scene)
    }

    /// The content of an asset of the project. It is checked against its name.
    pub fn asset(&self, id: &AssetId) -> Result<Arc<[u8]>> {
        read_asset(id, self.assets, self.project)
    }

    /// The saved project, for operations about it.
    pub(crate) fn folder(&self) -> Result<&'a Folder> {
        let project = self.project.ok_or_else(project_required)?;
        project.folder.ok_or_else(|| {
            let message = "the operation needs a project that is saved in a folder";
            Error::new(Code::ProjectRequired, "", message)
        })
    }

    /// The registry that runs this call, for operations about operations.
    pub fn registry(&self) -> &'a Registry {
        self.registry
    }

    pub fn warn(&mut self, warning: Warning) {
        self.warnings.push(warning);
    }

    /// Runs a batch of built-in query-only operations on this context.
    pub fn run_query_batch(&mut self, operations: Value) -> Result<Value> {
        let scene = self.scene()?;
        batch::run_builtin_queries(self.registry, operations, scene, self.assets, self.warnings)
    }
}

/// Context passed to [`Operation::create_with_assets`] so a new project can include initial assets.
pub struct CreateContext<'a> {
    assets: &'a mut NewAssets,
    dry_run: bool,
}

impl CreateContext<'_> {
    /// True when the caller asked for `--dry-run`.
    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    /// Stores initial immutable asset bytes in the new project's `assets/` directory.
    pub fn add_asset(&mut self, bytes: Vec<u8>) -> Result<AssetId> {
        assets::check_size(&bytes)?;
        let id = AssetId::of(&bytes);
        self.assets.insert(id, bytes.into());
        Ok(id)
    }
}

/// What an edit receives: a mutable scene that replaces the project if the call succeeds.
pub struct EditContext<'a> {
    scene: &'a mut Scene,
    undo: Option<&'a mut SceneUndo>,
    folder: Option<&'a Folder>,
    assets: &'a mut NewAssets,
    registry: &'a Registry,
    warnings: &'a mut Vec<Warning>,
    defer_writes: bool,
}

impl<'a> EditContext<'a> {
    pub fn scene(&self) -> &Scene {
        self.scene
    }

    /// The saved project folder path, if this edit runs on an on-disk project.
    pub(crate) fn folder_path(&self) -> Option<Arc<Path>> {
        self.folder.map(|f| Arc::clone(f.path()))
    }

    /// The registry that runs this call, for its evaluators.
    pub fn registry(&self) -> &'a Registry {
        self.registry
    }

    /// The saved project folder, for operations that resolve paths relative to it.
    pub(crate) fn folder(&self) -> Result<&'a Folder> {
        self.folder.ok_or_else(|| {
            let message = "the operation needs a project that is saved in a folder";
            Error::new(Code::ProjectRequired, "", message)
        })
    }

    /// The content of an asset of the project, or of one that this call added. It is checked
    /// against its name.
    pub fn asset(&self, id: &AssetId) -> Result<Arc<[u8]>> {
        if let Some(bytes) = self.assets.get(id) {
            return Ok(Arc::clone(bytes));
        }
        let folder = self.folder.ok_or_else(project_required)?;
        assets::read(folder.path(), id).map(Arc::from)
    }

    /// Keeps large data as an asset. Put the ID into the document. The file is written if the
    /// call succeeds and is no dry run.
    pub fn add_asset(&mut self, bytes: Vec<u8>) -> Result<AssetId> {
        assets::check_size(&bytes)?;
        let id = AssetId::of(&bytes);
        self.assets.insert(id, bytes.into());
        Ok(id)
    }

    /// Writes a content-addressed asset immediately to `assets/` on disk (for incremental bakers).
    /// Returns the asset ID without waiting for the operation to finish.
    /// In `--dry-run`, inside `batch.run`, or without a saved project folder, buffers in memory only.
    pub fn write_asset_atomic(&mut self, bytes: Vec<u8>) -> Result<AssetId> {
        assets::check_size(&bytes)?;
        let id = AssetId::of(&bytes);
        let arc: Arc<[u8]> = bytes.into();
        if !self.defer_writes {
            if let Some(folder) = self.folder {
                let mut batch = NewAssets::new();
                batch.insert(id, Arc::clone(&arc));
                assets::write(folder.path(), &batch).map_err(|error| {
                    Error::new(
                        Code::ProjectIo,
                        format!("/assets/{id}"),
                        format!("cannot write asset: {error}"),
                    )
                })?;
            }
        }
        self.assets.insert(id, arc);
        Ok(id)
    }

    /// Atomically flushes the current scene document to `project.json` on disk (for incremental
    /// bakers that must preserve completed frames across interrupts or budget limits).
    /// In `--dry-run`, inside `batch.run`, or without a saved project folder, this is a no-op.
    pub fn flush_scene(&mut self) -> Result<()> {
        if self.defer_writes {
            return Ok(());
        }
        let Some(folder) = self.folder else {
            return Ok(());
        };
        let bytes = document::to_bytes(&document::of(self.scene))?;
        let path = folder.document_path();
        crate::project::write_bytes_atomic(&path, &bytes)
            .and_then(|()| crate::project::sync_folder_now(folder.path()))
            .map_err(|error| {
                Error::new(
                    Code::ProjectIo,
                    "",
                    format!("cannot flush project.json: {error}"),
                )
            })
    }

    /// Applies a [`crate::scene::Command`] incrementally, recording only touched keys for
    /// validation, `changes`, undo patches, and rollback on error.
    pub(crate) fn apply_command(&mut self, command: crate::scene::Command) -> Result<()> {
        match self.undo.as_deref_mut() {
            Some(undo) => command.apply_tracked(self.scene, undo),
            None => command.apply(self.scene),
        }
    }

    /// The registry sets `revision` after the handler, so a change to it has no effect.
    pub fn scene_mut(&mut self) -> &mut Scene {
        if let Some(undo) = self.undo.as_deref_mut() {
            undo.ensure_full_backup(self.scene);
        }
        self.scene
    }

    pub fn warn(&mut self, warning: Warning) {
        self.warnings.push(warning);
    }

    /// Runs a batch of built-in operations atomically on this edit context.
    ///
    /// On failure, rolls back all mutations made inside this batch and leaves `revision`
    /// unchanged. Plugin operations and `plugin.*` are disallowed to prevent recursion.
    pub fn run_batch(&mut self, operations: Value) -> Result<Value> {
        let base_revision = self.scene.revision;
        let project_path = self.folder.map(|f| f.path().as_ref());
        match self.undo.as_deref_mut() {
            Some(undo) => {
                let (result, _) = batch::run_builtin_tracked(
                    self.registry,
                    operations,
                    self.scene,
                    undo,
                    project_path,
                    self.folder,
                    self.assets,
                    self.warnings,
                )?;
                self.scene.revision = base_revision;
                Ok(result)
            }
            None => {
                let mut undo = SceneUndo::default();
                let res = batch::run_builtin_tracked(
                    self.registry,
                    operations,
                    self.scene,
                    &mut undo,
                    project_path,
                    self.folder,
                    self.assets,
                    self.warnings,
                );
                match res {
                    Ok((result, _)) => {
                        self.scene.revision = base_revision;
                        Ok(result)
                    }
                    Err(err) => {
                        undo.rollback(self.scene);
                        self.scene.revision = base_revision;
                        Err(err)
                    }
                }
            }
        }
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
    assets: &'a NewAssets,
    registry: &'a Registry,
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
    pub fn asset(&self, id: &AssetId) -> Result<Arc<[u8]>> {
        read_asset(id, self.assets, self.project)
    }

    /// Where the project is saved, so that the operation can refuse to write over it.
    pub fn project_path(&self) -> Option<&'a Path> {
        self.project?.path
    }

    /// The registry that runs this call, for its evaluators.
    pub fn registry(&self) -> &'a Registry {
        self.registry
    }

    /// Whether `path` is the project or something in it, by any name. It does not have to exist.
    pub fn is_in_project(&self, path: &Path) -> bool {
        self.project_path().is_some_and(|project| {
            is_inside(project, path) || same_file(&project.join(document::NAME), path)
        })
    }

    pub fn warn(&mut self, warning: Warning) {
        self.warnings.push(warning);
    }
}

fn read_asset(id: &AssetId, new: &NewAssets, project: Option<Project>) -> Result<Arc<[u8]>> {
    if let Some(bytes) = new.get(id) {
        return Ok(Arc::clone(bytes));
    }
    let folder = project.and_then(|project| project.folder);
    let folder = folder.ok_or_else(project_required)?;
    assets::read(folder.path(), id).map(Arc::from)
}

pub(crate) fn project_required() -> Error {
    Error::new(Code::ProjectRequired, "", "the operation needs a project")
}

/// The input and output types of an operation end here. Behind these pointers every
/// operation has the same type, so the dispatch code exists once.
#[expect(
    clippy::type_complexity,
    reason = "aliases would only repeat these lines"
)]
enum Run {
    Query(Box<dyn Fn(&mut QueryContext, Value) -> Result<Value> + Send + Sync>),
    Edit(Box<dyn Fn(&mut EditContext, Value) -> Result<Value> + Send + Sync>),
    External(Box<dyn Fn(&mut ExternalContext, Value) -> Result<Value> + Send + Sync>),
    /// Makes the scene of a new project.
    Create(Box<dyn Fn(&mut QueryContext, Value) -> Result<(Scene, Value)> + Send + Sync>),
    /// Makes the scene and initial content-addressed assets of a new project.
    CreateWithAssets(
        Box<dyn Fn(&mut CreateContext, Value) -> Result<(Scene, Value)> + Send + Sync>,
    ),
    /// `history.undo` and `history.redo`, which replace the document by another one.
    Travel(Direction),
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

fn empty_schema() -> Value {
    Value::Null
}

/// One capability: a name, a summary, two types, examples and a function.
pub struct Operation {
    name: String,
    summary: String,
    project: ProjectUse,
    dynamic: bool,
    examples: Vec<Example>,
    input: fn() -> Value,
    input_cache: OnceLock<Value>,
    output: fn() -> Value,
    output_cache: OnceLock<Value>,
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
            dynamic: false,
            examples: Vec::new(),
            input,
            input_cache: OnceLock::new(),
            output,
            output_cache: OnceLock::new(),
            run,
        }
    }

    /// Creates a dynamic query operation backed by runtime JSON Schemas (used by plugins).
    pub fn dynamic_query(
        name: &str,
        summary: &str,
        input_schema: Value,
        output_schema: Value,
        examples: Vec<Example>,
        run: impl Fn(&mut QueryContext, Value) -> Result<Value> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            summary: summary.into(),
            project: ProjectUse::Required,
            dynamic: true,
            examples,
            input: empty_schema,
            input_cache: OnceLock::from(input_schema),
            output: empty_schema,
            output_cache: OnceLock::from(output_schema),
            run: Run::Query(Box::new(run)),
        }
    }

    /// Creates a dynamic edit operation backed by runtime JSON Schemas (used by plugins).
    pub fn dynamic_edit(
        name: &str,
        summary: &str,
        input_schema: Value,
        output_schema: Value,
        examples: Vec<Example>,
        run: impl Fn(&mut EditContext, Value) -> Result<Value> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            summary: summary.into(),
            project: ProjectUse::Required,
            dynamic: true,
            examples,
            input: empty_schema,
            input_cache: OnceLock::from(input_schema),
            output: empty_schema,
            output_cache: OnceLock::from(output_schema),
            run: Run::Edit(Box::new(run)),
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

    /// Makes a new project. The context has no project, and the scene is the content.
    pub fn create<I, O>(
        name: &str,
        summary: &str,
        run: fn(&mut QueryContext, I) -> Result<(Scene, O)>,
    ) -> Self
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
    {
        let run = Run::Create(Box::new(move |cx, input| {
            run(cx, decode(input)?).map(|(scene, output)| (scene, encode(output)))
        }));
        Self {
            project: ProjectUse::New,
            ..Self::new(name, summary, input_schema::<I>, output_schema::<O>, run)
        }
    }

    /// Makes a new project with initial content-addressed assets.
    pub fn create_with_assets<I, O>(
        name: &str,
        summary: &str,
        run: fn(&mut CreateContext, I) -> Result<(Scene, O)>,
    ) -> Self
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
    {
        let run = Run::CreateWithAssets(Box::new(move |cx, input| {
            run(cx, decode(input)?).map(|(scene, output)| (scene, encode(output)))
        }));
        Self {
            project: ProjectUse::New,
            ..Self::new(name, summary, input_schema::<I>, output_schema::<O>, run)
        }
    }

    /// `history.undo` and `history.redo`.
    pub(crate) fn travel<I: JsonSchema, O: JsonSchema>(
        name: &str,
        summary: &str,
        direction: Direction,
    ) -> Self {
        let run = Run::Travel(direction);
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
            Run::Edit(_)
            | Run::Create(_)
            | Run::CreateWithAssets(_)
            | Run::Travel(_)
            | Run::Batch => Effect::Edit,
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

    /// True when this operation was registered dynamically at runtime (for example from a plugin).
    pub fn is_dynamic(&self) -> bool {
        self.dynamic
    }

    pub fn examples(&self) -> &[Example] {
        &self.examples
    }

    /// Cached per operation so repeated calls and large batches build each schema once.
    pub(crate) fn input_schema_ref(&self) -> &Value {
        self.input_cache.get_or_init(self.input)
    }

    pub(crate) fn output_schema_ref(&self) -> &Value {
        self.output_cache.get_or_init(self.output)
    }

    pub fn input_schema(&self) -> Value {
        self.input_schema_ref().clone()
    }

    pub fn output_schema(&self) -> Value {
        self.output_schema_ref().clone()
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
    /// An edit without a project, an edit that accepts a broken one, or a new project where
    /// the operation does not make one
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
    /// What [`crate::project::call`] has opened. Without it there are no saved assets and
    /// no history.
    pub folder: Option<&'a Folder>,
}

impl<'a> Project<'a> {
    /// A scene in memory that is saved nowhere.
    pub fn of(scene: &'a Scene) -> Self {
        Self {
            scene,
            path: None,
            folder: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// The new scene after an edit. The caller saves it, or drops it.
    pub scene: Option<Scene>,
    /// The assets that the edit added.
    pub assets: NewAssets,
    /// What can be undone after `history.undo` or `history.redo`.
    pub(crate) history: Option<History>,
    pub result: Value,
    pub warnings: Vec<Warning>,
}

/// Every operation of a program, in the order of their names.
#[derive(Default)]
pub struct Registry {
    operations: BTreeMap<String, Operation>,
    aliases: BTreeMap<String, String>,
    /// In the order in which they run.
    pub(crate) evaluators: BTreeMap<(Stage, &'static str), Evaluate>,
    particle_gpu_runner: Option<crate::particles::ParticleGpuRunner>,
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

    /// Register the optional `wgpu` compute runner for `sim.bake --backend gpu`.
    pub fn set_particle_gpu_runner(&mut self, runner: crate::particles::ParticleGpuRunner) {
        self.particle_gpu_runner = Some(runner);
    }

    /// Return the registered GPU compute runner for particle systems, if available.
    pub fn particle_gpu_runner(&self) -> Option<crate::particles::ParticleGpuRunner> {
        self.particle_gpu_runner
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
        let fits = match operation.run {
            Run::Create(_) | Run::CreateWithAssets(_) => operation.project == ProjectUse::New,
            _ => operation.effect() != Effect::Edit || operation.project == ProjectUse::Required,
        };
        if !fits {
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

    /// True when any built-in (non-dynamic) operation or alias uses `domain`.
    pub fn has_domain(&self, domain: &str) -> bool {
        self.operations
            .values()
            .any(|op| !op.is_dynamic() && op.domain() == domain)
            || self.aliases.contains_key(domain)
    }

    /// True when an operation with this exact name is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.operations.contains_key(name)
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
        self.run_with_dry_run(name, input, project, false)
    }

    /// Same as [`Registry::run`], forwarding `dry_run` to [`QueryContext::is_dry_run`].
    pub(crate) fn run_with_dry_run(
        &self,
        name: &str,
        input: Value,
        project: Option<Project>,
        dry_run: bool,
    ) -> Result<Outcome> {
        let operation = self.find(name)?;
        let project = match operation.project {
            ProjectUse::None | ProjectUse::New => None,
            _ => Some(project.ok_or_else(project_required)?),
        };
        schema::check(operation.input_schema_ref(), &input)?;
        if let (ProjectUse::Required, Some(project)) = (operation.project, project) {
            project.scene.validate().map_err(scene_invalid)?;
        }
        let mut warnings = Vec::new();
        let mut assets = NewAssets::new();
        let mut history = None;
        let (result, scene) = match &operation.run {
            Run::Batch => {
                let project = project.ok_or_else(project_required)?;
                batch::run(self, input, project, &mut assets, &mut warnings)?
            }
            Run::Create(run) => {
                let context = &mut QueryContext {
                    project: None,
                    assets: &assets,
                    registry: self,
                    warnings: &mut warnings,
                    dry_run,
                };
                let (scene, result) = run(context, input)?;
                scene.validate().map_err(scene_invalid)?;
                (result, Some(scene))
            }
            Run::CreateWithAssets(run) => {
                let context = &mut CreateContext {
                    assets: &mut assets,
                    dry_run,
                };
                let (scene, result) = run(context, input)?;
                scene.validate().map_err(scene_invalid)?;
                (result, Some(scene))
            }
            Run::Travel(direction) => {
                let project = project.ok_or_else(project_required)?;
                let count = decode::<Travel>(input)?.steps;
                let folder = project.folder.ok_or_else(|| history_empty(*direction, 0))?;
                let (mut scene, new, operations) = folder.travel(*direction, count)?;
                scene.validate().map_err(scene_invalid)?;
                scene.revision = next_revision(project.scene.revision)?;
                let result = encode(Traveled {
                    operations,
                    undo_steps: new.undo_steps(),
                    redo_steps: new.redo_steps(),
                });
                history = Some(new);
                (result, Some(scene))
            }
            _ => {
                let (result, mut scene) = self.apply(
                    operation,
                    input,
                    project,
                    &mut assets,
                    &mut warnings,
                    dry_run,
                )?;
                if let (Some(after), Some(project)) = (&mut scene, project) {
                    after.revision = next_revision(project.scene.revision)?;
                }
                (result, scene)
            }
        };
        Ok(Outcome {
            scene,
            assets,
            history,
            result,
            warnings,
        })
    }

    /// Calls the handler on a cloned scene (fallback when caller has only `&Scene`).
    pub(crate) fn apply(
        &self,
        operation: &Operation,
        input: Value,
        project: Option<Project>,
        assets: &mut NewAssets,
        warnings: &mut Vec<Warning>,
        dry_run: bool,
    ) -> Result<(Value, Option<Scene>)> {
        let mut scene = None;
        let result = match &operation.run {
            Run::Query(run) => run(
                &mut QueryContext {
                    project,
                    assets,
                    registry: self,
                    warnings,
                    dry_run,
                },
                input,
            )?,
            Run::External(run) => run(
                &mut ExternalContext {
                    project,
                    assets,
                    registry: self,
                    warnings,
                },
                input,
            )?,
            Run::Edit(run) => {
                let project = project.ok_or_else(project_required)?;
                let mut after = project.scene.clone();
                let mut undo = SceneUndo::default();
                let context = &mut EditContext {
                    scene: &mut after,
                    undo: Some(&mut undo),
                    folder: project.folder,
                    assets,
                    registry: self,
                    warnings,
                    defer_writes: dry_run,
                };
                let result = run(context, input)?;
                delta::validate(&after, &undo.step_delta).map_err(scene_invalid)?;
                scene = Some(after);
                result
            }
            // `run` handles them, and a batch does not run them.
            Run::Batch | Run::Create(_) | Run::CreateWithAssets(_) | Run::Travel(_) => {
                unreachable!("not a step")
            }
        };
        Ok((result, scene))
    }

    /// Calls a query, external, or edit handler directly against a mutable `scene` with
    /// incremental `SceneUndo` tracking (zero full scene clones for tracked edits).
    #[expect(clippy::too_many_arguments, reason = "internal dispatch helper")]
    pub(crate) fn apply_tracked(
        &self,
        operation: &Operation,
        input: Value,
        scene: &mut Scene,
        undo: &mut SceneUndo,
        project_path: Option<&Path>,
        folder: Option<&Folder>,
        assets: &mut NewAssets,
        warnings: &mut Vec<Warning>,
        defer_writes: bool,
    ) -> Result<(Value, bool)> {
        undo.step_delta.clear();
        let mut edited = false;
        let result = match &operation.run {
            Run::Query(run) => {
                let project = (operation.project != ProjectUse::None).then_some(Project {
                    scene: &*scene,
                    path: project_path,
                    folder,
                });
                run(
                    &mut QueryContext {
                        project,
                        assets,
                        registry: self,
                        warnings,
                        dry_run: false,
                    },
                    input,
                )?
            }
            Run::Edit(run) => {
                let context = &mut EditContext {
                    scene,
                    undo: Some(undo),
                    folder,
                    assets,
                    registry: self,
                    warnings,
                    defer_writes,
                };
                let result = run(context, input)?;
                delta::validate(scene, &undo.step_delta).map_err(scene_invalid)?;
                edited = true;
                result
            }
            Run::Batch
            | Run::Create(_)
            | Run::CreateWithAssets(_)
            | Run::Travel(_)
            | Run::External(_) => {
                unreachable!("not a step")
            }
        };
        Ok((result, edited))
    }

    pub(crate) fn is_batch(&self, operation: &Operation) -> bool {
        matches!(operation.run, Run::Batch)
    }

    pub(crate) fn is_edit_op(&self, operation: &Operation) -> bool {
        matches!(operation.run, Run::Edit(_))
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

pub(crate) fn scene_invalid(error: SceneError) -> Error {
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
