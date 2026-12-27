//! The project folder: the document, the assets, the history and the lock. See `docs/project.md`.
//!
//! Every frontend calls [`call`], so none of them knows how a project is stored.
use crate::call::{Completed, Options};
use crate::error::{Code, Error};
use crate::files::FileLock;
use crate::operation::{Effect, Project, ProjectUse, Registry, Result, project_required};
use crate::scene::Scene;
use history::{Direction, Entry, History, Step};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

pub(crate) mod assets;
mod disk;
pub(crate) mod document;
#[cfg(test)]
mod faults;
pub(crate) mod history;
pub(crate) mod operations;
#[cfg(test)]
mod tests;

pub use assets::NewAssets;

pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    disk::replace(path, bytes)
}

pub(crate) fn sync_folder_now(path: &Path) -> io::Result<()> {
    disk::sync_folder(path)
}

/// The `schema_version` of `project.json`.
pub const SCHEMA_VERSION: u32 = 2;
/// The most bytes of `project.json`.
pub const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
/// The most bytes of one asset, and of a scene file that is migrated.
pub const MAX_ASSET_BYTES: u64 = 1024 * 1024 * 1024;

/// How much of the history stays. The oldest steps go first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLimits {
    pub steps: usize,
    /// Of all files in `history/` together.
    pub bytes: u64,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            steps: 1000,
            bytes: 256 * 1024 * 1024,
        }
    }
}

/// The name of an asset: the SHA-256 of its bytes. As text it has 64 lowercase hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId([u8; 32]);

impl AssetId {
    /// The name of an asset with this content.
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Raw 32-byte SHA-256 digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Constructs an asset ID from a raw 32-byte SHA-256 digest.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for AssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl FromStr for AssetId {
    type Err = Error;

    /// `project.corrupt` for any other text, because such a name can only come from a document.
    fn from_str(text: &str) -> Result<Self> {
        let digit = |digit: u8| match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            _ => None,
        };
        let mut bytes = [0; 32];
        let fits = text.len() == 2 * bytes.len()
            && text
                .as_bytes()
                .chunks(2)
                .zip(&mut bytes)
                .all(|(pair, byte)| {
                    let value = digit(pair[0]).zip(digit(pair[1]));
                    *byte = value.map_or(0, |(high, low)| (high << 4) | low);
                    value.is_some()
                });
        if fits {
            return Ok(Self(bytes));
        }
        let message = "the name of an asset has 64 of the digits 0-9 a-f";
        Err(Error::new(Code::ProjectCorrupt, "", message))
    }
}

/// Runs an operation on the project at `path` and saves what it changed. This is the whole
/// access to the disk around [`Registry::call`]: it opens the project, or makes sure that
/// there is none, and an edit holds the lock from the read to the save.
pub fn call(
    registry: &Registry,
    name: &str,
    input: Value,
    path: Option<&Path>,
    options: Options,
) -> Result<Completed> {
    call_with(
        registry,
        name,
        input,
        path,
        options,
        HistoryLimits::default(),
    )
}

/// Reads the latest revision of a project without taking a lock.
///
/// Retries if another process replaces the project during the read.
pub fn read<T>(path: &Path, f: impl FnMut(&Scene) -> Result<T>) -> Result<(u64, T)> {
    read_with(path, f, Folder::is_replaced)
}

/// Serializes `scene` into canonical sorted `project.json` bytes (LF, trailing newline).
pub fn scene_to_canonical_bytes(scene: &Scene) -> Result<Vec<u8>> {
    document::to_bytes(&document::of(scene))
}

