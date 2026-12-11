//! State and key handling of the editor search. Uses the `search` feature of
//! `ratatui-textarea`: the search only sets the document's search pattern and
//! moves its cursor, so the document `TextArea` (and its undo history) is
//! never replaced. Contains no drawing code.

use std::time::Instant;

use crossterm::event::KeyEvent;
use ratatui::style::Style;
use ratatui_textarea::{CursorMove, TextArea};
use regex::Regex;

use crate::editor::{MESSAGE_TIMEOUT, Message};
use crate::keymap::{self, Action, Mode};
use crate::statusbar::MessageKind;
use crate::theme;

/// Height of the search box (border, input line, border).
pub const SEARCH_BOX_HEIGHT: u16 = 3;
const MIN_BOX_WIDTH: u16 = 20;
const MAX_BOX_WIDTH: u16 = 60;

pub const INVALID_REGEX: &str = "Invalid regex";
pub const NO_MATCHES: &str = "No matches";

/// How the search input is interpreted; toggled with Tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMode {
    /// Literal text, case-insensitive.
    #[default]
    Text,
    /// Regular expression as typed, case-sensitive.
    Regex,
}

impl SearchMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::Text => Self::Regex,
            Self::Regex => Self::Text,
        }
    }

    /// Short name shown in the search box title.
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Regex => "regex",
        }
    }
}

/// Turns the user's input into the pattern for the text area: in text mode
/// the input is escaped and matched case-insensitively (never invalid), in
/// regex mode it is used unchanged. Empty input gives an empty pattern, which
/// stops the search (a bare "(?i)" would match everywhere).
pub fn build_pattern(input: &str, mode: SearchMode) -> String {
    match mode {
        _ if input.is_empty() => String::new(),
        SearchMode::Text => format!("(?i){}", regex::escape(input)),
        SearchMode::Regex => input.to_string(),
    }
}

/// Width of the centered search box: half of `available`, kept between a
/// minimum and a maximum, but never wider than `available`.
pub fn search_box_width(available: u16) -> u16 {
    (available / 2)
        .clamp(MIN_BOX_WIDTH, MAX_BOX_WIDTH)
        .min(available)
}

/// Matches of `pattern` in `lines`, counted like the text area searches:
/// line by line, each match at its start. Returns the total and how many
/// start at or before `cursor` (row, column in characters); right after a
/// jump the cursor is on a match start, so that is its number.
///
/// With overlapping regex matches (e.g. "aa" in "aaaa") a jump can stop at
/// a start `find_iter` does not report; the number is then the one of the
/// last counted match before it.
fn count_matches(lines: &[String], pattern: &Regex, cursor: (usize, usize)) -> (usize, usize) {
    let (row, col) = cursor;
    let mut total = 0;
    let mut up_to_cursor = 0;
    for (i, line) in lines.iter().enumerate() {
        let count = pattern.find_iter(line).count();
        total += count;
        if i < row {
            up_to_cursor += count;
        } else if i == row {
            // Byte offset of the cursor column; past the end = whole line.
            let cursor_byte = line
                .char_indices()
                .nth(col)
                .map_or(line.len(), |(byte, _)| byte);
            up_to_cursor += pattern
                .find_iter(line)
                .take_while(|m| m.start() <= cursor_byte)
                .count();
        }
    }
    (total, up_to_cursor)
}

/// The counter on the search box: all matches and, after a jump, the
/// number of the one under the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MatchCount {
    total: usize,
    current: Option<usize>,
}

/// What the editor should do after a key was handled by the search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchOutcome {
    Stay,
    Close,
}

#[derive(Debug)]
pub struct Search {
    /// Single-line input field.
    field: TextArea<'static>,
    /// The current input compiled; otherwise the previous pattern is active.
    valid: bool,
    /// The input or mode changed since the last jump, so the next forward
    /// jump also accepts a match at the cursor position.
    fresh: bool,
    mode: SearchMode,
    message: Option<Message>,
    /// Matches of the current input; `None` for an empty input or an
    /// invalid regex. Counted when the pattern changes and after a jump:
    /// the document cannot change while the search is open.
    matches: Option<MatchCount>,
}

