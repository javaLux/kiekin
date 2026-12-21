//! Colors and styles of the whole UI, in one place: the defaults (`DEFAULT`)
//! and the theme of this run (`current`), built once at startup from the
//! defaults and the `[theme]` section of the configuration (`build`).
//!
//! The theme of a run never changes, but it is used deep inside (hexdump
//! colors of the preview, the editor's and the input fields' widget styles,
//! the whole `ui.rs`), so it lives in a `OnceLock` set by `main` instead of
//! being passed through `App`, `Editor`, `Search` and `Filter`. Tests never
//! call `init`, so they always see `DEFAULT`. Functions that already take a
//! `&Theme` (status bar, hexdump, help) keep doing so.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};

use crate::config::{Allowed, ColorSetting, ColorValue, ModifierName, NamedColor, StyleSpec};

/// Colors of the bars and the editor. Every bar style sets foreground and
/// background together so the bars stay readable in light and dark terminal
/// themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Default text and the background of the whole bar.
    pub text: Style,
    /// Entry type ("File", "Directory", "Symlink").
    pub kind: Style,
    /// Keys in the help text.
    pub key: Style,
    /// Separators between fields.
    pub separator: Style,
    /// "No information available", error messages, write errors.
    pub warning: Style,
    /// Success messages such as "Saved" or "Bookmarked …".
    pub success: Style,
    /// Path in the editor title bar.
    pub title: Style,
    /// "[+]" marker for unsaved changes.
    pub modified: Style,
    /// Line number gutter of the editor.
    pub line_number: Style,
    /// Subtle highlight of the editor's cursor line (background only, so the
    /// text keeps its color).
    pub cursor_line: Style,
    /// Text and border of the confirmation popup.
    pub popup: Style,
    /// Text and border of the search field.
    pub search_box: Style,
    /// "Invalid regex" / "No matches" on the border of an input box (editor
    /// search and directory filter): one field, so both look the same.
    pub input_note: Style,
    /// Highlighted search matches in the editor text.
    pub search_match: Style,
    /// Selected text in the editor (e.g. after ^A). Drawn by the widget;
    /// foreground and background, so the text stays readable.
    pub selection: Style,
    /// Border, title and background of the help page.
    pub help_frame: Style,
    /// Column headings of the help table. Foreground and modifiers only; the
    /// background comes from its stripe (the header is stripe 0).
    pub help_header: Style,
    /// Odd stripes of the help table (the 1st, 3rd, … data row).
    pub help_row: Style,
    /// Even stripes (the header, the 2nd, 4th, … data row): same text color,
    /// a subtly different background so neighboring rows can be told apart.
    pub help_row_alt: Style,
    /// Key labels in the help table. Foreground and modifiers only, so the
    /// row stripes run through the key column.
    pub help_key: Style,
    /// "5–22 / 34" scroll position on the help page's border.
    pub help_more: Style,
    /// "first 64.0 KB of 2.3 MB" and the scroll position on the preview's
    /// border.
    pub preview_note: Style,
    /// "3 hidden" / "hidden shown" on the file list's border.
    pub list_note: Style,
    /// Border of the viewer pane that has the focus (file list or preview).
    /// Foreground only; the titles keep their own styles.
    pub focus_border: Style,
    // Hexdump preview, by byte class. Foreground only (no background), so the
    // preview pane's background shows through; medium-bright 256-color
    // indices stay readable on dark and light terminals.
    /// Offset column.
    pub hex_offset: Style,
    /// "|" around the ASCII column, the gap between the two 8-byte groups
    /// and the padding of a short last line.
    pub hex_separator: Style,
    /// 0x00.
    pub hex_null: Style,
    /// Printable ASCII (0x21..=0x7e).
    pub hex_ascii: Style,
    /// Whitespace: 0x09, 0x0a, 0x0d, 0x20.
    pub hex_space: Style,
    /// Other control characters (0x01..=0x1f without whitespace, 0x7f).
    pub hex_control: Style,
    /// Bytes from 0x80 on.
    pub hex_high: Style,
    /// Title of the list pane: the cwd path, or " History " / " Bookmarks "
    /// while a place view is open. One field, so all titles look the same.
    /// Foreground only, the pane's background shows through.
    pub list_title: Style,
    /// Places in the history and bookmark views. Foreground only (like the
    /// directories in the file list), so the selection highlight works as
    /// usual.
    pub place_entry: Style,
    /// The "*" in front of the current directory in the bookmark view.
    /// Foreground only, like `place_entry`.
    pub bookmark_marker: Style,
    /// Directories in the file list. Foreground only, so the selection
    /// highlight works as usual.
    pub dir_entry: Style,
    /// Entries of the file list that are in the clipboard ('c'/'x'), and the
    /// clipboard label in the status bar. Foreground only, so the selection
    /// highlight and the status bar background work as usual.
    pub clipboard: Style,
    /// The done part of the paste's progress bar in the status bar.
    /// Foreground only, on the status bar's background.
    pub progress_done: Style,
    /// The part of the progress bar still to do. Foreground only.
    pub progress_todo: Style,
    /// Git status on the bottom of the file list frame, by state: nothing
    /// to commit, changes or untracked files, conflicts or an operation in
    /// progress. Foreground only, the pane's background shows through.
    /// Without known counts (slow repository, inside `.git`) it is drawn
    /// as `list_note`.
    pub git_clean: Style,
    pub git_dirty: Style,
    pub git_conflict: Style,
    /// Selected row of the list pane (file list and place views).
    pub list_highlight: Style,
    /// Title of the preview pane (name of the selected entry). Foreground
    /// only, on the pane's own background.
    pub preview_title: Style,
}

