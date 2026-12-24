//! The files that the approved edits of the last sync changed.
//!
//! The sync that writes them also pushes them, so their change must start no other
//! sync. The agent can write the same file at any time. So a change counts as our
//! own only while the file still has the modification time that the edit gave it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::file_mtime;
use crate::curation::WrittenFile;

/// Each file with its time after the write. `None`: the edit removed the file.
#[derive(Default)]
pub(super) struct OwnWrites(BTreeMap<PathBuf, Option<SystemTime>>);

impl OwnWrites {
    pub(super) fn new(wrote: Vec<WrittenFile>) -> Self {
        Self(wrote.into_iter().map(|f| (f.path, f.modified)).collect())
    }

    /// Whether `path` is as the edits left it, so that a change of it is our own.
    pub(super) fn explains(&self, path: &Path) -> bool {
        let unchanged = |file: &Path, modified: &Option<SystemTime>| file_mtime(file) == *modified;
        self.0.iter().any(|(file, modified)| {
            if file == path {
                return unchanged(file, modified);
            }
            // A new folder. Each other file in it has its own change.
            (file.starts_with(path) && path.is_dir())
                || (is_side_file(path, file) && unchanged(file, modified))
        })
    }
}

/// Whether `path` is a file that a write of `file` leaves or removes, with no
/// content of its own: the temporary file of alf, or a side file of a SQLite
/// database. The export can create these side files again when it reads.
fn is_side_file(path: &Path, file: &Path) -> bool {
    let (Some(name), Some(of)) = (path.file_name(), file.file_name()) else {
        return false;
    };
    let (name, of) = (name.to_string_lossy(), of.to_string_lossy());
    if path.parent() != file.parent() {
        return false;
    }
    if name.starts_with(&format!(".{of}.alf-extract-tmp.")) {
        return !path.exists();
    }
    match name.strip_prefix(&*of) {
        // The index of the write-ahead log.
        Some("-shm") => true,
        // With content, it holds a change that is not in the database file.
        Some("-wal" | "-journal") => fs::metadata(path).map_or(true, |m| m.len() == 0),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tempfile::TempDir;

    fn own(files: &[&PathBuf]) -> OwnWrites {
        let wrote = files.iter().map(|path| WrittenFile {
            path: path.to_path_buf(),
            modified: file_mtime(path),
        });
        OwnWrites::new(wrote.collect())
    }

    /// Write the file as the agent does a moment later.
    fn write_later(path: &Path) {
        let time = file_mtime(path).unwrap() + Duration::from_millis(10);
        fs::write(path, "agent").unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[test]
    fn a_file_is_our_own_until_the_agent_writes_it() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("notes/NOTES.md");
        let other = tmp.path().join("notes/OTHER.md");
        let temporary = tmp.path().join("notes/.NOTES.md.alf-extract-tmp.12.0");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "edit").unwrap();
        fs::write(&other, "agent").unwrap();
        let own = own(&[&file]);
        assert!(own.explains(&file));
        assert!(own.explains(&temporary));
        assert!(own.explains(file.parent().unwrap()), "a new folder");
        assert!(!own.explains(&other));
        assert!(!own.explains(&tmp.path().join("notes/NOTES.md.bak")));
        write_later(&file);
        assert!(!own.explains(&file));
        assert!(!OwnWrites::default().explains(&other));
    }

    #[test]
    fn a_removed_file_is_our_own_until_it_comes_back() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("fact.md");
        let own = own(&[&file]);
        assert!(own.explains(&file));
        fs::write(&file, "agent").unwrap();
        assert!(!own.explains(&file));
    }

    #[test]
    fn a_log_with_content_is_a_write_of_the_agent() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("brain.db");
        let wal = tmp.path().join("brain.db-wal");
        let shm = tmp.path().join("brain.db-shm");
        let journal = tmp.path().join("brain.db-journal");
        fs::write(&db, "pages").unwrap();
        let own_db = own(&[&db]);
        assert!(own_db.explains(&wal) && own_db.explains(&shm) && own_db.explains(&journal));
        fs::write(&wal, "").unwrap();
        fs::write(&shm, "index").unwrap();
        assert!(own_db.explains(&wal) && own_db.explains(&shm));
        fs::write(&wal, "frames").unwrap();
        assert!(!own_db.explains(&wal));

        // The agent has the database open, so the edit is in the log.
        let own_both = own(&[&db, &wal]);
        assert!(own_both.explains(&wal));
        write_later(&wal);
        assert!(!own_both.explains(&wal));
    }
}
