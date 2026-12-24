//! Facts about files that every writer of an output needs.
use std::path::Path;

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

#[cfg(test)]
mod tests {
    use super::*;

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
