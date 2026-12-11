//! Layout and styling of the bars: the viewer status bar (file info on the
//! left, key help on the right) and the editor's title and help lines. Only
//! pure functions, so it can be tested without a terminal. The colors come
//! from `crate::theme`.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::fileinfo::{InfoFields, InfoState, info_fields};
use crate::keymap::HelpItem;
use crate::theme::Theme;
use crate::transfer::Progress;

/// Kind of a temporary message in the editor help line or the viewer status
/// bar: only errors are red, everything else (a successful operation, a
/// state change) is green.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    Info,
    Error,
}

impl MessageKind {
    /// `theme.success` for `Info`, `theme.warning` for `Error`.
    pub fn style(self, theme: &Theme) -> Style {
        match self {
            Self::Info => theme.success,
            Self::Error => theme.warning,
        }
    }
}

/// Separator between the fields of the file info.
const INFO_SEPARATOR: &str = " │ ";
/// Separator between the entries of the help.
const HELP_SEPARATOR: &str = " · ";
/// Minimum number of spaces between info and help.
const MIN_GAP: usize = 2;
const NO_INFO: &str = "No information available";
/// Shown while preview and file info are read in the background (status
/// bar and preview pane).
pub const LOADING: &str = "loading…";

/// Left part of the status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusInfo {
    /// Nothing is selected; the left part stays empty.
    None,
    Fields(InfoFields),
    /// Reading the metadata failed.
    Unavailable,
    /// The metadata is still being read in the background.
    Loading,
    /// A short message shown instead of the info, e.g. why a file cannot be
    /// edited (`Error`, red) or that a bookmark was set (`Info`, green).
    Message(String, MessageKind),
    /// A question such as "Delete file 'name'? (y/N)": when space is short
    /// only `name` is shortened (in the middle), so the question stays
    /// readable.
    Question {
        prefix: String,
        name: String,
        suffix: String,
    },
}

impl From<&InfoState> for StatusInfo {
    fn from(state: &InfoState) -> Self {
        match state {
            InfoState::None => Self::None,
            InfoState::Available(info) => Self::Fields(info_fields(info)),
            InfoState::Unavailable => Self::Unavailable,
            InfoState::Loading => Self::Loading,
        }
    }
}

/// Builds the status bar for a terminal `width` (in display cells).
///
/// The hints have priority: they are right-aligned and always shown whole.
/// The info is left-aligned in the remaining space (keeping a gap of
/// `MIN_GAP`); when it does not fit, its details are dropped from the end
/// (permissions, then time, then size) and finally the rest is cut with "…".
/// If not even the hints fit, they are cut with "…" and the info is left out.
///
/// An optional `lead` (clipboard badge or paste progress) comes in front of
/// the info: after the hints it has priority, the info gets the rest.
pub fn status_line(
    width: usize,
    lead: Option<&Lead>,
    info: &StatusInfo,
    hints: &[HelpItem],
    theme: &Theme,
) -> Line<'static> {
    let hints = help_spans(hints, theme);
    let hints_width = spans_width(&hints);
    if hints_width > width {
        return fit_to_width(hints, width, theme);
    }
    let mut room = (width - hints_width).saturating_sub(MIN_GAP);
    let mut spans = Vec::new();
    if let Some(lead) = lead {
        spans = match lead {
            Lead::Badge(badge) => fit_badge(badge, room, theme),
            Lead::Progress(label) => fit_progress(label, room, theme),
        };
        room -= spans_width(&spans);
        let separator = BADGE_SEPARATOR.width();
        if *info != StatusInfo::None && room > separator + 1 {
            spans.push(Span::styled(BADGE_SEPARATOR, theme.separator));
            room -= separator;
        } else {
            room = 0;
        }
    }
    spans.extend(fit_info(info, room, theme));
    let fill = width - spans_width(&spans) - hints_width;
    spans.push(Span::styled(" ".repeat(fill), theme.text));
    spans.extend(hints);
    spans.retain(|span| !span.content.is_empty());
    Line::from(spans).style(theme.text)
}

/// A label that stays on the left of the status bar while a state lasts,
/// e.g. the clipboard "Copy: 'name'": only `name` is shortened (in the
/// middle) when space is short.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    pub prefix: String,
    pub name: String,
    pub suffix: String,
}

/// What stays on the left of the status bar while a state lasts.
#[derive(Debug, Clone, PartialEq)]
pub enum Lead {
    /// The clipboard.
    Badge(Badge),
    /// A running paste (it replaces the clipboard badge).
    Progress(ProgressLabel),
}

/// The progress of a running paste, ready to be drawn:
/// " Copying 3/12 ██████░░░░  45% name".
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressLabel {
    /// "Copying", "Moving", "Counting…" or "Cancelling…".
    pub verb: &'static str,
    /// "3/12"; empty before the first entry.
    pub position: String,
    /// The share of the bytes done; `None` while there is nothing to count
    /// yet (counting, moves on the same file system).
    pub ratio: Option<f64>,
    /// The entry in progress.
    pub name: String,
}

