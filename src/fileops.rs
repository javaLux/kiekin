//! File management in the viewer's list: create a file or directory, rename,
//! delete, copy, move. A thin I/O layer: every function takes the paths it works on, so
//! the tests use a temporary directory. The name check before these calls
//! is pure and lives in `filename.rs`.
//!
//! Decisions:
//! - Nothing is ever overwritten. Creating relies on the atomic operations
//!   (`create_new`, `create_dir` fail if the name exists, also for symlinks
//!   and for a match that differs only in case on a case-insensitive file
//!   system). Whether two spellings collide is up to the file system; the
//!   program never guesses from the operating system.
//! - Renaming checks the target first and only then calls `fs::rename`
//!   (which would replace an existing file on Unix). Between the check and
//!   the rename there is a tiny window in which another program could
//!   create the target; accepted on purpose to avoid platform-specific
//!   system calls (`renameat2`, `renamex_np`) and a new dependency.
//! - A target that exists may be the source itself under another spelling
//!   (`a.txt` → `A.txt` on a case-insensitive file system, Unicode
//!   normalization on APFS). This is found without guessing and without
//!   comparing inodes (hard links would look "the same"): the source is
//!   moved to a free temporary name; if the target is gone then, it was an
//!   alias and the entry moves on to the target. Otherwise it goes back and
//!   the rename fails with "already exists". If a step fails, the original
//!   name is restored; only if that fails too, the entry is left under the
//!   temporary name, and the error says which one.
//! - Deleting is final (no trash). A symlink is removed as a link, never its
//!   target. `delete` removes directories only when empty (like `rmdir`,
//!   `DirContents::Keep`) or with all their contents (`DirContents::Delete`).
//!   `Keep` protects a directory that was empty when the user was asked and
//!   got contents before the answer. `Delete` uses
//!   `fs::remove_dir_all`, which never follows symlinks and on Unix is safe
//!   against a symlink swapped in while it runs (`openat`/`unlinkat`); an
//!   own walk would bring back exactly that race. Its limits: it stops at
//!   the first error (the directory may then be partly deleted), it crosses
//!   mount points like `rm -rf`, and it runs synchronously.
//! - Before the question, `count_entries` counts what would go, up to a
//!   limit, so a large tree does not keep the question waiting.
//! - Copying (`copy`) never replaces anything either: every entry of the
//!   copy is created with `create_new`/`create_dir`/`symlink`, which fail if
//!   the name exists. Symlinks are copied as links, never followed; special
//!   files (FIFOs, sockets, devices) are refused. File contents and
//!   permissions are copied, timestamps are not (like `cp` without `-p`). A
//!   copy that fails half-way is removed again, the source is never
//!   touched. Next to the original, `copy_beside` picks "x-copy",
//!   "x-copy-2", … A directory is never copied or moved into itself.
//! - Moving (`move_into`) checks the target and then renames, with the same
//!   accepted window as renaming. Across file systems the rename fails; the
//!   entry is then copied and the original deleted afterwards
//!   (`DirContents::Delete`). If that delete fails, the copy stays and the
//!   error says so.
//! - Copying and moving report their progress and can be cancelled through
//!   an `Observer` (the paste runs in a background thread, `transfer.rs`).
//!   A cancelled copy is removed like a failed one; a cancelled move across
//!   file systems leaves the original untouched. The delete after such a
//!   copy is never cancelled.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::filename;

/// What a directory entry is, for messages and the delete question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A symlink, whatever it points to.
    Link,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "directory",
            Self::Link => "link",
        }
    }
}

/// The kind of the entry at `path` itself (symlinks are not followed).
pub fn kind_of(path: &Path) -> io::Result<Kind> {
    let file_type = fs::symlink_metadata(path)?.file_type();
    Ok(if file_type.is_symlink() {
        Kind::Link
    } else if file_type.is_dir() {
        Kind::Dir
    } else {
        Kind::File
    })
}

/// Creates the empty file `name` in `dir`. Fails if anything of that name
/// exists.
pub fn create_file(dir: &Path, name: &str) -> io::Result<PathBuf> {
    let path = dir.join(name);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    Ok(path)
}

/// Creates the directory `name` in `dir`. Fails if anything of that name
/// exists.
pub fn create_dir(dir: &Path, name: &str) -> io::Result<PathBuf> {
    let path = dir.join(name);
    fs::create_dir(&path)?;
    Ok(path)
}

/// What `delete` does with the contents of a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirContents {
    /// The directory goes only when empty (like `rmdir`); otherwise the
    /// delete fails with "directory not empty".
    Keep,
    /// The directory goes with all its contents.
    Delete,
}

/// Deletes the entry at `path`: a file, a directory (with its contents
/// only for `DirContents::Delete`), or a symlink (only the link; symlinks
/// inside a directory are removed as links too). Returns what it was.
pub fn delete(path: &Path, contents: DirContents) -> io::Result<Kind> {
    let kind = kind_of(path)?;
    match (kind, contents) {
        (Kind::File, _) => fs::remove_file(path)?,
        (Kind::Dir, DirContents::Keep) => fs::remove_dir(path)?,
        (Kind::Dir, DirContents::Delete) => fs::remove_dir_all(path)?,
        (Kind::Link, _) => remove_link(path)?,
    }
    Ok(kind)
}

/// Most entries `count_entries` counts for the delete question.
pub const COUNT_LIMIT: u64 = 10_000;

/// The number of entries below a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    pub entries: u64,
    /// There are more than `entries`: the limit was reached or a part could
    /// not be read.
    pub more: bool,
}

impl Count {
    /// Nothing below the directory.
    pub fn is_empty(self) -> bool {
        self.entries == 0 && !self.more
    }
}

