//! The clipboard of the file list: entries marked for copying ('c') or
//! moving ('x'), pasted into the current directory with 'p'. Holds paths
//! only; no file system access and no drawing code.
//!
//! Decisions:
//! - 'c'/'x' collect: each press adds the selected entry, a second press on
//!   a marked entry takes it out again. Entries may come from different
//!   directories.
//! - One operation for all entries: switching from copy to cut (or back)
//!   starts a new clipboard with the selected entry.
//! - The clipboard lives for the session: across directory changes, the
//!   place views and the editor; Esc in the file list clears it.

use std::path::{Path, PathBuf};

use crate::paths;

/// What paste does with the entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Copy,
    Cut,
}

impl Op {
    /// "Copy" or "Cut", for the status bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::Cut => "Cut",
        }
    }
}

/// What `Clipboard::toggle` did with the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggled {
    Added,
    Removed,
}

/// The marked entries; never empty while it exists (`App::clipboard` is
/// `None` then).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clipboard {
    op: Op,
    /// In the order they were marked; each path once.
    paths: Vec<PathBuf>,
}

impl Clipboard {
    /// A clipboard holding `path` for `op`.
    pub fn new(op: Op, path: PathBuf) -> Self {
        Self {
            op,
            paths: vec![path],
        }
    }

    pub fn op(&self) -> Op {
        self.op
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.paths.iter().any(|p| p == path)
    }

    /// Adds `path` for `op`, or takes it out if it is already marked for
    /// `op`. Another operation starts over with just `path`.
    pub fn toggle(&mut self, op: Op, path: &Path) -> Toggled {
        if op != self.op {
            *self = Self::new(op, path.to_path_buf());
            return Toggled::Added;
        }
        if self.remove(path) {
            Toggled::Removed
        } else {
            self.paths.push(path.to_path_buf());
            Toggled::Added
        }
    }

    /// Takes `path` out; returns whether it was there.
    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.paths.len();
        self.paths.retain(|p| p != path);
        self.paths.len() != before
    }

    /// Takes out `path` and everything below it (after a delete).
    pub fn remove_below(&mut self, path: &Path) {
        self.paths.retain(|p| !p.starts_with(path));
    }

    /// Moves the paths at or below `from` to `to` (after a rename or move of
    /// a directory). Compared by components (`paths::replace_prefix`).
    pub fn replace_prefix(&mut self, from: &Path, to: &Path) {
        let mut moved: Vec<PathBuf> = Vec::with_capacity(self.paths.len());
        for path in self.paths.drain(..) {
            let path = paths::replace_prefix(&path, from, to).unwrap_or(path);
            if !moved.contains(&path) {
                moved.push(path);
            }
        }
        self.paths = moved;
    }

    /// The status bar label in parts, so only the name is shortened when
    /// space is short: ("Cut: '", "notes.txt", "'") for one entry,
    /// ("Copy: 3 entries", "", "") for more.
    pub fn label(&self) -> (String, String, String) {
        let op = self.op.label();
        match self.paths.as_slice() {
            [path] => (
                format!("{op}: '"),
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string()),
                "'".to_string(),
            ),
            paths => (
                format!("{op}: {} entries", paths.len()),
                String::new(),
                String::new(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    #[test]
    fn toggling_adds_and_removes() {
        let mut clip = Clipboard::new(Op::Copy, p("/a/x"));
        assert_eq!(clip.toggle(Op::Copy, &p("/b/y")), Toggled::Added);
        assert_eq!(clip.paths(), [p("/a/x"), p("/b/y")]);
        assert_eq!(clip.toggle(Op::Copy, &p("/a/x")), Toggled::Removed);
        assert_eq!(clip.paths(), [p("/b/y")]);
        assert!(clip.contains(&p("/b/y")));
        assert!(!clip.contains(&p("/a/x")));
        assert_eq!(clip.toggle(Op::Copy, &p("/b/y")), Toggled::Removed);
        assert!(clip.is_empty());
    }

    #[test]
    fn another_operation_starts_over() {
        let mut clip = Clipboard::new(Op::Copy, p("/a/x"));
        clip.toggle(Op::Copy, &p("/a/y"));
        // Also for a path that is already marked: it is cut now.
        assert_eq!(clip.toggle(Op::Cut, &p("/a/x")), Toggled::Added);
        assert_eq!(clip.op(), Op::Cut);
        assert_eq!(clip.paths(), [p("/a/x")]);
    }

    #[test]
    fn remove_below_takes_out_a_deleted_tree() {
        let mut clip = Clipboard::new(Op::Cut, p("/a/d"));
        for path in ["/a/d/x", "/a/dx", "/b"] {
            clip.toggle(Op::Cut, &p(path));
        }
        clip.remove_below(&p("/a/d"));
        assert_eq!(clip.paths(), [p("/a/dx"), p("/b")]);
        assert!(clip.remove(&p("/b")));
        assert!(!clip.remove(&p("/b")));
    }

    #[test]
    fn replace_prefix_follows_a_renamed_directory() {
        let mut clip = Clipboard::new(Op::Copy, p("/a/d"));
        for path in ["/a/d/x", "/a/dx", "/a/e"] {
            clip.toggle(Op::Copy, &p(path));
        }
        clip.replace_prefix(&p("/a/d"), &p("/a/e"));
        // "/a/d" becomes "/a/e", which is there already: kept once.
        assert_eq!(clip.paths(), [p("/a/e"), p("/a/e/x"), p("/a/dx")]);
    }

    #[test]
    fn label_names_one_entry_and_counts_more() {
        let mut clip = Clipboard::new(Op::Cut, p("/a/notes.txt"));
        assert_eq!(
            clip.label(),
            ("Cut: '".into(), "notes.txt".into(), "'".into())
        );
        clip = Clipboard::new(Op::Copy, p("/a/x"));
        clip.toggle(Op::Copy, &p("/a/y"));
        clip.toggle(Op::Copy, &p("/a/z"));
        assert_eq!(
            clip.label(),
            ("Copy: 3 entries".into(), String::new(), String::new())
        );
    }
}
