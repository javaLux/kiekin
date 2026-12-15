//! Command line: options, what they ask for, help and version text. Pure: the
//! arguments and the value of `KIEKIN_CONFIG` are parameters, the texts
//! go to a writer. Hand-written (no argument crate): five options are not
//! worth one.
//!
//! Decisions:
//! - `OPTIONS` is the one list of options; the parser looks names up in it
//!   and the help is generated from it.
//! - All arguments are read before anything happens. Order: an argument
//!   error wins (exit 2), then `--help`, `--version`,
//!   `--print-default-config`, `--check-config`, the normal start: the less
//!   an action does and depends on, the earlier it comes.
//! - Arguments without a leading `-` are ignored, as before. Every unknown
//!   argument with one is an error (also `-`, `-hV`).
//! - `--config PATH` takes the next argument unless it starts with `-`
//!   (then the value is missing); `--config=PATH` takes anything. The last
//!   `--config` wins.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::terminal;

/// Environment variable naming the configuration file.
pub const CONFIG_ENV: &str = "KIEKIN_CONFIG";

const NAME: &str = env!("CARGO_PKG_NAME");

/// What an option is, independent of its spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opt {
    Help,
    Version,
    Config,
    CheckConfig,
    PrintDefaultConfig,
}

/// One option: its spellings, the name of its value and its help text.
#[derive(Debug)]
pub struct OptSpec {
    pub opt: Opt,
    pub long: &'static str,
    pub short: Option<&'static str>,
    pub value: Option<&'static str>,
    pub help: &'static str,
}

/// All options; parser and help both use this list.
pub const OPTIONS: &[OptSpec] = &[
    OptSpec {
        opt: Opt::Help,
        long: "--help",
        short: Some("-h"),
        value: None,
        help: "Print the help and exit: -h the options only, --help also the \
               configuration file.",
    },
    OptSpec {
        opt: Opt::Version,
        long: "--version",
        short: Some("-V"),
        value: None,
        help: "Print the version and exit.",
    },
    OptSpec {
        opt: Opt::Config,
        long: "--config",
        short: None,
        value: Some("PATH"),
        help: "Read the configuration from PATH (also --config=PATH).",
    },
    OptSpec {
        opt: Opt::CheckConfig,
        long: "--check-config",
        short: None,
        value: None,
        help: "Check the configuration file and exit: 0 without problems, \
               1 with warnings (listed on stderr).",
    },
    OptSpec {
        opt: Opt::PrintDefaultConfig,
        long: "--print-default-config",
        short: None,
        value: None,
        help: "Print the default configuration as TOML and exit. Ignores \
               --config and KIEKIN_CONFIG.",
    },
];

/// Which configuration file to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigChoice {
    /// `--config PATH`.
    Argument(PathBuf),
    /// `KIEKIN_CONFIG` (set and not empty).
    Env(PathBuf),
    /// The default file (`config_io::default_file`).
    Default,
}

/// How much help: `-h` the options, `--help` also the configuration file.
/// Ordered, so the fuller one wins when both are given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HelpLevel {
    Short,
    Full,
}

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help(HelpLevel),
    Version,
    /// The defaults as TOML on stdout, nothing else.
    PrintDefaultConfig,
    CheckConfig(ConfigChoice),
    Run(ConfigChoice),
    /// Invalid arguments; the message names the problem.
    Error(String),
}

/// The options found, before deciding.
#[derive(Debug, Default)]
struct Found {
    help: Option<HelpLevel>,
    version: bool,
    print_default_config: bool,
    check_config: bool,
    config: Option<PathBuf>,
}

