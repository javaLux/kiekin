//! File I/O of the editor: loading with checks (directory, size, binary),
//! line-ending handling and atomic saving. Contains no UI code.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow};

use crate::content;

const MIB: u64 = 1024 * 1024;

/// Default limit for files opened in the editor, in MB (MiB); the
/// configuration can change it (`max_edit_mb`) within `MAX_EDIT_MB_CAP`.
pub const DEFAULT_MAX_EDIT_MB: u64 = 5;

/// Hard upper bound for the configured limit. The editor's cost grows with
/// the whole text on every keystroke, not only when opening: the text area
/// rebuilds its screen map of all lines after each edit, `is_modified`
/// compares the whole buffer on every frame, and `saved_lines` keeps a
/// second copy. Beyond about this size typing stops feeling instant.
pub const MAX_EDIT_MB_CAP: u64 = 20;

/// The default limit in bytes (for tests that build files around it).
#[cfg(test)]
pub const MAX_EDIT_SIZE: u64 = DEFAULT_MAX_EDIT_MB * MIB;

// Checked when compiling: the default must be a value the config accepts.
const _: () = assert!(DEFAULT_MAX_EDIT_MB >= 1 && DEFAULT_MAX_EDIT_MB <= MAX_EDIT_MB_CAP);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }
}

/// Text of a file split into lines, plus what is needed to write it back in
/// its original form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub lines: Vec<String>,
    pub line_ending: LineEnding,
    /// The file ended with a line break.
    pub trailing_newline: bool,
}

/// Why a file cannot be opened in the editor.
#[derive(Debug)]
pub enum LoadError {
    Directory,
    /// FIFO, socket, device, … (reading could block or never end).
    NotRegularFile,
    /// Larger than the limit (in MB) it was loaded with.
    TooLarge {
        max_mb: u64,
    },
    Binary,
    Io(anyhow::Error),
}

impl LoadError {
    /// Short reason for the status line, e.g. "binary file".
    pub fn reason(&self) -> String {
        match self {
            Self::Directory => "directory".to_string(),
            Self::NotRegularFile => "not a regular file".to_string(),
            Self::TooLarge { max_mb } => format!("larger than {max_mb} MB"),
            Self::Binary => "binary file".to_string(),
            Self::Io(err) => format!("{err:#}"),
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason())
    }
}

/// `load_limited` with the default limit.
#[cfg(test)]
pub fn load(path: &Path) -> std::result::Result<Document, LoadError> {
    load_limited(path, DEFAULT_MAX_EDIT_MB)
}

/// Reads `path` completely for editing, if it is at most `max_mb` MB (MiB).
/// Symlinks are followed.
pub fn load_limited(path: &Path, max_mb: u64) -> std::result::Result<Document, LoadError> {
    let max_bytes = max_mb.saturating_mul(MIB);
    let too_large = LoadError::TooLarge { max_mb };
    let meta = fs::metadata(path)
        .with_context(|| format!("cannot read metadata of {}", path.display()))
        .map_err(LoadError::Io)?;
    if meta.is_dir() {
        return Err(LoadError::Directory);
    }
    if !meta.is_file() {
        return Err(LoadError::NotRegularFile);
    }
    if meta.len() > max_bytes {
        return Err(too_large);
    }
    let file = File::open(path)
        .with_context(|| format!("cannot open {}", path.display()))
        .map_err(LoadError::Io)?;
    let mut bytes = Vec::new();
    // Read one byte more than allowed: the file may have grown since `metadata`.
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))
        .map_err(LoadError::Io)?;
    if bytes.len() as u64 > max_bytes {
        return Err(too_large);
    }
    // The whole file was read, so an incomplete sequence at the end is broken.
    if content::is_binary(&bytes, false) {
        return Err(LoadError::Binary);
    }
    let text = String::from_utf8(bytes).map_err(|_| LoadError::Binary)?;
    Ok(parse(&text))
}

/// Splits `text` into lines. The line ending is taken from the first line
/// break; files with mixed endings are written back with that one.
pub fn parse(text: &str) -> Document {
    let line_ending = match text.find('\n') {
        Some(i) if i > 0 && text.as_bytes()[i - 1] == b'\r' => LineEnding::CrLf,
        _ => LineEnding::Lf,
    };
    let trailing_newline = text.ends_with(line_ending.as_str());
    let body = if trailing_newline {
        &text[..text.len() - line_ending.as_str().len()]
    } else {
        text
    };
    let lines = if text.is_empty() {
        Vec::new()
    } else {
        body.split(line_ending.as_str()).map(String::from).collect()
    };
    Document {
        lines,
        line_ending,
        trailing_newline,
    }
}

/// Joins `lines` back into file content; inverse of [`parse`].
pub fn encode(lines: &[String], line_ending: LineEnding, trailing_newline: bool) -> String {
    let mut text = lines.join(line_ending.as_str());
    if trailing_newline {
        text.push_str(line_ending.as_str());
    }
    text
}

