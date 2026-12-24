//! Facts about files that every writer of an output needs.
use crate::error::{Code, Error};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

/// Whether two paths lead to one file: the same name, a link, or another spelling.
/// Without Unix file identities a hard link is not found.
pub fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(a), Ok(b)) = (a.metadata(), b.metadata()) {
            return (a.dev(), a.ino()) == (b.dev(), b.ino());
        }
    }
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Whether `path` is the folder or leads into it, by any spelling or link. The path does not
/// have to exist.
pub fn is_inside(folder: &Path, path: &Path) -> bool {
    folder
        .canonicalize()
        .is_ok_and(|folder| resolved(path, MAX_LINKS).starts_with(folder))
}

/// As many links as the system follows, about.
const MAX_LINKS: usize = 40;

/// The path without links, as far as it exists. The rest stays as it is.
fn resolved(path: &Path, links: usize) -> PathBuf {
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    let parent = match path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
        None => return path.into(),
    };
    // A link to a file that does not exist yet.
    if let (Ok(target), 1..) = (path.read_link(), links) {
        return resolved(&parent.join(target), links - 1);
    }
    let mut folder = resolved(parent, links);
    match path.file_name() {
        Some(name) => folder.push(name),
        // Two dots at the end.
        None => {
            folder.pop();
        }
    }
    folder
}

/// The right to write something. Other processes see it as a locked file.
#[derive(Debug)]
pub struct FileLock(pub File);

impl Drop for FileLock {
    fn drop(&mut self) {
        // A concurrent fork may keep an inherited descriptor alive until exec.
        // Release ownership explicitly instead of waiting for its last close.
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

impl FileLock {
    /// Makes the file if it is absent. `project.locked` if another process has it.
    pub fn take(path: &Path) -> Result<Self, Error> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|error| {
                let message = format!("cannot open the lock {}: {error}", path.display());
                Error::new(Code::ProjectIo, "", message)
            })?;
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|error| {
            let code = if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
                Code::ProjectLocked
            } else {
                Code::ProjectIo
            };
            let message = format!("cannot lock scene for writing: {error}");
            Error::new(code, "", message).hint("wait until the other process has finished")
        })?;
        Ok(Self(lock))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_path_is_inside_by_every_name_also_before_it_exists() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("formora-inside-{}", std::process::id()));
        let folder = root.join("room");
        std::fs::create_dir_all(folder.join("assets")).unwrap();
        std::fs::create_dir(root.join("room2")).unwrap();
        symlink("room", root.join("link")).unwrap();
        symlink("room/new.txt", root.join("to a new file")).unwrap();
        symlink("loop", root.join("loop")).unwrap();
        for (path, inside) in [
            ("room", true),
            ("room/new.txt", true),
            ("room/a/b/c", true),
            ("room/a/../b", true),
            ("room/assets/..", true),
            ("room/../room/x", true),
            ("link/x", true),
            ("to a new file", true),
            ("room2/x", false),
            ("room/../x", false),
            ("room/a/../../x", false),
            ("x", false),
            ("loop", false),
        ] {
            assert_eq!(is_inside(&folder, &root.join(path)), inside, "{path}");
        }
        assert!(!is_inside(&root.join("absent"), &root.join("absent/x")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_is_the_same_by_every_name() {
        let folder = std::env::temp_dir().join(format!("formora-files-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let [a, b, link] = ["a", "b", "link"].map(|name| folder.join(name));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "a").unwrap();
        assert!(same_file(&a, &folder.join(".").join("a")));
        assert!(!same_file(&a, &b));
        assert!(!same_file(&a, &link));
        #[cfg(unix)]
        {
            std::fs::hard_link(&a, &link).unwrap();
            assert!(same_file(&a, &link));
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
