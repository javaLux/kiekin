//! State of the directory filter in the viewer's file list ("/"). The filter
//! is a view on the listed entries: it never changes `App::entries`, it only
//! decides which of them are shown (`filter_view`). Uses the same input
//! widget, modes and messages as the editor search (`search.rs`). Contains no
//! drawing code.

use std::path::PathBuf;

use crossterm::event::KeyEvent;
use ratatui::style::Style;
use ratatui_textarea::{CursorMove, TextArea};
use regex::{Regex, RegexBuilder};

use crate::app::Entry;
use crate::keymap;
use crate::search::{INVALID_REGEX, NO_MATCHES, SEARCH_BOX_HEIGHT, SearchMode, build_pattern};
use crate::theme;

/// Height of the filter box below the file list (border, input, border).
pub const FILTER_BOX_HEIGHT: u16 = SEARCH_BOX_HEIGHT;

/// Compiles the filter input. Empty input means no filter (`None`). Text mode
/// is a case-insensitive substring match (escaped, never invalid); regex mode
/// uses the input as typed, case-insensitive and unanchored (`^`/`$` work).
pub fn compile(input: &str, mode: SearchMode) -> Result<Option<Regex>, regex::Error> {
    if input.is_empty() {
        return Ok(None);
    }
    let regex = match mode {
        SearchMode::Text => Regex::new(&build_pattern(input, mode))?,
        SearchMode::Regex => RegexBuilder::new(input).case_insensitive(true).build()?,
    };
    Ok(Some(regex))
}

/// Indices of the `entries` the filter lets through, in their order; all of
/// them without a filter. The only place where the name filter is applied.
pub fn filter_view(entries: &[Entry], filter: Option<&Filter>) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| filter.is_none_or(|f| f.matches(&entry.name)))
        .map(|(index, _)| index)
        .collect()
}

/// Match counter for the filter box's border, e.g. " 3/120 ".
pub fn count_label(matches: usize, total: usize) -> String {
    format!(" {matches}/{total} ")
}

/// Empty input field, styled like the editor's search field. Also used by
/// the name field (`prompt.rs`).
pub fn new_field() -> TextArea<'static> {
    let mut field = TextArea::default();
    field.set_style(theme::current().search_box);
    field.set_cursor_line_style(Style::default());
    field
}

#[derive(Debug)]
pub struct Filter {
    /// Single-line input field.
    field: TextArea<'static>,
    mode: SearchMode,
    /// The field takes the keys ("/" until Enter). Afterwards the filter
    /// stays applied and the list keys work on the filtered list.
    editing: bool,
    /// Matcher of the last valid input; `None`: no filter (empty input).
    matcher: Option<Regex>,
    /// The current input compiles; otherwise `matcher` is the previous one.
    valid: bool,
    /// Entry selected in the full list when the filter was opened; Esc
    /// selects it again.
    restore: Option<PathBuf>,
}

impl Filter {
    /// An empty filter in `mode`, taking keys. `restore` is the current
    /// selection of the full list.
    pub fn new(mode: SearchMode, restore: Option<PathBuf>) -> Self {
        Self {
            field: new_field(),
            mode,
            editing: true,
            matcher: None,
            valid: true,
            restore,
        }
    }

    pub fn mode(&self) -> SearchMode {
        self.mode
    }

    pub fn is_editing(&self) -> bool {
        self.editing
    }

    pub fn is_valid(&self) -> bool {
        self.valid
    }

    pub fn restore(&self) -> Option<&PathBuf> {
        self.restore.as_ref()
    }

    /// Title of the filter box, e.g. "Filter [text]".
    pub fn title(&self) -> String {
        format!("Filter [{}]", self.mode.label())
    }

