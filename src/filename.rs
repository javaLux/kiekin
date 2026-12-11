//! Checks a new file or directory name (create, rename) before it goes to
//! the file system, and builds the names of copies. Pure: no I/O.
//!
//! Decisions:
//! - Only what the operating system the program runs on really requires is
//!   checked. Portability to other systems is the user's business: there are
//!   no Windows rules on Unix "to be safe".
//! - Both rule sets are always compiled (`validate_unix`,
//!   `validate_windows`), so the tests check both on every platform; only the
//!   choice in `validate` depends on `cfg`.
//! - Common to all systems: empty name, "." and "..", the path separator,
//!   NUL.
//! - The check is a help, not a guarantee: a name the file system rejects
//!   anyway (FAT/exFAT on a USB stick, SMB shares, …) gets the file system's
//!   own error (`fileops::describe`).
//! - Case and Unicode normalization are left to the file system as well:
//!   conflicts are found by the file operations, not here.
//! - A new file or directory field may hold several names separated by
//!   `NAME_SEPARATOR` (`split_names`); all of them are checked before
//!   anything is created (`validate_names`). A name with ';' is given with
//!   rename, which never splits.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::Path;

/// Longest name on Unix file systems (`NAME_MAX`), in bytes.
pub const UNIX_MAX_BYTES: usize = 255;
/// Longest name on Windows, in UTF-16 code units.
pub const WINDOWS_MAX_UNITS: usize = 255;

/// Characters Windows does not allow in names (besides the separators and
/// control characters).
const WINDOWS_FORBIDDEN: [char; 7] = ['<', '>', ':', '"', '|', '?', '*'];

/// Device names Windows reserves, with or without an extension.
const WINDOWS_RESERVED: [&str; 30] = [
    "CON", "PRN", "AUX", "NUL", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
    "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6",
    "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// Why a name is rejected. Rules of one system only name it in the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameError {
    Empty,
    Dot,
    DotDot,
    /// A path separator: '/' everywhere, '\' on Windows.
    Separator(char),
    Nul,
    /// Longer than `UNIX_MAX_BYTES` (Unix).
    TooLongBytes,
    /// Longer than `WINDOWS_MAX_UNITS` (Windows).
    TooLongUnits,
    /// One of `WINDOWS_FORBIDDEN` (Windows).
    ForbiddenChar(char),
    /// A control character 1–31 (Windows).
    ControlChar,
    /// Ends with '.' (Windows).
    TrailingDot,
    /// Ends with a space (Windows).
    TrailingSpace,
    /// A reserved device name; holds the stem as typed (Windows).
    Reserved(String),
}

impl NameError {
    /// Short English message for the status bar.
    pub fn message(&self) -> String {
        match self {
            Self::Empty => "name is empty".into(),
            Self::Dot => "'.' is not a valid name".into(),
            Self::DotDot => "'..' is not a valid name".into(),
            Self::Separator('/') => "name contains '/'".into(),
            Self::Separator(c) => format!("name contains '{c}' (path separator on Windows)"),
            Self::Nul => "name contains NUL".into(),
            Self::TooLongBytes => format!("name longer than {UNIX_MAX_BYTES} bytes"),
            Self::TooLongUnits => {
                format!("name longer than {WINDOWS_MAX_UNITS} UTF-16 units on Windows")
            }
            Self::ForbiddenChar(c) => format!("name contains '{c}' (not allowed on Windows)"),
            Self::ControlChar => {
                "name contains a control character (not allowed on Windows)".into()
            }
            Self::TrailingDot => "name ends with '.' (not allowed on Windows)".into(),
            Self::TrailingSpace => "name ends with a space (not allowed on Windows)".into(),
            Self::Reserved(stem) => format!("'{stem}' is a reserved name on Windows"),
        }
    }
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// Checks `name` with the rules of the system the program runs on.
pub fn validate(name: &str) -> Result<(), NameError> {
    #[cfg(windows)]
    {
        validate_windows(name)
    }
    #[cfg(not(windows))]
    {
        validate_unix(name)
    }
}

/// Rules of every system.
fn common(name: &str) -> Result<(), NameError> {
    match name {
        "" => Err(NameError::Empty),
        "." => Err(NameError::Dot),
        ".." => Err(NameError::DotDot),
        _ if name.contains('/') => Err(NameError::Separator('/')),
        _ if name.contains('\0') => Err(NameError::Nul),
        _ => Ok(()),
    }
}

/// Unix: the common rules and at most `UNIX_MAX_BYTES` bytes. Everything
/// else is allowed, e.g. ':', '*', '\', control characters and leading or
/// trailing spaces.
#[cfg_attr(windows, allow(dead_code))]
pub fn validate_unix(name: &str) -> Result<(), NameError> {
    common(name)?;
    if name.len() > UNIX_MAX_BYTES {
        return Err(NameError::TooLongBytes);
    }
    Ok(())
}

/// Windows: the common rules, '\' as a separator, the characters
/// `WINDOWS_FORBIDDEN`, control characters, a trailing '.' or space, the
/// reserved device names (also with an extension, any case) and at most
/// `WINDOWS_MAX_UNITS` UTF-16 units.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn validate_windows(name: &str) -> Result<(), NameError> {
    common(name)?;
    if name.contains('\\') {
        return Err(NameError::Separator('\\'));
    }
    if let Some(c) = name.chars().find(|c| WINDOWS_FORBIDDEN.contains(c)) {
        return Err(NameError::ForbiddenChar(c));
    }
    if name.chars().any(|c| ('\u{1}'..='\u{1f}').contains(&c)) {
        return Err(NameError::ControlChar);
    }
    if name.ends_with('.') {
        return Err(NameError::TrailingDot);
    }
    if name.ends_with(' ') {
        return Err(NameError::TrailingSpace);
    }
    // "con", "Con.txt", "nul.tar.gz" and "con .txt" are reserved,
    // "console" and "conx" are not.
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if WINDOWS_RESERVED
        .iter()
        .any(|reserved| reserved.to_uppercase() == stem.to_uppercase())
    {
        return Err(NameError::Reserved(stem.to_string()));
    }
    if name.encode_utf16().count() > WINDOWS_MAX_UNITS {
        return Err(NameError::TooLongUnits);
    }
    Ok(())
}

