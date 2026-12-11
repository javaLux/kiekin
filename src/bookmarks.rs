//! Bookmarks: directories the user marks on purpose ('m'), kept across
//! restarts in a plain text file (one path per line, UTF-8). Unlike the
//! session history (`history.rs`) they are never recorded automatically.
//!
//! The list logic (`Bookmarks`, `parse`, `serialize`) is pure; only `load`
//! and `save` touch the file system, and they take the file as a parameter,
//! so tests use a temporary directory and never the real configuration.
//!
//! File format and decisions:
//! - One entry per line, `\n` after each. A trailing `\r` (file edited on
//!   Windows) is ignored when reading a path.
//! - Empty lines and lines starting with `#` (comments) are ignored. Lines
//!   that are not valid UTF-8 or not an absolute path are skipped and
//!   counted. All of these are kept byte for byte and written back at their
//!   position, so a hand-edited or partly broken file loses nothing but the
//!   bookmarks that were removed.
//! - A path listed twice is kept once (the first line).
//! - Paths with a line break or that are not valid UTF-8 cannot be stored
//!   (`Unstorable`): any escaping would need a character that is itself
//!   legal in file names, so ordinary paths would have to be escaped too and
//!   the file would stop being plain paths.
//! - Several running instances: each writes its whole list, the last writer
//!   wins (no locking).

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::editor_io::save_atomic;
use crate::paths;

/// File name of the bookmarks inside the tool's configuration directory.
const FILE_NAME: &str = "bookmarks";

/// The bookmarks in file order, which is the order they were added in.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Bookmarks {
    lines: Vec<FileLine>,
}

/// One line of the bookmarks file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FileLine {
    /// A bookmark; always `storable`.
    Path(PathBuf),
    /// A comment, an empty line or a line that could not be read, kept as
    /// it was (without the `\n`).
    Raw(Vec<u8>),
}

/// What `Bookmarks::toggle` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggled {
    Added,
    Removed,
}

/// Why a path cannot be written as a line of the bookmarks file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unstorable {
    LineBreak,
    NotUtf8,
}

impl Unstorable {
    pub fn reason(self) -> &'static str {
        match self {
            Unstorable::LineBreak => "path contains a line break",
            Unstorable::NotUtf8 => "path is not valid UTF-8",
        }
    }
}

/// The path as the text of one line, or why it cannot be one.
pub fn storable(path: &Path) -> Result<&str, Unstorable> {
    let text = path.to_str().ok_or(Unstorable::NotUtf8)?;
    if text.contains(['\n', '\r']) {
        return Err(Unstorable::LineBreak);
    }
    Ok(text)
}

impl Bookmarks {
    /// The bookmarked paths, in the order they were added.
    pub fn iter(&self) -> impl Iterator<Item = &Path> {
        self.lines.iter().filter_map(|line| match line {
            FileLine::Path(path) => Some(path.as_path()),
            FileLine::Raw(_) => None,
        })
    }

    /// Whether `path` is bookmarked. Compared by components like the
    /// history: "/a/b" and "/a/b/" are the same place.
    pub fn contains(&self, path: &Path) -> bool {
        self.iter().any(|p| p == path)
    }

    /// Removes the bookmark of `path` if there is one, else adds `path` at
    /// the end. A path that cannot be stored is rejected and nothing
    /// changes. `path` must be normalized (canonical) by the caller.
    pub fn toggle(&mut self, path: &Path) -> Result<Toggled, Unstorable> {
        if self.remove(path) {
            return Ok(Toggled::Removed);
        }
        storable(path)?;
        self.lines.push(FileLine::Path(path.to_path_buf()));
        Ok(Toggled::Added)
    }

    /// Removes the bookmark of `path`. Returns whether there was one; the
    /// order of the others (and all non-bookmark lines) stays.
    pub fn remove(&mut self, path: &Path) -> bool {
        let found = self
            .lines
            .iter()
            .position(|line| matches!(line, FileLine::Path(p) if p == path));
        match found {
            Some(index) => {
                self.lines.remove(index);
                true
            }
            None => false,
        }
    }