    /// The input field, for drawing while editing.
    pub fn field(&self) -> &TextArea<'static> {
        &self.field
    }

    pub fn query(&self) -> &str {
        self.field.lines().first().map_or("", String::as_str)
    }

    /// Whether an entry called `name` is listed (always without a filter).
    pub fn matches(&self, name: &str) -> bool {
        self.matcher.as_ref().is_none_or(|re| re.is_match(name))
    }

    /// Whether the filter leaves anything out (the input is not empty).
    pub fn is_active(&self) -> bool {
        self.matcher.is_some()
    }

    /// Message for the bottom of the filter box: an invalid regex, or no
    /// match among the entries (`matches` = number of entries listed).
    pub fn message(&self, matches: usize) -> Option<&'static str> {
        if !self.valid {
            Some(INVALID_REGEX)
        } else if self.is_active() && matches == 0 {
            Some(NO_MATCHES)
        } else {
            None
        }
    }

    /// Makes the field take keys again, with the input kept (cursor at its
    /// end).
    pub fn edit(&mut self) {
        self.editing = true;
        self.field.move_cursor(CursorMove::End);
    }

    /// Stops taking keys; the filter stays applied.
    pub fn stop_editing(&mut self) {
        self.editing = false;
    }

    /// Passes an unbound key to the field. Returns whether the input changed
    /// (then the matcher is updated). Line breaks are dropped.
    pub fn input(&mut self, key: KeyEvent) -> bool {
        if keymap::inserts_newline(&key) || !self.field.input(key) {
            return false;
        }
        self.recompile();
        true
    }

    /// Empties the field (no filter).
    pub fn clear(&mut self) {
        self.field = new_field();
        self.recompile();
    }

    /// Switches between text and regex and applies the input again.
    pub fn toggle_mode(&mut self) {
        self.mode = self.mode.toggled();
        self.recompile();
    }

    /// Compiles the input. An invalid regex keeps the previous matcher, so
    /// the list does not change while e.g. "(" is being typed.
    fn recompile(&mut self) {
        match compile(self.query(), self.mode) {
            Ok(matcher) => {
                self.matcher = matcher;
                self.valid = true;
            }
            Err(_) => self.valid = false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    fn type_text(filter: &mut Filter, text: &str) {
        for c in text.chars() {
            assert!(filter.input(KeyEvent::from(KeyCode::Char(c))), "{c:?}");
        }
    }

    fn matches(input: &str, mode: SearchMode, name: &str) -> bool {
        compile(input, mode)
            .unwrap()
            .is_none_or(|re| re.is_match(name))
    }

    fn entries(names: &[&str]) -> Vec<Entry> {
        names
            .iter()
            .map(|name| Entry {
                name: name.to_string(),
                path: PathBuf::from("/d").join(name),
                is_dir: false,
            })
            .collect()
    }

    #[test]
    fn empty_input_is_no_filter() {
        for mode in [SearchMode::Text, SearchMode::Regex] {
            assert!(compile("", mode).unwrap().is_none());
        }
    }

    #[test]
    fn text_mode_is_a_case_insensitive_substring() {
        assert!(matches("main", SearchMode::Text, "Main.rs"));
        assert!(matches("N.R", SearchMode::Text, "main.rs"));
        assert!(
            !matches("n.r", SearchMode::Text, "mainxrs"),
            "'.' is literal"
        );
        assert!(matches("(", SearchMode::Text, "a(b"), "never invalid");
        assert!(
            !matches("^m", SearchMode::Text, "main.rs"),
            "'^' is literal"
        );
        assert!(matches("ä", SearchMode::Text, "Ärger"));
    }

    #[test]
    fn regex_mode_is_case_insensitive_and_unanchored() {
        assert!(matches("n.r", SearchMode::Regex, "MAINXRS"));
        assert!(matches("^ma", SearchMode::Regex, "Main.rs"));
        assert!(!matches("^ain", SearchMode::Regex, "main.rs"));
        assert!(matches("\\.RS$", SearchMode::Regex, "main.rs"));
        assert!(!matches("\\.r$", SearchMode::Regex, "main.rs"));
        assert!(compile("(", SearchMode::Regex).is_err());
        assert!(compile("[", SearchMode::Regex).is_err());
    }

    #[test]
    fn filter_view_keeps_the_order_and_only_looks_at_names() {
        let list = entries(&["alpha", "Beta", "gamma", "delta"]);
        assert_eq!(filter_view(&list, None), [0, 1, 2, 3]);
        let mut filter = Filter::new(SearchMode::Text, None);
        assert_eq!(filter_view(&list, Some(&filter)), [0, 1, 2, 3]);
        type_text(&mut filter, "ta");
        assert_eq!(filter_view(&list, Some(&filter)), [1, 3]);
        // The path ("/d/…") is not matched.
        filter.clear();
        type_text(&mut filter, "d/");
        assert!(filter_view(&list, Some(&filter)).is_empty());
    }

    #[test]
    fn new_filter_takes_keys_and_filters_nothing() {
        let filter = Filter::new(SearchMode::Regex, Some(PathBuf::from("/d/x")));
        assert!(filter.is_editing());
        assert!(!filter.is_active());
        assert!(filter.is_valid());
        assert_eq!(filter.query(), "");
        assert_eq!(filter.mode(), SearchMode::Regex);
        assert_eq!(filter.title(), "Filter [regex]");
        assert_eq!(filter.restore(), Some(&PathBuf::from("/d/x")));
        assert_eq!(filter.message(0), None);
    }

    #[test]
    fn invalid_regex_keeps_the_previous_matcher() {
        let mut filter = Filter::new(SearchMode::Regex, None);
        type_text(&mut filter, "a");
        assert!(filter.matches("xa") && !filter.matches("xb"));
        type_text(&mut filter, "(");
        assert!(!filter.is_valid());
        assert_eq!(filter.message(5), Some(INVALID_REGEX));
        assert!(filter.matches("xa") && !filter.matches("xb"), "old matcher");
        type_text(&mut filter, "b)");
        assert!(filter.is_valid());
        assert!(filter.matches("ab") && !filter.matches("xa"));
    }

    #[test]
    fn tab_into_regex_with_invalid_input_and_back() {
        let mut filter = Filter::new(SearchMode::Text, None);
        type_text(&mut filter, "a(");
        assert!(filter.is_valid());
        assert!(filter.matches("A(b"));
        filter.toggle_mode();
        assert_eq!(filter.mode(), SearchMode::Regex);
        assert!(!filter.is_valid());
        assert!(filter.matches("A(b"), "text matcher stays");
        filter.toggle_mode();
        assert!(filter.is_valid());
        assert_eq!(filter.title(), "Filter [text]");
    }

    #[test]
    fn no_matches_only_with_a_filter() {
        let mut filter = Filter::new(SearchMode::Text, None);
        assert_eq!(filter.message(0), None, "empty input");
        type_text(&mut filter, "zzz");
        assert_eq!(filter.message(0), Some(NO_MATCHES));
        assert_eq!(filter.message(1), None);
    }

    #[test]
    fn clear_empties_the_field() {
        let mut filter = Filter::new(SearchMode::Regex, None);
        type_text(&mut filter, "(");
        filter.clear();
        assert_eq!(filter.query(), "");
        assert!(filter.is_valid());
        assert!(!filter.is_active());
        assert_eq!(filter.mode(), SearchMode::Regex, "mode stays");
    }

    #[test]
    fn line_breaks_and_cursor_moves_do_not_change_the_input() {
        let mut filter = Filter::new(SearchMode::Text, None);
        type_text(&mut filter, "ab");
        assert!(!filter.input(KeyEvent::from(KeyCode::Enter)));
        assert!(!filter.input(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL)));
        assert!(!filter.input(KeyEvent::from(KeyCode::Left)));
        assert_eq!(filter.field().lines().len(), 1);
        assert!(filter.input(KeyEvent::from(KeyCode::Backspace)));
        assert_eq!(filter.query(), "b");
    }

    #[test]
    fn editing_again_keeps_the_input() {
        let mut filter = Filter::new(SearchMode::Text, None);
        type_text(&mut filter, "ab");
        filter.stop_editing();
        assert!(!filter.is_editing());
        assert!(filter.is_active());
        filter.edit();
        assert!(filter.is_editing());
        type_text(&mut filter, "c");
        assert_eq!(filter.query(), "abc");
    }

    #[test]
    fn counter_label() {
        assert_eq!(count_label(3, 120), " 3/120 ");
        assert_eq!(count_label(0, 0), " 0/0 ");
    }
}
