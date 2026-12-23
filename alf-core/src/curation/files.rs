//! Writes of approved edits into the files of a live store (specification
//! Section 6.5).
//!
//! The agent can change a file at any time. Each write names the text that the
//! caller read, compares it with the file directly before the change, and
//! writes nothing when the file differs. Only the moment between this
//! comparison and the rename (or the removal) remains: `std` has no operation
//! that does both.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::archive::safe_extract_path;
use crate::extract::{is_link_or_reparse, replace_file, write_temporary, ExtractWriteMode};

/// Fails when an edit must not change the file `relative` below `base`: a part
/// of the path is a symbolic link, or the target is not a regular file. `base`
/// itself can be a symbolic link. A missing file is no error.
pub fn check_target(base: &Path, relative: &str) -> Result<()> {
    safe_extract_path(base, relative)?;
    let mut path = base.to_path_buf();
    let mut parts = relative.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if is_link_or_reparse(&metadata) => {
                bail!("alf does not write {relative}: a symbolic link is in its path")
            }
            Ok(metadata) if parts.peek().is_none() && !metadata.is_file() => {
                bail!("alf does not write {relative}: it is not a regular file")
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).with_context(|| format!("cannot read {relative}")),
        }
    }
    Ok(())
}

/// Replace the file `relative` below `base` with `new`, atomically, and keep its
/// permissions. `current` is the text that the caller read, or `None` for a file
/// that does not exist yet. Returns `false`, and writes nothing, when the file
/// differs from `current`.
pub fn replace_if_unchanged(
    base: &Path,
    relative: &str,
    current: Option<&str>,
    new: &str,
) -> Result<bool> {
    let target = base.join(relative);
    if !can_change(base, relative, current)? {
        return Ok(false);
    }
    // The new file stays private until it has the permissions of the old one.
    let mode = match current {
        Some(_) => ExtractWriteMode::PrivateAtomic,
        None => ExtractWriteMode::Normal,
    };
    let temporary = write_temporary(&target, new.as_bytes(), mode)
        .with_context(|| format!("cannot write {relative}"))?;
    let result = (|| -> Result<bool> {
        if current.is_some() {
            fs::set_permissions(&temporary, fs::metadata(&target)?.permissions())?;
        }
        check_target(base, relative)?;
        if !holds(&target, current)? {
            return Ok(false);
        }
        replace_file(&temporary, &target)?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(&temporary);
    }
    result.with_context(|| format!("cannot write {relative}"))
}

/// Remove the file `relative` below `base`. Returns `false`, and removes
/// nothing, when the file differs from `current`.
pub fn remove_if_unchanged(base: &Path, relative: &str, current: &str) -> Result<bool> {
    if !can_change(base, relative, Some(current))? {
        return Ok(false);
    }
    fs::remove_file(base.join(relative)).with_context(|| format!("cannot remove {relative}"))?;
    Ok(true)
}

/// `false` when the file differs from `current`. Fails when it is a file that
/// alf must not write: a rename or a removal ignores its permissions.
fn can_change(base: &Path, relative: &str, current: Option<&str>) -> Result<bool> {
    check_target(base, relative)?;
    let target = base.join(relative);
    if current.is_some() && target.is_file() {
        let read_only = fs::metadata(&target)?.permissions().readonly()
            || fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .is_err_and(|e| e.kind() == ErrorKind::PermissionDenied);
        if read_only {
            bail!("alf does not write {relative}: it is read-only");
        }
    }
    holds(&target, current).with_context(|| format!("cannot read {relative}"))
}

fn holds(target: &Path, current: Option<&str>) -> std::io::Result<bool> {
    match fs::read(target) {
        Ok(bytes) => Ok(current.is_some_and(|text| text.as_bytes() == bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(current.is_none()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_changed_file_is_not_written() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("a.md");
        fs::write(&file, "agent").unwrap();
        assert!(!replace_if_unchanged(dir.path(), "a.md", Some("read"), "new").unwrap());
        assert!(!replace_if_unchanged(dir.path(), "a.md", None, "new").unwrap());
        assert!(!remove_if_unchanged(dir.path(), "a.md", "read").unwrap());
        assert_eq!(fs::read(&file).unwrap(), b"agent");
        assert!(!replace_if_unchanged(dir.path(), "gone.md", Some("read"), "new").unwrap());
        assert_eq!(names(dir.path()), ["a.md"]);

        assert!(replace_if_unchanged(dir.path(), "a.md", Some("agent"), "new").unwrap());
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert!(replace_if_unchanged(dir.path(), "b.md", None, "b").unwrap());
        assert!(remove_if_unchanged(dir.path(), "a.md", "new").unwrap());
        assert_eq!(names(dir.path()), ["b.md"]);
    }

    #[test]
    #[cfg(unix)]
    fn replace_keeps_the_mode_and_refuses_a_read_only_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let file = dir.path().join("a.md");
        fs::write(&file, "old").unwrap();
        for mode in [0o600, 0o664] {
            fs::write(&file, "old").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            assert!(replace_if_unchanged(dir.path(), "a.md", Some("old"), "new").unwrap());
            let found = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(found, mode);
        }

        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        for result in [
            replace_if_unchanged(dir.path(), "a.md", Some("new"), "x"),
            remove_if_unchanged(dir.path(), "a.md", "new"),
        ] {
            assert!(result.unwrap_err().to_string().contains("read-only"));
        }
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(names(dir.path()), ["a.md"]);
    }

    #[test]
    fn a_path_outside_the_base_fails() {
        let dir = TempDir::new().unwrap();
        let base = dir.path().join("base");
        fs::create_dir(&base).unwrap();
        fs::write(dir.path().join("out.md"), "old").unwrap();
        assert!(check_target(&base, "../out.md").is_err());
        assert!(replace_if_unchanged(&base, "../out.md", Some("old"), "new").is_err());
        assert!(check_target(dir.path(), "base").is_err());
    }
}