/// Loads `project.json` from a project or cooked package folder with lazy asset handles attached.
pub fn load_scene_from_folder(folder: &Path) -> Result<Scene> {
    let resolved = folder.canonicalize().map_err(|error| {
        Error::new(
            Code::ProjectIo,
            "",
            format!("cannot read {}: {error}", folder.display()),
        )
    })?;
    let bytes = read_document(&resolved).map_err(|failure| match failure {
        disk::Failure::TooLarge => document::too_large(),
        disk::Failure::NotAFile => Error::new(
            Code::ProjectIo,
            "",
            format!(
                "{} is not a regular file",
                resolved.join(document::NAME).display()
            ),
        ),
        disk::Failure::Io(error) => Error::new(
            Code::ProjectIo,
            "",
            format!(
                "cannot read {}: {error}",
                resolved.join(document::NAME).display()
            ),
        ),
    })?;
    let path: Arc<Path> = resolved.into();
    document::from_bytes(&bytes, &path)
}

/// Reads and SHA-256 verifies a content-addressed asset blob from `folder/assets/<id>`.
pub fn read_asset_bytes(folder: &Path, id: &AssetId) -> Result<Vec<u8>> {
    assets::read(folder, id)
}

fn read_with<T>(
    path: &Path,
    mut f: impl FnMut(&Scene) -> Result<T>,
    mut replaced: impl FnMut(&Folder) -> bool,
) -> Result<(u64, T)> {
    for _ in 0..MAX_READS {
        let folder = Folder::open(path, false)?;
        let value = f(folder.scene());
        if !replaced(&folder) {
            return value.map(|v| (folder.scene().revision, v));
        }
    }
    let message = "other processes change the project all the time";
    Err(Error::new(Code::ProjectLocked, "", message).hint("repeat the call later"))
}

pub(crate) fn call_with(
    registry: &Registry,
    name: &str,
    input: Value,
    path: Option<&Path>,
    options: Options,
    limits: HistoryLimits,
) -> Result<Completed> {
    let operation = registry.find(name)?;
    if operation.project() == ProjectUse::None {
        return registry.call(name, input, None, options);
    }
    let path = path.ok_or_else(project_required)?;
    if operation.project() == ProjectUse::New {
        check_place(path)?;
        let mut completed = registry.complete(name, input, None, options)?;
        let documents = completed.documents.take();
        let [_, document] = documents.expect("a new project has a document");
        let document = document::to_bytes(&document)?;
        if options.dry_run {
            completed.scene = None;
        } else {
            make(path, &document, &all_assets(&completed, None)?)?;
        }
        return Ok(completed);
    }
    let writes = operation.effect() == Effect::Edit && !options.dry_run;
    // A reader can meet a save that removes the old history. It starts again then, and each
    // time a writer has made progress.
    for _ in 0..MAX_READS {
        let mut folder = Folder::open(path, writes)?;
        if writes && !batch_uses_diff(name, &input) {
            // Fast path: mutate `folder.scene` in place with zero full clones.
            // Keep `folder.scene.revision` at the saved revision so `project.info` inside a batch
            // still reports the on-disk project revision.
            let mut scene = std::mem::take(&mut folder.scene);
            folder.scene.revision = scene.revision;
            let fast = registry.complete_owned(
                name,
                input.clone(),
                &mut scene,
                &folder.path,
                Some(&folder),
                options,
                true,
            );
            folder.scene = scene;
            if let Some(completed) = fast {
                return folder.finish(name, completed?, options, limits);
            }
        }
        let completed = registry.complete(name, input.clone(), Some(folder.project()), options);
        if !folder.is_replaced() {
            return folder.finish(name, completed?, options, limits);
        }
    }
    let message = "other processes change the project all the time";
    Err(Error::new(Code::ProjectLocked, "", message).hint("repeat the call later"))
}

const MAX_READS: usize = 100;

/// Returns true if a `batch.run` input calls an operation that reads the saved `Folder::scene`.
fn batch_uses_diff(name: &str, input: &Value) -> bool {
    if name != "batch.run" {
        return false;
    }
    input["operations"]
        .as_array()
        .is_some_and(|ops| ops.iter().any(|s| s["operation"] == "diff.revisions"))
}