/// Separates several names in the field for new files and directories.
pub const NAME_SEPARATOR: char = ';';

/// The names in the field for new entries. Without `NAME_SEPARATOR` the
/// input is the one name, exactly as typed (Unix allows " x"). With it,
/// every part is trimmed and empty parts are dropped ("a; b;" → a, b).
pub fn split_names(input: &str) -> Vec<&str> {
    if !input.contains(NAME_SEPARATOR) {
        return vec![input];
    }
    input
        .split(NAME_SEPARATOR)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect()
}

/// Checks all `names` before anything is created. One name gives its
/// message as is; with several, the message names the culprit, the reason
/// first ("name contains '/': a/b"). The same name twice is an error, too.
pub fn validate_names(names: &[&str]) -> Result<(), String> {
    match names {
        [] => Err(NameError::Empty.message()),
        [name] => validate(name).map_err(|why| why.message()),
        _ => {
            for (i, name) in names.iter().enumerate() {
                validate(name).map_err(|why| format!("{why}: {name}"))?;
                if names[..i].contains(name) {
                    return Err(format!("name given twice: {name}"));
                }
            }
            Ok(())
        }
    }
}

/// The name of the `n`-th copy of `name` next to the original:
/// "notes-copy.txt" for `n = 1`, then "notes-copy-2.txt". The suffix is
/// joined with '-', not spaces, so the copy needs no quoting in a shell;
/// spaces already in the name stay. With `split_ext` the suffix goes before
/// the extension (files); directories keep their name whole ("v1.2-copy").
/// A dotfile has no extension (".bashrc-copy"). Works on names that are not
/// UTF-8, too.
pub fn copy_name(name: &OsStr, n: u32, split_ext: bool) -> OsString {
    let path = Path::new(name);
    let (stem, ext) = match (split_ext, path.file_stem(), path.extension()) {
        (true, Some(stem), Some(ext)) => (stem, Some(ext)),
        _ => (name, None),
    };
    let mut copy = stem.to_os_string();
    copy.push("-copy");
    if n >= 2 {
        copy.push(format!("-{n}"));
    }
    if let Some(ext) = ext {
        copy.push(".");
        copy.push(ext);
    }
    copy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_names_trims_only_with_a_separator() {
        assert_eq!(split_names("a.txt"), ["a.txt"]);
        assert_eq!(split_names(" x "), [" x "]);
        assert_eq!(split_names(""), [""]);
        assert_eq!(split_names("a.txt; b.txt ;c"), ["a.txt", "b.txt", "c"]);
        assert_eq!(split_names("a;;b"), ["a", "b"]);
        assert_eq!(split_names("a;"), ["a"]);
        assert!(split_names(";").is_empty());
        assert!(split_names(" ; ; ").is_empty());
        assert_eq!(split_names("my notes.txt; x"), ["my notes.txt", "x"]);
    }

    #[test]
    fn validate_names_checks_all_before_anything_is_created() {
        assert_eq!(validate_names(&[]), Err("name is empty".to_string()));
        assert_eq!(validate_names(&["a"]), Ok(()));
        assert_eq!(
            validate_names(&["a/b"]),
            Err("name contains '/'".to_string())
        );
        assert_eq!(validate_names(&["a", "b", "c"]), Ok(()));
        assert_eq!(
            validate_names(&["a", "b/c"]),
            Err("name contains '/': b/c".to_string())
        );
        assert_eq!(
            validate_names(&["a", "..", "a"]),
            Err("'..' is not a valid name: ..".to_string())
        );
        assert_eq!(
            validate_names(&["a", "b", "a"]),
            Err("name given twice: a".to_string())
        );
        // Only exact duplicates: other spellings are the file system's call.
        assert_eq!(validate_names(&["A", "a"]), Ok(()));
    }

    #[test]
    fn copy_names_join_the_suffix_with_hyphens() {
        let copy = |name: &str, n, split| copy_name(OsStr::new(name), n, split);
        assert_eq!(copy("notes.txt", 1, true), "notes-copy.txt");
        assert_eq!(copy("notes.txt", 2, true), "notes-copy-2.txt");
        assert_eq!(copy("notes.txt", 12, true), "notes-copy-12.txt");
        assert_eq!(copy("a.tar.gz", 1, true), "a.tar-copy.gz");
        assert_eq!(copy("README", 1, true), "README-copy");
        assert_eq!(copy(".bashrc", 1, true), ".bashrc-copy");
        assert_eq!(copy(".env.local", 1, true), ".env-copy.local");
        assert_eq!(copy("v1.2", 1, false), "v1.2-copy");
        assert_eq!(copy("v1.2", 3, false), "v1.2-copy-3");
        assert_eq!(copy("my notes.txt", 2, true), "my notes-copy-2.txt");
    }

    #[cfg(unix)]
    #[test]
    fn copy_names_keep_bytes_that_are_not_utf8() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let name = OsStr::from_bytes(b"caf\xe9.txt");
        assert_eq!(
            copy_name(name, 2, true).into_vec(),
            b"caf\xe9-copy-2.txt".to_vec()
        );
    }

    fn common_cases(validate: fn(&str) -> Result<(), NameError>) {
        assert_eq!(validate(""), Err(NameError::Empty));
        assert_eq!(validate("."), Err(NameError::Dot));
        assert_eq!(validate(".."), Err(NameError::DotDot));
        assert_eq!(validate("a/b"), Err(NameError::Separator('/')));
        assert_eq!(validate("/"), Err(NameError::Separator('/')));
        assert_eq!(validate("a\0b"), Err(NameError::Nul));
        // Dots inside or in front are fine.
        assert_eq!(validate(".hidden"), Ok(()));
        assert_eq!(validate("a.b.c"), Ok(()));
    }

    #[test]
    fn unix_common_rules() {
        common_cases(validate_unix);
        assert_eq!(validate_unix("..."), Ok(()));
    }

    #[test]
    fn unix_length_is_counted_in_bytes() {
        assert_eq!(validate_unix(&"a".repeat(255)), Ok(()));
        assert_eq!(
            validate_unix(&"a".repeat(256)),
            Err(NameError::TooLongBytes)
        );
        // 'ä' is two bytes: 127 of them are 254 bytes, 128 are 256.
        assert_eq!(validate_unix(&"ä".repeat(127)), Ok(()));
        assert_eq!(
            validate_unix(&"ä".repeat(128)),
            Err(NameError::TooLongBytes)
        );
        // An emoji is four bytes: 63 are 252 bytes, 64 are 256.
        assert_eq!(validate_unix(&"😀".repeat(63)), Ok(()));
        assert_eq!(
            validate_unix(&"😀".repeat(64)),
            Err(NameError::TooLongBytes)
        );
        assert_eq!(
            NameError::TooLongBytes.message(),
            "name longer than 255 bytes"
        );
    }

    #[test]
    fn unix_allows_what_windows_forbids() {
        for name in [
            "a:b",
            "a*b",
            "a\\b",
            " lead",
            "trail ",
            "end.",
            "con",
            "NUL.txt",
            "a?b",
            "a\tb",
            "Ärger 😀",
        ] {
            assert_eq!(validate_unix(name), Ok(()), "{name:?}");
        }
    }

    #[test]
    fn windows_common_rules() {
        common_cases(validate_windows);
        assert_eq!(validate_windows("..."), Err(NameError::TrailingDot));
    }

    #[test]
    fn windows_rejects_each_forbidden_character() {
        for c in WINDOWS_FORBIDDEN {
            let name = format!("a{c}b");
            assert_eq!(
                validate_windows(&name),
                Err(NameError::ForbiddenChar(c)),
                "{name:?}"
            );
        }
        assert_eq!(validate_windows("a\\b"), Err(NameError::Separator('\\')));
        assert_eq!(
            NameError::ForbiddenChar('<').message(),
            "name contains '<' (not allowed on Windows)"
        );
        assert_eq!(
            NameError::Separator('\\').message(),
            "name contains '\\' (path separator on Windows)"
        );
        assert_eq!(NameError::Separator('/').message(), "name contains '/'");
    }

    #[test]
    fn windows_rejects_control_characters() {
        for code in 1u8..=31 {
            let name = format!("a{}b", char::from(code));
            assert_eq!(
                validate_windows(&name),
                Err(NameError::ControlChar),
                "{code}"
            );
        }
        assert_eq!(validate_windows("a\u{7f}b"), Ok(()), "DEL is allowed");
    }

    #[test]
    fn windows_rejects_a_trailing_dot_or_space() {
        assert_eq!(validate_windows("name."), Err(NameError::TrailingDot));
        assert_eq!(validate_windows("name "), Err(NameError::TrailingSpace));
        assert_eq!(validate_windows(" name"), Ok(()), "leading space");
        assert_eq!(validate_windows(".name"), Ok(()), "leading dot");
        assert_eq!(validate_windows("a. b"), Ok(()));
    }

    /// `text` with every other letter in uppercase, e.g. "cOm1".
    fn mixed_case(text: &str) -> String {
        text.chars()
            .enumerate()
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_lowercase().next().unwrap_or(c)
                } else {
                    c
                }
            })
            .collect()
    }

    #[test]
    fn windows_rejects_reserved_names_with_and_without_extension() {
        for reserved in WINDOWS_RESERVED {
            for name in [
                reserved.to_string(),
                reserved.to_lowercase(),
                mixed_case(reserved),
                format!("{}.txt", mixed_case(reserved)),
                format!("{}.tar.gz", reserved.to_lowercase()),
                format!("{reserved} .txt"),
            ] {
                assert!(
                    matches!(validate_windows(&name), Err(NameError::Reserved(_))),
                    "{name:?}"
                );
            }
        }
        assert_eq!(
            validate_windows("con"),
            Err(NameError::Reserved("con".into()))
        );
        assert_eq!(
            NameError::Reserved("con".into()).message(),
            "'con' is a reserved name on Windows"
        );
    }

    #[test]
    fn windows_allows_names_that_only_start_like_reserved_ones() {
        for name in [
            "console", "conx", "con_", "xcon", "com10", "lpt", "nul2.txt", "aux-",
        ] {
            assert_eq!(validate_windows(name), Ok(()), "{name:?}");
        }
    }

    #[test]
    fn windows_length_is_counted_in_utf16_units() {
        assert_eq!(validate_windows(&"a".repeat(255)), Ok(()));
        assert_eq!(
            validate_windows(&"a".repeat(256)),
            Err(NameError::TooLongUnits)
        );
        // 'ä' is one unit, an emoji two.
        assert_eq!(validate_windows(&"ä".repeat(255)), Ok(()));
        assert_eq!(validate_windows(&"😀".repeat(127)), Ok(()));
        assert_eq!(
            validate_windows(&"😀".repeat(128)),
            Err(NameError::TooLongUnits)
        );
        assert_eq!(
            NameError::TooLongUnits.message(),
            "name longer than 255 UTF-16 units on Windows"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn platform_entry_uses_the_unix_rules() {
        assert_eq!(validate("con"), Ok(()));
        assert_eq!(validate("a\\b"), Ok(()));
        assert_eq!(validate("a:b"), Ok(()));
        assert_eq!(validate(&"a".repeat(256)), Err(NameError::TooLongBytes));
        assert_eq!(validate("a/b"), Err(NameError::Separator('/')));
    }

    #[cfg(windows)]
    #[test]
    fn platform_entry_uses_the_windows_rules() {
        assert_eq!(validate("con"), Err(NameError::Reserved("con".into())));
        assert_eq!(validate("a\\b"), Err(NameError::Separator('\\')));
        assert_eq!(validate("a:b"), Err(NameError::ForbiddenChar(':')));
        assert_eq!(validate("a/b"), Err(NameError::Separator('/')));
    }
}
