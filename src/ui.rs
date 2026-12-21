//! Rendering of the application state. Contains no navigation logic.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph};

use unicode_width::UnicodeWidthStr;

use crate::app::{
    App, Focus, NO_BOOKMARKS, NO_PLACES, Places, Preview, QUIT_QUESTION, Screen,
    clamp_scroll_offset, empty_label, hidden_label, position_label,
};
use crate::editor::{Confirm, Editor};
use crate::filter::{FILTER_BOX_HEIGHT, Filter, count_label};
use crate::gitstatus::Tone;
use crate::help::{HelpPage, header_style, key_column_width, row_style};
use crate::keymap::{self, Mode};
use crate::prompt::{NameInput, Prompt};
use crate::search::{SEARCH_BOX_HEIGHT, Search, search_box_width};
use crate::statusbar::{
    Badge, LOADING, Lead, MessageKind, ProgressLabel, StatusInfo, editor_title_line, help_line,
    status_line, truncate_left,
};
use crate::theme;

/// Spaces between the key column and the description on the help page.
const HELP_COLUMN_GAP: usize = 2;

pub fn render(frame: &mut Frame, app: &App, list_states: &mut ListStates) {
    if let Some(help) = &app.help {
        render_help_page(frame, help);
        return;
    }
    match &app.screen {
        Screen::Viewer => render_viewer(frame, app, list_states),
        Screen::Editor(editor) => render_editor(frame, editor),
    }
}

/// Splits off the bottom row (status bar / hint line) shared by all screens.
fn split_bottom_line(area: Rect) -> [Rect; 2] {
    Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area)
}

/// Hint line of a full-screen view (editor, help page): the hints of `mode`,
/// or `message` instead.
fn render_help_line(
    frame: &mut Frame,
    area: Rect,
    mode: Mode,
    message: Option<(&str, MessageKind)>,
) {
    frame.render_widget(
        help_line(
            usize::from(area.width),
            &keymap::hints(mode),
            message,
            theme::current(),
        ),
        area,
    );
}

fn render_viewer(frame: &mut Frame, app: &App, list_states: &mut ListStates) {
    let [main, status] = split_bottom_line(frame.area());
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)]).areas(main);

    // The filter box or the name field gets its own rows below the list, so
    // the list frame keeps its path title and hidden marker.
    let box_height = if app.bottom_box_shown() {
        FILTER_BOX_HEIGHT
    } else {
        0
    };
    let [list_area, box_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(box_height)]).areas(left);

    render_list(frame, app, list_states, list_area);
    // The name field covers an applied filter's box while it is open; the
    // filter stays in effect.
    if let Some(Prompt::Name(input)) = &app.prompt {
        render_name_input(frame, input, box_area);
    } else if let Some(filter) = &app.filter {
        render_filter(frame, app, filter, box_area);
    }
    render_preview(frame, app, right);
    render_status(frame, app, status);
}

/// Filter box below the file list: mode in the title, match counter on the
/// right, "Invalid regex" / "No matches" on the bottom border. While typing
/// it shows the input widget (with cursor), afterwards just the text.
fn render_filter(frame: &mut Frame, app: &App, filter: &Filter, area: Rect) {
    let matches = app.visible_len();
    let mut block = Block::bordered()
        .title(format!(" {} ", filter.title()))
        .title(Line::raw(count_label(matches, app.entries.len())).right_aligned())
        .style(theme::current().search_box);
    if let Some(message) = filter.message(matches) {
        block = block.title_bottom(Line::styled(
            format!(" {message} "),
            theme::current().input_note,
        ));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if filter.is_editing() {
        frame.render_widget(filter.field(), inner);
    } else {
        frame.render_widget(Line::raw(filter.query()), inner);
    }
}

/// Name field below the file list (new file, new directory, rename): the
/// purpose in the title, a note (separator for several names, old name not
/// UTF-8) on the bottom border.
fn render_name_input(frame: &mut Frame, input: &NameInput, area: Rect) {
    let mut block = Block::bordered()
        .title(format!(" {} ", input.title()))
        .style(theme::current().search_box);
    if let Some(note) = input.note() {
        block = block.title_bottom(Line::styled(
            format!(" {note} "),
            theme::current().input_note,
        ));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(input.field(), inner);
}

/// Bordered block of a viewer pane; the pane with the focus gets the
/// highlighted border. Only the border cells change, the titles keep their
/// own styles.
fn pane_block(app: &App, pane: Focus) -> Block<'static> {
    let style = if app.focus == pane {
        theme::current().focus_border
    } else {
        Style::new()
    };
    Block::bordered().border_style(style)
}

/// Bottom bar: file info of the selected entry (or a status message) on the
/// left, key help on the right.
fn render_status(frame: &mut Frame, app: &App, area: Rect) {
    let info = match (&app.prompt, &app.status_message) {
        (Some(Prompt::ConfirmDelete(question)), _) => {
            let (prefix, name, suffix) = question.parts();
            StatusInfo::Question {
                prefix,
                name: name.to_string(),
                suffix,
            }
        }
        (Some(Prompt::ConfirmQuit), _) => StatusInfo::Question {
            prefix: QUIT_QUESTION.to_string(),
            name: String::new(),
            suffix: String::new(),
        },
        (_, Some(message)) => StatusInfo::Message(message.text.clone(), message.kind),
        (_, None) => StatusInfo::from(&app.info),
    };
    let mode = app.current_mode();
    let mut hints = keymap::hints(mode);
    if mode == Mode::ViewerList {
        // In front of "q quit · F1 help".
        let mut extra = if app.paste_running() {
            keymap::transfer_hints()
        } else if app.clipboard.is_some() {
            keymap::clipboard_hints()
        } else {
            Vec::new()
        };
        extra.append(&mut hints);
        hints = extra;
    }
    let progress = app
        .paste_progress(Instant::now())
        .map(|progress| Lead::Progress(ProgressLabel::new(progress, app.paste_cancelling())));
    let lead = progress.or_else(|| {
        app.clipboard.as_ref().map(|clip| {
            let (prefix, name, suffix) = clip.label();
            Lead::Badge(Badge {
                prefix,
                name,
                suffix,
            })
        })
    });
    let line = status_line(
        usize::from(area.width),
        lead.as_ref(),
        &info,
        &hints,
        theme::current(),
    );
    frame.render_widget(line, area);
}

/// Full-screen editor: title line, text area, help line; plus the
/// confirmation popup when closing with unsaved changes.
fn render_editor(frame: &mut Frame, editor: &Editor) {
    // The search box takes its own rows (the text area shrinks) instead of
    // covering document text; the widget scrolls to keep the cursor visible.
    let search_height = if editor.search().is_some() {
        SEARCH_BOX_HEIGHT
    } else {
        0
    };
    let [main, help] = split_bottom_line(frame.area());
    let [title, search_row, body] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(search_height),
        Constraint::Min(0),
    ])
    .areas(main);

    let path = editor.path.display().to_string();
    frame.render_widget(
        editor_title_line(
            usize::from(title.width),
            &path,
            editor.is_modified(),
            editor.cursor_position(),
            theme::current(),
        ),
        title,
    );
    frame.render_widget(&editor.textarea, body);
    if let Some(search) = editor.search() {
        render_search(frame, search, search_row);
    }

    let message = editor.message().map(|m| (m.text.as_str(), m.kind));
    render_help_line(frame, help, editor.keymap_mode(), message);

    match editor.confirm() {
        Some(Confirm::Close) => render_confirm_popup(
            frame,
            body,
            " Close editor ",
            "Unsaved changes.",
            Mode::ConfirmClose,
        ),
        Some(Confirm::Reload) => render_confirm_popup(
            frame,
            body,
            " Reload from disk? ",
            "Unsaved changes will be lost.",
            Mode::ConfirmReload,
        ),
        None => {}
    }
}

/// Search box centered in `area` with its message on the bottom border.
fn render_search(frame: &mut Frame, search: &Search, area: Rect) {
    let rect = centered(area, search_box_width(area.width), area.height);
    let mut block = Block::bordered()
        .title(format!(" {} ", search.title()))
        .style(theme::current().search_box);
    if let Some(message) = search.message() {
        block = block.title_bottom(Line::styled(
            format!(" {} ", message.text),
            theme::current().input_note,
        ));
    }
    // Match counter on the right ("5", after a jump "1/5"); never together
    // with a message, which only comes without matches.
    if let Some(label) = search.count_label() {
        block = block.title_bottom(Line::raw(label).right_aligned());
    }
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(search.field(), inner);
}

/// Centered confirmation popup with `title`, a line of `text` and the
/// choices of `mode` from the keymap.
fn render_confirm_popup(frame: &mut Frame, area: Rect, title: &str, text: &str, mode: Mode) {
    let choices = keymap::own_entries(mode)
        .iter()
        .map(|(key, description)| format!("{key} {description}"))
        .collect::<Vec<_>>()
        .join(" · ");
    let lines = vec![Line::raw(text), Line::raw(""), Line::raw(choices)];
    let content_width = lines.iter().map(Line::width).max().unwrap_or(0);
    // Content plus border and one space of padding on each side; at least
    // as wide as the title plus the corners.
    let width = (content_width + 4).max(title.width() + 2);
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let popup = centered(area, width, height);

    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines)
            .centered()
            .style(theme::current().popup)
            .block(Block::bordered().title(title).style(theme::current().popup)),
        popup,
    );
}

