//! File identity: whether two descriptors, or two paths, name the same file.
//!
//! [`FileId`] compares open files by device and inode. [`paths_same`]
//! compares paths, including ones that do not exist yet, which is what
//! `validate()`'s overlap checks need before any file is opened.

use std::ffi::OsStr;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

/// A file's identity: the device and inode `fstat` reports. Two paths, or two
/// descriptors, name the same file exactly when these match — however they
/// were spelled, through whatever symlinks, on whatever filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId {
    pub(crate) dev: libc::dev_t,
    pub(crate) ino: libc::ino_t,
}

pub(crate) fn file_id(fd: impl AsFd) -> Result<FileId, nix::errno::Errno> {
    nix::sys::stat::fstat(fd).map(|st| FileId::of(&st))
}

/// The file open on a descriptor number, which may be closed.
#[expect(
    unsafe_code,
    reason = "fstat requires a raw descriptor and a correctly sized output buffer"
)]
pub(crate) fn raw_file_id(fd: std::os::fd::RawFd) -> Option<FileId> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat writes only st and returns EBADF for a closed descriptor.
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: fstat initialized st on success.
    Some(FileId::of(&unsafe { st.assume_init() }))
}

impl FileId {
    pub(crate) fn of(st: &nix::sys::stat::FileStat) -> Self {
        FileId {
            dev: st.st_dev,
            ino: st.st_ino,
        }
    }
}

/// What `path` names, through any symlink, while that is still the file
/// `id`: `None` once the path is gone or names another file.
pub(crate) fn stat_if_named(
    path: &Path,
    id: FileId,
) -> Result<Option<nix::sys::stat::FileStat>, nix::errno::Errno> {
    if_named(nix::sys::stat::stat(path), id)
}

/// As [`stat_if_named`], for the path itself: a symlink there is not the
/// file `id`, even one to it. For a check before unlinking the path.
pub(crate) fn lstat_if_named(
    path: &Path,
    id: FileId,
) -> Result<Option<nix::sys::stat::FileStat>, nix::errno::Errno> {
    if_named(nix::sys::stat::lstat(path), id)
}

fn if_named(
    stat: nix::Result<nix::sys::stat::FileStat>,
    id: FileId,
) -> Result<Option<nix::sys::stat::FileStat>, nix::errno::Errno> {
    match stat {
        Ok(st) if FileId::of(&st) == id => Ok(Some(st)),
        Ok(_) | Err(nix::errno::Errno::ENOENT) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether `path` itself is a symlink, without following it.
pub(crate) fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// True when both paths name one file, whether or not it exists yet.
///
/// An existing file is settled by `canonicalize` on both operands. A file that
/// does not exist yet cannot be canonicalized — and for the overlap checks that
/// is the normal case, since a first run creates its pidfile and its log — so
/// the comparison resolves the *parent directory*, which does exist, and
/// compares `(canonical parent, file name)`. Two spellings of one parent (`..`
/// round trips, a symlinked directory such as `/var/run` -> `/run`) therefore
/// come out equal instead of slipping through as distinct paths.
///
/// Only when a path has no file name, or its parent cannot be resolved either,
/// does this fall back to byte equality. The fallback set is strictly narrower
/// than the comparison it replaces: any pair that was byte-equal has an equal
/// parent and an equal file name, so nothing that used to compare equal stops
/// doing so.
pub(crate) fn paths_same(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    match (resolve_in_parent(a), resolve_in_parent(b)) {
        (Some(ra), Some(rb)) => ra == rb,
        _ => a == b,
    }
}

/// A path as `(canonical parent directory, file name)`, or `None` when it names
/// no file or its parent does not resolve.
///
/// Callers hold absolute paths — validation refuses any other (R30) — so a
/// bare file name, whose parent is empty and so never resolves, falls back to
/// byte equality rather than being read against the working directory.
fn resolve_in_parent(path: &Path) -> Option<(PathBuf, &OsStr)> {
    let name = path.file_name()?;
    Some((std::fs::canonicalize(path.parent()?).ok()?, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symlink_and_target_are_canonically_equal() {
        // Distinguishes canonicalization from byte comparison: the spellings
        // differ (`Path` equality would say false) but resolve to one file.
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a");
        std::fs::write(&target, "x").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(paths_same(&target, &link));
    }

    #[test]
    fn existing_distinct_files_differ() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "x").unwrap();
        assert!(!paths_same(&a, &b));
    }

    // Covers: R115
    #[test]
    fn not_yet_created_file_named_two_ways_is_one_file() {
        // The first run of any daemon: neither the pidfile nor the stdout file
        // exists yet, so neither operand canonicalizes. The parent does exist —
        // `validate_parent_writable` has already proved it — and that is what
        // makes the two spellings comparable.
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("run");
        std::fs::create_dir(&sub).unwrap();

        let plain = sub.join("daemon.pid");
        let dotdot = sub.join("..").join("run").join("daemon.pid");
        assert!(paths_same(&plain, &dotdot));
    }

    // Covers: R115
    #[test]
    fn not_yet_created_file_under_a_symlinked_parent_is_one_file() {
        // The /var/run -> /run shape.
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("run");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("varrun");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(paths_same(
            &real.join("daemon.pid"),
            &link.join("daemon.pid")
        ));
    }

    // Covers: R115
    #[test]
    fn not_yet_created_distinct_files_in_one_directory_differ() {
        // The widening must not swallow genuinely distinct paths.
        let dir = tempfile::tempdir().unwrap();
        assert!(!paths_same(
            &dir.path().join("daemon.pid"),
            &dir.path().join("daemon.log")
        ));
    }

    #[test]
    fn nonexistent_paths_fall_back_to_byte_equality() {
        assert!(paths_same(
            Path::new("/nonexistent/a"),
            Path::new("/nonexistent/a")
        ));
        assert!(!paths_same(
            Path::new("/nonexistent/a"),
            Path::new("/nonexistent/b")
        ));
    }
}