impl ProgressLabel {
    pub fn new(progress: &Progress, cancelling: bool) -> Self {
        let verb = if cancelling {
            "Cancelling…"
        } else if progress.counting {
            "Counting…"
        } else {
            progress.verb()
        };
        let (position, name) = match &progress.current {
            Some((index, name)) => (
                format!("{}/{}", index + 1, progress.count),
                if progress.counting {
                    String::new()
                } else {
                    name.clone()
                },
            ),
            None => (String::new(), String::new()),
        };
        Self {
            verb,
            position,
            ratio: progress.ratio().filter(|_| !progress.counting),
            name,
        }
    }
}

/// Width of the progress bar in cells.
const BAR_WIDTH: usize = 10;

/// The name of the entry in progress is shown only with at least this many
/// cells (fewer if the name is shorter).
const MIN_PROGRESS_NAME: usize = 6;

/// The progress spans without the name: verb, position (if `position`),
/// bar (if `bar`) and percentage.
fn progress_spans(
    label: &ProgressLabel,
    position: bool,
    bar: bool,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(format!(" {}", label.verb), theme.text)];
    if position && !label.position.is_empty() {
        spans.push(Span::styled(format!(" {}", label.position), theme.text));
    }
    if let Some(ratio) = label.ratio {
        if bar {
            let done = ((ratio * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
            spans.push(Span::styled(" ", theme.text));
            spans.push(Span::styled("█".repeat(done), theme.progress_done));
            spans.push(Span::styled(
                "░".repeat(BAR_WIDTH - done),
                theme.progress_todo,
            ));
        }
        // Rounded down: 100% only when everything is done.
        let percent = (ratio * 100.0).floor() as u32;
        spans.push(Span::styled(format!(" {percent:>3}%"), theme.text));
    }
    spans
}

/// The progress in at most `room` cells, starting with a space like the
/// info. When space is short the name is shortened in the middle, then
/// left out, then the position, then the bar; finally cut with "…".
fn fit_progress(label: &ProgressLabel, room: usize, theme: &Theme) -> Vec<Span<'static>> {
    let full = progress_spans(label, true, true, theme);
    if !label.name.is_empty() {
        let name_room = room.saturating_sub(spans_width(&full) + 1);
        if name_room > 0 && name_room >= label.name.width().min(MIN_PROGRESS_NAME) {
            let mut spans = full;
            spans.push(Span::styled(
                format!(" {}", shorten_middle(&label.name, name_room)),
                theme.clipboard,
            ));
            return spans;
        }
    }
    let mut candidates = vec![
        full,
        progress_spans(label, false, true, theme),
        progress_spans(label, false, false, theme),
    ];
    match candidates
        .iter()
        .position(|spans| spans_width(spans) <= room)
    {
        Some(i) => candidates.swap_remove(i),
        None => candidates
            .pop()
            .map(|spans| truncate_spans(spans, room, theme.text))
            .unwrap_or_default(),
    }
}

/// Separator between the badge and the info (the info brings its own
/// leading space).
const BADGE_SEPARATOR: &str = " │";

/// Styled spans of the info with at most `room` cells: as many details as
/// fit (dropped from the end), otherwise the type field cut with "…".
/// Every variant starts with a space to keep the text off the screen edge.
fn fit_info(info: &StatusInfo, room: usize, theme: &Theme) -> Vec<Span<'static>> {
    let mut candidates: Vec<Vec<Span<'static>>> = match info {
        StatusInfo::None => return Vec::new(),
        StatusInfo::Unavailable => {
            vec![vec![Span::styled(format!(" {NO_INFO}"), theme.warning)]]
        }
        StatusInfo::Loading => vec![vec![Span::styled(format!(" {LOADING}"), theme.text)]],
        StatusInfo::Message(text, kind) => {
            vec![vec![Span::styled(format!(" {text}"), kind.style(theme))]]
        }
        StatusInfo::Question {
            prefix,
            name,
            suffix,
        } => {
            let fixed = 1 + prefix.width() + suffix.width();
            let name = shorten_middle(name, room.saturating_sub(fixed).max(1));
            vec![vec![Span::styled(
                format!(" {prefix}{name}{suffix}"),
                theme.warning,
            )]]
        }
        StatusInfo::Fields(fields) => {
            let mut kind = vec![Span::styled(format!(" {}", fields.kind), theme.kind)];
            if !fields.kind_suffix.is_empty() {
                kind.push(Span::styled(fields.kind_suffix.clone(), theme.text));
            }
            // All details first, then one fewer each time, down to none.
            (0..=fields.details.len())
                .rev()
                .map(|count| {
                    let mut spans = kind.clone();
                    for detail in &fields.details[..count] {
                        spans.push(Span::styled(INFO_SEPARATOR, theme.separator));
                        spans.push(Span::styled(detail.clone(), theme.text));
                    }
                    spans
                })
                .collect()
        }
    };
    match candidates
        .iter()
        .position(|spans| spans_width(spans) <= room)
    {
        Some(i) => candidates.swap_remove(i),
        // Nothing fits: the shortest candidate (no details) is cut.
        None => candidates
            .pop()
            .map(|spans| truncate_spans(spans, room, theme.text))
            .unwrap_or_default(),
    }
}