/// Counts the entries below `dir` (all of them, also hidden ones; symlinks
/// count as one and are not followed), stopping at `limit`. An error
/// reading `dir` itself is returned; parts below it that cannot be read
/// make the count a lower bound (`more`).
pub fn count_entries(dir: &Path, limit: u64) -> io::Result<Count> {
    let mut count = Count {
        entries: 0,
        more: false,
    };
    for entry in walkdir::WalkDir::new(dir).min_depth(1).follow_links(false) {
        match entry {
            Ok(_) if count.entries >= limit => {
                count.more = true;
                break;
            }
            Ok(_) => count.entries += 1,
            Err(err) if err.depth() == 0 => {
                return Err(err
                    .into_io_error()
                    .unwrap_or_else(|| io::Error::other("cannot read the directory")));
            }
            Err(_) => count.more = true,
        }
    }
    Ok(count)
}

/// Removes a symlink itself.
#[cfg(not(windows))]
fn remove_link(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

/// Removes a symlink itself. Windows has directory symlinks, which only
/// `remove_dir` removes (the link, not the target).
#[cfg(windows)]
fn remove_link(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    if fs::symlink_metadata(path)?.file_type().is_symlink_dir() {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

/// Renames the entry at `from` to `to_name` in the same directory without
/// ever replacing another entry (see the module docs). Returns the new path.
pub fn rename(from: &Path, to_name: &str) -> io::Result<PathBuf> {
    rename_with(from, to_name, |a, b| fs::rename(a, b))
}

/// `rename` with the rename call passed in, so tests can make single steps
/// fail.
fn rename_with(
    from: &Path,
    to_name: &str,
    mut fs_rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let dir = from
        .parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "no parent directory"))?;
    let to = dir.join(to_name);
    // The source must exist; this also reports a vanished entry first.
    fs::symlink_metadata(from)?;
    if from.file_name() == Some(OsStr::new(to_name)) {
        return Ok(to);
    }
    match fs::symlink_metadata(&to) {
        Err(err) if err.kind() == ErrorKind::NotFound => {
            fs_rename(from, &to)?;
            return Ok(to);
        }
        Err(err) => return Err(err),
        Ok(_) => {}
    }
    // The target exists: the source under another spelling, or another
    // entry. Move the source away and look again.
    let tmp = free_temp_path(dir)?;
    fs_rename(from, &tmp)?;
    match fs::symlink_metadata(&to) {
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        probe => {
            let why = match probe {
                Ok(_) => io::Error::from(ErrorKind::AlreadyExists),
                Err(err) => err,
            };
            return Err(match fs_rename(&tmp, from) {
                Ok(()) => why,
                Err(_) => interrupted(&tmp, &why),
            });
        }
    }
    if let Err(err) = fs_rename(&tmp, &to) {
        return Err(match fs_rename(&tmp, from) {
            Ok(()) => err,
            Err(_) => interrupted(&tmp, &err),
        });
    }
    Ok(to)
}

/// A name in `dir` that is not taken, for the intermediate step of a rename.
/// Short and without the original name, so it never gets too long.
fn free_temp_path(dir: &Path) -> io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            ".{}-rename.{}.{n}",
            env!("CARGO_PKG_NAME"),
            std::process::id()
        ));
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(path),
            Err(err) => return Err(err),
            Ok(_) => continue,
        }
    }
}

/// The error when a rename stopped half-way and the original name could not
/// be restored: says where the entry is now.
fn interrupted(tmp: &Path, cause: &io::Error) -> io::Error {
    let name = tmp
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    io::Error::new(
        cause.kind(),
        format!(
            "rename interrupted, entry kept as '{name}' ({})",
            describe(cause)
        ),
    )
}

/// Watches a copy or move: gets the bytes copied and may cancel it.
pub trait Observer {
    /// `n` more bytes of file contents were copied.
    fn bytes(&mut self, n: u64);
    /// Whether the operation should stop as soon as possible.
    fn cancelled(&self) -> bool;
}

/// An observer that ignores the progress and never cancels.
#[cfg(test)]
pub struct NoObserver;

#[cfg(test)]
impl Observer for NoObserver {
    fn bytes(&mut self, _: u64) {}

    fn cancelled(&self) -> bool {
        false
    }
}

/// Message of the error a cancelled operation returns.
pub const CANCELLED: &str = "cancelled";

/// The error of a cancelled operation (kind `Interrupted`).
fn cancelled_error() -> io::Error {
    io::Error::new(ErrorKind::Interrupted, CANCELLED)
}

