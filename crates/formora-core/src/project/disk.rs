//! Every read and write of a project. A write is complete or it did not happen.
use crate::error::{Code, Error};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The tests of this crate stop a save here. Nothing of it is in the binary.
macro_rules! reach {
    ($step:ident, $path:expr) => {
        #[cfg(test)]
        super::faults::reach(super::faults::Step::$step, $path)?;
    };
}

/// Why a file cannot be used.
pub(super) enum Failure {
    TooLarge,
    /// Something else is at the path, for example a folder.
    NotAFile,
    Io(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The whole file. The size is checked before the content is read.
pub(super) fn read(path: &Path, limit: u64) -> Result<Vec<u8>, Failure> {
    // Before it is opened: opening a pipe waits for a writer.
    let found = path.metadata()?;
    if !found.is_file() {
        return Err(Failure::NotAFile);
    }
    if found.len() > limit {
        return Err(Failure::TooLarge);
    }
    let mut bytes = Vec::with_capacity(found.len() as usize);
    // The file can have grown.
    let read = File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if read as u64 > limit {
        return Err(Failure::TooLarge);
    }
    Ok(bytes)
}

pub(super) fn is_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// The error of a save that changed nothing.
pub(super) fn not_saved(error: &io::Error) -> Error {
    Error::new(Code::ProjectIo, "", format!("cannot save: {error}"))
}

/// Makes the file `path` with this content, and syncs it.
pub(super) fn create(path: &Path, bytes: &[u8]) -> io::Result<()> {
    reach!(Write, path);
    // Not through a link that somebody has put there.
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let (first, second) = bytes.split_at(bytes.len() / 2);
    file.write_all(first)?;
    reach!(Write, path);
    file.write_all(second)?;
    flush(&file, path)
}

/// Waits until the content is on the disk.
#[cfg(not(test))]
fn flush(file: &File, _: &Path) -> io::Result<()> {
    file.sync_all()
}

/// The tests of this crate make hundreds of saves, so they do not wait. The step is recorded
/// here and not by the callers: a caller that does not flush is missing in the trace.
#[cfg(test)]
fn flush(file: &File, path: &Path) -> io::Result<()> {
    use super::faults::{Step, reach};
    let is_folder = file.metadata()?.is_dir();
    let step = if is_folder {
        Step::SyncFolder
    } else {
        Step::SyncFile
    };
    reach(step, path)
}

/// Makes or replaces `path` in one moment. The name survives a loss of power after
/// [`sync_folder`].
pub(super) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = with_suffix(path);
    // Only one process writes, so a crash has left it.
    if temporary.symlink_metadata().is_ok() {
        remove(&temporary)?;
    }
    let written = create(&temporary, bytes).and_then(|()| rename(&temporary, path));
    if written.is_err() {
        let _ = remove(&temporary);
    }
    written
}

/// The end of the name of an unfinished file.
pub(super) const UNFINISHED: &str = ".tmp";

fn with_suffix(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(UNFINISHED);
    name.into()
}

pub(super) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    reach!(Rename, to);
    fs::rename(from, to)
}

pub(super) fn create_folder(path: &Path) -> io::Result<()> {
    reach!(CreateFolder, path);
    fs::create_dir(path)
}

/// Makes the folder `name` in the project if it is absent. Its name is then safe too.
pub(super) fn subfolder(project: &Path, name: &str) -> io::Result<PathBuf> {
    let path = project.join(name);
    if !path.is_dir() {
        create_folder(&path)?;
        sync_folder(project)?;
    }
    Ok(path)
}

#[cfg(unix)]
pub(super) fn sync_folder(path: &Path) -> io::Result<()> {
    flush(&File::open(path)?, path)
}

/// Other systems cannot open a folder as a file, so there is nothing to wait for.
#[cfg(not(unix))]
pub(super) fn sync_folder(_path: &Path) -> io::Result<()> {
    reach!(SyncFolder, _path);
    Ok(())
}

pub(super) fn remove(path: &Path) -> io::Result<()> {
    reach!(Remove, path);
    fs::remove_file(path)
}

pub(super) fn remove_folder(path: &Path) -> io::Result<()> {
    reach!(Remove, path);
    fs::remove_dir_all(path)
}

/// Removes the files of `folder` whose name `goes`. The project is complete without that, so
/// a failure is left to the next edit.
pub(super) fn clean(folder: &Path, goes: impl Fn(&str) -> bool) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(&goes) {
            let _ = remove(&entry.path());
        }
    }
}

/// How many regular files of `folder` have a name that `counts`, and their bytes together.
pub(super) fn measure(folder: &Path, counts: impl Fn(&str) -> bool) -> io::Result<(u64, u64)> {
    let entries = match fs::read_dir(folder) {
        Err(error) if is_absent(&error) => return Ok((0, 0)),
        entries => entries?,
    };
    let (mut files, mut bytes) = (0, 0_u64);
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(&counts) {
            continue;
        }
        // A writer can have removed it in the meantime.
        if let Ok(found) = entry.path().metadata() {
            if found.is_file() {
                files += 1;
                // Files with holes can have any size.
                bytes = bytes.saturating_add(found.len());
            }
        }
    }
    Ok((files, bytes))
}