/// The badge in at most `room` cells, starting with a space like the info:
/// the name shortened in the middle, or everything cut with "…" if not even
/// the fixed text fits.
fn fit_badge(badge: &Badge, room: usize, theme: &Theme) -> Vec<Span<'static>> {
    let fixed = 1 + badge.prefix.width() + badge.suffix.width();
    let min_name = usize::from(!badge.name.is_empty());
    if fixed + min_name > room {
        let full = format!(" {}{}{}", badge.prefix, badge.name, badge.suffix);
        return truncate_spans(
            vec![Span::styled(full, theme.clipboard)],
            room,
            theme.clipboard,
        );
    }
    let name = shorten_middle(&badge.name, room - fixed);
    vec![Span::styled(
        format!(" {}{name}{}", badge.prefix, badge.suffix),
        theme.clipboard,
    )]
}

fn help_spans(help: &[HelpItem], theme: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (i, (key, description)) in help.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(HELP_SEPARATOR, theme.separator));
        }
        spans.push(Span::styled(*key, theme.key));
        spans.push(Span::styled(format!(" {description}"), theme.text));
    }
    spans.push(Span::styled(" ", theme.text));
    spans
}

/// Cuts `spans` so they plus a trailing "…" take at most `width` cells,
/// keeping each span's style. Expects the spans to be wider than `width`.
fn truncate_spans(spans: Vec<Span<'static>>, width: usize, ellipsis: Style) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let budget = width - 1; // "…" takes one cell
    let mut used = 0;
    let mut out = Vec::new();
    for span in spans {
        let mut text = String::new();
        let mut cut = false;
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > budget {
                cut = true;
                break;
            }
            used += w;
            text.push(c);
        }
        if !text.is_empty() {
            out.push(Span::styled(text, span.style));
        }
        if cut {
            break;
        }
    }
    out.push(Span::styled("…", ellipsis));
    out
}

fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| span.content.width()).sum()
}

/// Pads `spans` with spaces to exactly `width` cells, or cuts them with "…"
/// when they are wider.
fn fit_to_width(spans: Vec<Span<'static>>, width: usize, theme: &Theme) -> Line<'static> {
    let mut spans = if spans_width(&spans) > width {
        truncate_spans(spans, width, theme.text)
    } else {
        spans
    };
    let fill = width.saturating_sub(spans_width(&spans));
    spans.push(Span::styled(" ".repeat(fill), theme.text));
    spans.retain(|span| !span.content.is_empty());
    Line::from(spans).style(theme.text)
}

/// Builds the bottom line of a full-screen view (editor, help page) for a
/// terminal `width`: the `hints`, or a `message` instead of them; cut with
/// "…" when too long.
pub fn help_line(
    width: usize,
    hints: &[HelpItem],
    message: Option<(&str, MessageKind)>,
    theme: &Theme,
) -> Line<'static> {
    let spans = match message {
        Some((text, kind)) => vec![Span::styled(format!(" {text}"), kind.style(theme))],
        None => {
            let mut spans = vec![Span::styled(" ", theme.text)];
            spans.extend(help_spans(hints, theme));
            spans
        }
    };
    fit_to_width(spans, width, theme)
}

/// Cursor position and document size in the editor, all values 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPosition {
    pub line: usize,
    pub column: usize,
    /// Total number of lines in the document.
    pub total: usize,
}

/// Position labels in priority order: "line:column / total" first, then
/// the shorter "line:column" for when space is short.
pub fn position_labels(pos: CursorPosition) -> [String; 2] {
    let short = format!("{}:{}", pos.line, pos.column);
    [format!("{short} / {}", pos.total), short]
}

