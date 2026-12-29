//! The configuration file (`config.toml`): parsing, validation and the
//! commented default file. Pure: no I/O (`config_io.rs` reads the file) and
//! no ratatui (`theme.rs` turns `StyleSpec`s into styles), so the types here
//! are the interface between the two.
//!
//! Decisions:
//! - Two sections, `[behavior]` and `[theme]`; every key is optional and a
//!   missing one keeps its default.
//! - Nothing here stops the program: broken TOML gives the defaults plus one
//!   warning with line and column; a broken value only resets that value
//!   (one theme property, not the whole field); unknown sections, keys and
//!   properties are reported, so typos show up.
//! - `[theme]` keys are the `Theme` field names. A property a field must not
//!   have (e.g. a background on a foreground-only field, see `Allowed`) is
//!   rejected with a warning, so no configuration breaks the invariants the
//!   theme tests check.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};

use toml::{Table, Value};

use crate::gitstatus::{SYMBOLS, Symbols};
use crate::sysclip::{self, MODES as CLIPBOARD_MODES};
use crate::terminal::{Custom, Source};
use crate::{editor_io, history};

/// Allowed number of places in the session history.
pub const HISTORY_SIZE: RangeInclusive<usize> = 1..=1000;
/// Allowed limits for files opened in the editor, in MB; the upper bound is
/// fixed (`editor_io::MAX_EDIT_MB_CAP` explains why).
pub const EDIT_SIZE_MB: RangeInclusive<u64> = 1..=editor_io::MAX_EDIT_MB_CAP;
/// Allowed tab widths (spaces per tab).
pub const TAB_WIDTH: RangeInclusive<u8> = 1..=16;
/// Tab width of the preview and the editor without a configuration (the
/// text area's own default).
pub const DEFAULT_TAB_WIDTH: u8 = 4;

const BEHAVIOR: &str = "behavior";
const THEME: &str = "theme";

/// Soft wrapping in the editor. The preview never wraps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrap {
    None,
    /// At word boundaries.
    Word,
    /// At any character.
    Glyph,
}

const WRAPS: [(Wrap, &str); 3] = [
    (Wrap::None, "none"),
    (Wrap::Word, "word"),
    (Wrap::Glyph, "glyph"),
];

/// Default behavior, section `[behavior]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Behavior {
    /// Dotfiles are listed from the start ('.' toggles them).
    pub show_hidden: bool,
    /// Places kept in the session history ('H'), within `HISTORY_SIZE`.
    pub history_size: usize,
    /// Spaces per tab in the text preview and the editor, within
    /// `TAB_WIDTH`.
    pub tab_width: u8,
    /// Soft wrapping in the editor.
    pub wrap: Wrap,
    /// Line numbers in the editor.
    pub line_numbers: bool,
    /// Largest file the editor opens, in MB, within `EDIT_SIZE_MB`.
    pub max_edit_mb: u64,
    /// Ask "Delete …? (y/N)" before deleting in the file list ('d'). Off,
    /// directories go at once with all their contents.
    pub confirm_delete: bool,
    /// Git status of `cwd` on the bottom of the file list frame.
    pub git_status: bool,
    /// Count untracked files in the git status (off is faster in large
    /// working trees).
    pub git_untracked: bool,
    /// Characters of the git counts.
    pub git_symbols: Symbols,
    /// How text copied in the editor (^C/^X) reaches the system clipboard.
    pub clipboard: sysclip::Mode,
}

impl Default for Behavior {
    /// The behavior without a configuration file.
    fn default() -> Self {
        Self {
            show_hidden: false,
            history_size: history::LIMIT,
            tab_width: DEFAULT_TAB_WIDTH,
            wrap: Wrap::None,
            line_numbers: true,
            max_edit_mb: editor_io::DEFAULT_MAX_EDIT_MB,
            confirm_delete: true,
            git_status: true,
            git_untracked: true,
            git_symbols: Symbols::Unicode,
            clipboard: sysclip::Mode::Auto,
        }
    }
}

/// A named terminal color (the names ratatui knows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedColor {
    Reset,
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    White,
}

/// Names as written in the file (and as printed); reading ignores case,
/// `_`, `-` and spaces.
const NAMED_COLORS: [(NamedColor, &str); 17] = [
    (NamedColor::Black, "black"),
    (NamedColor::Red, "red"),
    (NamedColor::Green, "green"),
    (NamedColor::Yellow, "yellow"),
    (NamedColor::Blue, "blue"),
    (NamedColor::Magenta, "magenta"),
    (NamedColor::Cyan, "cyan"),
    (NamedColor::Gray, "gray"),
    (NamedColor::DarkGray, "dark_gray"),
    (NamedColor::LightRed, "light_red"),
    (NamedColor::LightGreen, "light_green"),
    (NamedColor::LightYellow, "light_yellow"),
    (NamedColor::LightBlue, "light_blue"),
    (NamedColor::LightMagenta, "light_magenta"),
    (NamedColor::LightCyan, "light_cyan"),
    (NamedColor::White, "white"),
    (NamedColor::Reset, "reset"),
];

/// A color: a name, "#rrggbb" or a 256-color index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorValue {
    Named(NamedColor),
    Rgb(u8, u8, u8),
    Indexed(u8),
}

/// The value of `fg` or `bg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSetting {
    Color(ColorValue),
    /// `"none"`: no color of its own, the one underneath shows through.
    Inherit,
}

/// Text modifiers (ratatui's `Modifier` flags).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierName {
    Bold,
    Dim,
    Italic,
    Underlined,
    SlowBlink,
    RapidBlink,
    Reversed,
    Hidden,
    CrossedOut,
}

const MODIFIER_NAMES: [(ModifierName, &str); 9] = [
    (ModifierName::Bold, "bold"),
    (ModifierName::Dim, "dim"),
    (ModifierName::Italic, "italic"),
    (ModifierName::Underlined, "underlined"),
    (ModifierName::SlowBlink, "slow_blink"),
    (ModifierName::RapidBlink, "rapid_blink"),
    (ModifierName::Reversed, "reversed"),
    (ModifierName::Hidden, "hidden"),
    (ModifierName::CrossedOut, "crossed_out"),
];

/// The properties of one theme field given in the file; `None` keeps the
/// default of that property. `modifiers` replaces the default list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StyleSpec {
    pub fg: Option<ColorSetting>,
    pub bg: Option<ColorSetting>,
    pub modifiers: Option<Vec<ModifierName>>,
}