/// Full-screen help page: framed table "Key | Description" of the mode it was
/// opened from, with the help page's own hint line at the bottom.
fn render_help_page(frame: &mut Frame, page: &HelpPage) {
    let [main, hints] = split_bottom_line(frame.area());
    render_help_line(frame, hints, Mode::Help, None);

    let theme = theme::current();
    let items = page.items();
    let mut block = Block::bordered()
        .title(format!(" Help – {} ", page.mode().title()))
        .style(theme.help_frame);
    let inner = block.inner(main);
    let [header, rows] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);

    // Clamped here too, so a terminal that got taller never shows a page
    // scrolled past its end.
    let visible = usize::from(rows.height);
    let offset = clamp_scroll_offset(page.offset(), items.len(), visible);
    if let Some(position) = position_label(offset, visible, items.len()) {
        block = block.title_bottom(Line::styled(position, theme.help_more).right_aligned());
    }
    frame.render_widget(block, main);

    let key_width = key_column_width(&items).max("Key".width()) + HELP_COLUMN_GAP;
    let pad = |text: &str| format!("{text}{}", " ".repeat(key_width - text.width()));
    frame.render_widget(
        Line::from(vec![Span::raw(pad("Key")), Span::raw("Description")])
            .style(header_style(theme)),
        header,
    );

    for (row, (index, (keys, description))) in items
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
        .enumerate()
    {
        let area = Rect {
            y: rows.y + u16::try_from(row).unwrap_or(u16::MAX),
            height: 1,
            ..rows
        };
        // The line style fills the whole row, so the stripe runs across the
        // full width, also behind the empty space right of the text.
        let line = Line::from(vec![
            Span::styled(pad(keys), theme.help_key),
            Span::raw(*description),
        ])
        .style(row_style(index, theme));
        frame.render_widget(line, area);
    }
}

/// A `width` × `height` rectangle centered in `area`, clipped to it.
fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let [row] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    let [rect] = Layout::horizontal([Constraint::Length(width.min(area.width))])
        .flex(Flex::Center)
        .areas(row);
    rect
}

/// Scroll state of the list pane: one for the file list and one for the
/// place views (history, bookmarks; never open together, both start at the
/// top). While a place view is shown, the file list's offset stays untouched
/// and is there again on Esc.
#[derive(Debug, Default)]
pub struct ListStates {
    pub files: ListState,
    pub places: ListState,
}

/// Highlight symbol in front of the selected list entry.
const HIGHLIGHT_SYMBOL: &str = "> ";

/// Column in front of each bookmark: "* " marks the current directory.
const MARKER_WIDTH: usize = 2;

/// One row of the bookmark view: the marker column ("* " for the current
/// directory, blank otherwise), then the path cut from the left to `width`
/// cells in total.
fn bookmark_line(name: &str, current: bool, width: usize) -> Line<'static> {
    let marker = if current { "* " } else { "  " };
    Line::from(vec![
        Span::styled(marker, theme::current().bookmark_marker),
        Span::raw(truncate_left(name, width.saturating_sub(MARKER_WIDTH))),
    ])
}

fn render_list(frame: &mut Frame, app: &App, states: &mut ListStates, area: Rect) {
    let theme = theme::current();
    // Two border cells plus the padding spaces around the title.
    let title_width = usize::from(area.width.saturating_sub(4));
    let places = app.places_open();
    let (items, title, state): (Vec<ListItem>, Span, &mut ListState) = if let Some(kind) = places {
        // Paths are cut from the left, so their end stays visible. The
        // widget indents every row by the highlight symbol.
        let width =
            usize::from(area.width.saturating_sub(2)).saturating_sub(HIGHLIGHT_SYMBOL.width());
        let items = app
            .visible_entries()
            .map(|entry| {
                let line = match kind {
                    Places::History => Line::raw(truncate_left(&entry.name, width)),
                    Places::Bookmarks => bookmark_line(&entry.name, entry.path == app.cwd, width),
                };
                ListItem::new(line).style(theme.place_entry)
            })
            .collect();
        let name = match kind {
            Places::History => " History ",
            Places::Bookmarks => " Bookmarks ",
        };
        (
            items,
            Span::styled(name, theme.list_title),
            &mut states.places,
        )
    } else {
        let items = app
            .visible_entries()
            .map(|entry| {
                let item = if entry.is_dir {
                    ListItem::new(format!("{}/", entry.name)).style(theme.dir_entry)
                } else {
                    ListItem::new(entry.name.as_str())
                };
                // Marked for copy or move: shows what a second 'c'/'x'
                // takes out again.
                if app
                    .clipboard
                    .as_ref()
                    .is_some_and(|clip| clip.contains(&entry.path))
                {
                    let base = if entry.is_dir {
                        theme.dir_entry
                    } else {
                        Style::new()
                    };
                    item.style(base.patch(theme.clipboard))
                } else {
                    item
                }
            })
            .collect();
        let path = app.cwd.display().to_string();
        let title = Span::styled(
            format!(" {} ", truncate_left(&path, title_width)),
            theme.list_title,
        );
        (items, title, &mut states.files)
    };

    let mut block = pane_block(app, Focus::List).title(title);
    // The hidden marker and the git status belong to `cwd`, not to the
    // visited places. The marker comes first, git gets the rest.
    if places.is_none() {
        let hidden = hidden_label(app.show_hidden, app.hidden);
        let hidden_width = hidden.as_ref().map_or(0, |label| label.width() + 1);
        let git_width = usize::from(area.width.saturating_sub(2)).saturating_sub(hidden_width);
        if let Some(label) = hidden {
            block = block.title_bottom(Line::styled(label, theme.list_note).left_aligned());
        }
        if let Some((label, tone)) = app.git_label(git_width) {
            let style = match tone {
                Tone::Clean => theme.git_clean,
                Tone::Dirty => theme.git_dirty,
                Tone::Conflict => theme.git_conflict,
                Tone::Unknown => theme.list_note,
            };
            block = block.title_bottom(Line::styled(label, style).right_aligned());
        }
    }

    let list = List::new(items)
        .block(block)
        .highlight_style(theme.list_highlight)
        .highlight_symbol(HIGHLIGHT_SYMBOL);

    let len = app.visible_len();
    state.select((len > 0).then_some(app.selected));
    // The widget keeps the selection visible; this keeps a shorter list
    // (e.g. after a refresh or filtering) from staying scrolled past its end.
    let visible = usize::from(area.height.saturating_sub(2));
    *state.offset_mut() = clamp_scroll_offset(state.offset(), len, visible);
    frame.render_stateful_widget(list, area, state);
}