/// Builds the editor's title line: the path (cut from the left if needed)
/// followed by "[+]" for unsaved changes on the left, the cursor position on
/// the right. When space is short, the line total is dropped first, then the
/// whole cursor position; the path is never overwritten.
pub fn editor_title_line(
    width: usize,
    path: &str,
    modified: bool,
    cursor: CursorPosition,
    theme: &Theme,
) -> Line<'static> {
    const MARKER: &str = " [+]";
    let marker = if modified { MARKER } else { "" };
    let left_width = 1 + path.width() + marker.width();
    let right = position_labels(cursor)
        .into_iter()
        .map(|label| format!("{label} "))
        .find(|right| left_width + MIN_GAP + right.width() <= width);

    let mut spans = Vec::new();
    if let Some(right) = right {
        spans.push(Span::styled(format!(" {path}"), theme.title));
        spans.push(Span::styled(marker, theme.modified));
        let fill = width - left_width - right.width();
        spans.push(Span::styled(" ".repeat(fill), theme.title));
        spans.push(Span::styled(right, theme.title));
    } else {
        // Keep the marker visible as long as possible; shorten the path.
        let path_budget = width.saturating_sub(1 + marker.width());
        if width > marker.width() {
            spans.push(Span::styled(
                format!(" {}", truncate_left(path, path_budget)),
                theme.title,
            ));
        }
        spans.push(Span::styled(marker, theme.modified));
    }
    fit_to_width(spans, width, theme)
}

/// Shortens `text` in the middle so its display width is at most
/// `max_width`, putting "…" where something was cut out. Keeps the start and
/// the end (e.g. the extension of a file name) visible.
pub fn shorten_middle(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let budget = max_width - 1; // "…" takes one cell
    let tail_budget = budget / 2;
    let head_budget = budget - tail_budget;
    let take = |chars: &mut dyn Iterator<Item = char>, budget: usize| {
        let mut used = 0;
        let mut out = Vec::new();
        for c in chars {
            let w = c.width().unwrap_or(0);
            if used + w > budget {
                break;
            }
            used += w;
            out.push(c);
        }
        out
    };
    let head = take(&mut text.chars(), head_budget);
    let mut tail = take(&mut text.chars().rev(), tail_budget);
    tail.reverse();
    head.into_iter()
        .chain(std::iter::once('…'))
        .chain(tail)
        .collect()
}