/// Writes `contents` to `path` without ever leaving a half-written file:
/// the data goes into a temporary file in the same directory, which then
/// replaces the original via `rename`. The permissions of an existing file are
/// kept. If `path` is a symlink, its target is replaced and the link stays.
pub fn save_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(_) => path.to_path_buf(),
    };
    let dir = target
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent directory", target.display()))?;
    let permissions = fs::metadata(&target).ok().map(|meta| meta.permissions());

    let (tmp_path, mut file) = create_temp(dir, &target)?;
    let result = (|| -> Result<()> {
        file.write_all(contents)
            .with_context(|| format!("cannot write {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("cannot write {}", tmp_path.display()))?;
        drop(file);
        if let Some(permissions) = permissions {
            fs::set_permissions(&tmp_path, permissions)
                .with_context(|| format!("cannot set permissions of {}", tmp_path.display()))?;
        }
        fs::rename(&tmp_path, &target)
            .with_context(|| format!("cannot replace {}", target.display()))
    })();
    if result.is_err() {
        // Best effort: the original file is untouched either way.
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

/// Creates a new, unique temporary file next to `target`.
fn create_temp(dir: &Path, target: &Path) -> Result<(PathBuf, File)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("cannot create temporary file in {}", dir.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(text: &str) -> String {
        let doc = parse(text);
        encode(&doc.lines, doc.line_ending, doc.trailing_newline)
    }

    #[test]
    fn lf_is_detected_and_kept() {
        let doc = parse("a\nb\n");
        assert_eq!(doc.lines, ["a", "b"]);
        assert_eq!(doc.line_ending, LineEnding::Lf);
        assert!(doc.trailing_newline);
        assert_eq!(roundtrip("a\nb\n"), "a\nb\n");
        assert_eq!(roundtrip("a\nb"), "a\nb");
    }

    #[test]
    fn crlf_is_detected_and_kept() {
        let doc = parse("a\r\nb\r\n");
        assert_eq!(doc.lines, ["a", "b"]);
        assert_eq!(doc.line_ending, LineEnding::CrLf);
        assert!(doc.trailing_newline);
        assert_eq!(roundtrip("a\r\nb\r\n"), "a\r\nb\r\n");
        assert_eq!(roundtrip("a\r\n\r\nb"), "a\r\n\r\nb");
    }

    #[test]
    fn edited_lines_use_the_original_ending() {
        let doc = parse("one\r\ntwo\r\n");
        let mut lines = doc.lines.clone();
        lines.insert(1, "new".into());
        assert_eq!(
            encode(&lines, doc.line_ending, doc.trailing_newline),
            "one\r\nnew\r\ntwo\r\n"
        );
    }

    #[test]
    fn edge_cases_roundtrip() {
        for text in ["", "\n", "\r\n", "x", "\n\n", "a\rb\n", "a\r\n\r\n"] {
            assert_eq!(roundtrip(text), text, "{text:?}");
        }
        assert!(parse("").lines.is_empty());
    }

    #[test]
    fn load_reads_text_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "x\r\ny\r\n").unwrap();
        let doc = load(&path).unwrap();
        assert_eq!(doc.lines, ["x", "y"]);
        assert_eq!(doc.line_ending, LineEnding::CrLf);
    }

    #[test]
    fn load_rejects_binary_directories_and_large_files() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::write(&bin, [b'a', 0, b'b']).unwrap();
        assert!(matches!(load(&bin), Err(LoadError::Binary)));

        let latin1 = dir.path().join("latin1.txt");
        fs::write(&latin1, [b'G', 0xf6, b'r']).unwrap();
        assert!(matches!(load(&latin1), Err(LoadError::Binary)));

        assert!(matches!(load(dir.path()), Err(LoadError::Directory)));

        let big = dir.path().join("big.txt");
        fs::write(&big, vec![b'x'; MAX_EDIT_SIZE as usize + 1]).unwrap();
        assert!(matches!(load(&big), Err(LoadError::TooLarge { .. })));

        let limit = dir.path().join("limit.txt");
        fs::write(&limit, vec![b'x'; MAX_EDIT_SIZE as usize]).unwrap();
        assert!(load(&limit).is_ok());

        assert!(matches!(
            load(&dir.path().join("missing")),
            Err(LoadError::Io(_))
        ));
    }

    #[test]
    fn load_limited_uses_the_given_limit() {
        let dir = tempfile::tempdir().unwrap();
        let exact = dir.path().join("exact.txt");
        fs::write(&exact, vec![b'x'; MIB as usize]).unwrap();
        assert!(load_limited(&exact, 1).is_ok());

        let over = dir.path().join("over.txt");
        fs::write(&over, vec![b'x'; MIB as usize + 1]).unwrap();
        let err = load_limited(&over, 1).unwrap_err();
        assert!(matches!(err, LoadError::TooLarge { max_mb: 1 }), "{err:?}");
        assert_eq!(err.reason(), "larger than 1 MB");
        // The default limit names its own value.
        assert!(load_limited(&over, DEFAULT_MAX_EDIT_MB).is_ok());
        assert_eq!(
            LoadError::TooLarge {
                max_mb: DEFAULT_MAX_EDIT_MB
            }
            .reason(),
            "larger than 5 MB"
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_symlink_to_directory() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("sub"), &link).unwrap();
        assert!(matches!(load(&link), Err(LoadError::Directory)));
    }

    fn dir_entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn save_replaces_content_without_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "old content").unwrap();
        save_atomic(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(dir_entries(dir.path()), ["a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn save_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("script.sh");
        fs::write(&path, "echo").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        save_atomic(&path, b"echo hi").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
    }

    #[cfg(unix)]
    #[test]
    fn save_through_symlink_keeps_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        fs::write(&target, "a").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        save_atomic(&link, b"b").unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&target).unwrap(), b"b");
    }

    #[cfg(unix)]
    #[test]
    fn failed_save_keeps_original() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("ro");
        fs::create_dir(&sub).unwrap();
        let path = sub.join("a.txt");
        fs::write(&path, "original").unwrap();
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o555)).unwrap();

        let result = save_atomic(&path, b"changed");
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(dir_entries(&sub), ["a.txt"]);
    }
}