/// Which properties a theme field may have; the theme module assigns one to
/// every field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allowed {
    /// Foreground and background, both required (the bars stay readable).
    FgBg,
    /// Foreground required, no background (the background underneath, e.g.
    /// a row stripe or the selection highlight, shows through).
    FgOnly,
    /// Background required, no foreground (the text keeps its color).
    BgOnly,
    /// Anything.
    Any,
    /// Modifiers only, including "reversed" (the selected row keeps its
    /// colors and is still visible).
    Reversed,
}

/// Whether a color property is needed, optional or not allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Need {
    Required,
    Optional,
    Forbidden,
}

impl Allowed {
    fn fg(self) -> Need {
        match self {
            Self::FgBg | Self::FgOnly => Need::Required,
            Self::Any => Need::Optional,
            Self::BgOnly | Self::Reversed => Need::Forbidden,
        }
    }

    fn bg(self) -> Need {
        match self {
            Self::FgBg | Self::BgOnly => Need::Required,
            Self::Any => Need::Optional,
            Self::FgOnly | Self::Reversed => Need::Forbidden,
        }
    }

    /// Comment for the field in the default file; empty for `Any`.
    fn note(self) -> &'static str {
        match self {
            Self::FgBg => "fg and bg required",
            Self::FgOnly => "fg only",
            Self::BgOnly => "bg only",
            Self::Any => "",
            Self::Reversed => "modifiers only, with \"reversed\"",
        }
    }

    fn check_color(self, property: &str, setting: ColorSetting) -> Result<ColorSetting, String> {
        let need = if property == "fg" {
            self.fg()
        } else {
            self.bg()
        };
        match (need, setting) {
            (Need::Required, ColorSetting::Inherit) => {
                Err(format!("must be a color ({})", self.note()))
            }
            (Need::Forbidden, ColorSetting::Color(_)) => {
                Err(format!("not allowed ({})", self.note()))
            }
            _ => Ok(setting),
        }
    }

    fn check_modifiers(self, list: Vec<ModifierName>) -> Result<Vec<ModifierName>, String> {
        if self == Self::Reversed && !list.contains(&ModifierName::Reversed) {
            return Err("must include \"reversed\" (the selected row must stay visible)".into());
        }
        Ok(list)
    }
}

/// The whole configuration; `Default` is the behavior without a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub behavior: Behavior,
    /// `[behavior] start_dir`: the directory to start in, absolute or with a
    /// leading `~` (not expanded here, see `paths::expand_home`). `None`
    /// starts in the home directory. Kept out of `Behavior`, which is `Copy`.
    pub start_dir: Option<PathBuf>,
    /// `[behavior] terminal`: the command 't' runs to open a terminal.
    /// `None` uses the platform's defaults; `KIEKIN_TERMINAL` overrides it.
    pub terminal: Option<Custom>,
    /// `[behavior] clipboard_command`: the program that gets text copied in
    /// the editor on stdin, split into words. `None` uses the platform's
    /// defaults.
    pub clipboard_command: Option<Vec<String>>,
    /// Overridden theme fields by name; fields not listed keep the default.
    pub theme: BTreeMap<&'static str, StyleSpec>,
}

/// A problem in the configuration that was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// Where: "line 3, column 7", "[theme] dir_entry.fg", or the file.
    pub location: String,
    pub reason: String,
}

impl Warning {
    pub fn new(location: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            location: location.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.location, self.reason)
    }
}