/// Shortens `text` from the left so its display width is at most `max_width`,
/// prefixing "…" when something was cut off. Keeps the end of the text visible.
pub fn truncate_left(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let budget = max_width - 1; // "…" takes one cell
    let mut used = 0;
    let mut suffix: Vec<char> = Vec::new();
    for c in text.chars().rev() {
        let w = c.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        suffix.push(c);
    }
    std::iter::once('…')
        .chain(suffix.into_iter().rev())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{self, Mode};
    use crate::theme::THEME;

    fn file_fields() -> StatusInfo {
        StatusInfo::Fields(InfoFields {
            kind: "File",
            kind_suffix: String::new(),
            details: vec![
                "2.0 KB".into(),
                "2026-03-04 05:06".into(),
                "rw-r--r--".into(),
            ],
        })
    }

    // A space before the type and after the hints keeps the text off the
    // screen edges.
    const INFO_TEXT: &str = " File │ 2.0 KB │ 2026-03-04 05:06 │ rw-r--r--";
    const HINTS: &str = "q quit · F1 help ";

    /// Status line with the hints derived from the viewer keymap.
    fn line(width: usize, info: &StatusInfo) -> Line<'static> {
        status_line(width, None, info, &keymap::hints(Mode::ViewerList), &THEME)
    }

    /// The status line at `width` must look like `info`, padding, hints.
    fn assert_layout(width: usize, info: &str) {
        let expected = format!(
            "{info}{}{HINTS}",
            " ".repeat(width - info.width() - HINTS.width())
        );
        assert_eq!(
            text(&line(width, &file_fields())),
            expected,
            "width {width}"
        );
    }

    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn style_of(line: &Line, content: &str) -> Style {
        line.spans
            .iter()
            .find(|s| s.content == content)
            .map(|s| s.style)
            .unwrap_or_else(|| panic!("no span {content:?} in {line:?}"))
    }

    #[test]
    fn enough_space_shows_info_left_and_hints_right() {
        assert_layout(120, INFO_TEXT);
    }

    #[test]
    fn keeps_at_least_two_spaces_between_info_and_hints() {
        let exact = INFO_TEXT.width() + MIN_GAP + HINTS.width();
        assert_eq!(
            text(&line(exact, &file_fields())),
            format!("{INFO_TEXT}  {HINTS}")
        );
    }

    #[test]
    fn hints_win_and_details_are_dropped_from_the_end() {
        let fits = |info: &str| info.width() + MIN_GAP + HINTS.width();
        let steps = [
            INFO_TEXT,
            " File │ 2.0 KB │ 2026-03-04 05:06", // permissions dropped
            " File │ 2.0 KB",                    // then the time
            " File",                             // then the size
        ];
        for pair in steps.windows(2) {
            assert_layout(fits(pair[0]), pair[0]);
            assert_layout(fits(pair[0]) - 1, pair[1]);
        }
        assert_layout(fits(" File"), " File");
        // Finally the type is cut.
        assert_layout(fits(" File") - 1, " Fi…");
        assert_layout(MIN_GAP + 2 + HINTS.width(), " …");
        assert_layout(MIN_GAP + 1 + HINTS.width(), "…");
        assert_layout(MIN_GAP + HINTS.width(), "");
        assert_layout(HINTS.width(), "");
    }

    #[test]
    fn hints_are_cut_when_even_they_do_not_fit() {
        let width = HINTS.width() - 1;
        assert_eq!(text(&line(width, &file_fields())), "q quit · F1 hel…");
        assert_eq!(text(&line(1, &file_fields())), "…");
        assert_eq!(text(&line(0, &file_fields())), "");
    }

    #[test]
    fn every_width_is_filled_exactly_without_panic() {
        let infos = [
            StatusInfo::None,
            StatusInfo::Unavailable,
            StatusInfo::Message(
                "Directory unavailable, moved up to /tmp/日本".into(),
                MessageKind::Error,
            ),
            file_fields(),
            StatusInfo::Fields(InfoFields {
                kind: "Symlink",
                kind_suffix: " → /tmp/日本語/Größe".into(),
                details: vec!["2026-03-04 05:06".into()],
            }),
        ];
        for width in 0..=100 {
            for info in &infos {
                let text = text(&line(width, info));
                assert_eq!(text.width(), width, "width {width}: {text:?}");
                if width >= HINTS.width() {
                    assert!(text.ends_with(HINTS), "width {width}: {text:?}");
                }
            }
        }
    }

    #[test]
    fn hints_are_right_aligned_without_info() {
        let text = text(&line(80, &StatusInfo::None));
        assert_eq!(text, format!("{}{HINTS}", " ".repeat(80 - HINTS.width())));
    }

    #[test]
    fn widths_use_display_cells() {
        let info = StatusInfo::Fields(InfoFields {
            kind: "File",
            kind_suffix: String::new(),
            details: vec!["1 B".into(), "日本語/Größe".into()],
        });
        let full = " File │ 1 B │ 日本語/Größe";
        assert_eq!(full.width(), 26);
        let width = 26 + MIN_GAP + HINTS.width();
        assert!(text(&line(width, &info)).starts_with(full));
        assert!(text(&line(width - 1, &info)).starts_with(" File │ 1 B  "));

        // A wide character that does not fit is left out entirely.
        let message = StatusInfo::Message("日本語".into(), MessageKind::Info);
        let room = |cells: usize| cells + MIN_GAP + HINTS.width();
        assert!(text(&line(room(6), &message)).starts_with(" 日本…  "));
        let cut = text(&line(room(5), &message));
        assert!(cut.starts_with(" 日…   "), "{cut:?}");
        assert_eq!(cut.width(), room(5));
    }

    #[test]
    fn symlink_target_belongs_to_the_type_field() {
        let info = StatusInfo::Fields(InfoFields {
            kind: "Symlink",
            kind_suffix: " → /tmp/target".into(),
            details: Vec::new(),
        });
        let line = line(60, &info);
        assert_eq!(style_of(&line, " Symlink"), THEME.kind);
        assert_eq!(style_of(&line, " → /tmp/target"), THEME.text);
        // The type field (with the target) is cut last, from the right.
        let width = 13 + MIN_GAP + HINTS.width();
        assert!(text(&self::line(width, &info)).starts_with(" Symlink → /…  "));
    }

    #[test]
    fn colors_are_applied() {
        let line = line(100, &file_fields());
        assert_eq!(line.style, THEME.text);
        assert_eq!(style_of(&line, " File"), THEME.kind);
        assert_eq!(style_of(&line, "q"), THEME.key);
        assert_eq!(style_of(&line, " quit"), THEME.text);
        assert_eq!(style_of(&line, INFO_SEPARATOR), THEME.separator);
        let line = self::line(60, &StatusInfo::Unavailable);
        assert_eq!(style_of(&line, &format!(" {NO_INFO}")), THEME.warning);
    }

    #[test]
    fn message_replaces_the_info() {
        let info = StatusInfo::Message("Cannot edit file (binary file)".into(), MessageKind::Error);
        let line = line(110, &info);
        let text = text(&line);
        // Like the file info, the message keeps a space to the screen edge.
        assert!(text.starts_with(" Cannot edit file (binary file)"));
        assert!(text.ends_with(HINTS));
        assert_eq!(
            style_of(&line, " Cannot edit file (binary file)"),
            THEME.warning
        );
        // A long message is cut instead of pushing the hints out.
        let width = 13 + MIN_GAP + HINTS.width();
        let text = self::text(&self::line(width, &info));
        assert_eq!(text, format!(" Cannot edit…  {HINTS}"));
    }

    #[test]
    fn only_error_messages_are_red() {
        let message = |kind| StatusInfo::Message("Bookmarked ~/dev".into(), kind);
        let style = |kind| style_of(&line(110, &message(kind)), " Bookmarked ~/dev");
        assert_eq!(style(MessageKind::Info), THEME.success);
        assert_eq!(style(MessageKind::Error), THEME.warning);
    }

    // --- help line (editor, help page) ---

    const EDITOR_HINTS: &str = " ^S save · Esc close · F1 help ";

    fn editor_help(width: usize, message: Option<(&str, MessageKind)>) -> Line<'static> {
        help_line(width, &keymap::hints(Mode::Editor), message, &THEME)
    }

    #[test]
    fn editor_help_shows_hints_and_fills_the_line() {
        let line = editor_help(60, None);
        let text = text(&line);
        assert_eq!(
            text,
            format!("{EDITOR_HINTS}{}", " ".repeat(60 - EDITOR_HINTS.width()))
        );
        assert_eq!(style_of(&line, "^S"), THEME.key);
        assert_eq!(style_of(&line, "Esc"), THEME.key);
        assert_eq!(style_of(&line, "F1"), THEME.key);
    }

    #[test]
    fn editor_help_is_cut_with_an_ellipsis() {
        let width = EDITOR_HINTS.width();
        assert_eq!(text(&editor_help(width, None)), EDITOR_HINTS);
        assert_eq!(
            text(&editor_help(width - 1, None)),
            " ^S save · Esc close · F1 hel…"
        );
        assert_eq!(text(&editor_help(10, None)), " ^S save …");
    }

    #[test]
    fn editor_help_narrow_widths_do_not_panic() {
        for width in 0..=40 {
            for message in [
                None,
                Some(("Saved", MessageKind::Info)),
                Some(("Save failed: permission denied", MessageKind::Error)),
            ] {
                let text = text(&editor_help(width, message));
                assert_eq!(text.width(), width, "width {width}");
            }
        }
    }

    #[test]
    fn editor_message_replaces_the_keys() {
        let line = editor_help(40, Some(("Saved", MessageKind::Info)));
        assert_eq!(text(&line).trim_end(), " Saved");
        assert_eq!(style_of(&line, " Saved"), THEME.success);

        let line = editor_help(40, Some(("Save failed", MessageKind::Error)));
        assert_eq!(style_of(&line, " Save failed"), THEME.warning);
    }

    // --- editor title line ---

    fn pos(line: usize, column: usize, total: usize) -> CursorPosition {
        CursorPosition {
            line,
            column,
            total,
        }
    }

    #[test]
    fn position_labels_long_and_short() {
        assert_eq!(position_labels(pos(12, 5, 340)), ["12:5 / 340", "12:5"]);
    }

    #[test]
    fn position_labels_empty_document() {
        assert_eq!(position_labels(pos(1, 1, 1)), ["1:1 / 1", "1:1"]);
    }

    #[test]
    fn position_labels_large_numbers() {
        assert_eq!(
            position_labels(pos(100_000, 1, 100_000)),
            ["100000:1 / 100000", "100000:1"]
        );
    }

    #[test]
    fn title_shows_path_marker_and_cursor() {
        let line = editor_title_line(40, "/tmp/a.txt", true, pos(3, 7, 9), &THEME);
        let text = text(&line);
        assert!(text.starts_with(" /tmp/a.txt [+]"));
        assert!(text.ends_with("3:7 / 9 "));
        assert_eq!(text.width(), 40);
        assert_eq!(style_of(&line, " [+]"), THEME.modified);

        let text = self::text(&editor_title_line(
            40,
            "/tmp/a.txt",
            false,
            pos(1, 1, 1),
            &THEME,
        ));
        assert!(!text.contains("[+]"));
    }

    #[test]
    fn title_drops_total_first_then_cursor() {
        // " /tmp/a.txt [+]" is 15 cells, the gap 2, "12:5 / 340 " 11 cells.
        let title = |width| {
            text(&editor_title_line(
                width,
                "/tmp/a.txt",
                true,
                pos(12, 5, 340),
                &THEME,
            ))
        };
        assert_eq!(title(28), " /tmp/a.txt [+]  12:5 / 340 ");
        // One cell less: the total goes, line:column stays.
        assert_eq!(title(27), format!(" /tmp/a.txt [+]{}12:5 ", " ".repeat(7)));
        // " /tmp/a.txt [+]" + gap + "12:5 " = 22 cells.
        assert_eq!(title(22), " /tmp/a.txt [+]  12:5 ");
        // Then the position goes, the path stays untouched.
        assert_eq!(title(21), format!(" /tmp/a.txt [+]{}", " ".repeat(6)));
    }

    #[test]
    fn title_drops_cursor_then_shortens_path() {
        let text = text(&editor_title_line(
            18,
            "/tmp/a.txt",
            true,
            pos(10, 20, 30),
            &THEME,
        ));
        assert_eq!(text, " /tmp/a.txt [+]   ");

        let text = self::text(&editor_title_line(
            12,
            "/home/user/notes.txt",
            true,
            pos(1, 1, 1),
            &THEME,
        ));
        assert_eq!(text, " …es.txt [+]");

        for cursor in [pos(1, 1, 1), pos(100_000, 1, 100_000)] {
            for width in 0..=40 {
                let text = self::text(&editor_title_line(
                    width,
                    "/home/日本/x.txt",
                    true,
                    cursor,
                    &THEME,
                ));
                assert_eq!(text.width(), width, "width {width}");
                if width >= " /home/日本/x.txt [+]".width() {
                    assert!(text.starts_with(" /home/日本/x.txt [+]"), "{text:?}");
                }
            }
        }
    }

    #[test]
    fn truncate_left_keeps_short_path() {
        assert_eq!(truncate_left("/home/user", 20), "/home/user");
        assert_eq!(truncate_left("/home/user", 10), "/home/user");
    }

    #[test]
    fn truncate_left_shortens_long_path() {
        let result = truncate_left("/home/user/projects/rust/kiekin", 15);
        assert_eq!(result, "…ts/rust/kiekin");
        assert_eq!(result.width(), 15);
        assert_eq!(truncate_left("/home/user", 0), "");
    }

    #[test]
    fn truncate_left_counts_umlauts_by_display_width() {
        let result = truncate_left("/home/jürgen/Übersicht/Größe", 12);
        assert_eq!(result, "…sicht/Größe");
        assert_eq!(result.width(), 12);
        // More bytes than cells: display width, not byte length, is what counts.
        assert!(result.len() > 12);
    }

    #[test]
    fn shorten_middle_keeps_start_and_end() {
        assert_eq!(shorten_middle("report.txt", 10), "report.txt");
        assert_eq!(shorten_middle("report-2026-final.txt", 11), "repor…l.txt");
        assert_eq!(shorten_middle("abcdef", 4), "ab…f");
        assert_eq!(shorten_middle("abcdef", 1), "…");
        assert_eq!(shorten_middle("abcdef", 0), "");
        // Wide characters count two cells and are never split.
        let result = shorten_middle("日本語のファイル名", 8);
        assert!(result.width() <= 8, "{result}");
        assert!(
            result.starts_with("日本") && result.ends_with("名"),
            "{result}"
        );
        for width in 0..20 {
            assert!(shorten_middle("日本語のファイル名.txt", width).width() <= width);
        }
    }

    fn question(name: &str) -> StatusInfo {
        StatusInfo::Question {
            prefix: "Delete file '".into(),
            name: name.into(),
            suffix: "'? (y/N)".into(),
        }
    }

    #[test]
    fn question_shortens_only_the_name_and_keeps_the_hints() {
        let hints = keymap::hints(Mode::ConfirmDelete);
        let long = format!("{}.txt", "very-long-file-name-".repeat(5));
        let line = status_line(80, None, &question(&long), &hints, &THEME);
        let text = text(&line);
        assert_eq!(text.width(), 80);
        assert!(text.starts_with(" Delete file 'very-long"), "{text}");
        assert!(text.contains("…"), "{text}");
        assert!(text.contains("-name-.txt'? (y/N)"), "{text}");
        assert!(
            text.ends_with("y delete · n/Esc cancel · F1 help "),
            "{text}"
        );
        assert_eq!(
            style_of(&line, " Delete file 'very-long-f…-name-.txt'? (y/N)").fg,
            THEME.warning.fg
        );
        // A short name stays whole.
        let text = self::text(&status_line(80, None, &question("a.txt"), &hints, &THEME));
        assert!(text.starts_with(" Delete file 'a.txt'? (y/N)  "), "{text}");
        // Every width is filled exactly.
        for width in 0..100 {
            let line = status_line(width, None, &question(&long), &hints, &THEME);
            assert_eq!(self::text(&line).width(), width, "{width}");
        }
    }

    fn badge(prefix: &str, name: &str, suffix: &str) -> Lead {
        Lead::Badge(Badge {
            prefix: prefix.into(),
            name: name.into(),
            suffix: suffix.into(),
        })
    }

    #[test]
    fn badge_comes_before_the_info_and_after_the_hints() {
        let hints = [("p", "paste here"), ("q", "quit")];
        let cut = badge("Cut: '", "notes.txt", "'");
        let line = status_line(80, Some(&cut), &file_fields(), &hints, &THEME);
        let text = text(&line);
        assert_eq!(text.width(), 80);
        assert!(text.starts_with(" Cut: 'notes.txt' │ File"), "{text}");
        assert!(text.ends_with("p paste here · q quit "), "{text}");
        assert_eq!(style_of(&line, " Cut: 'notes.txt'").fg, THEME.clipboard.fg);
        assert_eq!(style_of(&line, " │").fg, THEME.separator.fg);
        // Without info no separator.
        let copy = badge("Copy: 3 entries", "", "");
        let text = self::text(&status_line(
            40,
            Some(&copy),
            &StatusInfo::None,
            &hints,
            &THEME,
        ));
        assert!(text.starts_with(" Copy: 3 entries  "), "{text}");
        assert!(!text.contains('│'), "{text}");
    }

    #[test]
    fn badge_shortens_its_name_and_gives_the_info_the_rest() {
        let hints = keymap::hints(Mode::ViewerList);
        let long = format!("{}.txt", "very-long-file-name-".repeat(5));
        let cut = badge("Cut: '", &long, "'");
        let message = StatusInfo::Message("Copy: added 'x'".into(), MessageKind::Info);
        let text = text(&status_line(40, Some(&cut), &message, &hints, &THEME));
        assert_eq!(text.width(), 40);
        // The badge takes the room, its name cut in the middle; no info.
        assert!(text.starts_with(" Cut: 'very-l…e-.txt'  "), "{text}");
        assert!(text.ends_with("q quit · F1 help "), "{text}");
        // Every width is filled exactly, the hints always win.
        for width in 0..100 {
            for info in [&message, &StatusInfo::None] {
                let line = status_line(width, Some(&cut), info, &hints, &THEME);
                assert_eq!(self::text(&line).width(), width, "{width}");
            }
        }
    }

    /// A copy of 12 entries, at the 3rd ("photos.zip"), 45% done.
    fn copying() -> Progress {
        use crate::transfer::Event;
        let mut progress = Progress::new(crate::clipboard::Op::Copy, 12);
        progress.apply(&Event::Counted { bytes: 1000 });
        progress.apply(&Event::Started {
            index: 2,
            name: "photos.zip".into(),
        });
        progress.apply(&Event::Bytes(456));
        progress
    }

    fn progress_text(label: &ProgressLabel, width: usize) -> String {
        let hints = [("Esc", "cancel paste")];
        let lead = Lead::Progress(label.clone());
        text(&status_line(
            width,
            Some(&lead),
            &StatusInfo::None,
            &hints,
            &THEME,
        ))
    }

    #[test]
    fn progress_shows_bar_percentage_position_and_name() {
        let label = ProgressLabel::new(&copying(), false);
        let text = progress_text(&label, 80);
        assert!(
            text.starts_with(" Copying 3/12 █████░░░░░  45% photos.zip  "),
            "{text}"
        );
        assert!(text.ends_with("Esc cancel paste "), "{text}");
        let lead = Lead::Progress(label);
        let line = status_line(80, Some(&lead), &StatusInfo::None, &[], &THEME);
        assert_eq!(style_of(&line, "█████").fg, THEME.progress_done.fg);
        assert_eq!(style_of(&line, "░░░░░").fg, THEME.progress_todo.fg);
    }

    #[test]
    fn progress_drops_name_position_and_bar_in_this_order() {
        let label = ProgressLabel::new(&copying(), false);
        // Name shortened in the middle.
        let text = progress_text(&label, 55);
        assert!(
            text.starts_with(" Copying 3/12 █████░░░░░  45% pho…ip  "),
            "{text}"
        );
        // No room for the name.
        let text = progress_text(&label, 50);
        assert!(
            text.starts_with(" Copying 3/12 █████░░░░░  45%  "),
            "{text}"
        );
        // Then the position.
        let text = progress_text(&label, 45);
        assert!(text.starts_with(" Copying █████░░░░░  45%  "), "{text}");
        // Then the bar.
        let text = progress_text(&label, 40);
        assert!(text.starts_with(" Copying  45%  "), "{text}");
        // Every width is filled exactly.
        for width in 0..100 {
            assert_eq!(progress_text(&label, width).width(), width, "{width}");
        }
    }

    #[test]
    fn progress_while_counting_and_cancelling() {
        use crate::transfer::Event;
        let mut progress = Progress::new(crate::clipboard::Op::Copy, 2);
        progress.apply(&Event::Counting);
        let text = progress_text(&ProgressLabel::new(&progress, false), 60);
        assert!(text.starts_with(" Counting…  "), "{text}");
        // Moves on the same file system: no bar, just the position.
        let mut moving = Progress::new(crate::clipboard::Op::Cut, 2);
        moving.apply(&Event::Started {
            index: 0,
            name: "a".into(),
        });
        let text = progress_text(&ProgressLabel::new(&moving, false), 60);
        assert!(text.starts_with(" Moving 1/2 a  "), "{text}");
        let text = progress_text(&ProgressLabel::new(&copying(), true), 80);
        assert!(text.starts_with(" Cancelling… 3/12 █████"), "{text}");
    }
}
