//! Recently visited directories of the session, newest first. Pure logic
//! without I/O: the caller passes normalized (canonical) paths. The history
//! lasts for the session only (never saved; the persistent places are the
//! bookmarks, `bookmarks.rs`); `iter` is the read access for the history
//! view ('H').

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use crate::paths;

/// Default maximum number of places; the oldest one is dropped beyond it.
/// The configuration can change it (`config::HISTORY_SIZE`).
pub const LIMIT: usize = 50;

/// Visited places, each at most once, in visiting order. A `VecDeque`:
/// inserting at the front and dropping at the back are O(1); finding a
/// revisited place is a linear search over at most `limit` entries.
#[derive(Debug)]
pub struct History {
    /// Front = most recent.
    entries: VecDeque<PathBuf>,
    /// Maximum number of entries, at least 1.
    limit: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::with_limit(LIMIT)
    }
}

impl History {
    /// An empty history keeping at most `limit` places (at least one).
    pub fn with_limit(limit: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            limit: limit.max(1),
        }
    }

    /// Puts `path` in front. A place already in the list moves to the front
    /// (the newest spelling replaces the old one) instead of being added
    /// twice, so revisiting never drops anything; a new place beyond the
    /// limit drops the oldest.
    ///
    /// `path` must be normalized by the caller (the app passes its
    /// canonicalized `cwd`). Comparison is `Path`'s, by components: "/a/b",
    /// "/a/b/" and "/a/./b" are equal, but ".." is not folded here, because
    /// only the file system knows where "/link/.." leads.
    pub fn record(&mut self, path: &Path) {
        if let Some(index) = self.entries.iter().position(|p| p == path) {
            self.entries.remove(index);
        }
        self.entries.push_front(path.to_path_buf());
        self.entries.truncate(self.limit);
    }

    /// Removes `path` (e.g. a place that can no longer be opened). Returns
    /// whether it was listed; the order of the others stays.
    pub fn remove(&mut self, path: &Path) -> bool {
        match self.entries.iter().position(|p| p == path) {
            Some(index) => {
                self.entries.remove(index);
                true
            }
            None => false,
        }
    }

    /// Moves the places of the renamed directory `from` and below it to
    /// `to` (by components, see `paths::replace_prefix`). Not a visit: the
    /// order stays. A place that is listed already after the change is kept
    /// once, at the more recent position.
    pub fn rename_prefix(&mut self, from: &Path, to: &Path) {
        let mut entries = VecDeque::with_capacity(self.entries.len());
        for path in self.entries.drain(..) {
            let path = paths::replace_prefix(&path, from, to).unwrap_or(path);
            if !entries.contains(&path) {
                entries.push_back(path);
            }
        }
        self.entries = entries;
    }

    /// The places, most recent first.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Path> + DoubleEndedIterator {
        self.entries.iter().map(PathBuf::as_path)
    }
}