/// Reads the configuration from the text of the file. `theme_fields` are the
/// valid `[theme]` keys with their rules (`theme::field_rules`). Never fails:
/// whatever cannot be used is left at its default and reported.
pub fn parse(text: &str, theme_fields: &[(&'static str, Allowed)]) -> (Config, Vec<Warning>) {
    let mut config = Config::default();
    let mut warnings = Vec::new();
    let table = match text.parse::<Table>() {
        Ok(table) => table,
        Err(err) => {
            warnings.push(syntax_warning(text, &err));
            return (config, warnings);
        }
    };
    for (key, value) in table {
        let section = match key.as_str() {
            BEHAVIOR | THEME => key.as_str(),
            _ if value.is_table() => {
                warnings.push(Warning::new(format!("[{key}]"), "unknown section"));
                continue;
            }
            _ => {
                warnings.push(Warning::new(key, "unknown key"));
                continue;
            }
        };
        let Value::Table(table) = value else {
            warnings.push(Warning::new(
                format!("[{section}]"),
                format!("expected a section, got {}", value.type_str()),
            ));
            continue;
        };
        if section == BEHAVIOR {
            parse_behavior(table, &mut config, &mut warnings);
        } else {
            parse_theme(table, theme_fields, &mut config.theme, &mut warnings);
        }
    }
    (config, warnings)
}

/// Broken TOML: where (line and column, both from 1) and the first line of
/// the parser's message.
fn syntax_warning(text: &str, err: &toml::de::Error) -> Warning {
    let message = err.message().lines().next().unwrap_or("").trim();
    let location = match err.span() {
        Some(span) => {
            let start = text.floor_char_boundary(span.start.min(text.len()));
            let before = &text[..start];
            let line = before.matches('\n').count() + 1;
            let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
            format!("line {line}, column {column}")
        }
        None => "file".to_string(),
    };
    Warning::new(location, format!("invalid TOML: {message}"))
}

fn parse_behavior(table: Table, config: &mut Config, warnings: &mut Vec<Warning>) {
    let behavior = &mut config.behavior;
    for (key, value) in table {
        let result = match key.as_str() {
            "show_hidden" => as_bool(&value).map(|v| behavior.show_hidden = v),
            "history_size" => in_range(&value, &HISTORY_SIZE).map(|v| behavior.history_size = v),
            "tab_width" => in_range(&value, &TAB_WIDTH).map(|v| behavior.tab_width = v),
            "wrap" => as_wrap(&value).map(|v| behavior.wrap = v),
            "line_numbers" => as_bool(&value).map(|v| behavior.line_numbers = v),
            "max_edit_mb" => in_range(&value, &EDIT_SIZE_MB).map(|v| behavior.max_edit_mb = v),
            "confirm_delete" => as_bool(&value).map(|v| behavior.confirm_delete = v),
            "git_status" => as_bool(&value).map(|v| behavior.git_status = v),
            "git_untracked" => as_bool(&value).map(|v| behavior.git_untracked = v),
            "git_symbols" => as_symbols(&value).map(|v| behavior.git_symbols = v),
            "start_dir" => as_start_dir(&value).map(|v| config.start_dir = v),
            "terminal" => as_terminal(&value).map(|v| config.terminal = v),
            "clipboard" => as_clipboard(&value).map(|v| behavior.clipboard = v),
            "clipboard_command" => {
                as_clipboard_command(&value).map(|v| config.clipboard_command = v)
            }
            _ => Err("unknown key".to_string()),
        };
        if let Err(reason) = result {
            warnings.push(Warning::new(format!("[{BEHAVIOR}] {key}"), reason));
        }
    }
}

fn parse_theme(
    table: Table,
    fields: &[(&'static str, Allowed)],
    theme: &mut BTreeMap<&'static str, StyleSpec>,
    warnings: &mut Vec<Warning>,
) {
    for (key, value) in table {
        let Some(&(name, allowed)) = fields.iter().find(|(name, _)| *name == key) else {
            warnings.push(Warning::new(format!("[{THEME}] {key}"), "unknown key"));
            continue;
        };
        let Value::Table(properties) = value else {
            warnings.push(Warning::new(
                format!("[{THEME}] {key}"),
                format!(
                    "expected a table like {{ fg = \"white\" }}, got {}",
                    value.type_str()
                ),
            ));
            continue;
        };
        let mut spec = StyleSpec::default();
        for (property, value) in properties {
            let result = match property.as_str() {
                "fg" | "bg" => as_color(&value)
                    .and_then(|color| allowed.check_color(&property, color))
                    .map(|color| {
                        if property == "fg" {
                            spec.fg = Some(color);
                        } else {
                            spec.bg = Some(color);
                        }
                    }),
                "modifiers" => as_modifiers(&value)
                    .and_then(|list| allowed.check_modifiers(list))
                    .map(|list| spec.modifiers = Some(list)),
                _ => Err("unknown property (fg, bg, modifiers)".to_string()),
            };
            if let Err(reason) = result {
                warnings.push(Warning::new(format!("[{THEME}] {key}.{property}"), reason));
            }
        }
        if spec != StyleSpec::default() {
            theme.insert(name, spec);
        }
    }
}

fn expected(what: &str, value: &Value) -> String {
    format!("expected {what}, got {}", value.type_str())
}

fn as_bool(value: &Value) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| expected("true or false", value))
}

/// An integer within `range`.
fn in_range<T>(value: &Value, range: &RangeInclusive<T>) -> Result<T, String>
where
    T: TryFrom<i64> + PartialOrd + fmt::Display,
{
    let Some(number) = value.as_integer() else {
        return Err(expected("an integer", value));
    };
    let out_of_range = || {
        format!(
            "must be between {} and {}, got {number}",
            range.start(),
            range.end()
        )
    };
    let number_t = T::try_from(number).map_err(|_| out_of_range())?;
    if range.contains(&number_t) {
        Ok(number_t)
    } else {
        Err(out_of_range())
    }
}

/// Lowercase without `_`, `-` and spaces, so "DarkGray", "dark_gray" and
/// "Dark Gray" are the same name.
fn normalize(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The entry of `table` whose name matches `text` after normalizing.
fn lookup<T: Copy>(table: &[(T, &str)], text: &str) -> Option<T> {
    let wanted = normalize(text);
    table
        .iter()
        .find(|(_, name)| normalize(name) == wanted)
        .map(|(value, _)| *value)
}

fn as_wrap(value: &Value) -> Result<Wrap, String> {
    let Some(text) = value.as_str() else {
        return Err(expected("\"none\", \"word\" or \"glyph\"", value));
    };
    lookup(&WRAPS, text).ok_or_else(|| format!("unknown mode \"{text}\" (none, word, glyph)"))
}

fn as_symbols(value: &Value) -> Result<Symbols, String> {
    let Some(text) = value.as_str() else {
        return Err(expected("\"unicode\" or \"ascii\"", value));
    };
    lookup(&SYMBOLS, text).ok_or_else(|| format!("unknown symbols \"{text}\" (unicode, ascii)"))
}

/// `start_dir`: an absolute path or one whose first component is `~`; the
/// empty string means "not set" (like an empty `KIEKIN_CONFIG`). Relative
/// paths are rejected, since it is unclear what they would be relative to.
fn as_start_dir(value: &Value) -> Result<Option<PathBuf>, String> {
    let Some(text) = value.as_str() else {
        return Err(expected("a path", value));
    };
    if text.is_empty() {
        return Ok(None);
    }
    let path = Path::new(text);
    let from_home = path.components().next() == Some(Component::Normal("~".as_ref()));
    if path.is_absolute() || from_home {
        Ok(Some(path.to_path_buf()))
    } else {
        Err(format!(
            "must be an absolute path or start with ~, got \"{text}\""
        ))
    }
}

/// `terminal`: a command line (see `terminal::split_command`); the empty
/// string means "not set".
fn as_terminal(value: &Value) -> Result<Option<Custom>, String> {
    let Some(text) = value.as_str() else {
        return Err(expected("a command", value));
    };
    Custom::parse(text, Source::Config)
}

fn as_clipboard(value: &Value) -> Result<sysclip::Mode, String> {
    let Some(text) = value.as_str() else {
        return Err(expected("\"auto\", \"osc52\" or \"off\"", value));
    };
    lookup(&CLIPBOARD_MODES, text)
        .ok_or_else(|| format!("unknown mode \"{text}\" (auto, osc52, off)"))
}

/// `clipboard_command`: a command line like `terminal` (no `{dir}`); the
/// empty string means "not set".
fn as_clipboard_command(value: &Value) -> Result<Option<Vec<String>>, String> {
    let Some(text) = value.as_str() else {
        return Err(expected("a command", value));
    };
    Ok(Custom::parse(text, Source::Config)?.map(|custom| custom.words))
}

fn as_color(value: &Value) -> Result<ColorSetting, String> {
    match value {
        Value::Integer(index) => u8::try_from(*index)
            .map(|i| ColorSetting::Color(ColorValue::Indexed(i)))
            .map_err(|_| format!("color index must be between 0 and 255, got {index}")),
        Value::String(text) if normalize(text) == "none" => Ok(ColorSetting::Inherit),
        Value::String(text) if text.starts_with('#') => parse_hex(text)
            .map(ColorSetting::Color)
            .ok_or_else(|| format!("invalid hex color \"{text}\", expected \"#rrggbb\"")),
        Value::String(text) => lookup(&NAMED_COLORS, text)
            .map(|named| ColorSetting::Color(ColorValue::Named(named)))
            .ok_or_else(|| format!("unknown color \"{text}\"")),
        _ => Err(expected("a color name, \"#rrggbb\" or 0-255", value)),
    }
}

fn parse_hex(text: &str) -> Option<ColorValue> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).ok();
    Some(ColorValue::Rgb(channel(0)?, channel(2)?, channel(4)?))
}

fn as_modifiers(value: &Value) -> Result<Vec<ModifierName>, String> {
    let Some(items) = value.as_array() else {
        return Err(expected("a list like [\"bold\"]", value));
    };
    items
        .iter()
        .map(|item| match item.as_str() {
            Some(text) => {
                lookup(&MODIFIER_NAMES, text).ok_or_else(|| format!("unknown modifier \"{text}\""))
            }
            None => Err(expected("modifier names", item)),
        })
        .collect()
}

/// A color as written in the file.
fn color_toml(setting: ColorSetting) -> String {
    match setting {
        ColorSetting::Inherit => "\"none\"".to_string(),
        ColorSetting::Color(ColorValue::Indexed(index)) => index.to_string(),
        ColorSetting::Color(ColorValue::Rgb(r, g, b)) => format!("\"#{r:02x}{g:02x}{b:02x}\""),
        ColorSetting::Color(ColorValue::Named(named)) => {
            let name = NAMED_COLORS
                .iter()
                .find(|(n, _)| *n == named)
                .map_or("reset", |(_, name)| name);
            format!("\"{name}\"")
        }
    }
}

fn name_of<T: Copy + PartialEq>(table: &[(T, &'static str)], value: T) -> &'static str {
    table
        .iter()
        .find(|(v, _)| *v == value)
        .map_or("", |(_, name)| name)
}

/// One theme field as an inline table, e.g. `{ fg = "white", bg = 238 }`.
fn spec_toml(spec: &StyleSpec) -> String {
    let mut parts = Vec::new();
    if let Some(fg) = spec.fg {
        parts.push(format!("fg = {}", color_toml(fg)));
    }
    if let Some(bg) = spec.bg {
        parts.push(format!("bg = {}", color_toml(bg)));
    }
    if let Some(modifiers) = &spec.modifiers {
        let names: Vec<_> = modifiers
            .iter()
            .map(|m| format!("\"{}\"", name_of(&MODIFIER_NAMES, *m)))
            .collect();
        parts.push(format!("modifiers = [{}]", names.join(", ")));
    }
    if parts.is_empty() {
        "{}".to_string()
    } else {
        format!("{{ {} }}", parts.join(", "))
    }
}

/// Comment lines listing `words`, wrapped to stay within 80 columns.
fn word_list(intro: &str, words: impl Iterator<Item = &'static str>) -> String {
    let mut out = String::new();
    let mut line = format!("# {intro}");
    for (i, word) in words.enumerate() {
        let piece = if i == 0 {
            word.to_string()
        } else {
            format!(", {word}")
        };
        if line.len() + piece.len() > 78 {
            out.push_str(&line);
            out.push_str(",\n");
            line = format!("#   {}", piece.trim_start_matches(", "));
        } else {
            line.push_str(&piece);
        }
    }
    out.push_str(&line);
    out.push_str(".\n");
    out
}

/// The default configuration as commented TOML (`--print-default-config`),
/// built from the values the program uses: `behavior` and the theme fields
/// with their defaults. Reading it back gives exactly these values.
pub fn default_toml(behavior: &Behavior, theme: &[(&str, Allowed, StyleSpec)]) -> String {
    let mut out = String::new();
    out.push_str(
        "# kiekin configuration (the defaults, from --print-default-config).\n\
         #\n\
         # Read once at startup from <config dir>/kiekin/config.toml (config dir:\n\
         # ~/.config on Linux, ~/Library/Application Support on macOS). Every key\n\
         # is optional: a missing one keeps its default. Invalid values and unknown\n\
         # keys are reported in the status bar and on stderr and are ignored.\n\n",
    );

    out.push_str(&format!("[{BEHAVIOR}]\n"));
    out.push_str("# List dotfiles from the start ('.' toggles them).\n");
    out.push_str(&format!("show_hidden = {}\n", behavior.show_hidden));
    out.push_str(&format!(
        "# Directories kept in the session history ('H'), {} to {}.\n",
        HISTORY_SIZE.start(),
        HISTORY_SIZE.end()
    ));
    out.push_str(&format!("history_size = {}\n", behavior.history_size));
    out.push_str(&format!(
        "# Spaces per tab in the text preview and the editor, {} to {}.\n",
        TAB_WIDTH.start(),
        TAB_WIDTH.end()
    ));
    out.push_str(&format!("tab_width = {}\n", behavior.tab_width));
    out.push_str("# Soft wrapping in the editor: \"none\", \"word\" or \"glyph\".\n");
    out.push_str("# The preview never wraps.\n");
    out.push_str(&format!("wrap = \"{}\"\n", name_of(&WRAPS, behavior.wrap)));
    out.push_str("# Line numbers in the editor.\n");
    out.push_str(&format!("line_numbers = {}\n", behavior.line_numbers));
    out.push_str(&format!(
        "# Largest file the editor opens, in MB, {} to {}; larger files only\n\
         # get the preview.\n",
        EDIT_SIZE_MB.start(),
        EDIT_SIZE_MB.end()
    ));
    out.push_str(&format!("max_edit_mb = {}\n", behavior.max_edit_mb));
    out.push_str(
        "# Ask before deleting in the file list ('d'); false deletes at once,\n\
         # also directories with all their contents.\n",
    );
    out.push_str(&format!("confirm_delete = {}\n", behavior.confirm_delete));
    out.push_str(
        "# Git status of the current directory on the bottom of the file list\n\
         # (branch, ahead/behind, staged, changed, conflicts, untracked).\n",
    );
    out.push_str(&format!("git_status = {}\n", behavior.git_status));
    out.push_str("# Count untracked files; false is faster in very large repositories.\n");
    out.push_str(&format!("git_untracked = {}\n", behavior.git_untracked));
    out.push_str(
        "# Symbols of the git status: \"unicode\" (↑ ↓ ● ✚ ✖ …) or \"ascii\"\n\
         # (^ v + * ! ?) for fonts without those characters.\n",
    );
    out.push_str(&format!(
        "git_symbols = \"{}\"\n",
        name_of(&SYMBOLS, behavior.git_symbols)
    ));
    out.push_str(
        "# Directory to start in: an absolute path or one starting with \"~\".\n\
         # Not set: the home directory. If it cannot be opened, kiekin starts in\n\
         # the home directory, then in the current directory.\n\
         # start_dir = \"~/projects\"\n",
    );
    out.push_str(
        "# Command 't' runs to open a terminal in the current directory; {dir}\n\
         # is replaced by the directory. \"...\" or '...' group words, no shell.\n\
         # Not set: Terminal.app (macOS), $TERMINAL or a known terminal (Linux),\n\
         # Windows Terminal or cmd.exe (Windows). KIEKIN_TERMINAL overrides it.\n\
         # terminal = \"open -a iTerm {dir}\"\n",
    );
    out.push_str(
        "# Text copied or cut in the editor (^C/^X) also goes to the system\n\
         # clipboard: \"auto\" (a clipboard program, else the terminal via OSC 52;\n\
         # over SSH always OSC 52), \"osc52\" (only the terminal) or \"off\" (the\n\
         # text stays in kiekin for ^Y).\n",
    );
    out.push_str(&format!(
        "clipboard = \"{}\"\n",
        name_of(&CLIPBOARD_MODES, behavior.clipboard)
    ));
    out.push_str(
        "# Program that gets the copied text on stdin, for \"auto\". Not set:\n\
         # pbcopy (macOS), wl-copy, xclip or xsel (Linux), OSC 52 (Windows).\n\
         # clipboard_command = \"wl-copy\"\n\n",
    );

    out.push_str(&format!("[{THEME}]\n"));
    out.push_str(
        "# One entry per UI element: { fg = color, bg = color, modifiers = [...] }.\n\
         # Each property is optional; a missing one keeps the default shown here.\n\
         # Color: a name, \"#rrggbb\" or an index 0-255; \"none\" removes the color,\n\
         # so the one underneath shows through. The note after (or above) an entry\n\
         # says which properties it may have.\n",
    );
    out.push_str(&word_list(
        "Names: ",
        NAMED_COLORS.iter().map(|(_, name)| *name),
    ));
    out.push_str(&word_list(
        "Modifiers (a list replaces the default list): ",
        MODIFIER_NAMES.iter().map(|(_, name)| *name),
    ));
    let width = theme
        .iter()
        .map(|(name, _, _)| name.len())
        .max()
        .unwrap_or(0);
    for (name, allowed, spec) in theme {
        let entry = format!("{name:width$} = {}", spec_toml(spec));
        let note = allowed.note();
        // The note goes behind the entry if the line stays within 80
        // columns, otherwise on its own line above it.
        if note.is_empty() {
            out.push_str(&format!("{entry}\n"));
        } else if entry.chars().count() + note.len() + 4 <= 80 {
            out.push_str(&format!("{entry}  # {note}\n"));
        } else {
            out.push_str(&format!("# {name}: {note}\n{entry}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELDS: &[(&str, Allowed)] = &[
        ("text", Allowed::FgBg),
        ("dir_entry", Allowed::FgOnly),
        ("cursor_line", Allowed::BgOnly),
        ("preview_note", Allowed::Any),
        ("list_highlight", Allowed::Reversed),
    ];

    fn parse_ok(text: &str) -> Config {
        let (config, warnings) = parse(text, FIELDS);
        assert_eq!(warnings, [], "{text}");
        config
    }

    /// The warnings as "location: reason".
    fn warnings(text: &str) -> Vec<String> {
        parse(text, FIELDS)
            .1
            .iter()
            .map(Warning::to_string)
            .collect()
    }

    fn color(text: &str) -> Result<ColorSetting, String> {
        as_color(&format!("v = {text}").parse::<Table>().unwrap()["v"])
    }

    fn named(color: NamedColor) -> Result<ColorSetting, String> {
        Ok(ColorSetting::Color(ColorValue::Named(color)))
    }

    #[test]
    fn empty_file_gives_the_defaults() {
        assert_eq!(parse_ok(""), Config::default());
        assert_eq!(parse_ok("# only a comment\n\n"), Config::default());
        assert_eq!(parse_ok("[behavior]\n[theme]\n"), Config::default());
    }

    #[test]
    fn defaults_are_today_s_behavior() {
        let behavior = Behavior::default();
        assert!(!behavior.show_hidden);
        assert_eq!(behavior.history_size, 50);
        assert_eq!(behavior.tab_width, 4);
        assert_eq!(behavior.wrap, Wrap::None);
        assert!(behavior.line_numbers);
        assert_eq!(behavior.max_edit_mb, 5);
        assert!(behavior.confirm_delete);
    }

    #[test]
    fn confirm_delete_is_read_and_a_wrong_type_keeps_the_default() {
        for (text, expected) in [("true", true), ("false", false)] {
            let config = parse_ok(&format!("[behavior]\nconfirm_delete = {text}\n"));
            assert_eq!(config.behavior.confirm_delete, expected);
        }
        for text in ["\"no\"", "0"] {
            let (config, found) = parse(&format!("[behavior]\nconfirm_delete = {text}\n"), FIELDS);
            assert!(config.behavior.confirm_delete, "{text}: default stays");
            assert_eq!(found.len(), 1, "{text}");
            assert!(
                found[0]
                    .to_string()
                    .starts_with("[behavior] confirm_delete: expected true or false, got "),
                "{}",
                found[0]
            );
        }
    }

    #[test]
    fn git_options_are_read_and_bad_values_keep_the_default() {
        let behavior = Behavior::default();
        assert!(behavior.git_status && behavior.git_untracked);
        assert_eq!(behavior.git_symbols, Symbols::Unicode);
        for (text, expected) in [
            ("\"ascii\"", Symbols::Ascii),
            ("\"unicode\"", Symbols::Unicode),
        ] {
            let config = parse_ok(&format!("[behavior]\ngit_symbols = {text}\n"));
            assert_eq!(config.behavior.git_symbols, expected, "{text}");
        }
        for (text, reason) in [
            ("\"nerd\"", "unknown symbols \"nerd\" (unicode, ascii)"),
            ("1", "expected \"unicode\" or \"ascii\", got "),
        ] {
            let (config, found) = parse(&format!("[behavior]\ngit_symbols = {text}\n"), FIELDS);
            assert_eq!(config.behavior.git_symbols, Symbols::Unicode, "{text}");
            assert_eq!(found.len(), 1, "{text}");
            let message = found[0].to_string();
            assert!(
                message.starts_with(&format!("[behavior] git_symbols: {reason}")),
                "{message}"
            );
        }
        let (config, found) = parse("[behavior]\ngit_status = \"no\"\n", FIELDS);
        assert!(config.behavior.git_status, "default stays");
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn a_single_field_changes_only_that_field() {
        let config = parse_ok("[behavior]\nshow_hidden = true\n");
        assert_eq!(
            config.behavior,
            Behavior {
                show_hidden: true,
                ..Behavior::default()
            }
        );
        assert!(config.theme.is_empty());

        let config = parse_ok("[theme]\ntext = { fg = \"red\" }\n");
        assert_eq!(config.behavior, Behavior::default());
        assert_eq!(
            config.theme["text"],
            StyleSpec {
                fg: Some(named(NamedColor::Red).unwrap()),
                ..StyleSpec::default()
            }
        );
    }

    #[test]
    fn all_behavior_options_are_read() {
        let config = parse_ok(
            "[behavior]\nshow_hidden = true\nhistory_size = 7\ntab_width = 2\n\
             wrap = \"Word\"\nline_numbers = false\nmax_edit_mb = 12\nconfirm_delete = false\n\
             git_status = false\ngit_untracked = false\ngit_symbols = \"ascii\"\n\
             clipboard = \"OSC52\"\n",
        );
        assert_eq!(
            config.behavior,
            Behavior {
                show_hidden: true,
                history_size: 7,
                tab_width: 2,
                wrap: Wrap::Word,
                line_numbers: false,
                max_edit_mb: 12,
                confirm_delete: false,
                git_status: false,
                git_untracked: false,
                git_symbols: Symbols::Ascii,
                clipboard: sysclip::Mode::Osc52,
            }
        );
    }

    #[test]
    fn clipboard_modes_are_read_and_invalid_ones_reported() {
        assert_eq!(Behavior::default().clipboard, sysclip::Mode::Auto);
        for (text, expected) in [
            ("\"auto\"", sysclip::Mode::Auto),
            ("\"osc52\"", sysclip::Mode::Osc52),
            ("\"Off\"", sysclip::Mode::Off),
        ] {
            let config = parse_ok(&format!("[behavior]\nclipboard = {text}\n"));
            assert_eq!(config.behavior.clipboard, expected, "{text}");
        }
        for (text, reason) in [
            ("\"system\"", "unknown mode \"system\" (auto, osc52, off)"),
            (
                "true",
                "expected \"auto\", \"osc52\" or \"off\", got boolean",
            ),
        ] {
            let (config, found) = parse(&format!("[behavior]\nclipboard = {text}\n"), FIELDS);
            assert_eq!(config.behavior.clipboard, sysclip::Mode::Auto, "{text}");
            let found: Vec<String> = found.iter().map(Warning::to_string).collect();
            assert_eq!(found, [format!("[behavior] clipboard: {reason}")], "{text}");
        }
    }

    #[test]
    fn clipboard_command_is_a_command_line() {
        let command = |text: &str| {
            parse_ok(&format!("[behavior]\nclipboard_command = {text}\n")).clipboard_command
        };
        assert_eq!(
            command(r#"'xclip -selection "clipboard"'"#),
            Some(vec![
                "xclip".to_string(),
                "-selection".to_string(),
                "clipboard".to_string()
            ])
        );
        assert_eq!(command("\"\""), None, "empty means not set");
        assert_eq!(parse_ok("").clipboard_command, None);
        let (config, found) = parse("[behavior]\nclipboard_command = 'x \"y'\n", FIELDS);
        assert_eq!(config.clipboard_command, None);
        let found: Vec<String> = found.iter().map(Warning::to_string).collect();
        assert_eq!(
            found,
            ["[behavior] clipboard_command: unclosed quote \"".to_string()]
        );
    }

    #[test]
    fn default_toml_shows_clipboard_command_commented_out() {
        let text = default_toml(&Behavior::default(), &[]);
        assert!(text.contains("\nclipboard = \"auto\"\n"), "{text}");
        assert!(
            text.contains("\n# clipboard_command = \"wl-copy\"\n"),
            "{text}"
        );
        let config = parse_ok(&text.replace("# clipboard_command =", "clipboard_command ="));
        assert_eq!(config.clipboard_command, Some(vec!["wl-copy".to_string()]));
    }

    #[test]
    fn unknown_keys_and_sections_are_reported_and_ignored() {
        assert_eq!(
            warnings(
                "colour = 1\n[behavior]\nshow_hiden = true\n[theme]\ntxt = { fg = \"red\" }\n\
                 text = { fgg = \"red\" }\n[themes]\n"
            ),
            [
                "colour: unknown key",
                "[behavior] show_hiden: unknown key",
                "[theme] txt: unknown key",
                "[theme] text.fgg: unknown property (fg, bg, modifiers)",
                "[themes]: unknown section",
            ]
        );
        let (config, _) = parse("[behavior]\nshow_hiden = true\n", FIELDS);
        assert_eq!(config, Config::default());
    }

    #[test]
    fn wrong_types_are_reported() {
        assert_eq!(
            warnings(
                "behavior = 1\n[theme]\ntext = \"red\"\npreview_note = { fg = true, \
                 modifiers = \"bold\" }\n"
            ),
            [
                "[behavior]: expected a section, got integer",
                "[theme] text: expected a table like { fg = \"white\" }, got string",
                "[theme] preview_note.fg: expected a color name, \"#rrggbb\" or 0-255, got boolean",
                "[theme] preview_note.modifiers: expected a list like [\"bold\"], got string",
            ]
        );
        assert_eq!(
            warnings("[behavior]\nshow_hidden = \"yes\"\ntab_width = 2.5\nwrap = 1\n"),
            [
                "[behavior] show_hidden: expected true or false, got string",
                "[behavior] tab_width: expected an integer, got float",
                "[behavior] wrap: expected \"none\", \"word\" or \"glyph\", got integer",
            ]
        );
    }

    #[test]
    fn broken_toml_gives_the_defaults_and_the_position() {
        let (config, found) = parse("[behavior]\nshow_hidden = true\ntab_width 3\n", FIELDS);
        assert_eq!(
            config,
            Config::default(),
            "nothing of a broken file applies"
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].location, "line 3, column 11");
        assert!(
            found[0].reason.starts_with("invalid TOML: "),
            "{:?}",
            found[0]
        );
        assert!(!found[0].reason.contains('\n'));

        let found = warnings("[behavior\n");
        assert_eq!(found.len(), 1);
        assert!(found[0].starts_with("line 1, column "), "{found:?}");
    }

    #[test]
    fn colors_by_name_in_any_spelling() {
        assert_eq!(color("\"blue\""), named(NamedColor::Blue));
        assert_eq!(color("\"dark_gray\""), named(NamedColor::DarkGray));
        assert_eq!(color("\"DarkGray\""), named(NamedColor::DarkGray));
        assert_eq!(color("\"LIGHT-RED\""), named(NamedColor::LightRed));
        assert_eq!(color("\"light cyan\""), named(NamedColor::LightCyan));
        assert_eq!(color("\"Reset\""), named(NamedColor::Reset));
        assert_eq!(color("\"None\""), Ok(ColorSetting::Inherit));
        assert_eq!(color("\"blu\""), Err("unknown color \"blu\"".into()));
        assert_eq!(color("\"\""), Err("unknown color \"\"".into()));
    }

    #[test]
    fn colors_as_hex_and_index() {
        let rgb = |r, g, b| Ok(ColorSetting::Color(ColorValue::Rgb(r, g, b)));
        assert_eq!(color("\"#ff8000\""), rgb(255, 128, 0));
        assert_eq!(color("\"#FF80aB\""), rgb(255, 128, 171));
        for bad in [
            "\"#12345\"",
            "\"#1234567\"",
            "\"#gg0000\"",
            "\"#\"",
            "\"#ä0000\"",
        ] {
            let err = color(bad).unwrap_err();
            assert!(err.starts_with("invalid hex color"), "{bad}: {err}");
        }
        assert_eq!(color("0"), Ok(ColorSetting::Color(ColorValue::Indexed(0))));
        assert_eq!(
            color("255"),
            Ok(ColorSetting::Color(ColorValue::Indexed(255)))
        );
        assert_eq!(
            color("256"),
            Err("color index must be between 0 and 255, got 256".into())
        );
        assert!(color("-1").is_err());
        assert!(
            color("\"238\"").is_err(),
            "an index is a number, not a string"
        );
    }

    #[test]
    fn modifiers_are_read_in_any_spelling() {
        let config =
            parse_ok("[theme]\npreview_note = { modifiers = [\"Bold\", \"crossed-out\"] }\n");
        assert_eq!(
            config.theme["preview_note"].modifiers,
            Some(vec![ModifierName::Bold, ModifierName::CrossedOut])
        );
        let config = parse_ok("[theme]\npreview_note = { modifiers = [] }\n");
        assert_eq!(config.theme["preview_note"].modifiers, Some(vec![]));
        assert_eq!(
            warnings("[theme]\npreview_note = { modifiers = [\"bold\", \"blinky\"] }\n"),
            ["[theme] preview_note.modifiers: unknown modifier \"blinky\""]
        );
    }

    #[test]
    fn an_invalid_property_leaves_the_others_in_effect() {
        let (config, found) = parse(
            "[behavior]\nhistory_size = 0\ntab_width = 8\n[theme]\n\
             text = { fg = \"blu\", bg = \"#000000\" }\npreview_note = { fg = 33 }\n",
            FIELDS,
        );
        assert_eq!(
            found.iter().map(Warning::to_string).collect::<Vec<_>>(),
            [
                "[behavior] history_size: must be between 1 and 1000, got 0",
                "[theme] text.fg: unknown color \"blu\"",
            ]
        );
        assert_eq!(config.behavior.history_size, 50);
        assert_eq!(config.behavior.tab_width, 8);
        assert_eq!(
            config.theme["text"],
            StyleSpec {
                bg: Some(ColorSetting::Color(ColorValue::Rgb(0, 0, 0))),
                ..StyleSpec::default()
            }
        );
        assert_eq!(
            config.theme["preview_note"].fg,
            Some(ColorSetting::Color(ColorValue::Indexed(33)))
        );
    }

    #[test]
    fn properties_a_field_must_not_have_are_rejected() {
        assert_eq!(
            warnings(
                "[theme]\ntext = { fg = \"none\" }\ndir_entry = { bg = \"red\", fg = \"none\" }\n\
                 cursor_line = { fg = \"red\" }\nlist_highlight = { bg = 1, modifiers = [\"bold\"] }\n\
                 preview_note = { fg = \"none\", bg = \"none\" }\n"
            ),
            [
                "[theme] text.fg: must be a color (fg and bg required)",
                "[theme] dir_entry.bg: not allowed (fg only)",
                "[theme] dir_entry.fg: must be a color (fg only)",
                "[theme] cursor_line.fg: not allowed (bg only)",
                "[theme] list_highlight.bg: not allowed (modifiers only, with \"reversed\")",
                "[theme] list_highlight.modifiers: must include \"reversed\" (the selected row must stay visible)",
            ]
        );
        // "none" where no color is allowed anyway is fine.
        parse_ok("[theme]\ndir_entry = { bg = \"none\" }\ncursor_line = { fg = \"none\" }\n");
        parse_ok("[theme]\nlist_highlight = { modifiers = [\"reversed\", \"bold\"] }\n");
    }

    #[test]
    fn behavior_limits() {
        let history = |n: &str| {
            let (config, found) = parse(&format!("[behavior]\nhistory_size = {n}\n"), FIELDS);
            (config.behavior.history_size, found.len())
        };
        assert_eq!(history("1"), (1, 0));
        assert_eq!(history("1000"), (1000, 0));
        assert_eq!(history("0"), (50, 1));
        assert_eq!(history("-1"), (50, 1));
        assert_eq!(history("1001"), (50, 1));
        assert_eq!(history("99999999999"), (50, 1));

        let tab = |n: &str| {
            let (config, found) = parse(&format!("[behavior]\ntab_width = {n}\n"), FIELDS);
            (config.behavior.tab_width, found.len())
        };
        assert_eq!(tab("1"), (1, 0));
        assert_eq!(tab("16"), (16, 0));
        assert_eq!(tab("0"), (4, 1));
        assert_eq!(tab("17"), (4, 1));
        assert_eq!(tab("-4"), (4, 1));
        assert_eq!(
            warnings("[behavior]\ntab_width = 300\n"),
            ["[behavior] tab_width: must be between 1 and 16, got 300"]
        );

        assert_eq!(
            warnings("[behavior]\nwrap = \"lines\"\n"),
            ["[behavior] wrap: unknown mode \"lines\" (none, word, glyph)"]
        );

        let edit = |n: &str| {
            let (config, found) = parse(&format!("[behavior]\nmax_edit_mb = {n}\n"), FIELDS);
            (config.behavior.max_edit_mb, found.len())
        };
        assert_eq!(edit("1"), (1, 0));
        assert_eq!(edit("20"), (20, 0));
        assert_eq!(edit("0"), (5, 1));
        assert_eq!(edit("-1"), (5, 1));
        assert_eq!(edit("21"), (5, 1));
        assert_eq!(edit("\"5\""), (5, 1));
        assert_eq!(
            warnings("[behavior]\nmax_edit_mb = 100\n"),
            ["[behavior] max_edit_mb: must be between 1 and 20, got 100"]
        );
    }

    #[test]
    fn default_toml_reads_back_as_the_given_values() {
        let behavior = Behavior {
            show_hidden: true,
            history_size: 9,
            tab_width: 3,
            wrap: Wrap::Glyph,
            line_numbers: false,
            max_edit_mb: 20,
            confirm_delete: false,
            git_status: false,
            git_untracked: false,
            git_symbols: Symbols::Ascii,
            clipboard: sysclip::Mode::Off,
        };
        let theme = [
            (
                "text",
                Allowed::FgBg,
                StyleSpec {
                    fg: Some(ColorSetting::Color(ColorValue::Named(NamedColor::White))),
                    bg: Some(ColorSetting::Color(ColorValue::Rgb(1, 2, 255))),
                    modifiers: Some(vec![ModifierName::Italic]),
                },
            ),
            (
                "cursor_line",
                Allowed::BgOnly,
                StyleSpec {
                    bg: Some(ColorSetting::Color(ColorValue::Indexed(238))),
                    ..StyleSpec::default()
                },
            ),
            ("preview_note", Allowed::Any, StyleSpec::default()),
        ];
        let text = default_toml(&behavior, &theme);
        let config = parse_ok(&text);
        assert_eq!(config.behavior, behavior);
        assert_eq!(config.theme["text"], theme[0].2);
        assert_eq!(config.theme["cursor_line"], theme[1].2);
        assert!(!config.theme.contains_key("preview_note"));
        assert_eq!(config.start_dir, None);
        assert!(
            text.lines().all(|line| line.chars().count() <= 80),
            "{text}"
        );
    }

    #[test]
    fn default_toml_shows_start_dir_commented_out() {
        let text = default_toml(&Behavior::default(), &[]);
        assert!(text.contains("\n# start_dir = \"~/projects\"\n"), "{text}");
        // Uncommented, the example is a valid value.
        let config = parse_ok(&text.replace("# start_dir", "start_dir"));
        assert_eq!(config.start_dir, Some(PathBuf::from("~/projects")));
    }

    #[test]
    fn start_dir_is_absolute_or_starts_with_a_tilde() {
        let start_dir =
            |text: &str| parse_ok(&format!("[behavior]\nstart_dir = {text}\n")).start_dir;
        assert_eq!(start_dir("\"/tmp/demo\""), Some(PathBuf::from("/tmp/demo")));
        assert_eq!(start_dir("\"~\""), Some(PathBuf::from("~")));
        assert_eq!(start_dir("\"~/a b/c\""), Some(PathBuf::from("~/a b/c")));
        assert_eq!(start_dir("\"\""), None, "empty means not set");
        assert_eq!(parse_ok("").start_dir, None);
    }

    #[test]
    fn terminal_is_a_command_line() {
        let terminal = |text: &str| parse_ok(&format!("[behavior]\nterminal = {text}\n")).terminal;
        assert_eq!(
            terminal(r#"'open -a "Ghostty" {dir}'"#),
            Some(Custom {
                words: vec!["open".into(), "-a".into(), "Ghostty".into(), "{dir}".into()],
                source: Source::Config,
            })
        );
        assert_eq!(terminal("\"\""), None, "empty means not set");
        assert_eq!(parse_ok("").terminal, None);
    }

    #[test]
    fn invalid_terminals_are_reported_and_ignored() {
        for (text, reason) in [
            (r#"'open "x'"#, "unclosed quote \""),
            (r#"'"" x'"#, "the program name is empty"),
            ("[\"open\"]", "expected a command, got array"),
        ] {
            let (config, found) = parse(&format!("[behavior]\nterminal = {text}\n"), FIELDS);
            assert_eq!(config.terminal, None, "{text}");
            let found: Vec<String> = found.iter().map(Warning::to_string).collect();
            assert_eq!(found, [format!("[behavior] terminal: {reason}")], "{text}");
        }
    }

    #[test]
    fn default_toml_shows_terminal_commented_out() {
        let text = default_toml(&Behavior::default(), &[]);
        assert!(
            text.contains("\n# terminal = \"open -a iTerm {dir}\"\n"),
            "{text}"
        );
        let config = parse_ok(&text.replace("# terminal =", "terminal ="));
        assert_eq!(
            config.terminal.map(|custom| custom.words),
            Some(vec![
                "open".into(),
                "-a".into(),
                "iTerm".into(),
                "{dir}".into()
            ])
        );
    }

    #[test]
    fn invalid_start_dirs_are_reported_and_ignored() {
        for (text, reason) in [
            (
                "\"projects\"",
                "must be an absolute path or start with ~, got \"projects\"",
            ),
            (
                "\"./x\"",
                "must be an absolute path or start with ~, got \"./x\"",
            ),
            (
                "\"~user/x\"",
                "must be an absolute path or start with ~, got \"~user/x\"",
            ),
            ("42", "expected a path, got integer"),
        ] {
            let (config, found) = parse(&format!("[behavior]\nstart_dir = {text}\n"), FIELDS);
            assert_eq!(config.start_dir, None, "{text}");
            let found: Vec<String> = found.iter().map(Warning::to_string).collect();
            assert_eq!(found, [format!("[behavior] start_dir: {reason}")], "{text}");
        }
    }
}