/// Every asset that the scene of a call needs and that the project at `folder` lacks.
fn all_assets(completed: &Completed, folder: Option<&Path>) -> Result<NewAssets> {
    let mut assets = completed.assets.clone();
    let scene = completed.scene.iter();
    for mesh in scene.flat_map(|scene| scene.mesh_assets.values()) {
        if !folder.is_some_and(|folder| mesh.is_stored_in(folder)) {
            let bytes = mesh.to_bytes()?;
            assets::check_size(&bytes)?;
            assets.insert(mesh.id(), bytes.into());
        }
    }
    for mesh_keys in completed
        .scene
        .iter()
        .flat_map(|scene| scene.shape_keys.values())
    {
        for key in mesh_keys.keys.values() {
            if !folder.is_some_and(|folder| key.asset.is_stored_in(folder)) {
                if let Some(bytes) = key.asset.cached_bytes() {
                    assets::check_size(&bytes)?;
                    assets.insert(key.asset.id(), bytes);
                }
            }
        }
    }
    for hierarchy in completed
        .scene
        .iter()
        .flat_map(|scene| scene.multires.values())
    {
        if !folder.is_some_and(|folder| hierarchy.base_asset.is_stored_in(folder)) {
            if let Some(bytes) = hierarchy.base_asset.cached_bytes() {
                assets::check_size(&bytes)?;
                assets.insert(hierarchy.base_asset.id(), bytes);
            }
        }
        for level in &hierarchy.levels {
            if !folder.is_some_and(|folder| level.displacements.is_stored_in(folder)) {
                if let Some(bytes) = level.displacements.cached_bytes() {
                    assets::check_size(&bytes)?;
                    assets.insert(level.displacements.id(), bytes);
                }
            }
        }
    }
    for image in completed
        .scene
        .iter()
        .flat_map(|scene| scene.images.values())
    {
        if !folder.is_some_and(|folder| image.asset.is_stored_in(folder)) {
            if let Some(bytes) = image.asset.cached_bytes() {
                assets::check_size(&bytes)?;
                assets.insert(image.asset.id(), bytes);
            }
        }
    }
    for texture in completed
        .scene
        .iter()
        .flat_map(|scene| scene.textures.values())
    {
        for handle in texture.tiles.values() {
            if !folder.is_some_and(|folder| handle.is_stored_in(folder)) {
                if let Some(bytes) = handle.cached_bytes() {
                    assets::check_size(&bytes)?;
                    assets.insert(handle.id(), bytes);
                }
            }
        }
    }
    for cache in completed
        .scene
        .iter()
        .flat_map(|scene| scene.geometry_caches.values())
    {
        for frame in &cache.frames {
            if !folder.is_some_and(|folder| frame.is_stored_in(folder)) {
                if let Some(bytes) = frame.cached_bytes() {
                    assets::check_size(&bytes)?;
                    assets.insert(frame.id(), bytes);
                }
            }
        }
    }
    for lod in completed
        .scene
        .iter()
        .flat_map(|scene| scene.lod_assets.values())
    {
        if !folder.is_some_and(|folder| lod.asset.is_stored_in(folder)) {
            if let Some(bytes) = lod.asset.cached_bytes() {
                assets::check_size(&bytes)?;
                assets.insert(lod.asset.id(), bytes);
            }
        }
    }
    Ok(assets)
}

// ---- a new project ----

/// Accepts a place for a new project: nothing is there, and there is a folder around it.
fn check_place(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(_) => return Err(exists(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            let message = format!("cannot use {}: {error}", path.display());
            return Err(Error::new(Code::ProjectIo, "", message));
        }
    }
    let parent = parent(path);
    if path.file_name().is_none() || !parent.is_dir() {
        let message = format!("there is no folder {}", parent.display());
        return Err(Error::new(Code::ProjectIo, "", message).hint("make this folder first"));
    }
    Ok(())
}

fn exists(path: &Path) -> Error {
    let message = format!("there is already something at {}", path.display());
    Error::new(Code::ProjectExists, "", message).hint("choose another name")
}

