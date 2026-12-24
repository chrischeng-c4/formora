//! Reads and saves the project that an operation gets.
//!
//! Until #127 brings the project folder, a project is one scene file. Only this module
//! knows that.
pub use formora_core::project::{AssetId, call};

use crate::error::{Code, Error};
use crate::operation::{Project, Result};
use crate::scene::Scene;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// A project that is open for one call.
pub struct ProjectFile {
    scene: Scene,
    path: PathBuf,
    /// Keeps other writers out until the call has saved its change.
    _lock: Option<WriteLock>,
}

impl ProjectFile {
    /// Only a call that will save takes the lock: reading does not need one. The scene can
    /// break the rules of the format, because the registry decides which operations accept that.
    pub fn open(path: &Path, write: bool) -> Result<Self> {
        if !write {
            return Ok(Self {
                scene: load(path)?,
                path: path.into(),
                _lock: None,
            });
        }
        // The lock makes a file beside the project, so there has to be a project first.
        let found = path.metadata().map_err(|error| unreadable(path, &error))?;
        if !found.is_file() {
            let message = format!("{} is not a file", path.display());
            return Err(Error::new(Code::ProjectIo, "", message));
        }
        let (path, lock) = WriteLock::take(path)?;
        Ok(Self {
            scene: load(&path)?,
            path,
            _lock: Some(lock),
        })
    }

    pub fn project(&self) -> Project<'_> {
        Project {
            scene: &self.scene,
            path: Some(&self.path),
        }
    }

    /// Replaces the project with the scene of an edit.
    pub fn save(self, scene: &Scene) -> Result<()> {
        scene
            .save(&self.path)
            .map_err(|error| Error::new(Code::ProjectIo, "", format!("cannot save: {error}")))
    }
}

fn load(path: &Path) -> Result<Scene> {
    let bytes = std::fs::read(path).map_err(|error| unreadable(path, &error))?;
    serde_json::from_slice(&bytes).map_err(|error| {
        let message = format!("{} is not a scene document: {error}", path.display());
        Error::new(Code::ProjectCorrupt, "", message)
    })
}

fn unreadable(path: &Path, error: &io::Error) -> Error {
    if matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    ) {
        let message = format!("there is no project at {}", path.display());
        return Error::new(Code::ProjectNotFound, "", message)
            .hint("make one with formora scene init --scene FILE");
    }
    let message = format!("cannot read {}: {error}", path.display());
    Error::new(Code::ProjectIo, "", message)
}

/// The right to write one scene file. Other processes see it as a locked file beside the scene.
pub(crate) struct WriteLock(pub(crate) File);

impl Drop for WriteLock {
    fn drop(&mut self) {
        // A concurrent fork may keep an inherited descriptor alive until exec.
        // Release ownership explicitly instead of waiting for its last close.
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

impl WriteLock {
    /// Also gives the resolved path, which stays the same if the scene is a link.
    pub(crate) fn take(path: &Path) -> Result<(PathBuf, Self)> {
        let failed = |error: io::Error| Error::new(Code::ProjectIo, "", error.to_string());
        let nameless = || Error::new(Code::ProjectIo, "", "scene path needs a filename");
        let path = if path.exists() {
            path.canonicalize().map_err(failed)?
        } else {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            parent
                .canonicalize()
                .map_err(failed)?
                .join(path.file_name().ok_or_else(nameless)?)
        };
        let name = path.file_name().ok_or_else(nameless)?.to_string_lossy();
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_file_name(format!(".{name}.formora.lock")))
            .map_err(failed)?;
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|error| {
            let code = if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
                Code::ProjectLocked
            } else {
                Code::ProjectIo
            };
            let message = format!("cannot lock scene for writing: {error}");
            Error::new(code, "", message).hint("wait until the other process has finished")
        })?;
        Ok((path, Self(lock)))
    }
}
