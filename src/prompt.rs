//! State of the file management input in the viewer: the name field below
//! the file list (new file 'n', new directory 'N', rename 'r') and the
//! "Delete …? (y/N)" question in the status bar ('d'). The field works like
//! the filter field (`filter.rs`, same widget and style). Contains no
//! drawing code and no file system access.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui_textarea::{CursorMove, TextArea};

use crate::fileops::{Count, Kind};
use crate::filter::new_field;
use crate::keymap;

/// Note on the name field when the old name cannot be shown.
pub const NOT_UTF8_NOTE: &str = "old name not UTF-8";
/// Note on the field for new files and directories, which takes several
/// names (`filename::NAME_SEPARATOR`).
pub const SEPARATOR_NOTE: &str = "';' separates names";

/// An open input of the file management; `None` in `App` otherwise.
#[derive(Debug)]
pub enum Prompt {
    /// Boxed: the text widget is large compared to the question.
    Name(Box<NameInput>),
    ConfirmDelete(DeleteQuestion),
    /// "Paste in progress. Cancel and quit? (y/N)" ('q' while a paste runs).
    ConfirmQuit,
}

/// What the name is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    NewFile,
    NewDir,
    /// The entry to rename, by its exact path (names that are not UTF-8
    /// work too).
    Rename {
        from: PathBuf,
    },
}

/// The name field below the file list.
#[derive(Debug)]
pub struct NameInput {
    field: TextArea<'static>,
    purpose: Purpose,
    /// Shown on the bottom border, e.g. `NOT_UTF8_NOTE`.
    note: Option<&'static str>,
}

impl NameInput {
    /// An empty field for a new file or directory, with the note that it
    /// takes several names.
    pub fn new(purpose: Purpose) -> Self {
        let note = match purpose {
            Purpose::NewFile | Purpose::NewDir => Some(SEPARATOR_NOTE),
            Purpose::Rename { .. } => None,
        };
        Self {
            field: new_field(),
            purpose,
            note,
        }
    }

    /// A field for renaming `from`, holding its name with the cursor at the
    /// end. A name that is not UTF-8 is not shown (any lossy text would be
    /// wrong as a new name): the field starts empty with a note.
    pub fn rename(from: &Path) -> Self {
        let mut input = Self::new(Purpose::Rename {
            from: from.to_path_buf(),
        });
        match from.file_name().map(|name| name.to_str()) {
            Some(Some(name)) => {
                input.field.insert_str(name);
                input.field.move_cursor(CursorMove::End);
            }
            _ => input.note = Some(NOT_UTF8_NOTE),
        }
        input
    }

    pub fn purpose(&self) -> &Purpose {
        &self.purpose
    }

    pub fn note(&self) -> Option<&'static str> {
        self.note
    }

    /// Title of the box, e.g. "Rename".
    pub fn title(&self) -> &'static str {
        match self.purpose {
            Purpose::NewFile => "New file",
            Purpose::NewDir => "New directory",
            Purpose::Rename { .. } => "Rename",
        }
    }

    /// The input field, for drawing.
    pub fn field(&self) -> &TextArea<'static> {
        &self.field
    }

    pub fn query(&self) -> &str {
        self.field.lines().first().map_or("", String::as_str)
    }

    /// Passes an unbound key to the field. Line breaks and Tab are dropped:
    /// the field has one line, and a tab typed by accident would end up in
    /// the name.
    pub fn input(&mut self, key: KeyEvent) {
        if keymap::inserts_newline(&key) || key.code == KeyCode::Tab {
            return;
        }
        self.field.input(key);
    }

    /// Empties the field.
    pub fn clear(&mut self) {
        self.field = new_field();
    }

    /// Replaces the text, the cursor at its end (e.g. the names that could
    /// not be created).
    pub fn set_query(&mut self, text: &str) {
        self.field = new_field();
        self.field.insert_str(text);
        self.field.move_cursor(CursorMove::End);
    }
}

/// The open "Delete …? (y/N)" question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteQuestion {
    pub path: PathBuf,
    /// The name as listed (lossy for names that are not UTF-8).
    pub name: String,
    pub kind: Kind,
    /// What is below a directory that is not empty; `None` for a file, a
    /// link or an empty directory. Only then 'y' deletes with contents.
    pub contents: Option<Count>,
}

