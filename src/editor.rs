//! State and key handling of the editor mode. The text editing itself is done
//! by the `ratatui-textarea` widget; this module adds saving, the modified
//! state (buffer differs from the last loaded/saved text), the "unsaved
//! changes" confirmation and temporary messages. Contains no drawing code.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::KeyEvent;
use ratatui_textarea::{CursorMove, TextArea, WrapMode};

use crate::config::{Behavior, Wrap};
use crate::editor_io::{self, LineEnding, LoadError};
use crate::keymap::{self, Action, Mode};
use crate::search::{Search, SearchMode, SearchOutcome};
use crate::statusbar::{CursorPosition, MessageKind};
use crate::theme;
#[cfg(test)]
use crate::theme::THEME;

/// How long a message stays in the help line unless a key is pressed earlier.
pub const MESSAGE_TIMEOUT: Duration = Duration::from_secs(3);

/// A temporary message shown instead of the key help.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    pub kind: MessageKind,
    pub shown_at: Instant,
}

/// Which confirmation popup is open on top of the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    /// "Unsaved changes" when closing (save / discard / cancel).
    Close,
    /// "Reload from disk?" when reloading with unsaved changes.
    Reload,
}

/// The configurable parts of the text area (`[behavior]`). `Default` is
/// the text area as it was before the configuration existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorSettings {
    pub tab_width: u8,
    pub wrap: Wrap,
    pub line_numbers: bool,
    /// Largest file opened or reloaded, in MB.
    pub max_edit_mb: u64,
}

impl From<&Behavior> for EditorSettings {
    fn from(behavior: &Behavior) -> Self {
        Self {
            tab_width: behavior.tab_width,
            wrap: behavior.wrap,
            line_numbers: behavior.line_numbers,
            max_edit_mb: behavior.max_edit_mb,
        }
    }
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self::from(&Behavior::default())
    }
}

/// What the app should do after a key was handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
}

#[derive(Debug)]
pub struct Editor {
    pub path: PathBuf,
    pub textarea: TextArea<'static>,
    line_ending: LineEnding,
    trailing_newline: bool,
    /// Lines of the text area when the file was last loaded or saved. The
    /// buffer is modified exactly when its lines differ from these (undoing
    /// back to this state is no change).
    saved_lines: Vec<String>,
    /// The confirmation popup that is open, if any.
    confirm: Option<Confirm>,
    message: Option<Message>,
    /// The search field is open.
    search: Option<Search>,
    /// Input of the last closed search, restored on the next ^G. Lives as
    /// long as this editor (document), so a new editor starts empty.
    last_query: String,
    /// Mode of the last closed search (text/regex), restored like
    /// `last_query`; a new editor starts in text mode.
    search_mode: SearchMode,
    /// Applied to every new text area (open and reload).
    settings: EditorSettings,
    /// Text of the last ^C/^X, until the app takes it for the system
    /// clipboard (`take_copied`). Other yanks (^K, deleted words) stay out:
    /// they would overwrite the clipboard behind the user's back.
    copied: Option<String>,
}

impl Editor {
    /// Loads `path` for editing with the default settings. Fails for
    /// directories, binary files and files above the size limit.
    #[cfg(test)]
    pub fn open(path: &Path) -> Result<Self, LoadError> {
        Self::open_with(path, EditorSettings::default())
    }

    /// `open` with `settings`: their size limit when loading, and the text
    /// area settings now and after every reload.
    pub fn open_with(path: &Path, settings: EditorSettings) -> Result<Self, LoadError> {
        let doc = editor_io::load_limited(path, settings.max_edit_mb)?;
        let textarea = new_textarea(doc.lines);
        let editor = Self {
            settings,
            path: path.to_path_buf(),
            saved_lines: textarea.lines().to_vec(),
            textarea,
            line_ending: doc.line_ending,
            trailing_newline: doc.trailing_newline,
            confirm: None,
            message: None,
            search: None,
            last_query: String::new(),
            search_mode: SearchMode::default(),
            copied: None,
        };
        Ok(editor.with_settings(settings))
    }

    /// The text of the last ^C/^X, once: for the system clipboard.
    pub fn take_copied(&mut self) -> Option<String> {
        self.copied.take()
    }

    /// Copies (`cut` false) or cuts the selection into the yank buffer
    /// and keeps it for `take_copied`. Without a selection nothing happens,
    /// like the widget's own keys.
    fn copy_selection(&mut self, cut: bool) {
        if !self.textarea.is_selecting() {
            return;
        }
        if cut {
            self.textarea.cut();
        } else {
            self.textarea.copy();
        }
        let text = self.textarea.yank_text();
        if !text.is_empty() {
            self.copied = Some(text);
        }
    }

    /// Uses `settings` for the text area, now and after every reload.
    pub fn with_settings(mut self, settings: EditorSettings) -> Self {
        self.settings = settings;
        apply_settings(&mut self.textarea, settings);
        self
    }

    /// The open search, if any.
    pub fn search(&self) -> Option<&Search> {
        self.search.as_ref()
    }

    /// The buffer differs from the content last loaded or saved. Line ending
    /// and trailing newline are not part of the buffer, so equal lines mean
    /// saving would write the same bytes. Compares the line count first;
    /// slice equality then checks each line's length before its bytes.
    pub fn is_modified(&self) -> bool {
        let lines = self.textarea.lines();
        lines.len() != self.saved_lines.len() || lines != self.saved_lines.as_slice()
    }

    /// The confirmation popup that is open, if any.
    pub fn confirm(&self) -> Option<Confirm> {
        self.confirm
    }

    pub fn message(&self) -> Option<&Message> {
        self.message.as_ref()
    }

    /// Keymap whose bindings are currently active (and shown as help).
    pub fn keymap_mode(&self) -> Mode {
        match self.confirm {
            Some(Confirm::Close) => Mode::ConfirmClose,
            Some(Confirm::Reload) => Mode::ConfirmReload,
            None if self.search.is_some() => Mode::Search,
            None => Mode::Editor,
        }
    }

    /// Cursor position (1-based; the column counts characters) and the
    /// current number of lines in the text area (at least 1).
    pub fn cursor_position(&self) -> CursorPosition {
        let cursor = self.textarea.cursor();
        CursorPosition {
            line: cursor.0 + 1,
            column: cursor.1 + 1,
            total: self.textarea.lines().len().max(1),
        }
    }