/// Fails with the "cancelled" error if `obs` asks to stop.
fn check_cancelled(obs: &dyn Observer) -> io::Result<()> {
    if obs.cancelled() {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

/// Size of the blocks file contents are copied in; progress and
/// cancellation are checked once per block.
const COPY_CHUNK: usize = 256 * 1024;

/// The total size of the file contents at and below `path` (what a copy
/// reads): symlinks count 0 and are not followed. An error reading `path`
/// itself is returned; parts below it that cannot be read are skipped (the
/// size is then a lower bound, like `count_entries`). Stops with the
/// "cancelled" error when `obs` asks.
pub fn size_of(path: &Path, obs: &dyn Observer) -> io::Result<u64> {
    let mut total = 0;
    for entry in walkdir::WalkDir::new(path).follow_links(false) {
        check_cancelled(obs)?;
        match entry {
            Ok(entry) if entry.file_type().is_file() => {
                total += entry.metadata().map_or(0, |meta| meta.len());
            }
            Ok(_) => {}
            Err(err) if err.depth() == 0 => {
                return Err(err
                    .into_io_error()
                    .unwrap_or_else(|| io::Error::other("cannot read the entry")));
            }
            Err(_) => {}
        }
    }
    Ok(total)
}

/// Most numbered names `copy_beside` tries ("x-copy", "x-copy-2", …).
const COPY_NAME_LIMIT: u32 = 1000;

/// Copies the entry at `from` into the directory `to_dir` under `name`:
/// a file with its contents and permissions, a directory with everything
/// below it, a symlink as a link. Never replaces anything (see the module
/// docs); a copy that fails half-way is removed again. Returns the new path
/// and what was copied.
#[cfg(test)]
pub fn copy(from: &Path, to_dir: &Path, name: &OsStr) -> io::Result<(PathBuf, Kind)> {
    copy_with(from, to_dir, name, &mut NoObserver)
}

/// `copy` reporting to `obs`; a cancelled copy is removed again.
pub fn copy_with(
    from: &Path,
    to_dir: &Path,
    name: &OsStr,
    obs: &mut dyn Observer,
) -> io::Result<(PathBuf, Kind)> {
    let kind = kind_of(from)?;
    check_not_inside(from, to_dir, "copy")?;
    let to = to_dir.join(name);
    copy_new(from, &to, obs)?;
    Ok((to, kind))
}

/// Copies `from` next to itself under the first free name "x-copy",
/// "x-copy-2", … (`filename::copy_name`). Whether a name is free decides
/// the atomic create of the copy itself, not a check before it.
#[cfg(test)]
pub fn copy_beside(from: &Path) -> io::Result<(PathBuf, Kind)> {
    copy_beside_with(from, &mut NoObserver)
}

/// `copy_beside` reporting to `obs`.
pub fn copy_beside_with(from: &Path, obs: &mut dyn Observer) -> io::Result<(PathBuf, Kind)> {
    let (dir, name) = parent_and_name(from)?;
    let split_ext = kind_of(from)? != Kind::Dir;
    for n in 1..=COPY_NAME_LIMIT {
        let candidate = filename::copy_name(name, n, split_ext);
        match copy_with(from, dir, &candidate, obs) {
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            result => return result,
        }
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "no free name for the copy",
    ))
}

/// Moves the entry at `from` into the directory `to_dir`, keeping its name,
/// without ever replacing another entry (checked before the rename, like
/// `rename`). Across file systems it is copied and the original deleted
/// afterwards. Returns the new path and what was moved.
#[cfg(test)]
pub fn move_into(from: &Path, to_dir: &Path) -> io::Result<(PathBuf, Kind)> {
    move_with(from, to_dir, |a, b| fs::rename(a, b))
}

/// `move_into` with the rename call passed in, so tests can simulate a
/// move across file systems.
#[cfg(test)]
fn move_with(
    from: &Path,
    to_dir: &Path,
    fs_rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<(PathBuf, Kind)> {
    match rename_into_with(from, to_dir, fs_rename)? {
        Renamed::Done(to, kind) => Ok((to, kind)),
        Renamed::CrossesDevices => move_by_copy(from, to_dir, &mut NoObserver),
    }
}

/// The outcome of `rename_into`.
#[derive(Debug, PartialEq, Eq)]
pub enum Renamed {
    /// Moved to the new path.
    Done(PathBuf, Kind),
    /// `to_dir` is on another file system: nothing changed, the entry has
    /// to be copied (`move_by_copy`).
    CrossesDevices,
}

/// The fast part of a move: checks the target and renames `from` into
/// `to_dir`, keeping its name; never replaces another entry.
pub fn rename_into(from: &Path, to_dir: &Path) -> io::Result<Renamed> {
    rename_into_with(from, to_dir, |a, b| fs::rename(a, b))
}

/// `rename_into` with the rename call passed in (see `move_with`).
fn rename_into_with(
    from: &Path,
    to_dir: &Path,
    fs_rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<Renamed> {
    let kind = kind_of(from)?;
    let (_, name) = parent_and_name(from)?;
    check_not_inside(from, to_dir, "move")?;
    let to = to_dir.join(name);
    match fs::symlink_metadata(&to) {
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
        Ok(_) => return Err(io::Error::from(ErrorKind::AlreadyExists)),
    }
    match fs_rename(from, &to) {
        Ok(()) => Ok(Renamed::Done(to, kind)),
        Err(err) if err.kind() == ErrorKind::CrossesDevices => Ok(Renamed::CrossesDevices),
        Err(err) => Err(err),
    }
}

/// The slow part of a move across file systems: copies `from` into
/// `to_dir` (never replacing anything) and then deletes the original. A
/// cancelled copy is removed and leaves the original untouched; the delete
/// is not cancelled.
pub fn move_by_copy(
    from: &Path,
    to_dir: &Path,
    obs: &mut dyn Observer,
) -> io::Result<(PathBuf, Kind)> {
    let kind = kind_of(from)?;
    let (_, name) = parent_and_name(from)?;
    check_not_inside(from, to_dir, "move")?;
    let to = to_dir.join(name);
    copy_new(from, &to, obs)?;
    if let Err(err) = delete(from, DirContents::Delete) {
        return Err(io::Error::new(
            err.kind(),
            format!(
                "copied, but the original could not be removed ({})",
                describe(&err)
            ),
        ));
    }
    Ok((to, kind))
}

/// The directory and name of `path`.
fn parent_and_name(path: &Path) -> io::Result<(&Path, &OsStr)> {
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => Ok((dir, name)),
        _ => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "no parent directory",
        )),
    }
}

/// Refuses to copy or move a directory into itself or below itself (the
/// copy would never end). Compared on the resolved paths; a symlink as
/// `from` is copied as a link, so it is never inside anything.
fn check_not_inside(from: &Path, to_dir: &Path, verb: &str) -> io::Result<()> {
    if kind_of(from)? != Kind::Dir {
        return Ok(());
    }
    if to_dir.canonicalize()?.starts_with(from.canonicalize()?) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("cannot {verb} a directory into itself"),
        ));
    }
    Ok(())
}

/// Copies `from` to `to`, which must not exist. If `to` was created and
/// then a later step fails, it is removed again (only what this call
/// created); if even that fails, the error says the partial copy is left.
/// File contents go to `obs`, which may cancel between blocks and entries.
fn copy_new(from: &Path, to: &Path, obs: &mut dyn Observer) -> io::Result<()> {
    check_cancelled(obs)?;
    let meta = fs::symlink_metadata(from)?;
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        // One atomic step: nothing to clean up.
        return copy_link(from, to);
    }
    let filled = if file_type.is_dir() {
        fs::create_dir(to)?;
        copy_dir_contents(from, to, obs).and_then(|()| fs::set_permissions(to, meta.permissions()))
    } else if file_type.is_file() {
        // The source first: an unreadable file leaves nothing behind.
        let mut source = File::open(from)?;
        let mut target = OpenOptions::new().write(true).create_new(true).open(to)?;
        copy_contents(&mut source, &mut target, obs)
            .and_then(|()| target.set_permissions(meta.permissions()))
    } else {
        // FIFOs would block the read, devices and sockets make no sense.
        let name = from
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            format!("special file not copied: {name}"),
        ));
    };
    let Err(err) = filled else {
        return Ok(());
    };
    let removed = if file_type.is_dir() {
        fs::remove_dir_all(to)
    } else {
        fs::remove_file(to)
    };
    Err(match removed {
        Ok(()) => err,
        Err(_) => {
            let name = to
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            io::Error::new(
                err.kind(),
                format!("{}, partial copy left as '{name}'", describe(&err)),
            )
        }
    })
}