const BAR_BG: Color = Color::DarkGray;
/// Background of the help page and its odd stripes.
const PAGE_BG: Color = Color::Black;
/// Subtle background just off black: the editor's cursor line and the even
/// stripes of the help table (starting with its header).
const SUBTLE_BG: Color = Color::Indexed(238);
/// Medium gray of the hexdump's offsets, separators and zero bytes: dimmed
/// on dark and on light backgrounds.
const HEX_GRAY: Color = Color::Indexed(244);

/// The theme without a configuration. Production code reads the theme of
/// the run through `current`; tests use this as `THEME`.
pub const DEFAULT: Theme = Theme {
    text: Style::new().fg(Color::White).bg(BAR_BG),
    kind: Style::new().fg(Color::Cyan).bg(BAR_BG),
    key: Style::new().fg(Color::Yellow).bg(BAR_BG),
    separator: Style::new().fg(Color::Gray).bg(BAR_BG),
    warning: Style::new().fg(Color::LightRed).bg(BAR_BG),
    success: Style::new().fg(Color::LightGreen).bg(BAR_BG),
    title: Style::new().fg(Color::White).bg(BAR_BG),
    modified: Style::new().fg(Color::Yellow).bg(BAR_BG),
    line_number: Style::new().fg(Color::Gray).bg(Color::Black),
    cursor_line: Style::new().bg(SUBTLE_BG),
    popup: Style::new().fg(Color::White).bg(Color::Blue),
    search_box: Style::new().fg(Color::White).bg(Color::Black),
    input_note: Style::new()
        .fg(Color::LightRed)
        .bg(Color::Black)
        .add_modifier(Modifier::ITALIC),
    search_match: Style::new().fg(Color::Black).bg(Color::LightGreen),
    selection: Style::new().fg(Color::Black).bg(Color::LightBlue),
    help_frame: Style::new().fg(Color::White).bg(PAGE_BG),
    help_header: Style::new().fg(Color::Gray).add_modifier(Modifier::BOLD),
    help_row: Style::new().fg(Color::White).bg(PAGE_BG),
    help_row_alt: Style::new().fg(Color::White).bg(SUBTLE_BG),
    help_key: Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
    help_more: Style::new().fg(Color::Gray).bg(PAGE_BG),
    preview_note: Style::new().fg(Color::Gray),
    list_note: Style::new().fg(Color::Gray),
    focus_border: Style::new().fg(Color::LightGreen),
    hex_offset: Style::new().fg(HEX_GRAY),
    hex_separator: Style::new().fg(HEX_GRAY),
    hex_null: Style::new().fg(HEX_GRAY).add_modifier(Modifier::DIM),
    hex_ascii: Style::new().fg(Color::Indexed(37)),
    hex_space: Style::new().fg(Color::Indexed(71)),
    hex_control: Style::new().fg(Color::Indexed(133)),
    hex_high: Style::new().fg(Color::Indexed(172)),
    list_title: Style::new().fg(Color::Yellow),
    place_entry: Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
    bookmark_marker: Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
    dir_entry: Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
    clipboard: Style::new()
        .fg(Color::LightMagenta)
        .add_modifier(Modifier::ITALIC),
    progress_done: Style::new().fg(Color::LightGreen),
    progress_todo: Style::new().fg(Color::Gray),
    git_clean: Style::new().fg(Color::LightGreen),
    git_dirty: Style::new().fg(Color::Yellow),
    git_conflict: Style::new()
        .fg(Color::LightRed)
        .add_modifier(Modifier::BOLD),
    list_highlight: Style::new().add_modifier(Modifier::REVERSED),
    preview_title: Style::new().fg(Color::Yellow),
};