    /// Handles a key press. Program shortcuts are taken from the keymap first;
    /// all other keys go to the widget (unless the popup is open, then they
    /// are ignored; while the search is open they go to the search field).
    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        self.message = None;
        let action = keymap::action_for(self.keymap_mode(), &key);
        match self.confirm {
            Some(Confirm::Close) => {
                return match action {
                    Some(Action::ConfirmSave) => {
                        self.confirm = None;
                        if self.save() {
                            Outcome::Close
                        } else {
                            Outcome::Stay
                        }
                    }
                    Some(Action::ConfirmDiscard) => Outcome::Close,
                    Some(Action::ConfirmCancel) => {
                        self.confirm = None;
                        Outcome::Stay
                    }
                    _ => Outcome::Stay,
                };
            }
            Some(Confirm::Reload) => {
                match action {
                    Some(Action::ConfirmReload) => {
                        self.confirm = None;
                        self.reload();
                    }
                    Some(Action::ConfirmCancel) => self.confirm = None,
                    _ => {}
                }
                return Outcome::Stay;
            }
            None => {}
        }
        if let Some(search) = &mut self.search {
            // Saving works during a search; everything else is the search's.
            if action == Some(Action::Save) {
                self.save();
            } else if search.handle_key(key, &mut self.textarea) == SearchOutcome::Close {
                self.close_search();
            }
            return Outcome::Stay;
        }
        match action {
            Some(Action::Save) => {
                self.save();
                Outcome::Stay
            }
            Some(Action::OpenSearch) => {
                // A search jump only moves the cursor, so an open selection
                // would grow up to the match and the next key would replace
                // all of it.
                self.textarea.cancel_selection();
                self.search = Some(Search::new(
                    &self.last_query,
                    self.search_mode,
                    &mut self.textarea,
                ));
                Outcome::Stay
            }
            Some(Action::Reload) => {
                if self.is_modified() {
                    self.confirm = Some(Confirm::Reload);
                } else {
                    self.reload();
                }
                Outcome::Stay
            }
            Some(Action::Close) if self.is_modified() => {
                self.confirm = Some(Confirm::Close);
                Outcome::Stay
            }
            Some(Action::Close) => Outcome::Close,
            Some(Action::SelectAll) => {
                // Selecting changes no text, so the modified state stays;
                // replacing the selection goes through the widget below.
                select_all(&mut self.textarea);
                Outcome::Stay
            }
            Some(Action::CopySelection) => {
                self.copy_selection(false);
                Outcome::Stay
            }
            Some(Action::CutSelection) => {
                self.copy_selection(true);
                Outcome::Stay
            }
            Some(Action::ScrollTop) => {
                jump_to_line_start(&mut self.textarea, CursorMove::Top);
                Outcome::Stay
            }
            Some(Action::ScrollBottom) => {
                jump_to_line_start(&mut self.textarea, CursorMove::Bottom);
                Outcome::Stay
            }
            _ => {
                // Whether the text now differs from the saved state is
                // decided by `is_modified`, not by this key.
                self.textarea.input(key);
                Outcome::Stay
            }
        }
    }

    /// Writes the content atomically with the original line endings. Returns
    /// whether it succeeded; then the saved text is the new reference for
    /// `is_modified`. On failure the content and the reference stay as they
    /// are and an error message is shown.
    pub fn save(&mut self) -> bool {
        let text = editor_io::encode(
            self.textarea.lines(),
            self.line_ending,
            self.trailing_newline,
        );
        match editor_io::save_atomic(&self.path, text.as_bytes()) {
            Ok(()) => {
                self.saved_lines = self.textarea.lines().to_vec();
                self.show("Saved", MessageKind::Info);
                true
            }
            Err(err) => {
                self.show(&format!("Save failed: {err:#}"), MessageKind::Error);
                false
            }
        }
    }

    /// Replaces the content with the file on disk: unsaved changes and the
    /// undo history are dropped, the cursor keeps its line and column
    /// (clamped to the new text). Returns whether it succeeded; on failure
    /// (file gone, unreadable, binary, too large) nothing changes except the
    /// error message, so the changes can still be saved.
    pub fn reload(&mut self) -> bool {
        match editor_io::load_limited(&self.path, self.settings.max_edit_mb) {
            Ok(doc) => {
                let (row, col) = (self.textarea.cursor().0, self.textarea.cursor().1);
                let yank = self.textarea.yank_text();
                // A fresh text area: the undo history refers to the old text.
                // Copied text is not part of the file, so it stays.
                self.textarea = new_textarea(doc.lines);
                self.textarea.set_yank_text(yank);
                apply_settings(&mut self.textarea, self.settings);
                place_cursor(&mut self.textarea, row, col);
                self.line_ending = doc.line_ending;
                self.trailing_newline = doc.trailing_newline;
                self.saved_lines = self.textarea.lines().to_vec();
                self.show("Reloaded", MessageKind::Info);
                true
            }
            Err(err) => {
                self.show(
                    &format!("Reload failed: {}", err.reason()),
                    MessageKind::Error,
                );
                false
            }
        }
    }

    /// Closes the search, remembers its input for the next ^G and removes the
    /// match highlighting; the cursor stays on the last match.
    fn close_search(&mut self) {
        if let Some(search) = self.search.take() {
            self.last_query = search.query().to_string();
            self.search_mode = search.mode();
        }
        // An empty pattern only clears the search and cannot fail.
        let _ = self.textarea.set_search_pattern("");
    }

    /// Shows an error that happened outside the editor (system clipboard).
    pub fn show_error(&mut self, text: &str) {
        self.show(text, MessageKind::Error);
    }

    fn show(&mut self, text: &str, kind: MessageKind) {
        self.message = Some(Message {
            text: text.to_string(),
            kind,
            shown_at: Instant::now(),
        });
    }

    /// When the next message (editor or search) expires, if there is one.
    pub fn deadline(&self) -> Option<Instant> {
        let own = self.message.as_ref().map(|m| m.shown_at + MESSAGE_TIMEOUT);
        let search = self.search.as_ref().and_then(Search::deadline);
        own.into_iter().chain(search).min()
    }

    /// Removes messages once they have expired at `now`.
    pub fn tick(&mut self, now: Instant) {
        if self
            .message
            .as_ref()
            .is_some_and(|m| now >= m.shown_at + MESSAGE_TIMEOUT)
        {
            self.message = None;
        }
        if let Some(search) = &mut self.search {
            search.tick(now);
        }
    }
}

/// A text area for `lines` with the editor's styles and an empty undo
/// history.
fn new_textarea(lines: Vec<String>) -> TextArea<'static> {
    let theme = theme::current();
    let mut textarea = TextArea::new(lines);
    textarea.set_line_number_style(theme.line_number);
    textarea.set_cursor_line_style(theme.cursor_line);
    textarea.set_search_style(theme.search_match);
    textarea.set_selection_style(theme.selection);
    textarea
}

/// Tab width, wrapping and line numbers of `settings`; the defaults leave
/// the text area as `new_textarea` made it.
fn apply_settings(textarea: &mut TextArea<'static>, settings: EditorSettings) {
    textarea.set_tab_length(settings.tab_width);
    textarea.set_wrap_mode(match settings.wrap {
        Wrap::None => WrapMode::None,
        Wrap::Word => WrapMode::Word,
        Wrap::Glyph => WrapMode::Glyph,
    });
    if settings.line_numbers {
        textarea.set_line_number_style(theme::current().line_number);
    } else {
        textarea.remove_line_number();
    }
}

/// Selects the whole text, the cursor ends at the end of the text. Typing,
/// Backspace, Delete, ^X and ^Y then replace the selection; cursor keys
/// cancel it. `TextArea::select_all` is not used: it jumps with
/// `CursorMove::Jump(u16::MAX, u16::MAX)` and would stop at line 65 536.
/// These moves work on `usize` positions and take constant time.
fn select_all(textarea: &mut TextArea<'_>) {
    textarea.cancel_selection();
    textarea.move_cursor(CursorMove::Top);
    textarea.move_cursor(CursorMove::Head);
    textarea.start_selection();
    // `move_cursor` keeps the selection that was just started.
    textarea.move_cursor(CursorMove::Bottom);
    textarea.move_cursor(CursorMove::End);
}