/// `path` for display: "~" for `home` itself, "~/rest" below it, otherwise
/// unchanged. Compared by components, so "/home/userX" never becomes "~X".
pub fn display_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(history: &History) -> Vec<&str> {
        history.iter().map(|p| p.to_str().unwrap()).collect()
    }

    fn place(i: usize) -> PathBuf {
        PathBuf::from(format!("/dir{i}"))
    }

    #[test]
    fn starts_empty() {
        let history = History::default();
        assert_eq!(history.iter().len(), 0);
    }

    #[test]
    fn renaming_moves_places_and_merges_duplicates() {
        let mut history = History::default();
        for p in ["/a/foobar", "/a/new", "/a/old/s", "/a/old", "/x"] {
            history.record(Path::new(p));
        }
        // Newest first: /x, /a/old, /a/old/s, /a/new, /a/foobar.
        history.rename_prefix(Path::new("/a/old"), Path::new("/a/new"));
        assert_eq!(paths(&history), ["/x", "/a/new", "/a/new/s", "/a/foobar"]);
        history.rename_prefix(Path::new("/a/foo"), Path::new("/a/bar"));
        assert_eq!(
            paths(&history),
            ["/x", "/a/new", "/a/new/s", "/a/foobar"],
            "no text prefix"
        );
    }

    #[test]
    fn new_place_goes_in_front() {
        let mut history = History::default();
        history.record(Path::new("/a"));
        history.record(Path::new("/b"));
        assert_eq!(paths(&history), ["/b", "/a"]);
    }

    #[test]
    fn revisited_place_moves_to_the_front_without_a_duplicate() {
        let mut history = History::default();
        for p in ["/a", "/b", "/c"] {
            history.record(Path::new(p));
        }
        history.record(Path::new("/a"));
        assert_eq!(paths(&history), ["/a", "/c", "/b"]);
        // Already in front: nothing changes.
        history.record(Path::new("/a"));
        assert_eq!(paths(&history), ["/a", "/c", "/b"]);
    }

    #[test]
    fn the_oldest_place_is_dropped_beyond_the_limit() {
        let mut history = History::default();
        for i in 0..=LIMIT {
            history.record(&place(i));
        }
        assert_eq!(history.iter().len(), LIMIT);
        assert_eq!(history.iter().next(), Some(place(LIMIT).as_path()));
        assert_eq!(history.iter().last(), Some(place(1).as_path()));
        assert!(history.iter().all(|p| p != place(0)));
    }

    #[test]
    fn revisiting_with_a_full_list_drops_nothing() {
        let mut history = History::default();
        for i in 0..LIMIT {
            history.record(&place(i));
        }
        // The oldest place is visited again.
        history.record(&place(0));
        assert_eq!(history.iter().len(), LIMIT);
        assert_eq!(history.iter().next(), Some(place(0).as_path()));
        assert_eq!(history.iter().last(), Some(place(1).as_path()));
        for i in 0..LIMIT {
            assert!(history.iter().any(|p| p == place(i)), "{i}");
        }
    }

    #[test]
    fn a_configured_limit_drops_beyond_it() {
        let mut history = History::with_limit(3);
        for i in 0..4 {
            history.record(&place(i));
        }
        assert_eq!(paths(&history), ["/dir3", "/dir2", "/dir1"]);
        // Never below one place.
        let mut history = History::with_limit(0);
        history.record(&place(0));
        history.record(&place(1));
        assert_eq!(paths(&history), ["/dir1"]);
    }

    #[test]
    fn spellings_of_one_place_give_one_entry() {
        let mut history = History::default();
        history.record(Path::new("/a/b"));
        history.record(Path::new("/x"));
        history.record(Path::new("/a/b/"));
        history.record(Path::new("/a/./b"));
        assert_eq!(history.iter().len(), 2);
        assert_eq!(history.iter().next(), Some(Path::new("/a/b")));
    }

    #[test]
    fn remove_keeps_the_order_of_the_others() {
        let mut history = History::default();
        for p in ["/a", "/b", "/c"] {
            history.record(Path::new(p));
        }
        assert!(history.remove(Path::new("/b/")));
        assert_eq!(paths(&history), ["/c", "/a"]);
        assert!(!history.remove(Path::new("/b")), "already gone");
        assert!(history.remove(Path::new("/c")));
        assert!(history.remove(Path::new("/a")));
        assert_eq!(history.iter().len(), 0);
    }

    #[test]
    fn paths_below_home_start_with_a_tilde() {
        let home = Some(Path::new("/home/user"));
        let shown = |p: &str| display_path(Path::new(p), home);
        assert_eq!(shown("/home/user"), "~");
        assert_eq!(shown("/home/user/dev/x"), "~/dev/x");
        assert_eq!(shown("/home/userX/dev"), "/home/userX/dev");
        assert_eq!(shown("/etc"), "/etc");
        assert_eq!(shown("/"), "/");
        assert_eq!(
            display_path(Path::new("/home/user/a"), None),
            "/home/user/a"
        );
    }
}