/// The parent of a plain name is empty and means the current folder.
fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Builds the project beside its place and moves it there, so that it appears complete.
fn make(path: &Path, document: &[u8], new: &NewAssets) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = parent(path);
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    name.push(format!(
        ".{}-{number}{}",
        std::process::id(),
        disk::UNFINISHED
    ));
    let temporary = parent.join(name);
    let not_saved = |error| disk::not_saved(&error);
    disk::create_folder(&temporary).map_err(not_saved)?;
    let made = (|| {
        assets::write(&temporary, new)?;
        disk::create(&temporary.join(document::NAME), document)?;
        disk::sync_folder(&temporary)?;
        disk::rename(&temporary, path)
    })();
    if let Err(error) = made {
        let _ = disk::remove_folder(&temporary);
        // Another process can have made something there in the meantime.
        let taken = path.symlink_metadata().is_ok();
        return Err(if taken {
            exists(path)
        } else {
            not_saved(error)
        });
    }
    // The project is there now, so this cannot make the call fail.
    let _ = disk::sync_folder(parent);
    Ok(())
}

// ---- an existing project ----

/// A project that is open for one call.
#[derive(Debug)]
pub struct Folder {
    /// Resolved, so that every name of the project has the same lock.
    path: Arc<Path>,
    /// The exact content of `project.json`.
    document: Vec<u8>,
    hash: OnceLock<AssetId>,
    scene: Scene,
    /// Whether another process has saved since this one read the document, and that was noticed.
    is_replaced: AtomicBool,
    /// Keeps other writers out until the call has saved its change.
    lock: Option<FileLock>,
}

fn read_document(folder: &Path) -> std::result::Result<Vec<u8>, disk::Failure> {
    disk::read(&folder.join(document::NAME), MAX_DOCUMENT_BYTES)
}

impl Folder {
    /// Only a call that will save takes the lock: reading does not need one. The scene can
    /// break the rules of the format, because the registry decides which operations accept that.
    fn open(path: &Path, write: bool) -> Result<Self> {
        let not_found = |message: String| Error::new(Code::ProjectNotFound, "", message);
        let absent = || {
            not_found(format!("there is no project at {}", path.display()))
                .hint("make one with formora project init --project FOLDER")
        };
        let unreadable = |error: io::Error| {
            if disk::is_absent(&error) {
                return absent();
            }
            let message = format!("cannot read {}: {error}", path.display());
            Error::new(Code::ProjectIo, "", message)
        };
        if !path.metadata().map_err(unreadable)?.is_dir() {
            let message = format!("{} is a file, and a project is a folder", path.display());
            return Err(not_found(message).hint(
                "make a project from an old scene file with \
                 formora project migrate --file FILE --project FOLDER (project.migrate)",
            ));
        }
        let resolved = path.canonicalize().map_err(unreadable)?;
        // Before the lock, which would make a file in a folder that is no project.
        let document = resolved.join(document::NAME);
        document.metadata().map_err(unreadable)?;
        let lock = write.then(|| FileLock::take(&resolved.join(LOCK)));
        let lock = lock.transpose()?;
        let document = read_document(&resolved).map_err(|failure| match failure {
            disk::Failure::TooLarge => document::too_large(),
            disk::Failure::NotAFile => {
                let message = format!("{} is not a regular file", document.display());
                Error::new(Code::ProjectIo, "", message)
            }
            disk::Failure::Io(error) => unreadable(error),
        })?;
        let path: Arc<Path> = resolved.into();
        Ok(Self {
            scene: document::from_bytes(&document, &path)?,
            path,
            document,
            hash: OnceLock::new(),
            is_replaced: AtomicBool::new(false),
            lock,
        })
    }

    pub(crate) fn open_unlocked(path: &Path) -> Result<Self> {
        Self::open(path, false)
    }

    pub(crate) fn take_lock(path: &Path) -> Result<FileLock> {
        FileLock::take(&path.join(LOCK))
    }

    pub(crate) fn document_path(&self) -> PathBuf {
        self.path.join(document::NAME)
    }

    pub(crate) fn is_replaced(&self) -> bool {
        self.is_replaced.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn mark_replaced(&self) {
        self.is_replaced.store(true, Ordering::Relaxed);
    }

    pub(crate) fn project(&self) -> Project<'_> {
        Project {
            scene: &self.scene,
            path: Some(&self.path),
            folder: Some(self),
        }
    }