/// The default theme under its old name, for the tests (production code
/// cannot use it by accident).
#[cfg(test)]
pub use self::DEFAULT as THEME;

static CURRENT: OnceLock<Theme> = OnceLock::new();

/// Sets the theme of this run; only the first call counts.
pub fn init(theme: Theme) {
    let _ = CURRENT.set(theme);
}

/// The theme of this run: what `init` set, otherwise `DEFAULT`.
pub fn current() -> &'static Theme {
    CURRENT.get().unwrap_or(&DEFAULT)
}

/// Generates the list of all fields of a theme with their configuration
/// rules. The struct pattern names every field without `..`, so a new field
/// without an entry here does not compile; the key is the field's own name.
macro_rules! theme_fields {
    ($theme:expr; $($field:ident: $allowed:ident),* $(,)?) => {{
        let Theme { $($field),* } = $theme;
        vec![$((stringify!($field), Allowed::$allowed, $field)),*]
    }};
}

/// Every field of `theme` with its `[theme]` key and the properties it may
/// have (see `Allowed`; the rules are the ones the tests below check).
fn fields_mut(theme: &mut Theme) -> Vec<(&'static str, Allowed, &mut Style)> {
    theme_fields!(theme;
        text: FgBg,
        kind: FgBg,
        key: FgBg,
        separator: FgBg,
        warning: FgBg,
        success: FgBg,
        title: FgBg,
        modified: FgBg,
        line_number: FgBg,
        cursor_line: BgOnly,
        popup: FgBg,
        search_box: FgBg,
        input_note: FgBg,
        search_match: FgBg,
        selection: FgBg,
        help_frame: FgBg,
        help_header: FgOnly,
        help_row: FgBg,
        help_row_alt: FgBg,
        help_key: FgOnly,
        help_more: FgBg,
        preview_note: Any,
        list_note: Any,
        focus_border: FgOnly,
        hex_offset: FgOnly,
        hex_separator: FgOnly,
        hex_null: FgOnly,
        hex_ascii: FgOnly,
        hex_space: FgOnly,
        hex_control: FgOnly,
        hex_high: FgOnly,
        list_title: FgOnly,
        place_entry: FgOnly,
        bookmark_marker: FgOnly,
        dir_entry: FgOnly,
        clipboard: FgOnly,
        progress_done: FgOnly,
        progress_todo: FgOnly,
        git_clean: FgOnly,
        git_dirty: FgOnly,
        git_conflict: FgOnly,
        list_highlight: Reversed,
        preview_title: FgOnly,
    )
}

/// Every field of `theme` with its key and rules, by value.
fn fields(theme: &Theme) -> Vec<(&'static str, Allowed, Style)> {
    let mut copy = *theme;
    fields_mut(&mut copy)
        .into_iter()
        .map(|(name, allowed, style)| (name, allowed, *style))
        .collect()
}

/// The valid `[theme]` keys and their rules, for `config::parse`.
pub fn field_rules() -> Vec<(&'static str, Allowed)> {
    fields(&DEFAULT)
        .into_iter()
        .map(|(name, allowed, _)| (name, allowed))
        .collect()
}