impl Search {
    /// Opens the search with `last_query` in the field (cursor at its end)
    /// and the remembered `mode`. A non-empty query is applied to `doc` right
    /// away so its matches are highlighted. An invalid regex is only reported
    /// on the first jump, not on opening.
    pub fn new(last_query: &str, mode: SearchMode, doc: &mut TextArea<'_>) -> Self {
        let mut field = TextArea::new(vec![last_query.to_string()]);
        field.set_style(theme::current().search_box);
        field.set_cursor_line_style(Style::default());
        field.move_cursor(CursorMove::End);
        let valid = last_query.is_empty()
            || doc
                .set_search_pattern(build_pattern(last_query, mode))
                .is_ok();
        let mut search = Self {
            field,
            valid,
            fresh: true,
            mode,
            message: None,
            matches: None,
        };
        search.recount(doc);
        search
    }

    /// The counter for the box's bottom border: " 5 " before the first jump,
    /// " 1/5 " after it; `None` without matches (or for an invalid regex).
    pub fn count_label(&self) -> Option<String> {
        match self.matches? {
            MatchCount { total: 0, .. } => None,
            MatchCount {
                total,
                current: Some(current),
            } => Some(format!(" {current}/{total} ")),
            MatchCount { total, .. } => Some(format!(" {total} ")),
        }
    }

    /// Counts the matches of the pattern just set: the total only, the
    /// cursor is not on a match yet.
    fn recount(&mut self, doc: &TextArea<'_>) {
        self.matches = self.count(doc).map(|(total, _)| MatchCount {
            total,
            current: None,
        });
    }

    /// Total and matches up to the cursor, if the input is a valid,
    /// non-empty pattern (an invalid regex leaves the old one active in
    /// `doc`, which must not be counted).
    fn count(&self, doc: &TextArea<'_>) -> Option<(usize, usize)> {
        if self.query().is_empty() || !self.valid {
            return None;
        }
        let pattern = doc.search_pattern()?;
        let cursor = doc.cursor();
        Some(count_matches(doc.lines(), pattern, (cursor.0, cursor.1)))
    }

    pub fn mode(&self) -> SearchMode {
        self.mode
    }

    /// Title of the search box, e.g. "Search [text]".
    pub fn title(&self) -> String {
        format!("Search [{}]", self.mode.label())
    }