fn render_preview(frame: &mut Frame, app: &App, area: Rect) {
    let title = app
        .selected_entry()
        .map(|e| format!(" {} ", e.name))
        .unwrap_or_default();
    let theme = theme::current();
    let mut block = pane_block(app, Focus::Preview).title(Span::styled(title, theme.preview_title));
    if let Some(truncated) = &app.truncated {
        block = block.title_bottom(
            Line::styled(format!(" {} ", truncated.label()), theme.preview_note).right_aligned(),
        );
    }

    // Clamped here too, so a terminal that got taller never shows the
    // preview scrolled past its end.
    let visible = usize::from(area.height.saturating_sub(2));
    let len = app.preview.line_count();
    let offset = clamp_scroll_offset(app.preview_offset, len, visible);
    if let Some(position) = position_label(offset, visible, len) {
        block = block.title_bottom(Line::styled(position, theme.preview_note).left_aligned());
    }

    // Only the visible lines are taken, not the whole 64 KiB on every frame;
    // the hexdump brings its own colors. No wrapping: lines wider than the
    // pane (e.g. the 78 columns of the hexdump) are cut off.
    let lines = || app.preview.visible_lines(offset, visible);
    let content = match &app.preview {
        Preview::Text(_) | Preview::Hex(_) => Text::from(lines()),
        Preview::Directory { names, hidden } if names.is_empty() => {
            Text::raw(empty_label(*hidden)).dim()
        }
        Preview::Directory { .. } => Text::from(lines()).dim(),
        Preview::NotRegularFile => Text::raw("Not a regular file – no preview").dim(),
        Preview::Error(msg) => Text::raw(format!("Error: {msg}")).red(),
        // Nothing selected: no places besides `cwd` in the history view.
        Preview::Empty if app.places_open() == Some(Places::History) => Text::raw(NO_PLACES).dim(),
        // Nothing selected: no bookmarks at all.
        Preview::Empty if app.places_open() == Some(Places::Bookmarks) => {
            Text::raw(NO_BOOKMARKS).dim()
        }
        // Nothing selected: the current directory has no listed entries.
        Preview::Empty => Text::raw(empty_label(app.hidden)).dim(),
        // The filter lets nothing through ("No matches" is on the filter box).
        Preview::NoSelection => Text::raw("(nothing selected)").dim(),
        // Read in the background; comes in with a later tick.
        Preview::Loading => Text::raw(LOADING).dim(),
    };

    frame.render_widget(Paragraph::new(content).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileops::{self, Count};
    use crate::help::visible_rows;
    use crate::theme::THEME;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::{Color, Modifier};
    use std::fs;

    #[test]
    fn renders_both_panes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), "preview body").unwrap();
        let app = App::new(dir.path()).unwrap();

        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("> notes.txt"));
        assert!(content.contains("preview body"));
        assert!(content.contains("q quit"));
        assert!(content.contains("File │ 12 B"));
    }

    #[test]
    fn status_bar_fills_the_last_row() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), "x").unwrap();
        let app = App::new(dir.path()).unwrap();

        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();

        let buffer = terminal.backend().buffer();
        // Panels reach down to the second-to-last row (bottom border).
        assert_eq!(buffer[(0, 8)].symbol(), "└");
        let row: String = (0..80).map(|x| buffer[(x, 9)].symbol()).collect();
        assert!(row.starts_with(" File │ 1 B"), "{row:?}");
        assert!(row.ends_with("q quit · F1 help "), "{row:?}");
        assert!((0..80).all(|x| buffer[(x, 9)].bg == THEME.text.bg.unwrap()));
    }

    /// The status bar (last row) of `app` at 80 × 10.
    fn status_row(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, app, &mut state)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..80).map(|x| buffer[(x, 9)].symbol()).collect()
    }

    #[test]
    fn config_warning_replaces_the_home_fallback_at_80_columns() {
        use crate::config::Warning;
        let cwd = tempfile::tempdir().unwrap();
        fs::write(cwd.path().join("notes.txt"), "x").unwrap();
        let app = App::at_start(None, None, || Ok(cwd.path().to_path_buf())).unwrap();
        let (app, displaced) = app.with_config_warnings(&[
            Warning::new("[theme] dir_entry.fg", "unknown color \"blu\""),
            Warning::new("line 3, column 7", "invalid TOML: expected `=`"),
        ]);
        assert!(displaced.unwrap().starts_with("Home directory unknown"));

        let row = status_row(&app);
        assert!(
            row.starts_with(" Config (+2 more): [theme] dir_entry.fg: unknown color \"blu\""),
            "{row:?}"
        );
        assert!(row.ends_with("q quit · F1 help "), "{row:?}");
    }

    #[test]
    fn long_config_warning_is_cut_only_in_its_reason() {
        use crate::config::Warning;
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(dir.path()).unwrap();
        let (app, _) = app.with_config_warnings(&[
            Warning::new(
                "line 12, column 34",
                "invalid TOML: string values must be quoted, expected literal string",
            ),
            Warning::new("[behavior] wrap", "unknown mode"),
        ]);
        let row = status_row(&app);
        assert!(
            row.starts_with(" Config (+1 more): line 12, column 34: invalid TOML: "),
            "{row:?}"
        );
        assert!(row.contains('…'), "{row:?}");
        assert!(row.ends_with("q quit · F1 help "), "{row:?}");
    }

    #[test]
    fn binary_file_shows_a_hexdump_cut_off_at_the_pane() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), b"\x7fELF\0\x01").unwrap();
        let app = App::new(dir.path()).unwrap();
        let rows = draw(&app, 80, 10);
        // The preview pane is narrower than the 78 columns: no wrapping.
        assert!(
            rows[1].contains("│00000000  7f 45 4c 46 00 01"),
            "{rows:#?}"
        );
        assert!(!rows[2].contains("|.ELF..|"), "{rows:#?}");
        assert!(!rows.concat().contains("no preview"));

        let rows = draw(&app, 140, 10);
        assert!(
            rows[1].contains("00 01                                 |.ELF..|"),
            "{rows:#?}"
        );
    }

    #[test]
    fn hexdump_is_drawn_in_the_colors_of_the_byte_classes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), b"\x7fE\0\xff").unwrap();
        let app = App::new(dir.path()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(140, 10)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let buffer = terminal.backend().buffer();

        let row: String = (0..140).map(|x| buffer[(x, 1)].symbol()).collect();
        // Column, not byte index: the border "│" is several bytes long.
        let start = row[..row.find("00000000").unwrap()].chars().count();
        let start = u16::try_from(start).unwrap();
        let fg = |col: u16| buffer[(start + col, 1)].fg;
        assert_eq!(fg(0), THEME.hex_offset.fg.unwrap());
        // Hex digits of 7f, 45, 00, ff.
        assert_eq!(fg(10), THEME.hex_control.fg.unwrap());
        assert_eq!(fg(13), THEME.hex_ascii.fg.unwrap());
        assert_eq!(fg(16), THEME.hex_null.fg.unwrap());
        assert_eq!(fg(19), THEME.hex_high.fg.unwrap());
        // ASCII column ".E.." after the bar at 60.
        assert_eq!(fg(60), THEME.hex_separator.fg.unwrap());
        assert_eq!(fg(62), THEME.hex_ascii.fg.unwrap());
        assert_eq!(fg(64), THEME.hex_high.fg.unwrap());
        assert!(buffer[(start + 64, 1)].modifier.contains(Modifier::DIM));
    }

    #[test]
    fn truncated_preview_shows_a_hint_in_the_bottom_border() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big.txt"), "x".repeat(100 * 1024)).unwrap();
        fs::write(dir.path().join("small.txt"), "x").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        let rows = draw(&app, 80, 10);
        assert!(
            rows[8].trim_end().ends_with(" first 64.0 KB of 100.0 KB ┘"),
            "{rows:#?}"
        );

        app.handle_key(KeyCode::Down);
        let rows = draw(&app, 80, 10);
        assert!(!rows[8].contains("first"), "{rows:#?}");
    }

    /// Viewer on a 100 KiB binary file (6400 hexdump lines, 4096 shown).
    fn big_binary_app(dir: &std::path::Path) -> App {
        fs::write(dir.join("big.bin"), vec![0u8; 100 * 1024]).unwrap();
        let mut app = App::new(dir).unwrap();
        app.set_viewport_height(24);
        app
    }

    #[test]
    fn scrolled_preview_shows_its_position_and_keeps_the_size_hint() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = big_binary_app(dir.path());
        let rows = draw(&app, 80, 24);
        assert!(rows[1].contains("│00000000  00 00"), "{rows:#?}");
        assert!(rows[22].contains("└ 1–21 / 4096 ─"), "{rows:#?}");

        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        let rows = draw(&app, 80, 24);
        // 21 lines further: offset 21 × 16 bytes = 0x150.
        assert!(rows[1].contains("│00000150  00 00"), "{rows:#?}");
        assert!(rows[21].contains("│00000290  00 00"), "{rows:#?}");
        assert!(rows[22].contains("└ 22–42 / 4096 ─"), "{rows:#?}");
        assert!(
            rows[22]
                .trim_end()
                .ends_with(" first 64.0 KB of 100.0 KB ┘"),
            "{rows:#?}"
        );
    }

    #[test]
    fn short_preview_has_no_position() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let app = App::new(dir.path()).unwrap();
        let rows = draw(&app, 80, 24);
        assert!(!rows[22].contains(" / "), "{rows:#?}");
    }

    #[test]
    fn preview_is_not_scrolled_past_its_end_after_a_resize() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = big_binary_app(dir.path());
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::End);
        assert_eq!(app.preview_offset, 4096 - 21);

        // Taller (37 preview rows): the last line moves to the bottom.
        let rows = draw(&app, 80, 40);
        assert!(rows[37].contains("│0000fff0  00 00"), "{rows:#?}");
        assert!(rows[38].contains("└ 4060–4096 / 4096 ─"), "{rows:#?}");
    }

    #[test]
    fn scrolled_preview_renders_at_any_size() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = big_binary_app(dir.path());
        for focus in [Focus::List, Focus::Preview] {
            if focus == Focus::Preview {
                app.handle_key(KeyCode::Tab);
                app.handle_key(KeyCode::End);
            }
            assert_eq!(app.focus, focus);
            for (w, h) in [(0, 0), (1, 1), (5, 2), (10, 3), (20, 4), (300, 10)] {
                draw(&app, w, h);
            }
        }
    }

    /// Foreground colors of the cells of row `y` at the columns where
    /// `needle` appears in that row (one cell per character).
    fn fg_of(terminal: &Terminal<TestBackend>, y: u16, needle: &str) -> Vec<Color> {
        let rows = screen(terminal);
        let row = &rows[usize::from(y)];
        let start = row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} in {row:?}"));
        let x = row[..start].chars().count();
        let buffer = terminal.backend().buffer();
        (x..x + needle.chars().count())
            .map(|x| buffer[(u16::try_from(x).unwrap(), y)].fg)
            .collect()
    }

    #[test]
    fn focused_pane_has_the_green_border() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = big_binary_app(dir.path());
        let green = THEME.focus_border.fg.unwrap();
        let note = THEME.preview_note.fg.unwrap();
        // 80 columns: the list takes x 0..=27, the preview x 28..=79.
        let (list_border, preview_border) = ((0, 5), (79, 5));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = ListStates::default();

        for (focus, list, preview) in [
            (Focus::List, true, false),
            (Focus::Preview, false, true),
            (Focus::List, true, false),
        ] {
            if app.focus != focus {
                app.handle_key(KeyCode::Tab);
            }
            terminal.draw(|f| render(f, &app, &mut state)).unwrap();
            let buffer = terminal.backend().buffer();
            for ((x, y), focused) in [(list_border, list), (preview_border, preview)] {
                assert_eq!(
                    buffer[(x, y)].fg == green,
                    focused,
                    "{focus:?} at ({x}, {y})"
                );
            }
            assert_eq!(
                buffer[(28, 0)].fg == green,
                preview,
                "{focus:?} preview corner"
            );
            // Titles keep their own colors on either border.
            let bottom = fg_of(&terminal, 22, "1–21 / 4096");
            assert!(bottom.iter().all(|&fg| fg == note), "{focus:?} {bottom:?}");
            let hint = fg_of(&terminal, 22, "first 64.0 KB of 100.0 KB");
            assert!(hint.iter().all(|&fg| fg == note), "{focus:?} {hint:?}");
            let name = fg_of(&terminal, 0, "big.bin");
            assert!(name.iter().all(|&fg| fg == Color::Yellow), "{focus:?}");
            // The hint line is the same in both panes.
            let rows = screen(&terminal);
            assert!(rows[23].ends_with("q quit · F1 help "), "{rows:#?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn fifo_shows_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(dir.path().join("pipe"))
            .status()
            .unwrap();
        assert!(status.success());
        let app = App::new(dir.path()).unwrap();
        let rows = draw(&app, 80, 10);
        assert!(
            rows[1].contains("Not a regular file – no preview"),
            "{rows:#?}"
        );
    }

    #[test]
    fn a_preview_still_loading_says_so() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "a").unwrap();
        fs::write(dir.path().join("b.txt"), "b").unwrap();
        let gate = crate::loader::tests::Gate::new();
        let mut app = App::new(dir.path()).unwrap();
        app.set_loader(std::sync::Arc::clone(&gate.load), std::time::Duration::ZERO);
        app.handle_key(KeyCode::Down);
        let rows = draw(&app, 80, 10);
        assert!(
            rows[0].contains(" b.txt "),
            "title of the new entry: {rows:#?}"
        );
        assert!(rows[1].contains("loading…"), "{rows:#?}");
        assert!(rows[9].starts_with(" loading…"), "{rows:#?}");
        gate.open(1);
    }

    fn screen(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    fn editing_app(dir: &std::path::Path) -> App {
        fs::write(dir.join("notes.txt"), "first line\nsecond\n").unwrap();
        let mut app = App::new(dir).unwrap();
        app.handle_key(KeyCode::Enter);
        assert!(matches!(app.screen, Screen::Editor(_)));
        app
    }

    #[test]
    fn selected_text_uses_the_theme_s_selection_style() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        let selection = (THEME.selection.fg, THEME.selection.bg);
        let styles_of = |terminal: &Terminal<TestBackend>, y: u16, needle: &str| {
            let row = &screen(terminal)[usize::from(y)];
            let start = row
                .find(needle)
                .unwrap_or_else(|| panic!("{needle:?} in {row:?}"));
            let x = row[..start].chars().count();
            let buffer = terminal.backend().buffer();
            (x..x + needle.chars().count())
                .map(|x| {
                    let cell = &buffer[(u16::try_from(x).unwrap(), y)];
                    (Some(cell.fg), Some(cell.bg))
                })
                .collect::<Vec<_>>()
        };

        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert!(
            buffer.content().iter().all(|c| Some(c.bg) != selection.1),
            "nothing selected yet"
        );

        app.handle_key(ctrl('a'));
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        // Row 0 is the title bar; the text starts in row 1.
        for (y, text) in [(1, "first line"), (2, "second")] {
            assert!(
                styles_of(&terminal, y, text)
                    .iter()
                    .all(|&s| s == selection),
                "{text:?}"
            );
        }
    }

    #[test]
    fn editor_covers_the_whole_screen() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        app.handle_key(KeyCode::Char('x'));

        // Wide enough for the long temp path plus the cursor position.
        let mut terminal = Terminal::new(TestBackend::new(200, 8)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);

        assert!(rows[0].contains("notes.txt [+]"), "{rows:#?}");
        assert!(rows[0].trim_end().ends_with("1:2 / 2"), "{rows:#?}");
        assert!(rows[1].contains("1 xfirst line"), "{rows:#?}");
        assert!(rows[2].contains("2 second"), "{rows:#?}");
        assert_eq!(rows[7].trim_end(), " ^S save · Esc close · F1 help");
        // No viewer panels or status bar.
        let all = rows.concat();
        assert!(!all.contains('┌') && !all.contains("q quit"), "{rows:#?}");
    }

    #[test]
    fn unsaved_changes_popup_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        app.handle_key(KeyCode::Char('x'));
        app.handle_key(KeyCode::Esc);

        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        let all = rows.concat();

        assert!(all.contains("Unsaved changes."), "{rows:#?}");
        assert!(all.contains("Close editor"), "{rows:#?}");
        assert_eq!(
            rows[11].trim_end(),
            " s save · d discard · c cancel · F1 help",
            "{rows:#?}"
        );
        // The popup itself lists only its own choices.
        assert!(
            all.contains("│ s save · d discard · c cancel │"),
            "{rows:#?}"
        );
    }

    #[test]
    fn tiny_terminals_do_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        app.handle_key(KeyCode::Char('x'));
        let mut state = ListStates::default();
        for (w, h) in [(0, 0), (1, 1), (5, 2), (10, 3), (20, 4)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        }
        app.handle_key(KeyCode::Esc); // popup
        for (w, h) in [(0, 0), (1, 1), (5, 2), (10, 3), (20, 4)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        }
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle_key(KeyCode::Char(c));
        }
    }

    fn draw(app: &App, w: u16, h: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, app, &mut state)).unwrap();
        screen(&terminal)
    }

    #[test]
    fn search_box_pushes_the_text_down() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        app.handle_key(ctrl('g'));
        type_text(&mut app, "sec");

        let rows = draw(&app, 200, 10);
        // Centered box in rows 1-3, 60 cells wide (half of 200, capped at 60).
        assert!(rows[1].contains("┌ Search [text] "), "{rows:#?}");
        let start = rows[1].chars().position(|c| c == '┌');
        let end = rows[1].chars().position(|c| c == '┐');
        assert_eq!((start, end), (Some(70), Some(129)), "{rows:#?}");
        assert!(rows[2].contains("│sec"), "{rows:#?}");
        assert!(rows[3].contains('└'), "{rows:#?}");
        // The document starts below the box; nothing is covered.
        assert!(rows[4].contains("1 first line"), "{rows:#?}");
        assert!(rows[5].contains("2 second"), "{rows:#?}");
        assert_eq!(
            rows[9].trim_end(),
            " Enter/↓ next · Esc close · F1 help",
            "{rows:#?}"
        );

        // Tab switches the label.
        app.handle_key(KeyCode::Tab);
        let rows = draw(&app, 200, 10);
        assert!(rows[1].contains("┌ Search [regex] "), "{rows:#?}");
        assert!(rows[2].contains("│sec "), "Tab inserts nothing: {rows:#?}");

        // Closing gives the rows back.
        app.handle_key(KeyCode::Esc);
        let rows = draw(&app, 200, 10);
        assert!(rows[1].contains("1 first line"), "{rows:#?}");
        assert!(!rows.concat().contains("Search"), "{rows:#?}");
    }

    #[test]
    fn search_help_fits_in_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        app.handle_key(ctrl('g'));
        let rows = draw(&app, 80, 10);
        assert_eq!(
            rows[9].trim_end(),
            " Enter/↓ next · Esc close · F1 help",
            "{rows:#?}"
        );
        assert!(rows[1].contains("┌ Search [text] "), "{rows:#?}");
    }

    #[test]
    fn search_message_is_on_the_bottom_border() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        app.handle_key(ctrl('g'));
        type_text(&mut app, "zzz");
        app.handle_key(KeyCode::Enter);
        let rows = draw(&app, 200, 10);
        assert!(rows[3].contains("└ No matches "), "{rows:#?}");
    }

    #[test]
    fn search_counter_is_on_the_bottom_right_at_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        // "first line\nsecond\n": "n" matches twice.
        let mut app = editing_app(dir.path());
        app.handle_key(ctrl('g'));
        type_text(&mut app, "n");
        let rows = draw(&app, 80, 10);
        assert!(rows[3].trim_end().ends_with(" 2 ┘"), "{rows:#?}");

        app.handle_key(KeyCode::Enter);
        let rows = draw(&app, 80, 10);
        assert!(rows[3].trim_end().ends_with(" 1/2 ┘"), "{rows:#?}");
        app.handle_key(KeyCode::Enter);
        let rows = draw(&app, 80, 10);
        assert!(rows[3].trim_end().ends_with(" 2/2 ┘"), "{rows:#?}");

        // No matches: the message on the left, no counter.
        type_text(&mut app, "zzz");
        app.handle_key(KeyCode::Enter);
        let rows = draw(&app, 80, 10);
        assert!(rows[3].contains("└ No matches "), "{rows:#?}");
        assert!(rows[3].trim_end().ends_with("─┘"), "{rows:#?}");
    }

    /// Whether the editor shows line number `n` in its gutter.
    fn shows_line(rows: &[String], n: usize) -> bool {
        let label = format!("{n} line {n}");
        rows.iter().any(|row| row.trim_start().starts_with(&label))
    }

    #[test]
    fn cursor_stays_visible_when_the_search_opens() {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (1..=40).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.path().join("long.txt"), text).unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Enter);

        // 10 rows: title + 8 text rows + help. Cursor on the last visible line.
        for _ in 0..7 {
            app.handle_key(KeyCode::Down);
        }
        let rows = draw(&app, 80, 10);
        assert!(shows_line(&rows, 8), "{rows:#?}");

        // The box takes 3 rows, the text area scrolls instead of hiding line 8.
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        app.handle_key(ctrl('g'));
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(shows_line(&rows, 8), "{rows:#?}");

        // Jumping to the end scrolls there.
        type_text(&mut app, "line 40");
        app.handle_key(KeyCode::Enter);
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(shows_line(&rows, 40), "{rows:#?}");
    }

    #[test]
    fn tiny_terminals_with_search_do_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        app.handle_key(ctrl('g'));
        type_text(&mut app, "zzz");
        app.handle_key(KeyCode::Enter);
        for (w, h) in [(0, 0), (1, 1), (5, 2), (10, 3), (20, 4), (3, 6), (30, 5)] {
            draw(&app, w, h);
        }
    }

    #[test]
    fn viewer_hints_and_info_fit_in_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(dir.path()).unwrap();
        let rows = draw(&app, 80, 6);
        // A space on each side keeps the text off the screen edges.
        assert_eq!(rows[5].trim_start(), "q quit · F1 help ", "{rows:#?}");

        // Directory and file info stay complete next to the hints.
        fs::write(dir.path().join("notes.txt"), "x".repeat(200 * 1024)).unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        for i in 0..12 {
            fs::write(dir.path().join(format!("sub/{i}")), "").unwrap();
        }
        app.handle_key(KeyCode::F(5));
        for (name, info) in [
            ("sub", " Directory │ 12 entries │ "),
            ("notes.txt", " File │ 200.0 KB │ "),
        ] {
            assert_eq!(app.selected_entry().unwrap().name, name);
            let rows = draw(&app, 80, 6);
            assert!(rows[5].starts_with(info), "{rows:#?}");
            // Permissions (the last field) are still there.
            assert!(rows[5].contains("│ rw"), "{rows:#?}");
            assert!(rows[5].ends_with("  q quit · F1 help "), "{rows:#?}");
            app.handle_key(KeyCode::Down);
        }
    }

    #[test]
    fn refresh_keeps_selection_visible() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..30 {
            fs::write(dir.path().join(format!("f{i:02}.txt")), "").unwrap();
        }
        let mut app = App::new(dir.path()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        // 8 rows minus borders: 6 visible entries. Scroll down to f25.
        for _ in 0..25 {
            app.handle_key(KeyCode::Down);
        }
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        assert!(screen(&terminal).concat().contains("> f25.txt"));

        // Unchanged selection: the scroll position stays.
        let offset = state.files.offset();
        app.handle_key(KeyCode::F(5));
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        assert_eq!(state.files.offset(), offset);

        // Most entries vanish, the selected one with them: the list scrolls
        // back so the new selection is visible.
        for i in 3..30 {
            fs::remove_file(dir.path().join(format!("f{i:02}.txt"))).unwrap();
        }
        app.handle_key(KeyCode::F(5));
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(rows[1].contains("│  f00.txt"), "{rows:#?}");
        assert!(rows[2].contains("│  f01.txt"), "{rows:#?}");
        assert!(rows[3].contains("│> f02.txt"), "{rows:#?}");
        assert_eq!(state.files.offset(), 0);
    }

    // --- hidden entries ---

    #[test]
    fn list_frame_shows_hidden_marker_and_toggle_message() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".a", ".b", ".c", "x.txt"] {
            fs::write(dir.path().join(name), name).unwrap();
        }
        let mut app = App::new(dir.path()).unwrap();
        // 10 rows: list frame rows 0–8, status bar row 9.
        let rows = draw(&app, 80, 10);
        assert!(rows[8].contains("└ 3 hidden "), "{rows:#?}");

        app.handle_key(KeyCode::Char('.'));
        let rows = draw(&app, 80, 10);
        assert!(rows[8].contains("└ hidden shown "), "{rows:#?}");
        assert!(rows[9].starts_with(" Showing hidden files"), "{rows:#?}");
        // The hint line is unchanged.
        assert!(rows[9].ends_with("q quit · F1 help "), "{rows:#?}");

        app.handle_key(KeyCode::Char('.'));
        let rows = draw(&app, 80, 10);
        assert!(rows[9].starts_with(" Hiding hidden files (3)"), "{rows:#?}");
    }

    // --- git status ---

    /// `app` with a git reader that reports every directory as a
    /// repository on `branch` with two changed files, at once.
    fn git_app(app: App, branch: &'static str) -> App {
        use crate::gitstatus::{Counts, GitInfo, GitStatus, Head};
        let read = std::sync::Arc::new(move |dir: &std::path::Path| {
            Some(GitInfo::Repo(GitStatus {
                root: dir.to_path_buf(),
                head: Head::Branch(branch.to_string()),
                operation: None,
                counts: Some(Counts {
                    changed: 2,
                    ..Counts::default()
                }),
            }))
        });
        let watch = crate::gitstatus_io::Watch::new(read);
        app.with_git(watch, std::time::Duration::from_secs(10))
    }

    /// The bottom row of the list frame, up to its corner.
    fn list_bottom(rows: &[String]) -> String {
        let row = &rows[8];
        let end = row.find('┘').expect("list frame corner");
        row[..end + '┘'.len_utf8()].to_string()
    }

    #[test]
    fn list_frame_shows_the_git_status_right_of_the_hidden_marker() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".a", "x.txt"] {
            fs::write(dir.path().join(name), name).unwrap();
        }
        let mut app = git_app(App::new(dir.path()).unwrap(), "main");
        let bottom = list_bottom(&draw(&app, 80, 10));
        assert!(bottom.starts_with("└ 1 hidden "), "{bottom}");
        assert!(bottom.ends_with(" main ✚2 ┘"), "{bottom}");
        assert_eq!(fg_of_terminal(&app, "main"), THEME.git_dirty.fg.unwrap());

        // Not in the place views: it belongs to `cwd`.
        app.handle_key(KeyCode::Char('H'));
        assert!(!list_bottom(&draw(&app, 80, 10)).contains("main"));
    }

    #[test]
    fn a_long_branch_gives_way_to_the_hidden_marker() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".a"), "a").unwrap();
        let branch = "feature/a-very-long-branch-name-for-testing";
        let app = git_app(App::new(dir.path()).unwrap(), branch);
        let bottom = list_bottom(&draw(&app, 60, 10));
        assert!(bottom.starts_with("└ 1 hidden "), "{bottom}");
        assert!(bottom.contains('…'), "shortened: {bottom}");
        assert!(!bottom.contains('✚'), "counts dropped first: {bottom}");
        // List frame of 20 cells: "└ 1 hidden ─ fea…ng ┘".
        assert!(
            bottom.ends_with(" fea…ng ┘"),
            "start and end stay: {bottom}"
        );
    }

    /// Foreground color of the first cell of `needle` in the list frame's
    /// bottom row (80×10).
    fn fg_of_terminal(app: &App, needle: &str) -> Color {
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, app, &mut state)).unwrap();
        fg_of(&terminal, 8, needle)[0]
    }

    #[test]
    fn clipboard_shows_in_the_status_bar_and_the_list() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt"] {
            fs::write(dir.path().join(name), name).unwrap();
        }
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('c'));
        app.handle_key(KeyCode::Char('j')); // clears the message
        let mut terminal = Terminal::new(TestBackend::new(100, 10)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        // Badge first, then the file info; paste and clear in the hints.
        assert!(rows[9].starts_with(" Copy: 'a.txt' │ File"), "{rows:#?}");
        assert!(
            rows[9].ends_with("p paste here · Esc clear clipboard · q quit · F1 help "),
            "{rows:#?}"
        );
        let buffer = terminal.backend().buffer();
        assert_eq!(Some(buffer[(1, 9)].fg), THEME.clipboard.fg);
        // The marked row (not selected) in the clipboard style, the other
        // one plain.
        let x = u16::try_from(rows[1].find("a.txt").unwrap()).unwrap();
        assert_eq!(Some(buffer[(x, 1)].fg), THEME.clipboard.fg, "{rows:#?}");
        assert!(buffer[(x, 1)].modifier.contains(Modifier::ITALIC));
        assert_ne!(Some(buffer[(x, 2)].fg), THEME.clipboard.fg);

        // In the history view the badge stays, the extra hints go.
        app.handle_key(KeyCode::Char('H'));
        let rows = draw(&app, 100, 10);
        assert!(rows[9].starts_with(" Copy: 'a.txt'"), "{rows:#?}");
        assert!(!rows[9].contains("paste"), "{rows:#?}");

        // Two entries: counted.
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::Char('c'));
        app.handle_key(KeyCode::Char('j'));
        let rows = draw(&app, 100, 10);
        assert!(rows[9].starts_with(" Copy: 2 entries │"), "{rows:#?}");
        // Cleared: back to the plain status bar.
        app.handle_key(KeyCode::Esc);
        app.handle_key(KeyCode::Char('k'));
        let rows = draw(&app, 100, 10);
        assert!(rows[9].starts_with(" File"), "{rows:#?}");
        assert!(rows[9].ends_with(" q quit · F1 help "), "{rows:#?}");
    }

    #[test]
    fn no_marker_without_hidden_entries() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.txt"), "x").unwrap();
        let app = App::new(dir.path()).unwrap();
        let rows = draw(&app, 80, 10);
        assert!(!rows[8].contains("hidden"), "{rows:#?}");
    }

    #[test]
    fn empty_display_counts_hidden_entries() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".a"), "a").unwrap();
        fs::write(dir.path().join(".b"), "b").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/.only"), "").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        // `sub` is selected; its preview has only a hidden entry.
        let rows = draw(&app, 80, 10);
        assert!(
            rows.concat().contains("(empty directory, 1 hidden)"),
            "{rows:#?}"
        );

        // Inside `sub`: nothing listed, the preview says why.
        app.handle_key(KeyCode::Enter);
        let rows = draw(&app, 80, 10);
        assert!(
            rows.concat().contains("(empty directory, 1 hidden)"),
            "{rows:#?}"
        );
        assert!(rows[8].contains("└ 1 hidden "), "{rows:#?}");

        // A really empty directory stays "(empty directory)".
        fs::remove_file(dir.path().join("sub/.only")).unwrap();
        app.handle_key(KeyCode::F(5));
        let rows = draw(&app, 80, 10);
        assert!(rows.concat().contains("(empty directory)"), "{rows:#?}");
        assert!(!rows.concat().contains("hidden"), "{rows:#?}");
    }

    #[test]
    fn hiding_entries_rescrolls_the_list() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..20 {
            fs::write(dir.path().join(format!(".h{i:02}")), "").unwrap();
        }
        for name in ["a.txt", "b.txt"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        let mut app = App::new(dir.path()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        app.handle_key(KeyCode::Char('.'));
        // Select b.txt, far below the 6 visible rows.
        app.handle_key(KeyCode::End);
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        assert!(state.files.offset() > 0);

        // Only two entries are left: the list starts at the top again, the
        // selection is still on b.txt.
        app.handle_key(KeyCode::Char('.'));
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert_eq!(state.files.offset(), 0);
        assert!(rows[1].contains("│  a.txt"), "{rows:#?}");
        assert!(rows[2].contains("│> b.txt"), "{rows:#?}");
    }

    // --- help page ---

    /// Viewer with three files, help page open.
    fn viewer_help(dir: &std::path::Path) -> App {
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(dir.join(name), name).unwrap();
        }
        let mut app = App::new(dir).unwrap();
        app.handle_key(KeyCode::F(1));
        assert!(app.help.is_some());
        app
    }

    /// First table row on screen (top border, header, then rows).
    const FIRST_ROW: u16 = 2;

    /// Text between the left and right border of screen row `y`.
    fn inner_text(rows: &[String], y: usize) -> String {
        let chars: Vec<char> = rows[y].chars().collect();
        chars[1..chars.len() - 1].iter().collect()
    }

    #[test]
    fn help_page_shows_the_table_of_the_viewer() {
        let dir = tempfile::tempdir().unwrap();
        let app = viewer_help(dir.path());
        let rows = draw(&app, 80, 28);

        assert!(rows[0].starts_with("┌ Help – Viewer ─"), "{rows:#?}");
        // Key column: widest label ("Backspace") + 2 spaces, left-aligned.
        assert!(
            inner_text(&rows, 1).starts_with("Key        Description"),
            "{rows:#?}"
        );
        let entries = keymap::entries(Mode::ViewerList);
        for (i, (keys, description)) in entries.iter().enumerate() {
            let row = inner_text(&rows, usize::from(FIRST_ROW) + i);
            let expected = format!("{keys}{}{description}", " ".repeat(11 - keys.width()));
            assert!(row.starts_with(&expected), "{row:?} vs {expected:?}");
        }
        assert!(inner_text(&rows, 3).starts_with("PgUp/PgDn  page"));
        // Below the last entry the table is empty.
        assert_eq!(
            inner_text(&rows, usize::from(FIRST_ROW) + entries.len()).trim(),
            ""
        );
        // Everything fits: no scroll position on the border.
        assert!(!rows[26].contains(" / "), "{rows:#?}");
        assert_eq!(rows[27].trim_end(), " j/k ↑/↓ scroll · Esc close");
        // No viewer underneath shows through.
        assert!(!rows.concat().contains("a.txt"), "{rows:#?}");
    }

    #[test]
    fn help_rows_are_striped_across_the_full_width() {
        let dir = tempfile::tempdir().unwrap();
        let app = viewer_help(dir.path());
        let mut terminal = Terminal::new(TestBackend::new(80, 28)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let buffer = terminal.backend().buffer();

        // The header is stripe 0: subtle background over the full width,
        // text in the header style.
        let header = FIRST_ROW - 1;
        for x in 1..79 {
            assert_eq!(
                buffer[(x, header)].bg,
                THEME.help_row_alt.bg.unwrap(),
                "header cell {x}"
            );
        }
        assert_eq!(Some(buffer[(1, header)].fg), THEME.help_header.fg);

        let count = keymap::entries(Mode::ViewerList).len();
        let mut previous = Some(buffer[(1, header)].bg);
        for i in 0..count {
            let y = FIRST_ROW + u16::try_from(i).unwrap();
            let expected = row_style(i, &THEME).bg;
            // Every inner cell, including the empty space right of the text.
            for x in 1..79 {
                assert_eq!(buffer[(x, y)].bg, expected.unwrap(), "cell ({x}, {y})");
            }
            assert_ne!(Some(buffer[(1, y)].bg), previous, "row {i}");
            previous = Some(buffer[(1, y)].bg);
            // Keys stand out by their color, not by a background of their own.
            assert_eq!(Some(buffer[(1, y)].fg), THEME.help_key.fg, "row {i}");
            assert_eq!(Some(buffer[(12, y)].fg), THEME.help_row.fg, "row {i}");
        }
        assert_eq!(buffer[(1, FIRST_ROW)].bg, THEME.help_row.bg.unwrap());
        assert_eq!(
            buffer[(1, FIRST_ROW + 1)].bg,
            THEME.help_row_alt.bg.unwrap()
        );
    }

    #[test]
    fn help_stripes_stay_with_their_rows_when_scrolling() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = viewer_help(dir.path());
        // 8 rows: hint line, two borders, header → 4 table rows of 23. The
        // scroll logic and the renderer agree on that number.
        assert_eq!(visible_rows(8), 4);
        app.set_viewport_height(8);
        let entries = keymap::entries(Mode::ViewerList);
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        let mut state = ListStates::default();

        for offset in 0..=19 {
            terminal.draw(|f| render(f, &app, &mut state)).unwrap();
            let rows = screen(&terminal);
            let buffer = terminal.backend().buffer();
            for row in 0..4 {
                let index = offset + row;
                let y = FIRST_ROW + u16::try_from(row).unwrap();
                assert!(
                    inner_text(&rows, usize::from(y)).starts_with(entries[index].0),
                    "offset {offset}: {rows:#?}"
                );
                assert_eq!(
                    buffer[(40, y)].bg,
                    row_style(index, &THEME).bg.unwrap(),
                    "entry {index} at offset {offset}"
                );
            }
            // A subtle position on the bottom border shows there is more.
            let position = format!(" {}–{} / 23 ", offset + 1, offset + 4);
            assert!(rows[6].contains(&position), "{rows:#?}");
            app.handle_key(KeyCode::Char('j'));
        }
        // At the end, further scrolling does nothing.
        assert_eq!(app.help.as_ref().unwrap().offset(), 19);
    }

    #[test]
    fn help_page_is_not_scrolled_past_its_end_after_a_resize() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = viewer_help(dir.path());
        let entries = keymap::entries(Mode::ViewerList);
        app.set_viewport_height(8);
        app.handle_key(KeyCode::End);
        assert_eq!(app.help.as_ref().unwrap().offset(), 19);

        // Taller (6 table rows): the last row moves to the bottom, nothing
        // is left empty below it.
        let rows = draw(&app, 80, 10);
        assert!(inner_text(&rows, 2).starts_with(entries[17].0), "{rows:#?}");
        assert!(inner_text(&rows, 7).starts_with(entries[22].0), "{rows:#?}");
        assert!(rows[8].contains(" 18–23 / 23 "), "{rows:#?}");

        // Everything fits: the whole table from the first entry.
        let rows = draw(&app, 80, 28);
        assert!(inner_text(&rows, 2).starts_with(entries[0].0), "{rows:#?}");
        assert!(
            inner_text(&rows, 24).starts_with(entries[22].0),
            "{rows:#?}"
        );
        assert_eq!(inner_text(&rows, 25).trim(), "", "{rows:#?}");
        assert!(!rows[26].contains(" / "), "{rows:#?}");
    }

    #[test]
    fn help_page_names_the_mode_it_was_opened_from() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        app.handle_key(KeyCode::F(1));
        let rows = draw(&app, 80, 24);
        assert!(rows[0].starts_with("┌ Help – Editor ─"), "{rows:#?}");
        let all = rows.concat();
        for text in ["^G", "search", "^U", "undo", "^R", "redo", "F1", "help"] {
            assert!(all.contains(text), "{text}: {rows:#?}");
        }
        app.handle_key(KeyCode::Esc);

        app.handle_key(ctrl('g'));
        app.handle_key(KeyCode::F(1));
        let rows = draw(&app, 80, 24);
        assert!(rows[0].starts_with("┌ Help – Search ─"), "{rows:#?}");
        assert!(rows.concat().contains("Tab"), "{rows:#?}");
    }

    #[test]
    fn help_page_renders_at_any_size() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = viewer_help(dir.path());
        for (w, h) in [(80, 24), (20, 6), (300, 10), (0, 0), (1, 1), (5, 3), (3, 6)] {
            let rows = draw(&app, w, h);
            if (w, h) == (80, 24) || (w, h) == (20, 6) || (w, h) == (300, 10) {
                assert!(rows[0].contains("Help – Viewer"), "{w}x{h}: {rows:#?}");
            }
        }
        // Scrolled to the end on a small terminal, drawn everywhere.
        app.set_viewport_height(6);
        app.handle_key(KeyCode::End);
        for (w, h) in [(20, 6), (80, 24), (0, 0), (300, 10)] {
            draw(&app, w, h);
        }
        let rows = draw(&app, 20, 6);
        assert!(rows[4].contains("/ 23"), "{rows:#?}");
    }

    // --- name filter ("/") ---

    /// Viewer with `main.rs`, `mod.rs`, `notes.txt` and a hidden `.env`,
    /// filter field open and "rs" typed.
    fn filter_app(dir: &std::path::Path) -> App {
        for name in ["main.rs", "mod.rs", "notes.txt", ".env"] {
            fs::write(dir.join(name), name).unwrap();
        }
        let mut app = App::new(dir).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "rs");
        app
    }

    // At 80×24 the left column is 28 cells wide: list frame in rows 0–19,
    // filter box in rows 20–22, status bar in row 23.

    #[test]
    fn filter_box_sits_below_the_list_with_mode_and_counter() {
        let dir = tempfile::tempdir().unwrap();
        let app = filter_app(dir.path());
        let rows = draw(&app, 80, 24);
        assert!(rows[1].starts_with("│> main.rs"), "{rows:#?}");
        assert!(rows[2].starts_with("│  mod.rs"), "{rows:#?}");
        assert!(!rows.concat().contains("notes.txt"), "{rows:#?}");
        // The list frame keeps its path title and hidden marker.
        assert!(rows[0].starts_with("┌ "), "{rows:#?}");
        assert!(rows[19].starts_with("└ 1 hidden ─"), "{rows:#?}");
        // Mode on the left, matches/entries on the right.
        assert!(rows[20].starts_with("┌ Filter [text] ─"), "{rows:#?}");
        assert!(rows[20].contains("─ 2/3 ┐│"), "{rows:#?}");
        assert!(rows[21].starts_with("│rs "), "{rows:#?}");
        assert!(rows[22].starts_with("└──────"), "{rows:#?}");
        // The filter's own hint line.
        assert!(
            rows[23].ends_with("Enter keep · Esc discard · F1 help "),
            "{rows:#?}"
        );
    }

    #[test]
    fn filter_box_shows_the_regex_mode_and_an_invalid_regex() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = filter_app(dir.path());
        app.handle_key(KeyCode::Tab);
        type_text(&mut app, "(");
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(rows[20].starts_with("┌ Filter [regex] ─"), "{rows:#?}");
        assert!(rows[20].contains("─ 2/3 ┐│"), "list unchanged: {rows:#?}");
        assert!(rows[22].starts_with("└ Invalid regex ─"), "{rows:#?}");
        assert!(rows[1].starts_with("│> main.rs"), "{rows:#?}");
        assert_input_note_style(&terminal, 22, "Invalid regex");
    }

    /// Asserts that every cell of `needle` in row `y` is drawn red and
    /// italic, the style of messages on the border of an input box.
    fn assert_input_note_style(terminal: &Terminal<TestBackend>, y: u16, needle: &str) {
        let rows = screen(terminal);
        let row = &rows[usize::from(y)];
        let start = row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} in {row:?}"));
        let x = row[..start].chars().count();
        let buffer = terminal.backend().buffer();
        for x in x..x + needle.chars().count() {
            let cell = &buffer[(u16::try_from(x).unwrap(), y)];
            assert_eq!(cell.fg, Color::LightRed, "{needle:?} at x {x}");
            assert!(
                cell.modifier.contains(Modifier::ITALIC),
                "{needle:?} at x {x}"
            );
        }
    }

    #[test]
    fn filter_messages_are_red_and_italic() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = filter_app(dir.path());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = ListStates::default();

        type_text(&mut app, "zzz");
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        assert_input_note_style(&terminal, 22, "No matches");

        app.handle_key(ctrl('u'));
        app.handle_key(KeyCode::Tab);
        type_text(&mut app, "(");
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        assert_input_note_style(&terminal, 22, "Invalid regex");
    }

    #[test]
    fn search_messages_are_red_and_italic_like_the_filter() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = editing_app(dir.path());
        let mut terminal = Terminal::new(TestBackend::new(200, 10)).unwrap();
        let mut state = ListStates::default();
        app.handle_key(ctrl('g'));

        // Search box in rows 1–3, the message on its bottom border.
        type_text(&mut app, "zzz");
        app.handle_key(KeyCode::Enter);
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        assert_input_note_style(&terminal, 3, "No matches");

        app.handle_key(KeyCode::Tab);
        type_text(&mut app, "(");
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        assert_input_note_style(&terminal, 3, "Invalid regex");
    }

    #[test]
    fn no_matches_is_shown_on_the_filter_box_not_as_an_empty_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = filter_app(dir.path());
        type_text(&mut app, "zzz");
        let rows = draw(&app, 80, 24);
        assert!(rows[20].contains("─ 0/3 ┐│"), "{rows:#?}");
        assert!(rows[22].starts_with("└ No matches ─"), "{rows:#?}");
        let all = rows.concat();
        assert!(!all.contains("empty directory"), "{rows:#?}");
        assert!(rows[1].contains("(nothing selected)"), "{rows:#?}");
        assert!(!all.contains('>'), "nothing selected: {rows:#?}");
    }

    #[test]
    fn applied_filter_shows_its_text_without_a_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = filter_app(dir.path());
        let cursor_cell = |app: &App| {
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            let mut state = ListStates::default();
            terminal.draw(|f| render(f, app, &mut state)).unwrap();
            // Right after "rs" in the field.
            terminal.backend().buffer()[(3, 21)].modifier
        };
        assert!(cursor_cell(&app).contains(Modifier::REVERSED));

        app.handle_key(KeyCode::Enter);
        assert!(!cursor_cell(&app).contains(Modifier::REVERSED));
        let rows = draw(&app, 80, 24);
        assert!(rows[21].starts_with("│rs "), "{rows:#?}");
        assert!(rows[20].starts_with("┌ Filter [text] ─"), "{rows:#?}");
        // Back to the viewer's hint line.
        assert!(rows[23].ends_with("q quit · F1 help "), "{rows:#?}");

        // Esc in the field removes the box.
        app.handle_key(KeyCode::Char('/'));
        app.handle_key(KeyCode::Esc);
        let rows = draw(&app, 80, 24);
        assert!(!rows.concat().contains("Filter"), "{rows:#?}");
        assert!(rows[22].starts_with("└ 1 hidden ─"), "{rows:#?}");
    }

    #[test]
    fn filter_titles_fit_into_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..120 {
            fs::write(dir.path().join(format!("f{i:03}")), "x").unwrap();
        }
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        app.handle_key(KeyCode::Tab);
        type_text(&mut app, "1");
        let rows = draw(&app, 80, 24);
        // 39 of 120 names contain a "1"; both titles are complete.
        assert!(
            rows[20].starts_with("┌ Filter [regex] ── 39/120 ┐│"),
            "{rows:#?}"
        );
        // "1[0-1]$": f010, f011, f110, f111.
        type_text(&mut app, "[0-1]$");
        let rows = draw(&app, 80, 24);
        assert!(
            rows[20].starts_with("┌ Filter [regex] ─── 4/120 ┐│"),
            "{rows:#?}"
        );
    }

    #[test]
    fn filter_box_renders_at_any_size() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = filter_app(dir.path());
        for _ in 0..2 {
            for (w, h) in [(0, 0), (1, 1), (5, 2), (10, 3), (20, 4), (30, 6), (300, 10)] {
                draw(&app, w, h);
            }
            type_text(&mut app, "zzz");
        }
    }

    /// Editor with unsaved changes and the "Reload from disk?" popup open.
    fn reload_popup_app(dir: &std::path::Path) -> App {
        let mut app = editing_app(dir);
        app.handle_key(KeyCode::Char('x'));
        app.handle_key(KeyCode::F(5));
        assert_eq!(app.current_mode(), Mode::ConfirmReload);
        app
    }

    #[test]
    fn reload_popup_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let app = reload_popup_app(dir.path());
        let rows = draw(&app, 80, 24);
        let all = rows.concat();

        assert!(all.contains("┌ Reload from disk? "), "{rows:#?}");
        assert!(all.contains("Unsaved changes will be lost."), "{rows:#?}");
        // The popup lists only its own choices (centered, without F1).
        assert!(
            rows.iter().any(|row| row.contains('│')
                && row.contains("r reload · c cancel")
                && !row.contains("F1")),
            "{rows:#?}"
        );
        assert!(!all.contains("Close editor"), "{rows:#?}");
        assert_eq!(
            rows[23].trim_end(),
            " r reload · c cancel · F1 help",
            "{rows:#?}"
        );
        // The document stays visible around the popup.
        assert!(rows[1].contains("1 xfirst line"), "{rows:#?}");
    }

    #[test]
    fn reload_popup_on_tiny_terminals_does_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let app = reload_popup_app(dir.path());
        for (w, h) in [(0, 0), (1, 1), (5, 2), (10, 3), (20, 6), (300, 10)] {
            draw(&app, w, h);
        }
    }

    #[test]
    fn viewer_status_bar_shows_edit_errors() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("bin"), [b'x', 0]).unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Enter);

        let mut terminal = Terminal::new(TestBackend::new(100, 6)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(
            rows[5].starts_with(" Cannot edit file (binary file)"),
            "{rows:#?}"
        );
    }

    // --- history view ("H") ---

    #[test]
    fn history_view_fits_into_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("some/nested/path/deep_target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("inside.txt"), "x").unwrap();
        let mut app = App::new(&target).unwrap();
        app.handle_key(KeyCode::Backspace);
        app.handle_key(KeyCode::Char('H'));

        let rows = draw(&app, 80, 24);
        assert!(rows[0].starts_with("┌ History ─"), "{rows:#?}");
        // The long temp path is cut from the left; its end stays visible
        // and nothing spills into the preview (list pane = 28 columns).
        assert!(rows[1].starts_with("│> …"), "{rows:#?}");
        assert!(rows[1].contains("/deep_target"), "{rows:#?}");
        assert_eq!(rows[1].chars().nth(27), Some('│'), "{rows:#?}");
        // The preview shows the place's directory.
        assert!(rows[1].contains("inside.txt"), "{rows:#?}");
        assert!(
            rows[23].ends_with("Enter go to · Esc back · q quit · F1 help "),
            "{rows:#?}"
        );
    }

    #[test]
    fn history_title_looks_like_the_path_title_and_has_no_hidden_marker() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".dot"), "").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('.'));
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(rows[8].contains("hidden shown"), "{rows:#?}");
        // A character of the path title.
        let path_title = terminal.backend().buffer()[(2, 0)].clone();

        app.handle_key(KeyCode::Char('H'));
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(rows[0].starts_with("┌ History ─"), "{rows:#?}");
        assert!(!rows[8].contains("hidden"), "{rows:#?}");
        // Only `cwd` in the history: nothing to list, the preview says so.
        assert!(rows.concat().contains(NO_PLACES), "{rows:#?}");
        // "H" of the title: same color, background and modifiers as the
        // path title of the file list.
        let history_title = &terminal.backend().buffer()[(2, 0)];
        assert_eq!(history_title.fg, THEME.list_title.fg.unwrap());
        assert_eq!(history_title.fg, path_title.fg);
        assert_eq!(history_title.bg, path_title.bg);
        assert_eq!(history_title.modifier, path_title.modifier);
    }

    #[test]
    fn file_list_keeps_its_scroll_position_across_the_place_views() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..30 {
            fs::write(dir.path().join(format!("f{i:02}.txt")), "").unwrap();
        }
        let mut app = App::new(dir.path()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = ListStates::default();
        for _ in 0..25 {
            app.handle_key(KeyCode::Down);
        }
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let before = screen(&terminal);
        let offset = state.files.offset();
        assert!(offset > 0);

        for key in ['H', 'B'] {
            app.handle_key(KeyCode::Char(key));
            terminal.draw(|f| render(f, &app, &mut state)).unwrap();
            assert_eq!(
                state.files.offset(),
                offset,
                "{key}: untouched while hidden"
            );
            app.handle_key(KeyCode::Esc);
            terminal.draw(|f| render(f, &app, &mut state)).unwrap();
            assert_eq!(state.files.offset(), offset, "{key}");
            assert_eq!(screen(&terminal), before, "{key}");
        }
    }

    // --- bookmark view ("B") ---

    #[test]
    fn bookmark_rows_have_a_marker_column() {
        let text = |line: Line| line.to_string();
        assert_eq!(text(bookmark_line("~/a", true, 10)), "* ~/a");
        assert_eq!(text(bookmark_line("~/a", false, 10)), "  ~/a");
        // The path is cut from the left to the width minus the marker.
        assert_eq!(text(bookmark_line("/long/path/x", true, 8)), "* …ath/x");
        assert_eq!(text(bookmark_line("/x", false, 0)), "  ");
        assert_eq!(
            bookmark_line("/x", true, 5).spans[0].style,
            THEME.bookmark_marker
        );
    }

    #[test]
    fn bookmark_view_fits_into_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("some/nested/path/deep_target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("inside.txt"), "x").unwrap();
        let mut app = App::new(&target).unwrap();
        app.handle_key(KeyCode::Char('m'));
        app.handle_key(KeyCode::Backspace);
        app.handle_key(KeyCode::Char('m'));
        app.handle_key(KeyCode::Char('B'));

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(rows[0].starts_with("┌ Bookmarks ─"), "{rows:#?}");
        // Selected, not the current directory: blank marker column, the
        // long temp path cut from the left (list pane = 28 columns).
        assert!(rows[1].starts_with("│>   …"), "{rows:#?}");
        assert!(rows[1].contains("/deep_target"), "{rows:#?}");
        assert_eq!(rows[1].chars().nth(27), Some('│'), "{rows:#?}");
        // The current directory ("…/path") carries the marker.
        assert!(rows[2].starts_with("│  * …"), "{rows:#?}");
        assert!(rows[2].contains("/nested/path│"), "{rows:#?}");
        assert_eq!(rows[2].chars().nth(27), Some('│'), "{rows:#?}");
        let marker = &terminal.backend().buffer()[(3, 2)];
        assert_eq!(marker.symbol(), "*");
        assert_eq!(marker.fg, THEME.bookmark_marker.fg.unwrap());
        // The preview shows the selected place's directory.
        assert!(rows[1].contains("inside.txt"), "{rows:#?}");
        // Hint line complete, the directory info still starts on the left.
        assert!(
            rows[23].ends_with("Enter go to · Esc back · d remove · q quit · F1 help "),
            "{rows:#?}"
        );
        assert!(rows[23].starts_with(" Directory"), "{rows:#?}");
    }

    #[test]
    fn empty_bookmark_view_says_how_to_add_one() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".dot"), "").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = ListStates::default();
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let path_title = terminal.backend().buffer()[(2, 0)].clone();
        assert!(screen(&terminal)[22].contains("1 hidden"));

        app.handle_key(KeyCode::Char('B'));
        terminal.draw(|f| render(f, &app, &mut state)).unwrap();
        let rows = screen(&terminal);
        assert!(rows[0].starts_with("┌ Bookmarks ─"), "{rows:#?}");
        assert!(
            rows[1].contains(NO_BOOKMARKS),
            "fits the preview: {rows:#?}"
        );
        assert!(!rows[22].contains("hidden"), "{rows:#?}");
        let title = &terminal.backend().buffer()[(2, 0)];
        assert_eq!(title.fg, path_title.fg);
        assert_eq!(title.modifier, path_title.modifier);
    }

    // --- file management ('n', 'N', 'r', 'd') ---

    /// A name of 120 characters, far wider than the status bar's room.
    fn long_name() -> String {
        format!("{}-end.txt", "a-very-long-file-name".repeat(5))
    }

    fn select_name(app: &mut App, name: &str) {
        app.handle_key(KeyCode::Home);
        for _ in 0..app.visible_len() {
            if app.selected_entry().is_some_and(|e| e.name == name) {
                return;
            }
            app.handle_key(KeyCode::Down);
        }
        panic!("{name} not listed");
    }

    #[test]
    fn name_field_sits_below_the_list_at_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), "x").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('r'));
        let rows = draw(&app, 80, 24);
        assert!(rows[0].starts_with("┌ "), "{rows:#?}");
        assert!(rows[19].starts_with("└"), "{rows:#?}");
        assert!(rows[20].starts_with("┌ Rename ─"), "{rows:#?}");
        assert!(rows[21].starts_with("│notes.txt "), "{rows:#?}");
        assert!(rows[22].starts_with("└──────"), "{rows:#?}");
        assert!(
            rows[23].ends_with("Enter ok · Esc cancel · F1 help "),
            "{rows:#?}"
        );
        app.handle_key(KeyCode::Esc);
        app.handle_key(KeyCode::Char('N'));
        let rows = draw(&app, 80, 24);
        assert!(rows[20].starts_with("┌ New directory ─"), "{rows:#?}");
        assert!(rows[21].starts_with("│ "), "empty: {rows:#?}");
        assert!(
            rows[22].contains(" ';' separates names "),
            "separator note: {rows:#?}"
        );
        app.handle_key(KeyCode::Esc);
        let rows = draw(&app, 80, 24);
        assert!(!rows.concat().contains("New directory"), "{rows:#?}");
        assert!(rows[23].ends_with("q quit · F1 help "), "{rows:#?}");
    }

    #[test]
    fn name_field_covers_an_applied_filter_box() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = filter_app(dir.path());
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('n'));
        let rows = draw(&app, 80, 24);
        assert!(rows[20].starts_with("┌ New file ─"), "{rows:#?}");
        assert!(!rows.concat().contains("Filter"), "{rows:#?}");
        app.handle_key(KeyCode::Esc);
        let rows = draw(&app, 80, 24);
        assert!(rows[20].starts_with("┌ Filter [text] ─"), "{rows:#?}");
    }

    #[test]
    fn delete_question_keeps_its_core_and_the_hints_at_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        let name = long_name();
        fs::write(dir.path().join(&name), "x").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('d'));
        let rows = draw(&app, 80, 24);
        let bar = &rows[23];
        assert!(bar.starts_with(" Delete file 'a-very-long"), "{bar}");
        assert!(bar.contains("…"), "{bar}");
        assert!(bar.contains("-end.txt'? (y/N)"), "{bar}");
        assert!(bar.ends_with("y delete · n/Esc cancel · F1 help "), "{bar}");
        // A short name stays whole.
        fs::write(dir.path().join("a"), "x").unwrap();
        app.handle_key(KeyCode::Esc);
        app.refresh();
        select_name(&mut app, "a");
        app.handle_key(KeyCode::Char('d'));
        let rows = draw(&app, 80, 24);
        assert!(
            rows[23].starts_with(" Delete file 'a'? (y/N)  "),
            "{rows:#?}"
        );
        // A long directory name with a count: only the name is shortened.
        app.handle_key(KeyCode::Esc);
        let full = dir.path().join(format!("{name}-dir"));
        fs::create_dir(&full).unwrap();
        for i in 0..12 {
            fs::write(full.join(i.to_string()), "x").unwrap();
        }
        app.refresh();
        select_name(&mut app, &format!("{name}-dir"));
        app.handle_key(KeyCode::Char('d'));
        let bar = &draw(&app, 80, 24)[23];
        assert!(bar.starts_with(" Delete 'a-ver"), "{bar}");
        assert!(bar.contains("…"), "{bar}");
        assert!(bar.contains("-dir' with 12 entries? (y/N)"), "{bar}");
        assert!(bar.ends_with("y delete · n/Esc cancel · F1 help "), "{bar}");
        // The longest count still leaves room for part of the name.
        let Some(Prompt::ConfirmDelete(question)) = &mut app.prompt else {
            panic!("question open");
        };
        question.contents = Some(Count {
            entries: fileops::COUNT_LIMIT,
            more: true,
        });
        let bar = &draw(&app, 80, 24)[23];
        assert!(bar.starts_with(" Delete 'a-"), "{bar}");
        assert!(bar.contains("…"), "{bar}");
        assert!(bar.contains("' with 10000+ entries? (y/N)"), "{bar}");
        assert!(bar.ends_with("y delete · n/Esc cancel · F1 help "), "{bar}");
    }

    #[test]
    fn file_errors_keep_their_core_and_the_hints_at_80_columns() {
        let dir = tempfile::tempdir().unwrap();
        let name = long_name();
        fs::create_dir(dir.path().join(&name)).unwrap();
        let mut app = App::new(dir.path()).unwrap();
        // Delete fails (asked as empty, filled before the answer): status
        // bar of the list.
        app.handle_key(KeyCode::Char('d'));
        fs::write(dir.path().join(&name).join("inner"), "x").unwrap();
        app.handle_key(KeyCode::Char('y'));
        let bar = &draw(&app, 80, 24)[23];
        assert!(
            bar.starts_with(" Delete failed: directory not empty: a-very-long"),
            "{bar}"
        );
        assert!(bar.contains("…"), "{bar}");
        assert!(bar.ends_with("q quit · F1 help "), "{bar}");
        // Create fails: the field stays open with its hints.
        app.handle_key(KeyCode::Char('N'));
        type_text(&mut app, &name);
        app.handle_key(KeyCode::Enter);
        let bar = &draw(&app, 80, 24)[23];
        assert!(
            bar.starts_with(" Create failed: already exists: a-very"),
            "{bar}"
        );
        assert!(bar.ends_with("Enter ok · Esc cancel · F1 help "), "{bar}");
        // The longest name rule fits completely next to the hints.
        app.handle_key(ctrl('u'));
        type_text(&mut app, &"x".repeat(256));
        app.handle_key(KeyCode::Enter);
        let bar = &draw(&app, 80, 24)[23];
        assert!(bar.starts_with(" name longer than 255 bytes  "), "{bar}");
    }

    #[test]
    fn file_management_renders_at_any_size() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(long_name()), "x").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        for key in ['r', 'd'] {
            app.handle_key(KeyCode::Char(key));
            for (w, h) in [(0, 0), (1, 1), (5, 3), (20, 6), (80, 24), (300, 10)] {
                draw(&app, w, h);
            }
            app.handle_key(KeyCode::Esc);
        }
    }
}