/// Moves the cursor to the first column of the first (`CursorMove::Top`) or
/// last (`CursorMove::Bottom`) line. An open selection is dropped first, as
/// `move_cursor` would otherwise extend it up to the new position.
fn jump_to_line_start(textarea: &mut TextArea<'_>, top_or_bottom: CursorMove) {
    textarea.cancel_selection();
    textarea.move_cursor(top_or_bottom);
    textarea.move_cursor(CursorMove::Head);
}

/// Moves the cursor to `row`/`col` (0-based, column in characters), clamped
/// to the text. `CursorMove::Jump` takes `u16`, so far positions in large
/// files are reached step by step instead.
fn place_cursor(textarea: &mut TextArea<'_>, row: usize, col: usize) {
    if let (Ok(r), Ok(c)) = (u16::try_from(row), u16::try_from(col)) {
        // Jump clamps both values to the text.
        textarea.move_cursor(CursorMove::Jump(r, c));
        return;
    }
    let row = row.min(textarea.lines().len().saturating_sub(1));
    let len = textarea.lines().get(row).map_or(0, |l| l.chars().count());
    let col = col.min(len);
    textarea.move_cursor(CursorMove::Top);
    for _ in 0..row {
        textarea.move_cursor(CursorMove::Down);
    }
    textarea.move_cursor(CursorMove::Head);
    for _ in 0..col {
        textarea.move_cursor(CursorMove::Forward);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::fs;
    use tempfile::TempDir;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn open(content: &str) -> (TempDir, PathBuf, Editor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, content).unwrap();
        let editor = Editor::open(&path).unwrap();
        (dir, path, editor)
    }

    fn type_text(editor: &mut Editor, text: &str) {
        for c in text.chars() {
            assert_eq!(editor.handle_key(key(KeyCode::Char(c))), Outcome::Stay);
        }
    }

    #[test]
    fn opens_with_content_and_clean_state() {
        let (_dir, _path, editor) = open("one\ntwo\n");
        assert_eq!(editor.textarea.lines(), ["one", "two"]);
        assert!(!editor.is_modified());
        assert_eq!(editor.keymap_mode(), Mode::Editor);
        assert_eq!(editor.cursor_position(), pos(1, 1, 2));
        assert_eq!(editor.textarea.line_number_style(), Some(THEME.line_number));
    }

    #[test]
    fn default_settings_leave_the_text_area_as_before() {
        let (_dir, _path, editor) = open("x");
        let plain = TextArea::<'static>::default();
        assert_eq!(editor.textarea.tab_length(), plain.tab_length());
        assert_eq!(editor.textarea.wrap_mode(), plain.wrap_mode());
        let (_dir, _path, configured) = open("x");
        let configured = configured.with_settings(EditorSettings::default());
        assert_eq!(configured.textarea.tab_length(), 4);
        assert_eq!(configured.textarea.wrap_mode(), WrapMode::None);
        assert_eq!(
            configured.textarea.line_number_style(),
            Some(THEME.line_number)
        );
    }

    #[test]
    fn settings_apply_and_survive_a_reload() {
        let (_dir, path, editor) = open("a\tb");
        let settings = EditorSettings {
            tab_width: 2,
            wrap: Wrap::Word,
            line_numbers: false,
            ..EditorSettings::default()
        };
        let mut editor = editor.with_settings(settings);
        let check = |editor: &Editor| {
            assert_eq!(editor.textarea.tab_length(), 2);
            assert_eq!(editor.textarea.wrap_mode(), WrapMode::Word);
            assert_eq!(editor.textarea.line_number_style(), None);
        };
        check(&editor);
        fs::write(&path, "changed").unwrap();
        assert!(editor.reload());
        assert_eq!(editor.textarea.lines(), ["changed"]);
        check(&editor);
    }

    #[test]
    fn the_size_limit_applies_to_open_and_reload() {
        const MIB: usize = 1024 * 1024;
        let limited = EditorSettings {
            max_edit_mb: 1,
            ..EditorSettings::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.txt");
        fs::write(&big, "x".repeat(2 * MIB)).unwrap();
        let err = Editor::open_with(&big, limited).unwrap_err();
        assert_eq!(err.reason(), "larger than 1 MB");
        // The default limit (5 MB) opens it.
        assert!(Editor::open_with(&big, EditorSettings::default()).is_ok());

        let path = dir.path().join("small.txt");
        fs::write(&path, "keep").unwrap();
        let mut editor = Editor::open_with(&path, limited).unwrap();
        fs::write(&path, "x".repeat(2 * MIB)).unwrap();
        assert!(!editor.reload());
        assert_eq!(
            editor.message().map(|m| m.text.as_str()),
            Some("Reload failed: larger than 1 MB")
        );
        assert_eq!(editor.textarea.lines(), ["keep"]);
    }

    fn pos(line: usize, column: usize, total: usize) -> CursorPosition {
        CursorPosition {
            line,
            column,
            total,
        }
    }

    fn ctrl_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    #[test]
    fn ctrl_end_and_ctrl_home_jump_to_the_first_column() {
        let (_dir, _path, mut editor) = open("one\ntwo\nthree\n");
        editor.handle_key(key(KeyCode::Down));
        editor.handle_key(key(KeyCode::End));
        assert_eq!(editor.textarea.cursor(), (1, 3));

        editor.handle_key(ctrl_key(KeyCode::End));
        assert_eq!(editor.textarea.cursor(), (2, 0));
        editor.handle_key(ctrl_key(KeyCode::Home));
        assert_eq!(editor.textarea.cursor(), (0, 0));
        assert!(!editor.is_modified());
    }

    #[test]
    fn ctrl_l_and_ctrl_t_jump_like_ctrl_end_and_ctrl_home() {
        let (_dir, _path, mut editor) = open("one\ntwo\nthree\n");
        editor.handle_key(key(KeyCode::End));
        editor.handle_key(ctrl('l'));
        assert_eq!(editor.textarea.cursor(), (2, 0));
        editor.handle_key(key(KeyCode::End));
        editor.handle_key(ctrl('t'));
        assert_eq!(editor.textarea.cursor(), (0, 0));
        assert_eq!(editor.textarea.lines(), ["one", "two", "three"]);
    }

    #[test]
    fn jumping_drops_an_open_selection() {
        let (_dir, _path, mut editor) = open("one\ntwo\n");
        editor.handle_key(ctrl('a'));
        assert!(editor.textarea.selection_range().is_some());
        editor.handle_key(ctrl_key(KeyCode::Home));
        assert!(editor.textarea.selection_range().is_none());
        assert_eq!(editor.textarea.cursor(), (0, 0));
    }

    #[test]
    fn jumping_in_an_empty_document_stays_at_the_start() {
        let (_dir, _path, mut editor) = open("");
        editor.handle_key(ctrl_key(KeyCode::End));
        assert_eq!(editor.textarea.cursor(), (0, 0));
        editor.handle_key(ctrl_key(KeyCode::Home));
        assert_eq!(editor.textarea.cursor(), (0, 0));
    }

    #[test]
    fn empty_document_has_one_line() {
        let (_dir, _path, editor) = open("");
        assert_eq!(editor.cursor_position(), pos(1, 1, 1));
    }

    #[test]
    fn line_total_follows_edits() {
        let (_dir, _path, mut editor) = open("one\ntwo\n");
        editor.handle_key(key(KeyCode::End));
        editor.handle_key(key(KeyCode::Enter));
        assert_eq!(editor.cursor_position(), pos(2, 1, 3));
        editor.handle_key(key(KeyCode::Backspace));
        assert_eq!(editor.cursor_position(), pos(1, 4, 2));
    }

    #[test]
    fn column_counts_characters_not_bytes() {
        let (_dir, _path, mut editor) = open("äöü");
        editor.handle_key(key(KeyCode::End));
        assert_eq!(editor.cursor_position(), pos(1, 4, 1));
    }

    #[test]
    fn modified_flag_follows_edits_and_saves() {
        let (_dir, path, mut editor) = open("one\ntwo\n");
        editor.handle_key(key(KeyCode::Down));
        editor.handle_key(key(KeyCode::End));
        assert!(!editor.is_modified(), "cursor movement is no change");
        assert_eq!(editor.cursor_position(), pos(2, 4, 2));

        type_text(&mut editor, "!");
        assert!(editor.is_modified());

        assert_eq!(editor.handle_key(ctrl('s')), Outcome::Stay);
        assert!(!editor.is_modified());
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo!\n");
        let message = editor.message().unwrap();
        assert_eq!(
            (message.text.as_str(), message.kind),
            ("Saved", MessageKind::Info)
        );
    }

    #[test]
    fn ctrl_s_does_not_reach_the_widget() {
        let (_dir, _path, mut editor) = open("abc");
        editor.handle_key(ctrl('s'));
        assert_eq!(editor.textarea.lines(), ["abc"]);
        // Plain "s" is text.
        editor.handle_key(key(KeyCode::Char('s')));
        assert_eq!(editor.textarea.lines(), ["sabc"]);
    }

    #[test]
    fn undo_and_redo_reach_the_widget() {
        let (_dir, _path, mut editor) = open("abc");
        type_text(&mut editor, "x");
        assert_eq!(editor.textarea.lines(), ["xabc"]);
        editor.handle_key(ctrl('u'));
        assert_eq!(editor.textarea.lines(), ["abc"]);
        editor.handle_key(ctrl('r'));
        assert_eq!(editor.textarea.lines(), ["xabc"]);
    }

    #[test]
    fn saving_keeps_crlf() {
        let (_dir, path, mut editor) = open("a\r\nb\r\n");
        editor.handle_key(key(KeyCode::End));
        editor.handle_key(key(KeyCode::Enter));
        type_text(&mut editor, "x");
        assert!(editor.save());
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\r\nx\r\nb\r\n");
    }

    #[test]
    fn esc_without_changes_closes() {
        let (_dir, _path, mut editor) = open("x");
        assert_eq!(editor.handle_key(key(KeyCode::Esc)), Outcome::Close);
    }

    #[test]
    fn esc_with_changes_asks_and_popup_only_accepts_its_keys() {
        let (_dir, path, mut editor) = open("x");
        type_text(&mut editor, "y");
        assert_eq!(editor.handle_key(key(KeyCode::Esc)), Outcome::Stay);
        assert_eq!(editor.confirm(), Some(Confirm::Close));
        assert_eq!(editor.keymap_mode(), Mode::ConfirmClose);

        for code in [KeyCode::Char('z'), KeyCode::Esc, KeyCode::Enter] {
            assert_eq!(editor.handle_key(key(code)), Outcome::Stay);
        }
        assert_eq!(editor.handle_key(ctrl('s')), Outcome::Stay);
        assert_eq!(editor.confirm(), Some(Confirm::Close));
        assert_eq!(
            editor.textarea.lines(),
            ["yx"],
            "ignored keys change nothing"
        );

        // Cancel returns to the editor.
        assert_eq!(editor.handle_key(key(KeyCode::Char('c'))), Outcome::Stay);
        assert_eq!(editor.confirm(), None);
        assert!(editor.is_modified());

        // Discard closes without writing.
        editor.handle_key(key(KeyCode::Esc));
        assert_eq!(editor.handle_key(key(KeyCode::Char('d'))), Outcome::Close);
        assert_eq!(fs::read_to_string(&path).unwrap(), "x");
    }

    #[test]
    fn popup_save_writes_and_closes() {
        let (_dir, path, mut editor) = open("x");
        type_text(&mut editor, "y");
        editor.handle_key(key(KeyCode::Esc));
        assert_eq!(editor.handle_key(key(KeyCode::Char('s'))), Outcome::Close);
        assert_eq!(fs::read_to_string(&path).unwrap(), "yx");
    }

    #[cfg(unix)]
    #[test]
    fn write_error_keeps_editor_open_and_content() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("ro");
        fs::create_dir(&sub).unwrap();
        let path = sub.join("a.txt");
        fs::write(&path, "x").unwrap();
        let mut editor = Editor::open(&path).unwrap();
        type_text(&mut editor, "y");
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o555)).unwrap();

        editor.handle_key(ctrl('s'));
        let failed_message = editor.message().cloned();
        editor.handle_key(key(KeyCode::Esc));
        let outcome = editor.handle_key(key(KeyCode::Char('s')));
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();

        let message = failed_message.unwrap();
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.starts_with("Save failed"));
        assert_eq!(outcome, Outcome::Stay, "failed save from popup stays open");
        assert_eq!(editor.confirm(), None);
        assert!(editor.is_modified());
        assert_eq!(editor.textarea.lines(), ["yx"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "x");
    }

    #[test]
    fn message_disappears_on_key_or_timeout() {
        let (_dir, _path, mut editor) = open("x");
        editor.save();
        assert!(editor.message().is_some());
        editor.handle_key(key(KeyCode::Right));
        assert!(editor.message().is_none());

        editor.save();
        let shown = editor.message().unwrap().shown_at;
        assert_eq!(editor.deadline(), Some(shown + MESSAGE_TIMEOUT));
        editor.tick(shown + MESSAGE_TIMEOUT - Duration::from_millis(1));
        assert!(editor.message().is_some());
        editor.tick(shown + MESSAGE_TIMEOUT);
        assert!(editor.message().is_none());
        assert_eq!(editor.deadline(), None);
    }

    // --- search ---

    fn search_query(editor: &Editor) -> Option<&str> {
        editor.search().map(Search::query)
    }

    #[test]
    fn ctrl_g_opens_and_esc_closes_the_search() {
        let (_dir, _path, mut editor) = open("one\ntwo\n");
        assert_eq!(editor.handle_key(ctrl('g')), Outcome::Stay);
        assert_eq!(editor.keymap_mode(), Mode::Search);

        type_text(&mut editor, "two");
        assert_eq!(search_query(&editor), Some("two"));
        assert_eq!(editor.textarea.lines(), ["one", "two"], "doc unchanged");
        assert!(!editor.is_modified());
        editor.handle_key(key(KeyCode::Enter));
        assert_eq!(editor.cursor_position(), pos(2, 1, 2));

        assert_eq!(editor.handle_key(key(KeyCode::Esc)), Outcome::Stay);
        assert!(editor.search().is_none());
        assert_eq!(editor.keymap_mode(), Mode::Editor);
        assert!(editor.textarea.search_pattern().is_none(), "no highlight");
        assert_eq!(editor.cursor_position(), pos(2, 1, 2), "cursor stays");

        // Keys reach the document again.
        type_text(&mut editor, "x");
        assert_eq!(editor.textarea.lines(), ["one", "xtwo"]);
    }

    #[test]
    fn reopened_search_restores_the_last_query() {
        let (_dir, _path, mut editor) = open("foo x\nfoo");
        editor.handle_key(ctrl('g'));
        type_text(&mut editor, "foo");
        editor.handle_key(key(KeyCode::Enter));
        editor.handle_key(key(KeyCode::Enter));
        assert_eq!(editor.cursor_position(), pos(2, 1, 2));
        editor.handle_key(key(KeyCode::Esc));
        assert!(editor.textarea.search_pattern().is_none());

        editor.handle_key(ctrl('g'));
        assert_eq!(search_query(&editor), Some("foo"));
        assert_eq!(
            editor.textarea.search_pattern().map(|r| r.as_str()),
            Some("(?i)foo"),
            "matches are highlighted right away"
        );
        // The first Enter includes the match at the cursor.
        editor.handle_key(key(KeyCode::Enter));
        assert_eq!(editor.cursor_position(), pos(2, 1, 2));
        editor.handle_key(key(KeyCode::Enter));
        assert_eq!(editor.cursor_position(), pos(1, 1, 2));
    }

    #[test]
    fn cleared_query_stays_empty() {
        let (_dir, _path, mut editor) = open("abc");
        editor.handle_key(ctrl('g'));
        type_text(&mut editor, "b");
        editor.handle_key(key(KeyCode::Esc));
        editor.handle_key(ctrl('g'));
        editor.handle_key(key(KeyCode::Backspace));
        editor.handle_key(key(KeyCode::Esc));

        editor.handle_key(ctrl('g'));
        assert_eq!(search_query(&editor), Some(""));
        assert!(editor.textarea.search_pattern().is_none());
    }

    fn search_mode(editor: &Editor) -> Option<SearchMode> {
        editor.search().map(Search::mode)
    }

    #[test]
    fn new_editor_starts_empty_in_text_mode() {
        let (_dir, path, mut editor) = open("abc");
        editor.handle_key(ctrl('g'));
        assert_eq!(search_mode(&editor), Some(SearchMode::Text));
        editor.handle_key(key(KeyCode::Tab));
        type_text(&mut editor, "b");
        editor.handle_key(key(KeyCode::Esc));

        let mut editor = Editor::open(&path).unwrap();
        editor.handle_key(ctrl('g'));
        assert_eq!(search_query(&editor), Some(""));
        assert_eq!(search_mode(&editor), Some(SearchMode::Text));
        assert!(editor.textarea.search_pattern().is_none());
    }

    #[test]
    fn reopened_search_restores_mode_and_query() {
        let (_dir, _path, mut editor) = open("axb");
        editor.handle_key(ctrl('g'));
        editor.handle_key(key(KeyCode::Tab));
        type_text(&mut editor, "a.b");
        editor.handle_key(key(KeyCode::Esc));

        editor.handle_key(ctrl('g'));
        assert_eq!(search_mode(&editor), Some(SearchMode::Regex));
        assert_eq!(search_query(&editor), Some("a.b"));
        assert_eq!(
            editor.textarea.search_pattern().map(|r| r.as_str()),
            Some("a.b"),
            "regex used unescaped"
        );

        // Back to text: remembered as well.
        editor.handle_key(key(KeyCode::Tab));
        editor.handle_key(key(KeyCode::Esc));
        editor.handle_key(ctrl('g'));
        assert_eq!(search_mode(&editor), Some(SearchMode::Text));
        assert_eq!(
            editor.textarea.search_pattern().map(|r| r.as_str()),
            Some("(?i)a\\.b")
        );
    }

    #[test]
    fn invalid_query_is_restored_without_a_message() {
        let (_dir, _path, mut editor) = open("a(b");
        editor.handle_key(ctrl('g'));
        editor.handle_key(key(KeyCode::Tab));
        type_text(&mut editor, "a(");
        editor.handle_key(key(KeyCode::Esc));

        editor.handle_key(ctrl('g'));
        assert_eq!(search_query(&editor), Some("a("));
        assert_eq!(search_mode(&editor), Some(SearchMode::Regex));
        assert!(editor.search().and_then(Search::message).is_none());
        editor.handle_key(key(KeyCode::Enter));
        let message = editor.search().and_then(Search::message);
        assert_eq!(message.map(|m| m.text.as_str()), Some("Invalid regex"));
    }

    #[test]
    fn undo_and_redo_survive_a_search() {
        let (_dir, _path, mut editor) = open("abc\nabc");
        type_text(&mut editor, "x");
        editor.handle_key(ctrl('g'));
        type_text(&mut editor, "abc");
        for code in [KeyCode::Enter, KeyCode::Down, KeyCode::Up, KeyCode::Esc] {
            editor.handle_key(key(code));
        }
        editor.handle_key(ctrl('u'));
        assert_eq!(editor.textarea.lines(), ["abc", "abc"]);
        editor.handle_key(ctrl('r'));
        assert_eq!(editor.textarea.lines(), ["xabc", "abc"]);
    }

    #[test]
    fn ctrl_s_saves_while_searching() {
        let (_dir, path, mut editor) = open("abc");
        type_text(&mut editor, "x");
        editor.handle_key(ctrl('g'));
        type_text(&mut editor, "b");
        assert_eq!(editor.handle_key(ctrl('s')), Outcome::Stay);
        assert_eq!(fs::read_to_string(&path).unwrap(), "xabc");
        assert!(!editor.is_modified());
        assert_eq!(editor.message().map(|m| m.text.as_str()), Some("Saved"));
        assert_eq!(editor.keymap_mode(), Mode::Search, "search stays open");
        assert_eq!(search_query(&editor), Some("b"), "no 's' in the field");
    }

    #[test]
    fn esc_with_changes_closes_only_the_search() {
        let (_dir, path, mut editor) = open("abc");
        type_text(&mut editor, "x");
        assert!(editor.is_modified());
        editor.handle_key(ctrl('g'));
        type_text(&mut editor, "a");

        assert_eq!(editor.handle_key(key(KeyCode::Esc)), Outcome::Stay);
        assert_eq!(editor.confirm(), None, "no popup");
        assert!(editor.search().is_none());
        assert_eq!(editor.keymap_mode(), Mode::Editor);
        assert!(editor.is_modified());
        assert_eq!(fs::read_to_string(&path).unwrap(), "abc");
    }

    #[test]
    fn deadline_includes_the_search_message() {
        let (_dir, _path, mut editor) = open("abc");
        editor.handle_key(ctrl('g'));
        type_text(&mut editor, "zzz");
        editor.handle_key(key(KeyCode::Enter));
        let shown = editor
            .search()
            .and_then(Search::message)
            .map(|m| m.shown_at)
            .unwrap();
        assert_eq!(editor.deadline(), Some(shown + MESSAGE_TIMEOUT));
        editor.tick(shown + MESSAGE_TIMEOUT);
        assert!(editor.search().and_then(Search::message).is_none());
        assert_eq!(editor.deadline(), None);
    }

    // --- reload (F5) ---

    fn message(editor: &Editor) -> Option<(&str, MessageKind)> {
        editor.message().map(|m| (m.text.as_str(), m.kind))
    }

    #[test]
    fn f5_reloads_an_unchanged_buffer_at_once() {
        let (_dir, path, mut editor) = open("one\ntwo\n");
        fs::write(&path, "new\r\ncontent\r\n").unwrap();

        assert_eq!(editor.handle_key(key(KeyCode::F(5))), Outcome::Stay);
        assert_eq!(editor.confirm(), None, "no question");
        assert_eq!(editor.textarea.lines(), ["new", "content"]);
        assert!(!editor.is_modified());
        assert_eq!(message(&editor), Some(("Reloaded", MessageKind::Info)));

        // The undo history was cleared: ^U has nothing to undo.
        editor.handle_key(ctrl('u'));
        assert_eq!(editor.textarea.lines(), ["new", "content"]);
        assert!(!editor.is_modified());

        // Line endings come from the reloaded file.
        type_text(&mut editor, "x");
        editor.handle_key(ctrl('s'));
        assert_eq!(fs::read_to_string(&path).unwrap(), "xnew\r\ncontent\r\n");
    }

    #[test]
    fn f5_with_changes_asks_first() {
        let (_dir, path, mut editor) = open("abc");
        type_text(&mut editor, "x");
        fs::write(&path, "disk").unwrap();

        editor.handle_key(key(KeyCode::F(5)));
        assert_eq!(editor.confirm(), Some(Confirm::Reload));
        assert_eq!(editor.keymap_mode(), Mode::ConfirmReload);
        assert_eq!(editor.textarea.lines(), ["xabc"]);
        assert!(editor.is_modified());

        // Other keys are ignored while the popup is open.
        for event in [
            key(KeyCode::Char('z')),
            key(KeyCode::Char('s')),
            key(KeyCode::Char('d')),
            key(KeyCode::Enter),
            key(KeyCode::F(5)),
            ctrl('s'),
        ] {
            assert_eq!(editor.handle_key(event), Outcome::Stay, "{event:?}");
        }
        assert_eq!(editor.confirm(), Some(Confirm::Reload));
        assert_eq!(editor.textarea.lines(), ["xabc"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "disk", "not saved");

        // c and Esc cancel: everything stays, undo still works.
        for cancel in [KeyCode::Char('c'), KeyCode::Esc] {
            editor.handle_key(key(KeyCode::F(5)));
            assert_eq!(editor.handle_key(key(cancel)), Outcome::Stay);
            assert_eq!(editor.confirm(), None, "{cancel:?}");
            assert_eq!(editor.textarea.lines(), ["xabc"]);
            assert!(editor.is_modified());
            assert_eq!(message(&editor), None);
        }
        editor.handle_key(ctrl('u'));
        assert_eq!(editor.textarea.lines(), ["abc"]);

        // r discards the changes and reloads.
        type_text(&mut editor, "y");
        editor.handle_key(key(KeyCode::F(5)));
        editor.handle_key(key(KeyCode::Char('r')));
        assert_eq!(editor.confirm(), None);
        assert_eq!(editor.textarea.lines(), ["disk"]);
        assert!(!editor.is_modified());
        assert_eq!(message(&editor), Some(("Reloaded", MessageKind::Info)));
        editor.handle_key(ctrl('u'));
        assert_eq!(editor.textarea.lines(), ["disk"], "history cleared");
    }

    #[test]
    fn reload_keeps_the_cursor_clamped_to_the_new_text() {
        let text: String = (1..=6).map(|i| format!("line number {i}\n")).collect();
        let (_dir, path, mut editor) = open(&text);
        for _ in 0..4 {
            editor.handle_key(key(KeyCode::Down));
        }
        for _ in 0..7 {
            editor.handle_key(key(KeyCode::Right));
        }
        assert_eq!(editor.cursor_position(), pos(5, 8, 6));

        // Still there: same line and column.
        fs::write(&path, text.to_uppercase()).unwrap();
        editor.handle_key(key(KeyCode::F(5)));
        assert_eq!(editor.cursor_position(), pos(5, 8, 6));

        // Shorter file: last line, end of that line.
        fs::write(&path, "ab\ncd\n").unwrap();
        editor.handle_key(key(KeyCode::F(5)));
        assert_eq!(editor.cursor_position(), pos(2, 3, 2));

        // Empty file.
        fs::write(&path, "").unwrap();
        editor.handle_key(key(KeyCode::F(5)));
        assert_eq!(editor.cursor_position(), pos(1, 1, 1));
    }

    #[test]
    fn place_cursor_handles_positions_beyond_u16() {
        let cursor = |t: &TextArea<'_>| (t.cursor().0, t.cursor().1);
        let mut textarea = new_textarea(vec!["xy".to_string(); 70_000]);
        place_cursor(&mut textarea, 69_999, 1);
        assert_eq!(cursor(&textarea), (69_999, 1));
        place_cursor(&mut textarea, 100_000, 9);
        assert_eq!(cursor(&textarea), (69_999, 2));
        place_cursor(&mut textarea, 3, 100_000);
        assert_eq!(cursor(&textarea), (3, 2));
        place_cursor(&mut textarea, 3, 1);
        assert_eq!(cursor(&textarea), (3, 1));
    }

    /// Name, how the file is broken, and the expected message (if fixed).
    type Breaker<'a> = (&'a str, &'a dyn Fn(&Path), Option<&'a str>);

    #[test]
    fn failed_reload_keeps_the_buffer() {
        let big = vec![b'x'; editor_io::MAX_EDIT_SIZE as usize + 1];
        let breakers: [Breaker; 4] = [
            ("deleted", &|p| fs::remove_file(p).unwrap(), None),
            (
                "latin-1",
                &|p| fs::write(p, [b'a', 0xe4]).unwrap(),
                Some("Reload failed: binary file"),
            ),
            (
                "nul",
                &|p| fs::write(p, b"a\0b").unwrap(),
                Some("Reload failed: binary file"),
            ),
            (
                "too large",
                &|p| fs::write(p, &big).unwrap(),
                Some("Reload failed: larger than 5 MB"),
            ),
        ];
        for (name, break_file, expected) in breakers {
            for modified in [false, true] {
                let (_dir, path, mut editor) = open("abc\ndef");
                if modified {
                    type_text(&mut editor, "x");
                }
                editor.handle_key(key(KeyCode::Down));
                let before = (
                    editor.textarea.lines().to_vec(),
                    editor.cursor_position(),
                    editor.is_modified(),
                );
                break_file(&path);

                editor.handle_key(key(KeyCode::F(5)));
                if modified {
                    editor.handle_key(key(KeyCode::Char('r')));
                }

                let state = (
                    editor.textarea.lines().to_vec(),
                    editor.cursor_position(),
                    editor.is_modified(),
                );
                assert_eq!(state, before, "{name}, modified {modified}");
                assert_eq!(editor.confirm(), None);
                let (text, kind) = message(&editor).unwrap();
                assert_eq!(kind, MessageKind::Error, "{name}");
                assert!(text.starts_with("Reload failed: "), "{name}: {text}");
                if let Some(expected) = expected {
                    assert_eq!(text, expected);
                }
                // The undo history is still there: with changes ^U takes
                // back the "x", without changes there is nothing to undo.
                editor.handle_key(ctrl('u'));
                assert_eq!(editor.textarea.lines(), ["abc", "def"], "{name}");

                // The changes can still be saved.
                if modified {
                    editor.handle_key(ctrl('r')); // redo the "x"
                    editor.handle_key(ctrl('s'));
                    assert_eq!(fs::read_to_string(&path).unwrap(), "xabc\ndef", "{name}");
                }
            }
        }
    }

    #[test]
    fn f5_in_search_and_close_popup_does_nothing() {
        let (_dir, path, mut editor) = open("abc");
        fs::write(&path, "disk").unwrap();

        editor.handle_key(ctrl('g'));
        type_text(&mut editor, "b");
        editor.handle_key(key(KeyCode::F(5)));
        assert_eq!(editor.search().map(Search::query), Some("b"));
        assert_eq!(editor.textarea.lines(), ["abc"]);
        assert_eq!(message(&editor), None);
        editor.handle_key(key(KeyCode::Esc));

        type_text(&mut editor, "x");
        editor.handle_key(key(KeyCode::Esc));
        assert_eq!(editor.confirm(), Some(Confirm::Close));
        assert_eq!(editor.handle_key(key(KeyCode::F(5))), Outcome::Stay);
        assert_eq!(editor.confirm(), Some(Confirm::Close));
        assert_eq!(editor.textarea.lines(), ["xabc"]);
        assert_eq!(message(&editor), None);
    }

    // --- select all ---

    #[test]
    fn ctrl_a_selects_everything_without_changing_anything() {
        let (_dir, _path, mut editor) = open("one\ntwo\nlast\n");
        assert_eq!(editor.handle_key(ctrl('a')), Outcome::Stay);
        assert_eq!(editor.textarea.lines(), ["one", "two", "last"]);
        assert!(!editor.is_modified());
        assert!(editor.textarea.is_selecting());
        assert_eq!(
            editor.textarea.selection_range(),
            Some(((0, 0), (2, 4))),
            "from the start to the end of the text"
        );
        assert_eq!(editor.cursor_position(), pos(3, 5, 3), "cursor at the end");
        assert_eq!(editor.textarea.selection_style(), THEME.selection);
    }

    #[test]
    fn ctrl_a_keeps_an_existing_modified_flag() {
        let (_dir, _path, mut editor) = open("abc");
        type_text(&mut editor, "x");
        editor.handle_key(ctrl('a'));
        assert!(editor.is_modified());
        assert_eq!(editor.textarea.lines(), ["xabc"]);
    }

    #[test]
    fn backspace_or_delete_after_ctrl_a_empty_the_buffer() {
        for code in [KeyCode::Backspace, KeyCode::Delete] {
            let (_dir, path, mut editor) = open("one\ntwo\n");
            editor.handle_key(ctrl('a'));
            editor.handle_key(key(code));
            assert_eq!(editor.textarea.lines(), [""], "{code:?}");
            assert!(editor.is_modified(), "{code:?}");
            assert!(!editor.textarea.is_selecting(), "{code:?}");
            assert!(editor.save());
            // The trailing newline of the file is kept.
            assert_eq!(fs::read_to_string(&path).unwrap(), "\n", "{code:?}");
        }
    }

    #[test]
    fn typing_after_ctrl_a_replaces_everything() {
        let (_dir, path, mut editor) = open("a\r\nb\r\nc\r\n");
        editor.handle_key(ctrl('a'));
        type_text(&mut editor, "xy");
        assert_eq!(editor.textarea.lines(), ["xy"]);
        assert!(editor.is_modified());
        assert!(editor.save());
        assert_eq!(fs::read_to_string(&path).unwrap(), "xy\r\n");
    }

    #[test]
    fn ctrl_a_on_an_empty_buffer_is_harmless() {
        let (_dir, _path, mut editor) = open("");
        editor.handle_key(ctrl('a'));
        editor.handle_key(key(KeyCode::Backspace));
        editor.handle_key(key(KeyCode::Delete));
        assert_eq!(editor.textarea.lines(), [""]);
        assert!(!editor.is_modified());
        type_text(&mut editor, "x");
        assert_eq!(editor.textarea.lines(), ["x"]);
    }

    #[test]
    fn esc_after_only_selecting_closes_without_asking() {
        let (_dir, _path, mut editor) = open("abc");
        editor.handle_key(ctrl('a'));
        assert_eq!(editor.handle_key(key(KeyCode::Esc)), Outcome::Close);
        assert_eq!(editor.confirm(), None);
    }

    #[test]
    fn cursor_keys_cancel_the_selection() {
        let (_dir, _path, mut editor) = open("abc");
        editor.handle_key(ctrl('a'));
        editor.handle_key(key(KeyCode::Left));
        assert!(!editor.textarea.is_selecting());
        type_text(&mut editor, "x");
        assert_eq!(editor.textarea.lines(), ["abxc"]);
    }

    #[test]
    fn home_and_end_still_move_within_the_line() {
        let (_dir, _path, mut editor) = open("one\ntwo\n");
        editor.handle_key(key(KeyCode::Down));
        editor.handle_key(key(KeyCode::End));
        assert_eq!(editor.cursor_position(), pos(2, 4, 2));
        editor.handle_key(key(KeyCode::Home));
        assert_eq!(editor.cursor_position(), pos(2, 1, 2));
        assert!(!editor.textarea.is_selecting());
    }

    #[test]
    fn ctrl_a_selects_beyond_the_u16_line_limit() {
        let content: String = (0..70_000).map(|i| format!("{i}\n")).collect();
        let (_dir, _path, mut editor) = open(&content);
        editor.handle_key(ctrl('a'));
        assert_eq!(editor.cursor_position(), pos(70_000, 6, 70_000));
        editor.handle_key(key(KeyCode::Backspace));
        assert_eq!(editor.textarea.lines(), [""]);
    }

    #[test]
    fn undo_restores_the_text_replaced_after_ctrl_a() {
        let (_dir, _path, mut editor) = open("one\ntwo");
        editor.handle_key(ctrl('a'));
        editor.handle_key(key(KeyCode::Backspace));
        editor.handle_key(ctrl('u'));
        assert_eq!(editor.textarea.lines(), ["one", "two"]);
    }

    #[test]
    fn copy_cut_and_paste_work_on_the_selection() {
        // ^C copies and changes nothing.
        let (_dir, _path, mut editor) = open("one\ntwo");
        editor.handle_key(ctrl('a'));
        editor.handle_key(ctrl('c'));
        assert_eq!(editor.textarea.lines(), ["one", "two"]);
        assert!(!editor.is_modified());
        assert_eq!(editor.textarea.yank_text(), "one\ntwo");

        // ^X cuts everything, ^Y pastes it back.
        editor.handle_key(ctrl('a'));
        editor.handle_key(ctrl('x'));
        assert_eq!(editor.textarea.lines(), [""]);
        assert!(editor.is_modified());
        editor.handle_key(ctrl('y'));
        assert_eq!(editor.textarea.lines(), ["one", "two"]);

        // ^Y on a selection replaces it with the yanked text.
        editor.handle_key(key(KeyCode::Home));
        editor.handle_key(key(KeyCode::Char('!')));
        editor.handle_key(ctrl('a'));
        editor.handle_key(ctrl('y'));
        assert_eq!(editor.textarea.lines(), ["one", "two"]);
    }

    #[test]
    fn only_copy_and_cut_hand_text_to_the_system_clipboard() {
        let (_dir, _path, mut editor) = open("one\ntwo");
        // Nothing selected: nothing copied.
        editor.handle_key(ctrl('c'));
        editor.handle_key(ctrl('x'));
        assert_eq!(editor.take_copied(), None);
        assert_eq!(editor.textarea.lines(), ["one", "two"]);

        editor.handle_key(ctrl('a'));
        editor.handle_key(ctrl('c'));
        assert_eq!(editor.take_copied().as_deref(), Some("one\ntwo"));
        assert_eq!(editor.take_copied(), None, "taken once");

        // Selecting "two" from the end of the file and cutting it.
        editor.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        editor.handle_key(ctrl('x'));
        assert_eq!(editor.take_copied().as_deref(), Some("\ntwo"));
        assert_eq!(editor.textarea.lines(), ["one"]);

        // ^K yanks for ^Y but leaves the system clipboard alone.
        editor.handle_key(key(KeyCode::Home));
        editor.handle_key(ctrl('k'));
        assert_eq!(editor.textarea.yank_text(), "one");
        assert_eq!(editor.take_copied(), None);
    }

    #[test]
    fn reload_keeps_the_copied_text() {
        let (_dir, _path, mut editor) = open("one\ntwo");
        editor.handle_key(ctrl('a'));
        editor.handle_key(ctrl('c'));
        assert!(editor.reload());
        assert_eq!(editor.textarea.yank_text(), "one\ntwo");
    }

    #[test]
    fn ctrl_a_in_the_search_only_edits_the_search_field() {
        let (_dir, _path, mut editor) = open("one\ntwo\n");
        editor.handle_key(key(KeyCode::Down));
        editor.handle_key(ctrl('g'));
        type_text(&mut editor, "tw");
        editor.handle_key(ctrl('a'));
        assert_eq!(editor.keymap_mode(), Mode::Search);
        assert!(
            !editor.textarea.is_selecting(),
            "nothing selected in the doc"
        );
        assert_eq!(editor.textarea.lines(), ["one", "two"]);
        assert_eq!(editor.cursor_position(), pos(2, 1, 2));
        assert_eq!(search_query(&editor), Some("tw"));
        // Ctrl+A moved to the start of the search field.
        type_text(&mut editor, "x");
        assert_eq!(search_query(&editor), Some("xtw"));
        assert!(!editor.is_modified());
    }

    #[test]
    fn opening_the_search_cancels_the_selection() {
        let (_dir, _path, mut editor) = open("one\ntwo\n");
        editor.handle_key(ctrl('a'));
        editor.handle_key(ctrl('g'));
        assert!(!editor.textarea.is_selecting());
        type_text(&mut editor, "one");
        editor.handle_key(key(KeyCode::Enter));
        editor.handle_key(key(KeyCode::Esc));
        assert!(!editor.textarea.is_selecting());
        type_text(&mut editor, "x");
        assert_eq!(editor.textarea.lines(), ["xone", "two"], "nothing replaced");
    }

    #[test]
    fn ctrl_a_does_nothing_in_the_popups() {
        let (_dir, path, mut editor) = open("abc");
        type_text(&mut editor, "x");

        editor.handle_key(key(KeyCode::Esc));
        assert_eq!(editor.handle_key(ctrl('a')), Outcome::Stay);
        assert_eq!(editor.confirm(), Some(Confirm::Close));
        assert!(!editor.textarea.is_selecting());
        editor.handle_key(key(KeyCode::Char('c')));

        fs::write(&path, "disk").unwrap();
        editor.handle_key(key(KeyCode::F(5)));
        assert_eq!(editor.handle_key(ctrl('a')), Outcome::Stay);
        assert_eq!(editor.confirm(), Some(Confirm::Reload));
        assert!(!editor.textarea.is_selecting());
        assert_eq!(editor.textarea.lines(), ["xabc"]);
    }

    fn undo(editor: &mut Editor, times: usize) {
        for _ in 0..times {
            editor.handle_key(ctrl('u'));
        }
    }

    #[test]
    fn undo_back_to_the_start_is_no_change() {
        let (_dir, _path, mut editor) = open("abc\n");
        type_text(&mut editor, "xy");
        editor.handle_key(key(KeyCode::Enter));
        assert!(editor.is_modified());
        undo(&mut editor, 3);
        assert_eq!(editor.textarea.lines(), ["abc"]);
        assert!(!editor.is_modified());
        assert_eq!(editor.handle_key(key(KeyCode::Esc)), Outcome::Close);
        assert_eq!(editor.confirm(), None);
    }

    #[test]
    fn undo_back_to_the_start_reloads_without_asking() {
        let (_dir, path, mut editor) = open("abc");
        type_text(&mut editor, "x");
        undo(&mut editor, 1);
        fs::write(&path, "disk").unwrap();
        editor.handle_key(key(KeyCode::F(5)));
        assert_eq!(editor.confirm(), None);
        assert_eq!(editor.textarea.lines(), ["disk"]);
    }

    #[test]
    fn typing_after_saving_is_modified_again() {
        let (_dir, _path, mut editor) = open("abc");
        type_text(&mut editor, "a");
        assert!(editor.save());
        assert!(!editor.is_modified());
        type_text(&mut editor, "b");
        assert!(editor.is_modified());
    }

    #[test]
    fn undo_and_redo_are_measured_against_the_save_point() {
        let (_dir, _path, mut editor) = open("abc");
        type_text(&mut editor, "a");
        assert!(editor.save());
        type_text(&mut editor, "b");
        undo(&mut editor, 1);
        assert!(!editor.is_modified(), "back at the save point");
        undo(&mut editor, 1);
        assert_eq!(editor.textarea.lines(), ["abc"]);
        assert!(editor.is_modified(), "before the save point = not on disk");
        assert_eq!(editor.handle_key(key(KeyCode::Esc)), Outcome::Stay);
        assert_eq!(editor.confirm(), Some(Confirm::Close));
        editor.handle_key(key(KeyCode::Char('c')));
        editor.handle_key(ctrl('r'));
        assert!(!editor.is_modified(), "redo back to the save point");
    }

    #[test]
    fn unchanged_documents_are_not_modified() {
        for content in ["", "\n", "abc", "one", "one\ntwo", "a\r\nb\r\n", "a\r\nb"] {
            let (_dir, _path, mut editor) = open(content);
            assert!(!editor.is_modified(), "{content:?}");
            assert_eq!(
                editor.handle_key(key(KeyCode::Esc)),
                Outcome::Close,
                "{content:?}"
            );
        }
    }

    #[test]
    fn enter_and_backspace_on_an_empty_file_is_no_change() {
        let (_dir, _path, mut editor) = open("");
        editor.handle_key(key(KeyCode::Enter));
        assert!(editor.is_modified());
        editor.handle_key(key(KeyCode::Backspace));
        assert!(!editor.is_modified());
    }

    #[test]
    fn undoing_a_replaced_selection_is_no_change() {
        let (_dir, _path, mut editor) = open("one\ntwo\n");
        editor.handle_key(ctrl('a'));
        editor.handle_key(key(KeyCode::Backspace));
        assert!(editor.is_modified());
        undo(&mut editor, 1);
        assert!(!editor.is_modified());
    }

    #[test]
    fn reload_makes_the_new_text_the_reference() {
        let (_dir, path, mut editor) = open("abc");
        fs::write(&path, "disk").unwrap();
        editor.handle_key(key(KeyCode::F(5)));
        assert!(!editor.is_modified());
        type_text(&mut editor, "x");
        assert!(editor.is_modified());
        undo(&mut editor, 1);
        assert!(!editor.is_modified());
    }

    #[test]
    fn title_marker_disappears_after_undo() {
        let (_dir, _path, mut editor) = open("abc");
        let title = |editor: &Editor| {
            let line = crate::statusbar::editor_title_line(
                80,
                "a.txt",
                editor.is_modified(),
                editor.cursor_position(),
                &THEME,
            );
            line.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert!(!title(&editor).contains("[+]"));
        type_text(&mut editor, "x");
        assert!(title(&editor).contains("[+]"));
        undo(&mut editor, 1);
        assert!(!title(&editor).contains("[+]"));
    }
}