/// Copies everything below the directory `from` into the new directory
/// `to`.
fn copy_dir_contents(from: &Path, to: &Path, obs: &mut dyn Observer) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copy_new(&entry.path(), &to.join(entry.file_name()), obs)?;
    }
    Ok(())
}

/// Copies the contents of `source` to `target` block by block, telling
/// `obs` about every block and stopping when it cancels.
fn copy_contents(source: &mut File, target: &mut File, obs: &mut dyn Observer) -> io::Result<()> {
    let mut buffer = vec![0; COPY_CHUNK];
    loop {
        check_cancelled(obs)?;
        let n = match source.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            // A signal, not the "cancelled" error: just read again.
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        target.write_all(&buffer[..n])?;
        obs.bytes(n as u64);
    }
}

/// Creates a symlink at `to` with the same target as the link `from`.
#[cfg(not(windows))]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}

/// Creates a symlink at `to` with the same target as the link `from`; a
/// directory link stays a directory link.
#[cfg(windows)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
    let target = fs::read_link(from)?;
    if fs::symlink_metadata(from)?.file_type().is_symlink_dir() {
        symlink_dir(target, to)
    } else {
        symlink_file(target, to)
    }
}

/// A short, readable reason for an I/O error, for the status bar. Errors
/// with their own message keep it.
pub fn describe(err: &io::Error) -> String {
    if err.get_ref().is_some() {
        return err.to_string();
    }
    let text = match err.kind() {
        ErrorKind::NotFound => "no longer exists",
        ErrorKind::PermissionDenied => "permission denied",
        ErrorKind::AlreadyExists => "already exists",
        ErrorKind::DirectoryNotEmpty => "directory not empty",
        ErrorKind::ReadOnlyFilesystem => "read-only file system",
        ErrorKind::NotADirectory => "not a directory",
        ErrorKind::IsADirectory => "is a directory",
        ErrorKind::InvalidFilename => "name not accepted by the file system",
        ErrorKind::StorageFull => "no space left on the device",
        ErrorKind::ResourceBusy => "in use",
        _ => return err.to_string(),
    };
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Whether the file system of `dir` treats names case-insensitively,
    /// found out by trying instead of assuming it from the OS.
    fn case_insensitive(dir: &Path) -> bool {
        let probe = dir.join("probe.txt");
        fs::write(&probe, b"").unwrap();
        let insensitive = fs::symlink_metadata(dir.join("PROBE.TXT")).is_ok();
        fs::remove_file(&probe).unwrap();
        insensitive
    }

    #[test]
    fn creates_a_file_and_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = create_file(dir.path(), "a.txt").unwrap();
        assert_eq!(file, dir.path().join("a.txt"));
        assert!(file.is_file());
        assert_eq!(fs::read(&file).unwrap(), b"");
        let sub = create_dir(dir.path(), "sub").unwrap();
        assert!(sub.is_dir());
        assert_eq!(kind_of(&file).unwrap(), Kind::File);
        assert_eq!(kind_of(&sub).unwrap(), Kind::Dir);
    }

    #[test]
    fn creating_never_replaces_an_existing_entry() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file"), b"keep").unwrap();
        fs::create_dir(dir.path().join("dir")).unwrap();
        fs::write(dir.path().join("dir/inner"), b"x").unwrap();
        for name in ["file", "dir"] {
            for result in [create_file(dir.path(), name), create_dir(dir.path(), name)] {
                let err = result.unwrap_err();
                assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{name}");
            }
        }
        assert_eq!(fs::read(dir.path().join("file")).unwrap(), b"keep");
        assert_eq!(names(&dir.path().join("dir")), ["inner"]);
    }

    #[cfg(unix)]
    #[test]
    fn creating_never_replaces_a_symlink_even_a_dangling_one() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("target"), b"keep").unwrap();
        symlink("target", dir.path().join("link")).unwrap();
        symlink("missing", dir.path().join("dangling")).unwrap();
        for name in ["link", "dangling"] {
            assert_eq!(
                create_file(dir.path(), name).unwrap_err().kind(),
                ErrorKind::AlreadyExists
            );
            assert_eq!(
                create_dir(dir.path(), name).unwrap_err().kind(),
                ErrorKind::AlreadyExists
            );
        }
        assert_eq!(fs::read(dir.path().join("target")).unwrap(), b"keep");
        assert!(!dir.path().join("missing").exists(), "not created through");
    }

    #[test]
    fn create_conflict_in_case_follows_the_file_system() {
        let dir = tempfile::tempdir().unwrap();
        let insensitive = case_insensitive(dir.path());
        create_file(dir.path(), "a.txt").unwrap();
        let upper = create_file(dir.path(), "A.txt");
        if insensitive {
            assert_eq!(upper.unwrap_err().kind(), ErrorKind::AlreadyExists);
            assert_eq!(names(dir.path()), ["a.txt"]);
        } else {
            upper.unwrap();
            assert_eq!(names(dir.path()), ["A.txt", "a.txt"]);
        }
    }

    #[test]
    fn deletes_a_file_and_an_empty_directory() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("f"), b"x").unwrap();
        fs::create_dir(dir.path().join("d")).unwrap();
        assert_eq!(
            delete(&dir.path().join("f"), DirContents::Keep).unwrap(),
            Kind::File
        );
        assert_eq!(
            delete(&dir.path().join("d"), DirContents::Keep).unwrap(),
            Kind::Dir
        );
        assert!(names(dir.path()).is_empty());
    }

    #[test]
    fn a_directory_with_content_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let full = dir.path().join("full");
        fs::create_dir(&full).unwrap();
        fs::write(full.join("inner"), b"x").unwrap();
        let err = delete(&full, DirContents::Keep).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DirectoryNotEmpty);
        assert_eq!(describe(&err), "directory not empty");
        assert_eq!(names(&full), ["inner"]);
    }

    /// `root/a/b/c.txt`, `root/a/.hidden`, `root/d.txt`: 5 entries below
    /// `root`.
    fn tree(dir: &Path) -> PathBuf {
        let root = dir.join("root");
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/c.txt"), b"x").unwrap();
        fs::write(root.join("a/.hidden"), b"x").unwrap();
        fs::write(root.join("d.txt"), b"x").unwrap();
        root
    }

    #[test]
    fn counts_all_entries_below_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let count = count_entries(&empty, COUNT_LIMIT).unwrap();
        assert_eq!(
            count,
            Count {
                entries: 0,
                more: false
            }
        );
        assert!(count.is_empty());
        let root = tree(dir.path());
        let count = count_entries(&root, COUNT_LIMIT).unwrap();
        assert_eq!(
            count,
            Count {
                entries: 5,
                more: false
            },
            "hidden entries count too"
        );
        assert!(!count.is_empty());
    }

    #[test]
    fn counting_stops_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let count = count_entries(&root, 3).unwrap();
        assert_eq!(
            count,
            Count {
                entries: 3,
                more: true
            }
        );
        // Exactly at the limit: nothing more.
        let count = count_entries(&root, 5).unwrap();
        assert_eq!(
            count,
            Count {
                entries: 5,
                more: false
            }
        );
    }

    #[test]
    fn counting_a_vanished_directory_fails() {
        let dir = tempfile::tempdir().unwrap();
        let err = count_entries(&dir.path().join("gone"), COUNT_LIMIT).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn counting_does_not_follow_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tree(dir.path());
        let root = dir.path().join("with-link");
        fs::create_dir(&root).unwrap();
        symlink(&outside, root.join("link")).unwrap();
        let count = count_entries(&root, COUNT_LIMIT).unwrap();
        assert_eq!(
            count,
            Count {
                entries: 1,
                more: false
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_part_makes_the_count_a_lower_bound() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let locked = root.join("a");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let count = count_entries(&root, COUNT_LIMIT);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        // "a" and "d.txt" are seen, the inside of "a" is not.
        assert_eq!(
            count.unwrap(),
            Count {
                entries: 2,
                more: true
            }
        );
    }

    #[test]
    fn deleting_with_contents_removes_the_whole_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        fs::write(dir.path().join("keep"), b"x").unwrap();
        assert_eq!(delete(&root, DirContents::Delete).unwrap(), Kind::Dir);
        assert_eq!(names(dir.path()), ["keep"]);
        // Files and empty directories as with `DirContents::Keep`.
        fs::create_dir(dir.path().join("empty")).unwrap();
        assert_eq!(
            delete(&dir.path().join("empty"), DirContents::Delete).unwrap(),
            Kind::Dir
        );
        assert_eq!(
            delete(&dir.path().join("keep"), DirContents::Delete).unwrap(),
            Kind::File
        );
        assert!(names(dir.path()).is_empty());
        let err = delete(&dir.path().join("gone"), DirContents::Delete).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn deleting_with_contents_never_touches_what_symlinks_point_to() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tree(dir.path());
        // A link inside the deleted tree.
        let doomed = dir.path().join("doomed");
        fs::create_dir(&doomed).unwrap();
        symlink(&outside, doomed.join("link")).unwrap();
        symlink(outside.join("d.txt"), doomed.join("file-link")).unwrap();
        delete(&doomed, DirContents::Delete).unwrap();
        assert!(fs::symlink_metadata(&doomed).is_err());
        assert_eq!(count_entries(&outside, COUNT_LIMIT).unwrap().entries, 5);
        // A link as the entry itself.
        let link = dir.path().join("link");
        symlink(&outside, &link).unwrap();
        assert_eq!(delete(&link, DirContents::Delete).unwrap(), Kind::Link);
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(count_entries(&outside, COUNT_LIMIT).unwrap().entries, 5);
    }

    #[cfg(unix)]
    #[test]
    fn deleting_with_contents_stops_at_a_read_only_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let locked = root.join("a/b");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let result = delete(&root, DirContents::Delete);
        let left = names(&locked);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let err = result.unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert_eq!(left, ["c.txt"]);
        assert!(root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_symlink_to_a_directory_keeps_the_target() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inner"), b"x").unwrap();
        let link = dir.path().join("link");
        symlink(&target, &link).unwrap();
        assert_eq!(kind_of(&link).unwrap(), Kind::Link);
        assert_eq!(delete(&link, DirContents::Keep).unwrap(), Kind::Link);
        assert!(fs::symlink_metadata(&link).is_err(), "link gone");
        assert_eq!(names(&target), ["inner"], "target untouched");
    }

    #[test]
    fn vanished_entries_report_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        let err = delete(&gone, DirContents::Keep).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert_eq!(describe(&err), "no longer exists");
        assert_eq!(
            rename(&gone, "new").unwrap_err().kind(),
            ErrorKind::NotFound
        );
        assert!(names(dir.path()).is_empty(), "nothing created");
    }

    #[test]
    fn renames_files_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"content").unwrap();
        fs::create_dir(dir.path().join("d")).unwrap();
        fs::write(dir.path().join("d/inner"), b"x").unwrap();
        assert_eq!(
            rename(&dir.path().join("a"), "b").unwrap(),
            dir.path().join("b")
        );
        rename(&dir.path().join("d"), "e").unwrap();
        assert_eq!(names(dir.path()), ["b", "e"]);
        assert_eq!(fs::read(dir.path().join("b")).unwrap(), b"content");
        assert_eq!(names(&dir.path().join("e")), ["inner"]);
    }

    #[test]
    fn renaming_to_the_same_name_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"x").unwrap();
        assert_eq!(
            rename(&dir.path().join("a"), "a").unwrap(),
            dir.path().join("a")
        );
        assert_eq!(names(dir.path()), ["a"]);
    }

    #[test]
    fn renaming_onto_an_existing_entry_fails_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"one").unwrap();
        fs::write(dir.path().join("b"), b"two").unwrap();
        fs::create_dir(dir.path().join("d")).unwrap();
        fs::create_dir(dir.path().join("empty")).unwrap();
        for (from, to) in [("a", "b"), ("a", "d"), ("d", "a"), ("d", "empty")] {
            let err = rename(&dir.path().join(from), to).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{from} -> {to}");
            assert_eq!(describe(&err), "already exists");
        }
        assert_eq!(names(dir.path()), ["a", "b", "d", "empty"], "no leftovers");
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"one");
        assert_eq!(fs::read(dir.path().join("b")).unwrap(), b"two");
    }

    #[test]
    fn renaming_onto_a_hard_link_of_the_same_file_fails() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"x").unwrap();
        fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
        let err = rename(&dir.path().join("a"), "b").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(names(dir.path()), ["a", "b"]);
    }

    #[test]
    fn renaming_only_the_case_works_on_any_file_system() {
        let dir = tempfile::tempdir().unwrap();
        let insensitive = case_insensitive(dir.path());
        fs::write(dir.path().join("a.txt"), b"content").unwrap();
        let renamed = rename(&dir.path().join("a.txt"), "A.txt").unwrap();
        assert_eq!(renamed, dir.path().join("A.txt"));
        assert_eq!(names(dir.path()), ["A.txt"], "insensitive: {insensitive}");
        assert_eq!(fs::read(&renamed).unwrap(), b"content");
        if !insensitive {
            // Case-sensitive: "a.txt" and "A.txt" are two entries.
            fs::write(dir.path().join("a.txt"), b"other").unwrap();
            let err = rename(&dir.path().join("a.txt"), "A.txt").unwrap_err();
            assert_eq!(err.kind(), ErrorKind::AlreadyExists);
            assert_eq!(fs::read(dir.path().join("A.txt")).unwrap(), b"content");
            assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"other");
        }
    }

    /// A rename call that behaves like an alias (the target disappears with
    /// the first step) and fails at the calls listed in `fail`.
    fn faulty(to: PathBuf, fail: &'static [usize]) -> impl FnMut(&Path, &Path) -> io::Result<()> {
        let mut call = 0;
        move |a: &Path, b: &Path| {
            call += 1;
            if fail.contains(&call) {
                return Err(io::Error::from(ErrorKind::PermissionDenied));
            }
            fs::rename(a, b)?;
            if call == 1 {
                fs::remove_file(&to)?;
            }
            Ok(())
        }
    }

    #[test]
    fn a_failed_second_step_restores_the_original() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"content").unwrap();
        fs::write(dir.path().join("b"), b"").unwrap();
        let to = dir.path().join("b");
        let err = rename_with(&dir.path().join("a"), "b", faulty(to, &[2])).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert_eq!(names(dir.path()), ["a"], "no temporary file left");
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"content");
    }

    #[test]
    fn a_failed_restore_says_where_the_entry_is() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"content").unwrap();
        fs::write(dir.path().join("b"), b"").unwrap();
        let to = dir.path().join("b");
        let err = rename_with(&dir.path().join("a"), "b", faulty(to, &[2, 3])).unwrap_err();
        let left = names(dir.path());
        assert_eq!(left.len(), 1);
        assert!(left[0].starts_with(".kiekin-rename."), "{left:?}");
        let message = describe(&err);
        assert!(
            message.starts_with(&format!("rename interrupted, entry kept as '{}'", left[0])),
            "{message}"
        );
        assert_eq!(fs::read(dir.path().join(&left[0])).unwrap(), b"content");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_directory_reports_permission_denied() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("f"), b"x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let results = [
            create_file(&locked, "new").map(|_| ()),
            create_dir(&locked, "new").map(|_| ()),
            rename(&locked.join("f"), "g").map(|_| ()),
            delete(&locked.join("f"), DirContents::Keep).map(|_| ()),
        ];
        let left = names(&locked);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        for result in results {
            let err = result.unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
            assert_eq!(describe(&err), "permission denied");
        }
        assert_eq!(left, ["f"]);
    }

    fn new_dir(parent: &Path, name: &str) -> PathBuf {
        let dir = parent.join(name);
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn copies_a_file_with_contents_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let target = new_dir(dir.path(), "target");
        let file = dir.path().join("a.txt");
        fs::write(&file, b"content").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let (copy, kind) = super::copy(&file, &target, OsStr::new("a.txt")).unwrap();
        assert_eq!(copy, target.join("a.txt"));
        assert_eq!(kind, Kind::File);
        assert_eq!(fs::read(&copy).unwrap(), b"content");
        assert_eq!(fs::read(&file).unwrap(), b"content", "source kept");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&copy).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o640);
        }
    }

    #[test]
    fn copies_a_tree_with_hidden_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let target = new_dir(dir.path(), "target");
        let (copy, kind) = super::copy(&root, &target, OsStr::new("root")).unwrap();
        assert_eq!(kind, Kind::Dir);
        assert_eq!(count_entries(&copy, COUNT_LIMIT).unwrap().entries, 5);
        assert_eq!(names(&copy.join("a")), [".hidden", "b"]);
        assert_eq!(fs::read(copy.join("a/b/c.txt")).unwrap(), b"x");
        assert_eq!(count_entries(&root, COUNT_LIMIT).unwrap().entries, 5);
    }

    #[cfg(unix)]
    #[test]
    fn copying_keeps_symlinks_as_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tree(dir.path());
        let src = new_dir(dir.path(), "src");
        symlink(&outside, src.join("dir-link")).unwrap();
        symlink("missing", src.join("dangling")).unwrap();
        let target = new_dir(dir.path(), "target");
        let (copy, _) = super::copy(&src, &target, OsStr::new("src")).unwrap();
        assert_eq!(fs::read_link(copy.join("dir-link")).unwrap(), outside);
        assert_eq!(
            fs::read_link(copy.join("dangling")).unwrap(),
            PathBuf::from("missing")
        );
        assert_eq!(count_entries(&copy, COUNT_LIMIT).unwrap().entries, 2);
        // A link as the entry itself.
        let (link, kind) =
            super::copy(&src.join("dangling"), &target, OsStr::new("dangling")).unwrap();
        assert_eq!(kind, Kind::Link);
        assert_eq!(fs::read_link(link).unwrap(), PathBuf::from("missing"));
    }

    #[test]
    fn copying_never_replaces_an_existing_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let target = new_dir(dir.path(), "target");
        fs::write(target.join("d.txt"), b"keep").unwrap();
        let kept = new_dir(&target, "root");
        fs::write(kept.join("inner"), b"keep").unwrap();
        for (from, name) in [(root.join("d.txt"), "d.txt"), (root.clone(), "root")] {
            let err = super::copy(&from, &target, OsStr::new(name)).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{name}");
        }
        assert_eq!(fs::read(target.join("d.txt")).unwrap(), b"keep");
        assert_eq!(names(&kept), ["inner"]);
    }

    #[cfg(unix)]
    #[test]
    fn copying_never_writes_through_a_dangling_symlink() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"x").unwrap();
        let target = new_dir(dir.path(), "target");
        symlink(dir.path().join("missing"), target.join("a")).unwrap();
        let err = super::copy(&dir.path().join("a"), &target, OsStr::new("a")).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert!(!dir.path().join("missing").exists());
    }

    #[test]
    fn a_directory_is_never_copied_or_moved_into_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        for to_dir in [root.clone(), root.join("a/b")] {
            let err = super::copy(&root, &to_dir, OsStr::new("x")).unwrap_err();
            assert_eq!(describe(&err), "cannot copy a directory into itself");
            let err = move_into(&root, &to_dir).unwrap_err();
            assert_eq!(describe(&err), "cannot move a directory into itself");
        }
        assert_eq!(count_entries(&root, COUNT_LIMIT).unwrap().entries, 5);
        // A sibling whose name only starts the same is fine.
        let sibling = new_dir(dir.path(), "rootx");
        super::copy(&root, &sibling, OsStr::new("root")).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_special_file_fails_the_copy_without_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let status = std::process::Command::new("mkfifo")
            .arg(root.join("a/pipe"))
            .status()
            .unwrap();
        assert!(status.success());
        let target = new_dir(dir.path(), "target");
        let err = super::copy(&root, &target, OsStr::new("root")).unwrap_err();
        assert_eq!(describe(&err), "special file not copied: pipe");
        assert!(names(&target).is_empty(), "partial copy removed");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_fails_the_copy_without_leftovers() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let locked = root.join("a/b/c.txt");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let target = new_dir(dir.path(), "target");
        let result = super::copy(&root, &target, OsStr::new("root"));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert!(names(&target).is_empty(), "partial copy removed");
        // A single file: no empty target left either.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let result = super::copy(&locked, &target, OsStr::new("c.txt"));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert!(names(&target).is_empty());
    }

    #[test]
    fn copy_beside_picks_the_next_free_name() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"x").unwrap();
        let from = dir.path().join("a.txt");
        assert_eq!(
            copy_beside(&from).unwrap(),
            (dir.path().join("a-copy.txt"), Kind::File)
        );
        assert_eq!(
            copy_beside(&from).unwrap().0,
            dir.path().join("a-copy-2.txt")
        );
        let sub = new_dir(dir.path(), "v1.2");
        fs::write(sub.join("inner"), b"x").unwrap();
        let (copy, kind) = copy_beside(&sub).unwrap();
        assert_eq!(
            (copy.clone(), kind),
            (dir.path().join("v1.2-copy"), Kind::Dir)
        );
        assert_eq!(names(&copy), ["inner"]);
        assert_eq!(
            names(dir.path()),
            ["a-copy-2.txt", "a-copy.txt", "a.txt", "v1.2", "v1.2-copy"]
        );
    }

    #[test]
    fn moves_files_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let target = new_dir(dir.path(), "target");
        assert_eq!(
            move_into(&root.join("d.txt"), &target).unwrap(),
            (target.join("d.txt"), Kind::File)
        );
        assert_eq!(
            move_into(&root.join("a"), &target).unwrap(),
            (target.join("a"), Kind::Dir)
        );
        assert!(names(&root).is_empty());
        assert_eq!(names(&target), ["a", "d.txt"]);
        assert_eq!(count_entries(&target, COUNT_LIMIT).unwrap().entries, 5);
    }

    #[test]
    fn moving_onto_an_existing_entry_fails_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let target = new_dir(dir.path(), "target");
        fs::write(target.join("d.txt"), b"keep").unwrap();
        new_dir(&target, "a");
        for name in ["d.txt", "a"] {
            let err = move_into(&root.join(name), &target).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{name}");
        }
        assert_eq!(count_entries(&root, COUNT_LIMIT).unwrap().entries, 5);
        assert_eq!(fs::read(target.join("d.txt")).unwrap(), b"keep");
        assert!(names(&target.join("a")).is_empty());
        // Into its own directory: the entry itself is "already there".
        let err = move_into(&root.join("d.txt"), &root).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    }

    fn cross_device(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::CrossesDevices))
    }

    #[test]
    fn moving_across_file_systems_copies_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let target = new_dir(dir.path(), "target");
        let (moved, kind) = move_with(&root, &target, cross_device).unwrap();
        assert_eq!((moved.clone(), kind), (target.join("root"), Kind::Dir));
        assert!(fs::symlink_metadata(&root).is_err(), "original deleted");
        assert_eq!(count_entries(&moved, COUNT_LIMIT).unwrap().entries, 5);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_delete_after_a_cross_device_copy_keeps_the_copy() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let src = new_dir(dir.path(), "src");
        fs::write(src.join("f"), b"x").unwrap();
        let target = new_dir(dir.path(), "target");
        fs::set_permissions(&src, fs::Permissions::from_mode(0o555)).unwrap();
        let result = move_with(&src.join("f"), &target, cross_device);
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        let err = result.unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            describe(&err),
            "copied, but the original could not be removed (permission denied)"
        );
        assert_eq!(names(&src), ["f"]);
        assert_eq!(names(&target), ["f"]);
    }

    #[test]
    fn a_failed_rename_moves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let target = new_dir(dir.path(), "target");
        let err = move_with(&root, &target, |_, _| {
            Err(io::Error::from(ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert!(names(&target).is_empty());
        assert_eq!(count_entries(&root, COUNT_LIMIT).unwrap().entries, 5);
    }

    /// Counts the bytes and cancels once more than `cancel_after` came in.
    struct Watch {
        bytes: u64,
        cancel_after: Option<u64>,
    }

    impl Watch {
        fn new(cancel_after: Option<u64>) -> Self {
            Self {
                bytes: 0,
                cancel_after,
            }
        }
    }

    impl Observer for Watch {
        fn bytes(&mut self, n: u64) {
            self.bytes += n;
        }

        fn cancelled(&self) -> bool {
            self.cancel_after.is_some_and(|limit| self.bytes > limit)
        }
    }

    /// A file of `len` bytes in `dir`.
    fn big_file(dir: &Path, name: &str, len: usize) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, vec![7u8; len]).unwrap();
        path
    }

    #[test]
    fn copying_reports_every_byte() {
        let dir = tempfile::tempdir().unwrap();
        let src = new_dir(dir.path(), "src");
        big_file(&src, "a", 3 * COPY_CHUNK + 5);
        big_file(&src, "b", 10);
        let target = new_dir(dir.path(), "target");
        let mut watch = Watch::new(None);
        copy_with(&src, &target, OsStr::new("src"), &mut watch).unwrap();
        let expected = 3 * COPY_CHUNK as u64 + 15;
        assert_eq!(watch.bytes, expected);
        assert_eq!(size_of(&src, &NoObserver).unwrap(), expected);
        assert_eq!(
            fs::read(target.join("src/a")).unwrap().len(),
            3 * COPY_CHUNK + 5
        );
    }

    #[test]
    fn a_cancelled_copy_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let src = new_dir(dir.path(), "src");
        let file = big_file(&src, "a", 4 * COPY_CHUNK);
        big_file(&src, "b", 4 * COPY_CHUNK);
        let target = new_dir(dir.path(), "target");
        // Inside a large file.
        let mut watch = Watch::new(Some(COPY_CHUNK as u64));
        let err = copy_with(&file, &target, OsStr::new("a"), &mut watch).unwrap_err();
        assert_eq!(
            (err.kind(), describe(&err)),
            (ErrorKind::Interrupted, CANCELLED.to_string())
        );
        assert!(names(&target).is_empty());
        // Inside a tree, after the first file.
        let mut watch = Watch::new(Some(4 * COPY_CHUNK as u64 - 1));
        let err = copy_with(&src, &target, OsStr::new("src"), &mut watch).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Interrupted);
        assert!(names(&target).is_empty());
        // Already cancelled before the start: nothing is touched.
        let mut watch = Watch::new(Some(0));
        watch.bytes = 1;
        assert!(copy_beside_with(&file, &mut watch).is_err());
        assert_eq!(names(&src), ["a", "b"]);
    }

    #[test]
    fn a_cancelled_move_keeps_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let src = new_dir(dir.path(), "src");
        big_file(&src, "a", 4 * COPY_CHUNK);
        let target = new_dir(dir.path(), "target");
        let mut watch = Watch::new(Some(COPY_CHUNK as u64));
        let err = move_by_copy(&src, &target, &mut watch).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Interrupted);
        assert!(names(&target).is_empty());
        assert_eq!(fs::read(src.join("a")).unwrap().len(), 4 * COPY_CHUNK);
        // Without cancelling it moves.
        let mut watch = Watch::new(None);
        let (moved, kind) = move_by_copy(&src, &target, &mut watch).unwrap();
        assert_eq!((moved, kind), (target.join("src"), Kind::Dir));
        assert_eq!(watch.bytes, 4 * COPY_CHUNK as u64);
        assert!(fs::symlink_metadata(&src).is_err());
    }

    #[test]
    fn rename_into_reports_a_move_across_file_systems() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(dir.path());
        let target = new_dir(dir.path(), "target");
        assert_eq!(
            rename_into_with(&root, &target, cross_device).unwrap(),
            Renamed::CrossesDevices
        );
        assert_eq!(count_entries(&root, COUNT_LIMIT).unwrap().entries, 5);
        assert!(names(&target).is_empty());
        assert_eq!(
            rename_into(&root, &target).unwrap(),
            Renamed::Done(target.join("root"), Kind::Dir)
        );
    }

    #[cfg(unix)]
    #[test]
    fn size_of_skips_links_and_unreadable_parts() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let src = new_dir(dir.path(), "src");
        big_file(&src, "a", 100);
        let outside = big_file(dir.path(), "outside", 1000);
        std::os::unix::fs::symlink(&outside, src.join("link")).unwrap();
        let locked = new_dir(&src, "locked");
        big_file(&locked, "hidden", 50);
        assert_eq!(size_of(&src, &NoObserver).unwrap(), 150);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let size = size_of(&src, &NoObserver);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(size.unwrap(), 100, "a lower bound");
        assert_eq!(
            size_of(&dir.path().join("gone"), &NoObserver)
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
        let mut cancelled = Watch::new(Some(0));
        cancelled.bytes = 1;
        assert_eq!(
            size_of(&src, &cancelled).unwrap_err().kind(),
            ErrorKind::Interrupted
        );
    }

    #[test]
    fn describe_gives_short_reasons() {
        let cases = [
            (ErrorKind::AlreadyExists, "already exists"),
            (ErrorKind::NotFound, "no longer exists"),
            (ErrorKind::ReadOnlyFilesystem, "read-only file system"),
            (ErrorKind::NotADirectory, "not a directory"),
            (
                ErrorKind::InvalidFilename,
                "name not accepted by the file system",
            ),
        ];
        for (kind, text) in cases {
            assert_eq!(describe(&io::Error::from(kind)), text);
        }
        let own = io::Error::other("custom reason");
        assert_eq!(describe(&own), "custom reason");
        assert_eq!(Kind::Dir.label(), "directory");
    }
}