    /// The input field, for drawing.
    pub fn field(&self) -> &TextArea<'static> {
        &self.field
    }

    pub fn query(&self) -> &str {
        self.field.lines().first().map_or("", String::as_str)
    }

    pub fn message(&self) -> Option<&Message> {
        self.message.as_ref()
    }

    /// Handles a key press while the search is open. `doc` is the document's
    /// text area; only its search pattern and cursor are changed.
    pub fn handle_key(&mut self, key: KeyEvent, doc: &mut TextArea<'_>) -> SearchOutcome {
        self.message = None;
        match keymap::action_for(Mode::Search, &key) {
            Some(Action::SearchClose) => return SearchOutcome::Close,
            Some(Action::SearchNext) => self.jump(doc, true),
            Some(Action::SearchPrev) => self.jump(doc, false),
            Some(Action::SearchToggleMode) => {
                self.mode = self.mode.toggled();
                self.apply(doc);
            }
            // Other actions (e.g. saving) are handled by the editor.
            Some(_) => {}
            None => self.edit(key, doc),
        }
        SearchOutcome::Stay
    }

    fn jump(&mut self, doc: &mut TextArea<'_>, forward: bool) {
        if self.query().is_empty() {
            return;
        }
        if !self.valid {
            self.show(INVALID_REGEX);
            return;
        }
        let found = if forward {
            doc.search_forward(self.fresh)
        } else {
            doc.search_back(false)
        };
        self.fresh = false;
        if found {
            self.matches = self.count(doc).map(|(total, current)| MatchCount {
                total,
                current: Some(current),
            });
        } else {
            self.show(NO_MATCHES);
        }
    }

    fn edit(&mut self, key: KeyEvent, doc: &mut TextArea<'_>) {
        if keymap::inserts_newline(&key) || !self.field.input(key) {
            return;
        }
        self.apply(doc);
    }

    /// Sets the pattern for the current input and mode on `doc`. An invalid
    /// regex keeps the previous pattern active and shows a message (text
    /// patterns are escaped and always valid).
    fn apply(&mut self, doc: &mut TextArea<'_>) {
        self.fresh = true;
        self.valid = doc
            .set_search_pattern(build_pattern(self.query(), self.mode))
            .is_ok();
        if !self.valid {
            self.show(INVALID_REGEX);
        }
        self.recount(doc);
    }

    fn show(&mut self, text: &str) {
        self.message = Some(Message {
            text: text.to_string(),
            kind: MessageKind::Error,
            shown_at: Instant::now(),
        });
    }

    /// When the current message expires, if there is one.
    pub fn deadline(&self) -> Option<Instant> {
        self.message.as_ref().map(|m| m.shown_at + MESSAGE_TIMEOUT)
    }

    /// Removes the message once it has expired at `now`.
    pub fn tick(&mut self, now: Instant) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.message = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::time::Duration;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn type_text(search: &mut Search, doc: &mut TextArea<'_>, text: &str) {
        for c in text.chars() {
            assert_eq!(
                search.handle_key(key(KeyCode::Char(c)), doc),
                SearchOutcome::Stay
            );
        }
    }

    fn press(search: &mut Search, doc: &mut TextArea<'_>, code: KeyCode) -> SearchOutcome {
        search.handle_key(key(code), doc)
    }

    fn doc(lines: &[&str]) -> TextArea<'static> {
        TextArea::from(lines.iter().map(|l| l.to_string()))
    }

    fn message(search: &Search) -> Option<&str> {
        search.message().map(|m| m.text.as_str())
    }

    fn pattern(doc: &TextArea<'_>) -> Option<String> {
        doc.search_pattern().map(|r| r.as_str().to_string())
    }

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn matches_are_counted_up_to_the_cursor() {
        let text = lines(&["a x a", "x", "a a a"]);
        let a = Regex::new("a").unwrap();
        assert_eq!(count_matches(&text, &a, (0, 0)), (5, 1), "on the first");
        assert_eq!(count_matches(&text, &a, (0, 1)), (5, 1), "after the first");
        assert_eq!(count_matches(&text, &a, (0, 4)), (5, 2));
        assert_eq!(count_matches(&text, &a, (1, 0)), (5, 2), "line without");
        assert_eq!(count_matches(&text, &a, (2, 2)), (5, 4));
        assert_eq!(count_matches(&text, &a, (2, 99)), (5, 5), "past the end");
        let x = Regex::new("x").unwrap();
        assert_eq!(count_matches(&text, &x, (0, 0)), (2, 0), "before the first");
    }

    #[test]
    fn cursor_columns_are_characters_not_bytes() {
        // "ä" and "😀" take several bytes but one column each.
        let text = lines(&["ä😀a", "a"]);
        let a = Regex::new("a").unwrap();
        assert_eq!(count_matches(&text, &a, (0, 1)), (2, 0));
        assert_eq!(count_matches(&text, &a, (0, 2)), (2, 1), "on the 'a'");
    }

    fn label(search: &Search) -> Option<String> {
        search.count_label()
    }

    #[test]
    fn counter_shows_the_total_then_the_position_and_wraps() {
        let mut doc = doc(&["foo bar foo", "foo", "x foo foo"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        assert_eq!(label(&search).as_deref(), None, "empty input");
        type_text(&mut search, &mut doc, "foo");
        assert_eq!(label(&search).as_deref(), Some(" 5 "));
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(label(&search).as_deref(), Some(" 1/5 "));
        for expected in [" 2/5 ", " 3/5 ", " 4/5 ", " 5/5 ", " 1/5 "] {
            press(&mut search, &mut doc, KeyCode::Enter);
            assert_eq!(label(&search).as_deref(), Some(expected));
        }
        press(&mut search, &mut doc, KeyCode::Up);
        assert_eq!(
            label(&search).as_deref(),
            Some(" 5/5 "),
            "back from the first"
        );
        press(&mut search, &mut doc, KeyCode::Down);
        assert_eq!(label(&search).as_deref(), Some(" 1/5 "));
        // Typing again: a new pattern, the total only.
        press(&mut search, &mut doc, KeyCode::Backspace);
        assert_eq!(
            label(&search).as_deref(),
            Some(" 5 "),
            "\"fo\" matches the same"
        );
        type_text(&mut search, &mut doc, "o b");
        assert_eq!(label(&search).as_deref(), Some(" 1 "));
    }

    #[test]
    fn no_counter_without_matches_or_with_an_invalid_regex() {
        let mut doc = doc(&["abc"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "zz");
        assert_eq!(label(&search).as_deref(), None);
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(label(&search).as_deref(), None);
        assert_eq!(message(&search), Some(NO_MATCHES));

        let mut search = Search::new("", SearchMode::Regex, &mut doc);
        type_text(&mut search, &mut doc, "b");
        assert_eq!(label(&search).as_deref(), Some(" 1 "));
        // "b(" is invalid; the old pattern "b" stays active but is not counted.
        type_text(&mut search, &mut doc, "(");
        assert_eq!(pattern(&doc).as_deref(), Some("b"));
        assert_eq!(label(&search).as_deref(), None);
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(label(&search).as_deref(), None);
        assert_eq!(message(&search), Some(INVALID_REGEX));
    }

    #[test]
    fn mode_switch_and_reopening_count_again() {
        let mut doc = doc(&["A a A"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "A");
        assert_eq!(label(&search).as_deref(), Some(" 3 "), "text ignores case");
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(label(&search).as_deref(), Some(" 1/3 "));
        press(&mut search, &mut doc, KeyCode::Tab);
        assert_eq!(search.mode(), SearchMode::Regex);
        assert_eq!(
            label(&search).as_deref(),
            Some(" 2 "),
            "regex respects case"
        );

        // ^G again with the remembered input: the total only.
        let search = Search::new("a", SearchMode::Text, &mut doc);
        assert_eq!(label(&search).as_deref(), Some(" 3 "));
    }

    #[test]
    fn text_mode_escapes_and_ignores_case() {
        assert_eq!(build_pattern("foo", SearchMode::Text), "(?i)foo");
        assert_eq!(build_pattern("a.b", SearchMode::Text), "(?i)a\\.b");
        assert_eq!(build_pattern("foo(", SearchMode::Text), "(?i)foo\\(");
        assert_eq!(build_pattern("(?i)x", SearchMode::Text), "(?i)\\(\\?i\\)x");
    }

    #[test]
    fn regex_mode_keeps_the_input() {
        assert_eq!(build_pattern("a.b", SearchMode::Regex), "a.b");
        assert_eq!(build_pattern("foo(", SearchMode::Regex), "foo(");
        assert_eq!(build_pattern("(?i)FOO", SearchMode::Regex), "(?i)FOO");
    }

    #[test]
    fn empty_input_stops_the_search() {
        assert_eq!(build_pattern("", SearchMode::Text), "");
        assert_eq!(build_pattern("", SearchMode::Regex), "");
    }

    #[test]
    fn mode_toggles_and_labels() {
        assert_eq!(SearchMode::default(), SearchMode::Text);
        assert_eq!(SearchMode::Text.toggled(), SearchMode::Regex);
        assert_eq!(SearchMode::Regex.toggled(), SearchMode::Text);
        assert_eq!(SearchMode::Text.label(), "text");
        assert_eq!(SearchMode::Regex.label(), "regex");
    }

    #[test]
    fn box_width_is_half_within_limits() {
        assert_eq!(search_box_width(0), 0);
        assert_eq!(search_box_width(10), 10);
        assert_eq!(search_box_width(40), 20);
        assert_eq!(search_box_width(100), 50);
        assert_eq!(search_box_width(200), 60);
        for available in 0..=300 {
            assert!(search_box_width(available) <= available);
        }
    }

    #[test]
    fn typing_sets_the_pattern_without_moving_the_cursor() {
        let mut doc = doc(&["one", "Two", "three"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "two");
        assert_eq!(search.query(), "two");
        assert_eq!(doc.search_pattern().map(|r| r.as_str()), Some("(?i)two"));
        assert_eq!(doc.cursor(), (0, 0));
        assert_eq!(message(&search), None);
    }

    #[test]
    fn j_and_k_are_search_text() {
        let mut doc = doc(&["jk"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "jk");
        assert_eq!(search.query(), "jk");
        assert_eq!(doc.cursor(), (0, 0));
    }

    #[test]
    fn first_enter_counts_the_cursor_position_later_ones_move_on() {
        let mut doc = doc(&["foo x", "foo"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "foo");
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (0, 0), "match at the cursor counts");
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (1, 0));
        press(&mut search, &mut doc, KeyCode::Down);
        assert_eq!(doc.cursor(), (0, 0), "wraps around at the end");

        // Editing the query makes the cursor position count again.
        type_text(&mut search, &mut doc, "x");
        press(&mut search, &mut doc, KeyCode::Backspace);
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (0, 0));
    }

    #[test]
    fn up_goes_back_and_wraps_around() {
        let mut doc = doc(&["foo", "bar", "foo"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "foo");
        press(&mut search, &mut doc, KeyCode::Up);
        assert_eq!(doc.cursor(), (2, 0), "wraps around at the start");
        press(&mut search, &mut doc, KeyCode::Up);
        assert_eq!(doc.cursor(), (0, 0));
    }

    #[test]
    fn enter_with_empty_input_does_nothing() {
        let mut doc = doc(&["abc"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        press(&mut search, &mut doc, KeyCode::Enter);
        press(&mut search, &mut doc, KeyCode::Down);
        assert_eq!(doc.cursor(), (0, 0));
        assert_eq!(message(&search), None);
        assert!(doc.search_pattern().is_none());

        // Deleting the whole input stops the search again.
        type_text(&mut search, &mut doc, "b");
        press(&mut search, &mut doc, KeyCode::Backspace);
        assert!(doc.search_pattern().is_none());
    }

    #[test]
    fn text_mode_matches_literally() {
        let mut doc = doc(&["axb", "A.B"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "a.b");
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (1, 0), "'.' is literal, case is ignored");

        // Regex syntax is just text here and never invalid.
        let mut doc = self::doc(&["x", "call foo("]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "foo(");
        assert_eq!(message(&search), None);
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (1, 5));
        assert_eq!(message(&search), None);
    }

    #[test]
    fn regex_mode_is_case_sensitive() {
        let mut doc = doc(&["HELLO", "hallo"]);
        let mut search = Search::new("", SearchMode::Regex, &mut doc);
        type_text(&mut search, &mut doc, "h.llo");
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (1, 0));
    }

    #[test]
    fn invalid_regex_keeps_the_previous_pattern() {
        let mut doc = doc(&["a(b", "ab"]);
        let mut search = Search::new("", SearchMode::Regex, &mut doc);
        type_text(&mut search, &mut doc, "a");
        type_text(&mut search, &mut doc, "(");
        assert_eq!(message(&search), Some(INVALID_REGEX));
        assert_eq!(pattern(&doc).as_deref(), Some("a"));

        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(message(&search), Some(INVALID_REGEX));
        assert_eq!(doc.cursor(), (0, 0), "no jump with an invalid regex");

        // Escaping the paren makes it valid again.
        press(&mut search, &mut doc, KeyCode::Backspace);
        type_text(&mut search, &mut doc, "\\(");
        assert_eq!(message(&search), None);
        assert_eq!(doc.search_pattern().map(|r| r.as_str()), Some("a\\("));
    }

    #[test]
    fn missing_match_shows_a_message() {
        let mut doc = doc(&["abc"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "zzz");
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(message(&search), Some(NO_MATCHES));
        press(&mut search, &mut doc, KeyCode::Up);
        assert_eq!(message(&search), Some(NO_MATCHES));
        assert_eq!(doc.cursor(), (0, 0));
    }

    #[test]
    fn keys_never_change_the_document() {
        let mut doc = doc(&["abc", "def"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "xyz");
        for code in [
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Tab,
            KeyCode::Left,
            KeyCode::Enter,
        ] {
            press(&mut search, &mut doc, code);
        }
        assert_eq!(search.query(), "xy", "Tab inserts nothing");
        let ctrl_m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL);
        search.handle_key(ctrl_m, &mut doc);
        assert_eq!(doc.lines(), ["abc", "def"]);
        assert_eq!(search.field().lines().len(), 1, "no newline in the field");
    }

    #[test]
    fn tab_toggles_the_mode_and_reapplies_the_pattern() {
        let mut doc = doc(&["a.b axb", "x"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        assert_eq!(search.title(), "Search [text]");
        type_text(&mut search, &mut doc, "a.b");
        assert_eq!(pattern(&doc).as_deref(), Some("(?i)a\\.b"));
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (0, 0));

        press(&mut search, &mut doc, KeyCode::Tab);
        assert_eq!(search.mode(), SearchMode::Regex);
        assert_eq!(search.title(), "Search [regex]");
        assert_eq!(pattern(&doc).as_deref(), Some("a.b"), "applied at once");
        // Tab makes the search fresh again: the match at the cursor counts.
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (0, 0));
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(doc.cursor(), (0, 4), "'.' now matches any char");

        press(&mut search, &mut doc, KeyCode::Tab);
        assert_eq!(search.mode(), SearchMode::Text);
        assert_eq!(search.title(), "Search [text]");
        assert_eq!(pattern(&doc).as_deref(), Some("(?i)a\\.b"));
    }

    #[test]
    fn tab_into_regex_with_invalid_input() {
        let mut doc = doc(&["a(b"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "a(");
        assert_eq!(message(&search), None, "valid as text");

        press(&mut search, &mut doc, KeyCode::Tab);
        assert_eq!(message(&search), Some(INVALID_REGEX));
        assert_eq!(
            pattern(&doc).as_deref(),
            Some("(?i)a\\("),
            "old pattern stays"
        );
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(message(&search), Some(INVALID_REGEX));

        press(&mut search, &mut doc, KeyCode::Tab);
        assert_eq!(message(&search), None);
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(message(&search), None, "valid again as text");
        assert_eq!(doc.cursor(), (0, 0));
    }

    #[test]
    fn last_query_is_restored_and_highlighted() {
        let mut doc = doc(&["foo", "bar"]);
        let mut search = Search::new("Foo", SearchMode::Text, &mut doc);
        assert_eq!(search.query(), "Foo");
        assert_eq!(doc.search_pattern().map(|r| r.as_str()), Some("(?i)Foo"));
        assert_eq!(message(&search), None);

        // The cursor is at the end of the field: typing appends.
        type_text(&mut search, &mut doc, "!");
        assert_eq!(search.query(), "Foo!");
    }

    #[test]
    fn empty_last_query_sets_no_pattern() {
        let mut doc = doc(&["foo"]);
        let search = Search::new("", SearchMode::Text, &mut doc);
        assert_eq!(search.query(), "");
        assert!(doc.search_pattern().is_none());
    }

    #[test]
    fn restored_regex_mode_uses_the_input_unchanged() {
        let mut doc = doc(&["axb"]);
        let search = Search::new("a.b", SearchMode::Regex, &mut doc);
        assert_eq!(search.mode(), SearchMode::Regex);
        assert_eq!(search.title(), "Search [regex]");
        assert_eq!(pattern(&doc).as_deref(), Some("a.b"));
    }

    #[test]
    fn invalid_last_query_is_reported_on_the_first_jump() {
        let mut doc = doc(&["a(b"]);
        let mut search = Search::new("a(", SearchMode::Regex, &mut doc);
        assert_eq!(search.query(), "a(");
        assert_eq!(message(&search), None, "no message on opening");
        assert!(doc.search_pattern().is_none());
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(message(&search), Some(INVALID_REGEX));
        assert_eq!(doc.cursor(), (0, 0));
    }

    #[test]
    fn esc_closes() {
        let mut doc = doc(&["abc"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        assert_eq!(
            press(&mut search, &mut doc, KeyCode::Esc),
            SearchOutcome::Close
        );
    }

    #[test]
    fn message_disappears_on_key_or_timeout() {
        let mut doc = doc(&["abc"]);
        let mut search = Search::new("", SearchMode::Text, &mut doc);
        type_text(&mut search, &mut doc, "zzz");
        press(&mut search, &mut doc, KeyCode::Enter);
        assert_eq!(message(&search), Some(NO_MATCHES));
        press(&mut search, &mut doc, KeyCode::Left);
        assert_eq!(message(&search), None);

        press(&mut search, &mut doc, KeyCode::Enter);
        let shown = search.message().map(|m| m.shown_at).unwrap();
        assert_eq!(search.deadline(), Some(shown + MESSAGE_TIMEOUT));
        search.tick(shown + MESSAGE_TIMEOUT - Duration::from_millis(1));
        assert!(search.message().is_some());
        search.tick(shown + MESSAGE_TIMEOUT);
        assert!(search.message().is_none());
        assert_eq!(search.deadline(), None);
    }
}