impl DeleteQuestion {
    /// The question in parts, so the status bar can shorten only the name:
    /// ("Delete directory '", name, "'? (y/N)"). With contents the count
    /// replaces the kind, so the name keeps some room next to the hints at
    /// 80 columns: ("Delete '", name, "' with 42 entries? (y/N)").
    pub fn parts(&self) -> (String, &str, String) {
        match self.contents {
            None => (
                format!("Delete {} '", self.kind.label()),
                &self.name,
                "'? (y/N)".to_string(),
            ),
            Some(count) => {
                let plus = if count.more { "+" } else { "" };
                let noun = if count.entries == 1 && !count.more {
                    "entry"
                } else {
                    "entries"
                };
                (
                    "Delete '".to_string(),
                    &self.name,
                    format!("' with {}{plus} {noun}? (y/N)", count.entries),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    #[test]
    fn new_fields_start_empty() {
        for (purpose, title) in [
            (Purpose::NewFile, "New file"),
            (Purpose::NewDir, "New directory"),
        ] {
            let input = NameInput::new(purpose);
            assert_eq!(input.query(), "");
            assert_eq!(input.title(), title);
            assert_eq!(input.note(), Some(SEPARATOR_NOTE));
        }
    }

    #[test]
    fn set_query_replaces_the_text_with_the_cursor_at_its_end() {
        let mut input = NameInput::new(Purpose::NewFile);
        input.input(key(KeyCode::Char('a')));
        input.set_query("bä; c");
        assert_eq!(input.query(), "bä; c");
        assert_eq!(input.field().cursor(), (0, 5));
    }

    #[test]
    fn rename_starts_with_the_name_and_the_cursor_at_its_end() {
        let mut input = NameInput::rename(Path::new("/d/äb c.txt"));
        assert_eq!(input.query(), "äb c.txt");
        assert_eq!(input.title(), "Rename");
        assert_eq!(input.note(), None, "rename takes one name");
        assert_eq!(input.field().cursor(), (0, 8));
        input.input(key(KeyCode::Char('x')));
        assert_eq!(input.query(), "äb c.txtx");
        assert_eq!(
            input.purpose(),
            &Purpose::Rename {
                from: PathBuf::from("/d/äb c.txt")
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn rename_of_a_name_that_is_not_utf8_starts_empty_with_a_note() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let from = Path::new(OsStr::from_bytes(b"/d/caf\xe9"));
        let input = NameInput::rename(from);
        assert_eq!(input.query(), "");
        assert_eq!(input.note(), Some(NOT_UTF8_NOTE));
        assert_eq!(
            input.purpose(),
            &Purpose::Rename {
                from: from.to_path_buf()
            }
        );
    }

    #[test]
    fn line_breaks_and_tabs_are_dropped() {
        let mut input = NameInput::new(Purpose::NewFile);
        input.input(key(KeyCode::Char('a')));
        input.input(key(KeyCode::Enter));
        input.input(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL));
        input.input(key(KeyCode::Tab));
        input.input(key(KeyCode::Char('b')));
        assert_eq!(input.field().lines().len(), 1);
        assert_eq!(input.query(), "ab");
        input.clear();
        assert_eq!(input.query(), "");
    }

    #[test]
    fn delete_question_parts() {
        let mut question = DeleteQuestion {
            path: PathBuf::from("/d/x"),
            name: "x".into(),
            kind: Kind::Dir,
            contents: None,
        };
        assert_eq!(
            question.parts(),
            ("Delete directory '".into(), "x", "'? (y/N)".into())
        );
        for (entries, more, suffix) in [
            (1, false, "' with 1 entry? (y/N)"),
            (42, false, "' with 42 entries? (y/N)"),
            (1, true, "' with 1+ entries? (y/N)"),
            (10_000, true, "' with 10000+ entries? (y/N)"),
        ] {
            question.contents = Some(Count { entries, more });
            assert_eq!(question.parts(), ("Delete '".into(), "x", suffix.into()));
        }
    }
}