    /// Moves the bookmarks of the renamed directory `from` and below it to
    /// `to` (prefix by components: "/a/foo" leaves "/a/foobar" alone).
    /// Returns how many bookmarks changed. A path that would become
    /// unstorable stays as it was (it is removed as unreachable when
    /// opened). A path that is bookmarked already after the change is kept
    /// once, at its first line, like `parse` does. Other lines stay byte for
    /// byte.
    pub fn rename_prefix(&mut self, from: &Path, to: &Path) -> usize {
        let mut changed = 0;
        let mut lines: Vec<FileLine> = Vec::with_capacity(self.lines.len());
        for line in std::mem::take(&mut self.lines) {
            let line = match line {
                FileLine::Path(path) => {
                    let path = match paths::replace_prefix(&path, from, to) {
                        Some(new) if storable(&new).is_ok() => {
                            changed += 1;
                            new
                        }
                        _ => path,
                    };
                    if lines
                        .iter()
                        .any(|kept| matches!(kept, FileLine::Path(p) if *p == path))
                    {
                        continue;
                    }
                    FileLine::Path(path)
                }
                raw @ FileLine::Raw(_) => raw,
            };
            lines.push(line);
        }
        self.lines = lines;
        changed
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.iter().count()
    }
}

/// Reads the content of a bookmarks file. Returns the bookmarks and the
/// number of lines that could not be read (see the module docs); those are
/// kept for writing back.
pub fn parse(bytes: &[u8]) -> (Bookmarks, usize) {
    let mut bookmarks = Bookmarks::default();
    let mut skipped = 0;
    if bytes.is_empty() {
        return (bookmarks, skipped);
    }
    // The `\n` after the last line does not start another one.
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    for line in body.split(|&b| b == b'\n') {
        let text = line.strip_suffix(b"\r").unwrap_or(line);
        if text.is_empty() || text.starts_with(b"#") {
            bookmarks.lines.push(FileLine::Raw(line.to_vec()));
            continue;
        }
        let path = std::str::from_utf8(text)
            .ok()
            .map(Path::new)
            .filter(|path| path.is_absolute() && storable(path).is_ok());
        match path {
            Some(path) if bookmarks.contains(path) => {}
            Some(path) => bookmarks.lines.push(FileLine::Path(path.to_path_buf())),
            None => {
                skipped += 1;
                bookmarks.lines.push(FileLine::Raw(line.to_vec()));
            }
        }
    }
    (bookmarks, skipped)
}

/// The file content for `bookmarks`: every line followed by `\n`, kept
/// lines unchanged.
pub fn serialize(bookmarks: &Bookmarks) -> Vec<u8> {
    let mut out = Vec::new();
    for line in &bookmarks.lines {
        match line {
            // Storable, i.e. UTF-8 without line breaks.
            FileLine::Path(path) => out.extend_from_slice(path.as_os_str().as_encoded_bytes()),
            FileLine::Raw(bytes) => out.extend_from_slice(bytes),
        }
        out.push(b'\n');
    }
    out
}

/// The bookmarks file below the configuration directory `config`, or below
/// `~/.config` if there is none; `None` without either.
#[cfg(test)]
pub fn file_in(config: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    paths::file_in(config, home, FILE_NAME)
}

/// The bookmarks file of the user: `<config dir>/kiekin/bookmarks`
/// (see `paths::config_file`).
pub fn default_file() -> Option<PathBuf> {
    paths::config_file(FILE_NAME)
}