/// Decides what `args` (without the program name) ask for; `env` is the
/// value of `KIEKIN_CONFIG`, an empty value counts as not set.
pub fn cli_action(args: impl IntoIterator<Item = OsString>, env: Option<OsString>) -> CliAction {
    match parse(args) {
        Err(message) => CliAction::Error(message),
        Ok(Found {
            help: Some(level), ..
        }) => CliAction::Help(level),
        Ok(found) if found.version => CliAction::Version,
        Ok(found) if found.print_default_config => CliAction::PrintDefaultConfig,
        Ok(found) => {
            let choice = config_choice(found.config, env);
            if found.check_config {
                CliAction::CheckConfig(choice)
            } else {
                CliAction::Run(choice)
            }
        }
    }
}

/// `--config` beats the variable beats the default file.
fn config_choice(argument: Option<PathBuf>, env: Option<OsString>) -> ConfigChoice {
    match (argument, env) {
        (Some(path), _) => ConfigChoice::Argument(path),
        (None, Some(value)) if !value.is_empty() => ConfigChoice::Env(PathBuf::from(value)),
        _ => ConfigChoice::Default,
    }
}

fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Found, String> {
    let mut found = Found::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if !text.starts_with('-') {
            continue;
        }
        // "--name=value" only for long options.
        let (name, inline) = match text.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (text.as_ref(), None),
        };
        let spec = OPTIONS
            .iter()
            .find(|spec| spec.long == name || spec.short == Some(name))
            .ok_or_else(|| format!("unknown option '{text}'"))?;
        let value = match (spec.value, inline) {
            (None, None) => None,
            (None, Some(_)) => return Err(format!("option '{}' takes no value", spec.long)),
            (Some(_), Some(_)) if arg.to_str().is_none() => {
                return Err(format!(
                    "the value of '{}=' is not valid UTF-8; use '{} PATH'",
                    spec.long, spec.long
                ));
            }
            (Some(_), Some("")) => return Err(missing_value(spec)),
            (Some(_), Some(value)) => Some(PathBuf::from(value)),
            (Some(_), None) => match args.next() {
                Some(next) if !next.to_string_lossy().starts_with('-') => Some(PathBuf::from(next)),
                _ => return Err(missing_value(spec)),
            },
        };
        match spec.opt {
            Opt::Help => {
                let level = if name == spec.long {
                    HelpLevel::Full
                } else {
                    HelpLevel::Short
                };
                found.help = found.help.max(Some(level));
            }
            Opt::Version => found.version = true,
            Opt::PrintDefaultConfig => found.print_default_config = true,
            Opt::CheckConfig => found.check_config = true,
            Opt::Config => found.config = value,
        }
    }
    Ok(found)
}

fn missing_value(spec: &OptSpec) -> String {
    format!("option '{}' requires a value", spec.long)
}

/// "kiekin 0.1.0" only; the description is part of the help.
pub fn write_version(out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "{NAME} {}", env!("CARGO_PKG_VERSION"))
}

/// An argument error and where to find help.
pub fn write_error(out: &mut impl Write, message: &str) -> io::Result<()> {
    writeln!(out, "{NAME}: {message}")?;
    writeln!(out, "Try '{NAME} --help' for more information.")
}

/// `path` quoted for a POSIX shell.
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

/// `text` split into lines of at most `width` columns (words never split).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    lines.push(line);
    lines
}

/// The help page. `default_config` is the default configuration file
/// (`config_io::default_file`), `None` if it cannot be determined.
pub fn write_help(out: &mut impl Write, default_config: Option<&Path>) -> io::Result<()> {
    write_usage(out)?;
    write_config_help(out, default_config)
}

/// The short help (`-h`): usage and options, plus where to find more.
pub fn write_short_help(out: &mut impl Write) -> io::Result<()> {
    write_usage(out)?;
    writeln!(out)?;
    writeln!(
        out,
        "Run '{NAME} --help' for the configuration file and how to create one."
    )
}