/// The default theme in configuration terms, for `config::default_toml`.
pub fn default_specs() -> Vec<(&'static str, Allowed, StyleSpec)> {
    fields(&DEFAULT)
        .into_iter()
        .map(|(name, allowed, style)| (name, allowed, spec_of(style)))
        .collect()
}

/// `DEFAULT` with the configured fields applied property by property.
pub fn build(overrides: &BTreeMap<&'static str, StyleSpec>) -> Theme {
    let mut theme = DEFAULT;
    for (name, _, style) in fields_mut(&mut theme) {
        if let Some(spec) = overrides.get(name) {
            apply(style, spec);
        }
    }
    theme
}

fn apply(style: &mut Style, spec: &StyleSpec) {
    if let Some(fg) = spec.fg {
        style.fg = color_of(fg);
    }
    if let Some(bg) = spec.bg {
        style.bg = color_of(bg);
    }
    if let Some(list) = &spec.modifiers {
        style.add_modifier = list
            .iter()
            .fold(Modifier::empty(), |all, name| all | modifier_of(*name));
    }
}

/// The properties a style of `DEFAULT` uses (fg, bg, added modifiers; no
/// default style uses anything else, see the tests).
fn spec_of(style: Style) -> StyleSpec {
    let color = |c: Option<Color>| c.map(|c| ColorSetting::Color(value_of(c)));
    let modifiers: Vec<_> = MODIFIERS
        .iter()
        .filter(|(_, flag)| style.add_modifier.contains(*flag))
        .map(|(name, _)| *name)
        .collect();
    StyleSpec {
        fg: color(style.fg),
        bg: color(style.bg),
        modifiers: (!modifiers.is_empty()).then_some(modifiers),
    }
}

const MODIFIERS: [(ModifierName, Modifier); 9] = [
    (ModifierName::Bold, Modifier::BOLD),
    (ModifierName::Dim, Modifier::DIM),
    (ModifierName::Italic, Modifier::ITALIC),
    (ModifierName::Underlined, Modifier::UNDERLINED),
    (ModifierName::SlowBlink, Modifier::SLOW_BLINK),
    (ModifierName::RapidBlink, Modifier::RAPID_BLINK),
    (ModifierName::Reversed, Modifier::REVERSED),
    (ModifierName::Hidden, Modifier::HIDDEN),
    (ModifierName::CrossedOut, Modifier::CROSSED_OUT),
];

fn modifier_of(name: ModifierName) -> Modifier {
    MODIFIERS
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(Modifier::empty(), |(_, flag)| *flag)
}

const NAMED: [(NamedColor, Color); 17] = [
    (NamedColor::Reset, Color::Reset),
    (NamedColor::Black, Color::Black),
    (NamedColor::Red, Color::Red),
    (NamedColor::Green, Color::Green),
    (NamedColor::Yellow, Color::Yellow),
    (NamedColor::Blue, Color::Blue),
    (NamedColor::Magenta, Color::Magenta),
    (NamedColor::Cyan, Color::Cyan),
    (NamedColor::Gray, Color::Gray),
    (NamedColor::DarkGray, Color::DarkGray),
    (NamedColor::LightRed, Color::LightRed),
    (NamedColor::LightGreen, Color::LightGreen),
    (NamedColor::LightYellow, Color::LightYellow),
    (NamedColor::LightBlue, Color::LightBlue),
    (NamedColor::LightMagenta, Color::LightMagenta),
    (NamedColor::LightCyan, Color::LightCyan),
    (NamedColor::White, Color::White),
];

fn color_of(setting: ColorSetting) -> Option<Color> {
    match setting {
        ColorSetting::Inherit => None,
        ColorSetting::Color(ColorValue::Rgb(r, g, b)) => Some(Color::Rgb(r, g, b)),
        ColorSetting::Color(ColorValue::Indexed(i)) => Some(Color::Indexed(i)),
        ColorSetting::Color(ColorValue::Named(named)) => NAMED
            .iter()
            .find(|(n, _)| *n == named)
            .map(|(_, color)| *color),
    }
}