    pub(crate) fn scene(&self) -> &Scene {
        &self.scene
    }

    pub(crate) fn path(&self) -> &Arc<Path> {
        &self.path
    }

    fn hash(&self) -> &AssetId {
        self.hash.get_or_init(|| AssetId::of(&self.document))
    }

    fn document_bytes(&self) -> u64 {
        self.document.len() as u64
    }

    fn asset_sizes(&self) -> Result<(u64, u64)> {
        assets::measure(&self.path).map_err(|error| self.unreadable(&error))
    }

    fn history_bytes(&self) -> Result<u64> {
        History::measure(&self.path).map_err(|error| self.unreadable(&error))
    }

    fn unreadable(&self, error: &io::Error) -> Error {
        let message = format!("cannot read {}: {error}", self.path.display());
        Error::new(Code::ProjectIo, "", message)
    }

    /// A part of the history is not there. The reason can be a save of another process.
    fn miss(&self) {
        let is_same = || read_document(&self.path).is_ok_and(|now| now == self.document);
        if self.lock.is_none() && !is_same() {
            self.is_replaced.store(true, Ordering::Relaxed);
        }
    }

    /// The steps that can be undone and done again. A damaged history is shorter or empty.
    fn history(&self) -> History {
        let loaded = History::load(&self.path, self.hash());
        let mut is_complete = loaded.is_some();
        let mut history = loaded.unwrap_or_default();
        is_complete &= !history.check_files(&self.path);
        if !is_complete {
            self.miss();
        }
        history
    }

    /// `None` if the file of the step is damaged.
    fn step(&self, entry: &Entry) -> Option<Step> {
        let step = entry.read(&self.path);
        if step.is_none() {
            self.miss();
        }
        step
    }

    /// The scene some steps back or forward, the history then, and the names of the steps.
    /// The scene still has the old revision.
    pub(crate) fn travel(
        &self,
        direction: Direction,
        count: usize,
    ) -> Result<(Scene, History, Vec<String>)> {
        let mut history = self.history();
        let mut document = document::of(&self.scene);
        let mut operations = Vec::new();
        while operations.len() < count {
            let (from, to) = match direction {
                Direction::Undo => (&mut history.undo, &mut history.redo),
                Direction::Redo => (&mut history.redo, &mut history.undo),
            };
            let step = from
                .pop()
                .and_then(|entry| Some((self.step(&entry)?, entry)));
            let Some((step, entry)) = step.filter(|(step, _)| {
                // A step that does not fit is as good as damaged.
                step.apply(&mut document, direction).is_some()
            }) else {
                return Err(history_empty(direction, operations.len()));
            };
            to.push(entry);
            operations.push(step.operation);
        }
        let scene =
            document::to_scene(document, &self.path).map_err(|_| history_empty(direction, 0))?;
        Ok((scene, history, operations))
    }

    /// Reconstructs the document at `target` revision by walking saved undo/redo steps.
    pub(crate) fn revision_document(&self, target: u64, path: &str) -> Result<Value> {
        let current = document::of(&self.scene);
        if target == self.scene.revision {
            return Ok(current);
        }
        let history = self.history();
        let current_base = history
            .undo
            .last()
            .and_then(|e| self.step(e))
            .map(|s| s.revision)
            .or_else(|| {
                history
                    .redo
                    .last()
                    .and_then(|e| self.step(e))
                    .map(|s| s.revision.saturating_sub(1))
            });
        if current_base == Some(target) {
            return Ok(current);
        }
        let mut doc = current.clone();
        let undo_steps: Vec<_> = history
            .undo
            .iter()
            .rev()
            .map_while(|e| self.step(e))
            .collect();
        for (i, step) in undo_steps.iter().enumerate() {
            if step.apply(&mut doc, Direction::Undo).is_none() {
                break;
            }
            let prev_rev = undo_steps.get(i + 1).map(|s| s.revision);
            if step.revision.saturating_sub(1) == target || prev_rev == Some(target) {
                return Ok(doc);
            }
        }
        let mut doc = current;
        for step in history.redo.iter().rev().map_while(|e| self.step(e)) {
            if step.apply(&mut doc, Direction::Redo).is_none() {
                break;
            }
            if step.revision == target {
                return Ok(doc);
            }
        }
        let message = format!("revision {target} is not in the project history");
        Err(Error::new(Code::HistoryUnavailable, path, message)
            .hint("history.list shows the available revisions"))
    }