/// Name, version, description, usage line and the options from `OPTIONS`.
fn write_usage(out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "{NAME} {}", env!("CARGO_PKG_VERSION"))?;
    let description = env!("CARGO_PKG_DESCRIPTION");
    if !description.is_empty() {
        writeln!(out, "{description}")?;
    }
    writeln!(out)?;
    writeln!(out, "Usage: {NAME} [OPTIONS]")?;
    writeln!(out)?;
    writeln!(out, "Options:")?;
    let labels: Vec<String> = OPTIONS
        .iter()
        .map(|spec| {
            let short = spec.short.map_or("    ".to_string(), |s| format!("{s}, "));
            let value = spec.value.map_or(String::new(), |v| format!(" <{v}>"));
            format!("  {short}{}{value}", spec.long)
        })
        .collect();
    let column = labels.iter().map(String::len).max().unwrap_or(0) + 2;
    for (label, spec) in labels.iter().zip(OPTIONS) {
        for (i, line) in wrap(spec.help, 80 - column).iter().enumerate() {
            let left = if i == 0 { label.as_str() } else { "" };
            writeln!(out, "{left:column$}{line}")?;
        }
    }
    Ok(())
}

/// The configuration part of the full help: which file is read and how to
/// create one with the defaults.
fn write_config_help(out: &mut impl Write, default_config: Option<&Path>) -> io::Result<()> {
    writeln!(out)?;
    writeln!(out, "Configuration file (first match wins):")?;
    writeln!(out, "  1. --config <PATH>")?;
    writeln!(out, "  2. {CONFIG_ENV}, if set and not empty")?;
    match default_config {
        Some(path) => writeln!(out, "  3. {}", path.display())?,
        None => writeln!(out, "  3. (unknown: no config or home directory)")?,
    }
    for line in wrap(
        "A file given by 1. or 2. that does not exist is reported; a missing \
         default file is not. --print-default-config ignores 1. and 2.",
        78,
    ) {
        writeln!(out, "{line}")?;
    }
    writeln!(out)?;
    for line in wrap(
        &format!(
            "Environment: {} sets the terminal 't' opens (wins over \
             [behavior] terminal), e.g. {}=\"open -a iTerm {{dir}}\".",
            terminal::ENV,
            terminal::ENV
        ),
        78,
    ) {
        writeln!(out, "{line}")?;
    }
    writeln!(out)?;
    match default_config {
        Some(path) => {
            writeln!(out, "Create a configuration file with the defaults:")?;
            if let Some(dir) = path.parent() {
                writeln!(out, "  mkdir -p {}", shell_quote(dir))?;
            }
            writeln!(
                out,
                "  {NAME} --print-default-config > {}",
                shell_quote(path)
            )?;
        }
        None => {
            writeln!(
                out,
                "Without a default location, create the file anywhere and pass it:"
            )?;
            writeln!(out, "  {NAME} --print-default-config > config.toml")?;
            writeln!(out, "  {NAME} --config config.toml")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(args: &[&str]) -> CliAction {
        cli_action(args.iter().map(OsString::from), None)
    }

    fn action_env(args: &[&str], env: &str) -> CliAction {
        cli_action(args.iter().map(OsString::from), Some(OsString::from(env)))
    }

    fn run(choice: ConfigChoice) -> CliAction {
        CliAction::Run(choice)
    }

    fn arg(path: &str) -> ConfigChoice {
        ConfigChoice::Argument(PathBuf::from(path))
    }

    fn help_text(default: Option<&Path>) -> String {
        let mut out = Vec::new();
        write_help(&mut out, default).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn error_of(args: &[&str]) -> String {
        match action(args) {
            CliAction::Error(message) => message,
            other => panic!("no error for {args:?}: {other:?}"),
        }
    }

    #[test]
    fn every_option_in_long_and_short_form() {
        assert_eq!(action(&["--help"]), CliAction::Help(HelpLevel::Full));
        assert_eq!(action(&["-h"]), CliAction::Help(HelpLevel::Short));
        assert_eq!(action(&["--version"]), CliAction::Version);
        assert_eq!(action(&["-V"]), CliAction::Version);
        assert_eq!(
            action(&["--print-default-config"]),
            CliAction::PrintDefaultConfig
        );
        assert_eq!(
            action(&["--check-config"]),
            CliAction::CheckConfig(ConfigChoice::Default)
        );
        assert_eq!(action(&["--config", "a.toml"]), run(arg("a.toml")));
        assert_eq!(action(&["--config=a.toml"]), run(arg("a.toml")));
        assert_eq!(action(&[]), run(ConfigChoice::Default));
    }

    #[test]
    fn config_values() {
        assert_eq!(action(&["--config=-x"]), run(arg("-x")));
        assert_eq!(action(&["--config=a=b"]), run(arg("a=b")));
        assert_eq!(
            action(&["--config", "a", "--config=b"]),
            run(arg("b")),
            "the last one wins"
        );
        for args in [
            &["--config"][..],
            &["--config="],
            &["--config", "--help"],
            &["--config", "-"],
        ] {
            assert_eq!(
                error_of(args),
                "option '--config' requires a value",
                "{args:?}"
            );
        }
    }

    #[test]
    fn unknown_options_are_errors_and_plain_words_are_ignored() {
        for bad in ["--hepl", "-x", "-", "-hV", "--", "--Help"] {
            assert_eq!(error_of(&[bad]), format!("unknown option '{bad}'"));
        }
        assert_eq!(error_of(&["--help=x"]), "option '--help' takes no value");
        assert_eq!(action(&["foo", "bar"]), run(ConfigChoice::Default));
        assert_eq!(
            action(&["foo", "--print-default-config"]),
            CliAction::PrintDefaultConfig
        );
    }

    #[test]
    fn argument_errors_come_first_then_help_version_print_check() {
        assert_eq!(error_of(&["--help", "--hepl"]), "unknown option '--hepl'");
        assert_eq!(
            error_of(&["--version", "--config"]),
            "option '--config' requires a value"
        );
        assert_eq!(
            action(&["--version", "--help"]),
            CliAction::Help(HelpLevel::Full)
        );
        assert_eq!(action(&["-V", "-h"]), CliAction::Help(HelpLevel::Short));
        // Both help forms: the full one wins, in any order.
        for args in [["-h", "--help"], ["--help", "-h"]] {
            assert_eq!(action(&args), CliAction::Help(HelpLevel::Full));
        }
        assert_eq!(
            action(&["--print-default-config", "-V"]),
            CliAction::Version
        );
        assert_eq!(
            action(&["--check-config", "--print-default-config"]),
            CliAction::PrintDefaultConfig
        );
        assert_eq!(
            action(&["--config", "a", "--check-config"]),
            CliAction::CheckConfig(arg("a"))
        );
    }

    #[test]
    fn config_argument_beats_variable_beats_default() {
        assert_eq!(action_env(&["--config", "a"], "b"), run(arg("a")));
        assert_eq!(
            action_env(&[], "b"),
            run(ConfigChoice::Env(PathBuf::from("b")))
        );
        assert_eq!(action_env(&[], ""), run(ConfigChoice::Default));
        assert_eq!(action(&[]), run(ConfigChoice::Default));
        assert_eq!(
            action_env(&["--check-config"], "b"),
            CliAction::CheckConfig(ConfigChoice::Env(PathBuf::from("b")))
        );
        // Printing the defaults reads no file, whatever is configured.
        assert_eq!(
            action_env(&["--print-default-config", "--config", "a"], "b"),
            CliAction::PrintDefaultConfig
        );
    }

    #[test]
    fn every_option_is_parsed_and_in_the_help() {
        let help = help_text(Some(Path::new("/cfg/kiekin/config.toml")));
        for spec in OPTIONS {
            let mut spellings = vec![spec.long];
            spellings.extend(spec.short);
            for spelling in spellings {
                assert!(help.contains(spelling), "{spelling} missing in help");
                let mut args = vec![spelling];
                if spec.value.is_some() {
                    args.push("x");
                }
                assert!(
                    !matches!(action(&args), CliAction::Error(_)),
                    "{args:?} not parsed"
                );
            }
        }
    }

    #[test]
    fn help_shows_the_config_order_and_the_default_path() {
        let path = Path::new("/home/u/Library/Application Support/kiekin/config.toml");
        let help = help_text(Some(path));
        assert!(help.contains("1. --config <PATH>"), "{help}");
        assert!(help.contains("2. KIEKIN_CONFIG"), "{help}");
        assert!(help.contains(&format!("3. {}", path.display())), "{help}");
        assert!(
            help.contains(
                "kiekin --print-default-config > \
                 '/home/u/Library/Application Support/kiekin/config.toml'"
            ),
            "{help}"
        );
        assert!(help.contains("ignores 1. and 2."), "{help}");
        assert!(help.contains("KIEKIN_TERMINAL sets the terminal"), "{help}");
        // Only the lines with the (user-dependent) path may be longer, so
        // the command stays one line to copy.
        let dir = path.parent().unwrap().to_str().unwrap();
        assert!(
            help.lines()
                .filter(|l| !l.contains(dir))
                .all(|l| l.chars().count() <= 80),
            "{help}"
        );

        let help = help_text(None);
        assert!(help.contains("3. (unknown: no config or home directory)"));
        assert!(help.lines().all(|l| l.chars().count() <= 80), "{help}");
    }

    #[test]
    fn paths_are_quoted_for_the_shell() {
        assert_eq!(shell_quote(Path::new("/a b/c")), "'/a b/c'");
        assert_eq!(shell_quote(Path::new("/it's")), r"'/it'\''s'");
    }

    fn short_help_text() -> String {
        let mut out = Vec::new();
        write_short_help(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn short_help_has_usage_and_options_but_no_config_part() {
        let short = short_help_text();
        let full = help_text(Some(Path::new("/cfg/kiekin/config.toml")));
        assert!(short.contains("Usage: kiekin [OPTIONS]"), "{short}");
        for spec in OPTIONS {
            assert!(
                short.contains(spec.long),
                "{} missing in:\n{short}",
                spec.long
            );
        }
        assert!(!short.contains("Configuration file (first match wins)"));
        assert!(!short.contains("Create a configuration file"));
        assert!(!short.contains("/cfg/"), "no path in the short help");
        assert!(short.contains("Run 'kiekin --help' for the configuration file"));
        assert!(short.lines().all(|l| l.chars().count() <= 80), "{short}");

        // The full help starts with the same usage and options.
        let usage = short
            .split("\nRun 'kiekin --help'")
            .next()
            .unwrap()
            .trim_end();
        assert!(full.starts_with(usage), "{full}");
        assert!(full.contains("Configuration file (first match wins)"));
    }

    #[test]
    fn version_is_one_line_with_name_and_version() {
        let mut out = Vec::new();
        write_version(&mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("kiekin {}\n", env!("CARGO_PKG_VERSION"))
        );
        // The description stays in the help.
        assert!(help_text(None).contains(env!("CARGO_PKG_DESCRIPTION")));
    }

    #[test]
    fn errors_point_to_the_help() {
        let mut out = Vec::new();
        write_error(&mut out, "unknown option '--hepl'").unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "kiekin: unknown option '--hepl'\n\
             Try 'kiekin --help' for more information.\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_work_as_a_separate_argument() {
        use std::os::unix::ffi::OsStringExt;
        let path = OsString::from_vec(b"/tmp/\xff.toml".to_vec());
        let action = cli_action([OsString::from("--config"), path.clone()], None);
        assert_eq!(action, run(ConfigChoice::Argument(PathBuf::from(path))));
        let mut inline = b"--config=".to_vec();
        inline.extend_from_slice(b"/tmp/\xff");
        let action = cli_action([OsString::from_vec(inline)], None);
        assert!(matches!(action, CliAction::Error(_)), "{action:?}");
    }
}