/// Reads the bookmarks from `file`. A missing file is an empty list, not an
/// error. Returns the number of skipped lines as `parse` does.
pub fn load(file: &Path) -> Result<(Bookmarks, usize)> {
    match fs::read(file) {
        Ok(bytes) => Ok(parse(&bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok((Bookmarks::default(), 0)),
        Err(err) => Err(err).with_context(|| format!("cannot read {}", file.display())),
    }
}

/// Writes `bookmarks` to `file` atomically (temporary file + rename),
/// creating the missing directories first.
pub fn save(file: &Path, bookmarks: &Bookmarks) -> Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    save_atomic(file, &serialize(bookmarks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(bookmarks: &Bookmarks) -> Vec<&str> {
        bookmarks.iter().map(|p| p.to_str().unwrap()).collect()
    }

    fn with(list: &[&str]) -> Bookmarks {
        let mut bookmarks = Bookmarks::default();
        for p in list {
            assert_eq!(bookmarks.toggle(Path::new(p)), Ok(Toggled::Added));
        }
        bookmarks
    }

    #[test]
    fn toggle_adds_at_the_end_and_removes() {
        let mut bookmarks = with(&["/b", "/a", "/c"]);
        assert_eq!(paths(&bookmarks), ["/b", "/a", "/c"], "insertion order");
        assert!(bookmarks.contains(Path::new("/a")));
        assert_eq!(bookmarks.toggle(Path::new("/a")), Ok(Toggled::Removed));
        assert_eq!(paths(&bookmarks), ["/b", "/c"]);
        assert!(!bookmarks.contains(Path::new("/a")));
        assert_eq!(bookmarks.toggle(Path::new("/a")), Ok(Toggled::Added));
        assert_eq!(paths(&bookmarks), ["/b", "/c", "/a"]);
    }

    #[test]
    fn spellings_of_one_place_are_one_bookmark() {
        let mut bookmarks = with(&["/a/b"]);
        assert!(bookmarks.contains(Path::new("/a/b/")));
        assert!(bookmarks.contains(Path::new("/a/./b")));
        assert_eq!(bookmarks.toggle(Path::new("/a/b/")), Ok(Toggled::Removed));
        assert_eq!(bookmarks.len(), 0);
    }

    #[test]
    fn remove_keeps_the_order_of_the_others() {
        let mut bookmarks = with(&["/a", "/b", "/c"]);
        assert!(bookmarks.remove(Path::new("/b")));
        assert_eq!(paths(&bookmarks), ["/a", "/c"]);
        assert!(!bookmarks.remove(Path::new("/b")), "already gone");
    }

    #[test]
    fn paths_with_line_breaks_cannot_be_stored() {
        let mut bookmarks = Bookmarks::default();
        for p in ["/a\nb", "/a\rb", "/a\n"] {
            assert_eq!(storable(Path::new(p)), Err(Unstorable::LineBreak));
            assert_eq!(
                bookmarks.toggle(Path::new(p)),
                Err(Unstorable::LineBreak),
                "{p:?}"
            );
        }
        assert_eq!(bookmarks.len(), 0);
        assert_eq!(storable(Path::new("/a b/ü")), Ok("/a b/ü"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_cannot_be_stored() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(OsStr::from_bytes(b"/caf\xe9"));
        assert_eq!(storable(path), Err(Unstorable::NotUtf8));
        let mut bookmarks = Bookmarks::default();
        assert_eq!(bookmarks.toggle(path), Err(Unstorable::NotUtf8));
        assert_eq!(bookmarks.len(), 0);
        assert_eq!(Unstorable::NotUtf8.reason(), "path is not valid UTF-8");
    }

    #[test]
    fn parse_reads_one_path_per_line() {
        let (bookmarks, skipped) = parse(b"/a\n/b c\n/\xc3\xbc\n");
        assert_eq!(paths(&bookmarks), ["/a", "/b c", "/ü"]);
        assert_eq!(skipped, 0);
        // Without a final newline, and with Windows line endings.
        assert_eq!(paths(&parse(b"/a\r\n/b").0), ["/a", "/b"]);
        assert_eq!(parse(b"").0.len(), 0);
    }

    #[test]
    fn parse_ignores_empty_and_comment_lines_without_counting_them() {
        let (bookmarks, skipped) = parse(b"# my places\n\n/a\n#/b\n  # indented\n");
        assert_eq!(paths(&bookmarks), ["/a"], "#/b is a comment");
        // A comment starts in the first column; the indented line is a
        // relative path and thus unreadable.
        assert_eq!(skipped, 1);
    }

    #[test]
    fn parse_skips_and_counts_unreadable_lines() {
        let (bookmarks, skipped) = parse(b"/a\nrelative/path\n/b\xff\n/c\n");
        assert_eq!(paths(&bookmarks), ["/a", "/c"]);
        assert_eq!(skipped, 2);
    }

    #[test]
    fn parse_keeps_the_first_of_duplicate_lines() {
        let (bookmarks, skipped) = parse(b"/a\n/b\n/a/\n");
        assert_eq!(paths(&bookmarks), ["/a", "/b"]);
        assert_eq!(skipped, 0);
        assert_eq!(serialize(&bookmarks), b"/a\n/b\n");
    }

    #[test]
    fn serialize_keeps_other_lines_in_place() {
        let input: &[u8] = b"# comment\n/a\n\nbroken\xff\n/b\r\n";
        let (mut bookmarks, _) = parse(input);
        assert_eq!(serialize(&bookmarks), b"# comment\n/a\n\nbroken\xff\n/b\n");
        bookmarks.remove(Path::new("/a"));
        bookmarks.toggle(Path::new("/c")).unwrap();
        assert_eq!(serialize(&bookmarks), b"# comment\n\nbroken\xff\n/b\n/c\n");
    }

    #[test]
    fn renaming_a_directory_moves_its_bookmarks_and_those_below() {
        let mut bookmarks = with(&["/a/foo", "/x", "/a/foo/sub/deep", "/a/foobar", "/a"]);
        let changed = bookmarks.rename_prefix(Path::new("/a/foo"), Path::new("/a/bar"));
        assert_eq!(changed, 2);
        assert_eq!(
            paths(&bookmarks),
            ["/a/bar", "/x", "/a/bar/sub/deep", "/a/foobar", "/a"],
            "order kept, /a/foobar and /a untouched"
        );
    }

    #[test]
    fn renaming_drops_bookmarks_that_become_duplicates() {
        let mut bookmarks = with(&["/a/new", "/a/old", "/a/old/s", "/a/new/s"]);
        bookmarks.rename_prefix(Path::new("/a/old"), Path::new("/a/new"));
        assert_eq!(paths(&bookmarks), ["/a/new", "/a/new/s"]);
    }

    #[test]
    fn renaming_keeps_other_lines_byte_for_byte() {
        let input: &[u8] = b"# mine\n/a/old\n\nbroken\xff\n/a/old/s\r\n/b\n";
        let (mut bookmarks, _) = parse(input);
        assert_eq!(
            bookmarks.rename_prefix(Path::new("/a/old"), Path::new("/a/new")),
            2
        );
        assert_eq!(
            serialize(&bookmarks),
            b"# mine\n/a/new\n\nbroken\xff\n/a/new/s\n/b\n"
        );
        // Nothing below: no change at all.
        let before = serialize(&bookmarks);
        assert_eq!(
            bookmarks.rename_prefix(Path::new("/zzz"), Path::new("/y")),
            0
        );
        assert_eq!(serialize(&bookmarks), before);
    }

    #[test]
    fn renaming_to_an_unstorable_path_keeps_the_bookmark() {
        let mut bookmarks = with(&["/a/old"]);
        assert_eq!(
            bookmarks.rename_prefix(Path::new("/a/old"), Path::new("/a/n\new")),
            0
        );
        assert_eq!(paths(&bookmarks), ["/a/old"]);
    }

    #[test]
    fn file_location_with_fallback() {
        let name = env!("CARGO_PKG_NAME");
        assert_eq!(
            file_in(Some("/cfg".into()), Some("/home/u".into())),
            Some(PathBuf::from(format!("/cfg/{name}/bookmarks")))
        );
        assert_eq!(
            file_in(None, Some("/home/u".into())),
            Some(PathBuf::from(format!("/home/u/.config/{name}/bookmarks")))
        );
        assert_eq!(file_in(None, None), None);
    }

    // --- file I/O, always in a temporary directory ---

    #[test]
    fn save_and_load_roundtrip_creating_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config/tool/bookmarks");
        let bookmarks = with(&["/x/y", "/a", "/ü ß"]);
        save(&file, &bookmarks).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"/x/y\n/a\n/\xc3\xbc \xc3\x9f\n");
        let (loaded, skipped) = load(&file).unwrap();
        assert_eq!(loaded, bookmarks);
        assert_eq!(skipped, 0);
        // Only the file itself is left, no temporary files.
        let names: Vec<_> = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["bookmarks"]);
    }

    #[test]
    fn missing_file_is_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let (bookmarks, skipped) = load(&dir.path().join("nope/bookmarks")).unwrap();
        assert_eq!(bookmarks.len(), 0);
        assert_eq!(skipped, 0);
    }

    #[test]
    fn unreadable_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file should be.
        let file = dir.path().join("bookmarks");
        fs::create_dir(&file).unwrap();
        assert!(load(&file).is_err());
    }

    #[test]
    fn broken_lines_survive_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bookmarks");
        fs::write(&file, b"# mine\n/a\nbad\xfe\xff\n").unwrap();
        let (mut bookmarks, skipped) = load(&file).unwrap();
        assert_eq!(skipped, 1);
        bookmarks.toggle(Path::new("/b")).unwrap();
        save(&file, &bookmarks).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"# mine\n/a\nbad\xfe\xff\n/b\n");
    }

    #[cfg(unix)]
    #[test]
    fn saving_into_a_read_only_directory_fails() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let bookmarks = with(&["/a"]);
        let direct = save(&locked.join("bookmarks"), &bookmarks);
        let nested = save(&locked.join("sub/bookmarks"), &bookmarks);
        let left: Vec<_> = fs::read_dir(&locked).unwrap().collect();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(direct.is_err());
        assert!(nested.is_err());
        assert!(left.is_empty(), "nothing written: {left:?}");
    }
}