    /// Saves what a call changed, if anything.
    fn finish(
        &self,
        name: &str,
        completed: Completed,
        options: Options,
        limits: HistoryLimits,
    ) -> Result<Completed> {
        let (completed, _) = self.save_inner(name, completed, options, limits, false)?;
        Ok(completed)
    }

    /// Saves what a call changed and returns the updated unlocked snapshot if `project.json` changed.
    pub(crate) fn save_and_advance(
        &self,
        name: &str,
        completed: Completed,
        options: Options,
        limits: HistoryLimits,
    ) -> Result<(Completed, Option<Self>)> {
        self.save_inner(name, completed, options, limits, true)
    }

    fn save_inner(
        &self,
        name: &str,
        mut completed: Completed,
        options: Options,
        limits: HistoryLimits,
        build_next: bool,
    ) -> Result<(Completed, Option<Self>)> {
        let (document, step_override) = if let Some(inc) = completed.patch.take() {
            let revision = completed.revision.unwrap_or_default();
            let document = match document::patch_bytes(&self.document, &inc.patch, revision) {
                Some(res) => res?,
                None => {
                    let after = completed.scene.as_ref().expect("edited call has scene");
                    document::to_bytes(&document::of(after))?
                }
            };
            let changes = completed.changes.clone().unwrap_or_default();
            let step = Step::from_patch(revision, name, changes, inc.patch);
            (document, Some(step))
        } else if let Some([before, after]) = completed.documents.take() {
            let document = document::to_bytes(&after)?;
            let changes = completed.changes.clone().unwrap_or_default();
            let revision = completed.revision.unwrap_or_default();
            let step = Step::new(revision, name, changes, &before, &after);
            (document, Some(step))
        } else {
            return Ok((completed, None));
        };
        let new = all_assets(&completed, Some(&self.path))?;
        if options.dry_run {
            completed.scene = None;
            completed.assets = NewAssets::new();
            return Ok((completed, None));
        }
        let (history, step) = match completed.history.take() {
            Some(history) => (history, None),
            None => {
                let mut history = History::load(&self.path, self.hash()).unwrap_or_default();
                let step = step_override.expect("non-travel edit has step");
                let step = history.push(&step, limits);
                (history, step)
            }
        };
        let hash = AssetId::of(&document);
        (|| {
            assets::write(&self.path, &new)?;
            history.save(&self.path, &hash, step.as_deref())?;
            disk::replace(&self.path.join(document::NAME), &document)
        })()
        .map_err(|error| disk::not_saved(&error))?;
        // The project is the new one now, so nothing below can make the call fail.
        let _ = disk::sync_folder(&self.path);
        history.clean(&self.path, &hash);
        if !new.is_empty() {
            assets::clean(&self.path);
        }
        let next = if build_next {
            completed.scene.clone().map(|scene| {
                let cell = OnceLock::new();
                let _ = cell.set(hash);
                Self {
                    path: Arc::clone(&self.path),
                    document,
                    hash: cell,
                    scene,
                    is_replaced: AtomicBool::new(false),
                    lock: None,
                }
            })
        } else {
            None
        };
        Ok((completed, next))
    }
}

const LOCK: &str = ".lock";

pub(crate) fn history_empty(direction: Direction, count: usize) -> Error {
    let what = match direction {
        Direction::Undo => "undo",
        Direction::Redo => "redo",
    };
    let message = match count {
        0 => format!("there is nothing to {what}"),
        _ => format!("{what} can go no further than {count}"),
    };
    Error::new(Code::HistoryEmpty, "/steps", message)
        .hint("history.list shows the steps of the project")
}