fn value_of(color: Color) -> ColorValue {
    match color {
        Color::Rgb(r, g, b) => ColorValue::Rgb(r, g, b),
        Color::Indexed(i) => ColorValue::Indexed(i),
        named => NAMED
            .iter()
            .find(|(_, c)| *c == named)
            .map_or(ColorValue::Named(NamedColor::Reset), |(n, _)| {
                ColorValue::Named(*n)
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_style_sets_foreground_and_background() {
        for style in [
            THEME.text,
            THEME.kind,
            THEME.key,
            THEME.separator,
            THEME.warning,
            THEME.success,
            THEME.title,
            THEME.modified,
            THEME.line_number,
            THEME.popup,
            THEME.search_box,
            THEME.input_note,
            THEME.search_match,
            THEME.selection,
            THEME.help_frame,
            THEME.help_row,
            THEME.help_row_alt,
            THEME.help_more,
        ] {
            assert!(style.fg.is_some() && style.bg.is_some(), "{style:?}");
        }
        // Background only, so text inside the cursor line keeps its color.
        assert!(THEME.cursor_line.fg.is_none() && THEME.cursor_line.bg.is_some());
        // Foreground only, so the help table's row stripes show through.
        for style in [THEME.help_key, THEME.help_header] {
            assert!(style.fg.is_some() && style.bg.is_none(), "{style:?}");
        }
        // Foreground only, on the list pane's own background.
        assert!(THEME.list_title.fg.is_some() && THEME.list_title.bg.is_none());
        // Foreground only, so the preview pane's background shows through
        // the hexdump.
        for style in [
            THEME.hex_offset,
            THEME.hex_separator,
            THEME.hex_null,
            THEME.hex_ascii,
            THEME.hex_space,
            THEME.hex_control,
            THEME.hex_high,
            // The list's selection highlight must show through too.
            THEME.place_entry,
            THEME.bookmark_marker,
            THEME.dir_entry,
            THEME.clipboard,
            // On the status bar's background.
            THEME.progress_done,
            THEME.progress_todo,
            // On the preview pane's own background.
            THEME.preview_title,
        ] {
            assert!(style.fg.is_some() && style.bg.is_none(), "{style:?}");
        }
        // Reversed only, so every row keeps its own colors when selected.
        assert!(THEME.list_highlight.fg.is_none() && THEME.list_highlight.bg.is_none());
        assert!(
            THEME
                .list_highlight
                .add_modifier
                .contains(Modifier::REVERSED)
        );
    }

    #[test]
    fn zero_bytes_are_dimmer_than_the_offsets() {
        assert_eq!(THEME.hex_null.fg, THEME.hex_offset.fg);
        assert!(THEME.hex_null.add_modifier.contains(Modifier::DIM));
        assert!(!THEME.hex_offset.add_modifier.contains(Modifier::DIM));
    }

    #[test]
    fn input_notes_share_one_red_italic_style() {
        assert_eq!(THEME.input_note.fg, Some(Color::LightRed));
        assert!(THEME.input_note.add_modifier.contains(Modifier::ITALIC));
    }

    use crate::config::{self, Behavior};

    /// The rules of `fields_mut`, checked against a built theme.
    fn assert_rules_hold(theme: &Theme) {
        for (name, allowed, style) in fields(theme) {
            let (fg, bg) = (style.fg.is_some(), style.bg.is_some());
            let ok = match allowed {
                Allowed::FgBg => fg && bg,
                Allowed::FgOnly => fg && !bg,
                Allowed::BgOnly => !fg && bg,
                Allowed::Any => true,
                Allowed::Reversed => !fg && !bg && style.add_modifier.contains(Modifier::REVERSED),
            };
            assert!(ok, "{name}: {allowed:?} {style:?}");
        }
    }

    #[test]
    fn the_rules_match_the_default_theme() {
        assert_rules_hold(&DEFAULT);
    }

    #[test]
    fn default_styles_use_only_properties_the_config_covers() {
        for (name, _, style) in fields(&DEFAULT) {
            assert!(style.sub_modifier.is_empty(), "{name}");
            assert!(style.underline_color.is_none(), "{name}");
            assert_eq!(
                spec_of(style).modifiers.is_some(),
                !style.add_modifier.is_empty()
            );
        }
    }

    #[test]
    fn field_keys_are_unique() {
        let mut names: Vec<_> = field_rules().into_iter().map(|(name, _)| name).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn no_configuration_breaks_the_rules() {
        // Tries to break every rule at once.
        let mut text = String::from("[theme]\n");
        for (name, _) in field_rules() {
            text.push_str(&format!(
                "{name} = {{ fg = \"none\", bg = \"none\", modifiers = [\"bold\"] }}\n"
            ));
        }
        for (name, _) in field_rules() {
            text.push_str(&format!("[theme.x_{name}]\n"));
        }
        let (config, warnings) = config::parse(&text, &field_rules());
        assert!(!warnings.is_empty());
        assert_rules_hold(&build(&config.theme));

        let mut text = String::from("[theme]\n");
        for (name, _) in field_rules() {
            text.push_str(&format!("{name} = {{ fg = \"red\", bg = \"blue\" }}\n"));
        }
        let (config, _) = config::parse(&text, &field_rules());
        assert_rules_hold(&build(&config.theme));
    }

    #[test]
    fn example_config_is_valid_and_sets_every_field() {
        // Read at compile time: the file in the project root, not a user's.
        let text = include_str!("../example.config.toml");
        let (config, warnings) = config::parse(text, &field_rules());
        assert_eq!(warnings, [], "example.config.toml is out of date");
        // A new theme field needs a color in the example too.
        for (name, _) in field_rules() {
            assert!(
                config.theme.contains_key(name),
                "example.config.toml has no entry for {name}"
            );
        }
        assert_rules_hold(&build(&config.theme));
    }

    #[test]
    fn printed_defaults_read_back_as_the_default_theme() {
        let text = config::default_toml(&Behavior::default(), &default_specs());
        let table: toml::Table = text.parse().expect("valid TOML");
        let (config, warnings) = config::parse(&text, &field_rules());
        assert_eq!(warnings, []);
        assert_eq!(config.behavior, Behavior::default());
        assert_eq!(build(&config.theme), DEFAULT);
        // Every field of the theme is listed, so a field without a config
        // entry cannot go unnoticed.
        let theme = table["theme"].as_table().unwrap();
        for (name, _, _) in fields(&DEFAULT) {
            assert!(theme.contains_key(name), "{name} missing in:\n{text}");
        }
        assert_eq!(theme.len(), fields(&DEFAULT).len());
    }

    #[test]
    fn a_configured_property_reaches_its_field_only() {
        let (config, warnings) = config::parse(
            "[theme]\ndir_entry = { fg = \"#102030\" }\ntext = { bg = 17, modifiers = [\"bold\"] }\n",
            &field_rules(),
        );
        assert_eq!(warnings, []);
        let theme = build(&config.theme);
        assert_eq!(theme.dir_entry.fg, Some(Color::Rgb(16, 32, 48)));
        assert_eq!(theme.dir_entry.add_modifier, DEFAULT.dir_entry.add_modifier);
        assert_eq!(theme.text.fg, DEFAULT.text.fg);
        assert_eq!(theme.text.bg, Some(Color::Indexed(17)));
        assert_eq!(theme.text.add_modifier, Modifier::BOLD);
        assert_eq!(
            Theme {
                dir_entry: DEFAULT.dir_entry,
                text: DEFAULT.text,
                ..theme
            },
            DEFAULT
        );
    }

    #[test]
    fn colors_convert_both_ways() {
        for (_, color) in NAMED {
            assert_eq!(color_of(ColorSetting::Color(value_of(color))), Some(color));
        }
        assert_eq!(value_of(Color::Indexed(7)), ColorValue::Indexed(7));
        assert_eq!(value_of(Color::Rgb(1, 2, 3)), ColorValue::Rgb(1, 2, 3));
        for (name, flag) in MODIFIERS {
            assert_eq!(modifier_of(name), flag);
        }
    }

    #[test]
    fn without_init_the_current_theme_is_the_default() {
        assert_eq!(*current(), DEFAULT);
    }
}
