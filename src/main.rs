mod app;
mod bookmarks;
mod cli;
mod clipboard;
mod config;
mod config_io;
mod content;
mod editor;
mod editor_io;
mod fileinfo;
mod filename;
mod fileops;
mod filter;
mod gitstatus;
mod gitstatus_io;
mod help;
mod hexdump;
mod history;
mod keymap;
mod loader;
mod paths;
mod prompt;
mod search;
mod statusbar;
mod sysclip;
mod terminal;
mod theme;
mod transfer;
mod ui;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Result;
use crossterm::event::{self, Event, KeyEventKind};
use ratatui::DefaultTerminal;

use crate::app::App;
use crate::cli::{CliAction, ConfigChoice, HelpLevel};
use crate::config::{Behavior, Warning};
use crate::terminal::Custom;
use crate::ui::ListStates;

/// Exit code of `--check-config` when the configuration has warnings.
const CHECK_FAILED: u8 = 1;
/// Exit code for invalid arguments.
const USAGE_ERROR: u8 = 2;

/// Writes the default configuration and nothing else, built from the same
/// defaults the program uses.
fn write_default_config(out: &mut impl Write) -> io::Result<()> {
    out.write_all(config::default_toml(&Behavior::default(), &theme::default_specs()).as_bytes())?;
    out.flush()
}

/// Configuration warnings (and a startup message they displaced from the
/// status bar), written to `out` when dropped: after a normal end, after an
/// error (dropped before the error is printed) and while unwinding from a
/// panic (after ratatui's panic hook restored the terminal). Relies on the
/// default `panic = "unwind"`; do not set `panic = "abort"`.
struct WarningReport<W: Write> {
    lines: Vec<String>,
    out: W,
}

impl<W: Write> WarningReport<W> {
    fn new(warnings: &[Warning], out: W) -> Self {
        Self {
            lines: warnings.iter().map(Warning::to_string).collect(),
            out,
        }
    }

    /// Adds a note that is not a warning (a displaced startup message).
    fn push_note(&mut self, note: Option<String>) {
        self.lines.extend(note);
    }
}

impl<W: Write> Drop for WarningReport<W> {
    fn drop(&mut self) {
        // Nothing sensible to do if stderr is gone.
        let _ = write_report(&mut self.out, &self.lines);
    }
}

/// Configuration problems, one per line, in the same form for the TUI's
/// report and `--check-config`: "kiekin: config: <line>".
fn write_report(out: &mut impl Write, lines: &[String]) -> io::Result<()> {
    for line in lines {
        writeln!(out, "{}: config: {line}", env!("CARGO_PKG_NAME"))?;
    }
    out.flush()
}

/// `--check-config`: reads the chosen file like a start would. Without
/// problems a confirmation goes to `out` (exit 0), otherwise every warning
/// goes to `err` (exit 1).
fn check_config(
    choice: &ConfigChoice,
    default: Option<PathBuf>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    let loaded = config_io::load_choice(choice, default);
    if !loaded.warnings.is_empty() {
        let lines: Vec<String> = loaded.warnings.iter().map(Warning::to_string).collect();
        write_report(err, &lines)?;
        return Ok(CHECK_FAILED);
    }
    match (&loaded.file, loaded.found) {
        (Some(file), true) => writeln!(out, "{}: OK", file.display())?,
        (Some(file), false) => writeln!(
            out,
            "no config file at {}, the defaults apply",
            file.display()
        )?,
        (None, _) => writeln!(out, "no config directory, the defaults apply")?,
    }
    Ok(0)
}

fn main() -> Result<ExitCode> {
    // Everything but the normal start ends here, before any terminal setup.
    let choice = match cli::cli_action(
        std::env::args_os().skip(1),
        std::env::var_os(cli::CONFIG_ENV),
    ) {
        CliAction::Error(message) => {
            cli::write_error(&mut io::stderr().lock(), &message)?;
            return Ok(ExitCode::from(USAGE_ERROR));
        }
        CliAction::Help(HelpLevel::Short) => {
            cli::write_short_help(&mut io::stdout().lock())?;
            return Ok(ExitCode::SUCCESS);
        }
        CliAction::Help(HelpLevel::Full) => {
            // Computing the path reads environment variables, no file.
            let default = config_io::default_file();
            cli::write_help(&mut io::stdout().lock(), default.as_deref())?;
            return Ok(ExitCode::SUCCESS);
        }
        CliAction::Version => {
            cli::write_version(&mut io::stdout().lock())?;
            return Ok(ExitCode::SUCCESS);
        }
        CliAction::PrintDefaultConfig => {
            // Before reading any file: only the TOML goes to stdout.
            write_default_config(&mut io::stdout().lock())?;
            return Ok(ExitCode::SUCCESS);
        }
        CliAction::CheckConfig(choice) => {
            let code = check_config(
                &choice,
                config_io::default_file(),
                &mut io::stdout().lock(),
                &mut io::stderr().lock(),
            )?;
            return Ok(ExitCode::from(code));
        }
        CliAction::Run(choice) => choice,
    };

    // Read once; a missing or broken file never stops the start.
    let loaded = config_io::load_choice(&choice, config_io::default_file());
    let (config, mut warnings) = (loaded.config, loaded.warnings);
    // `KIEKIN_TERMINAL` beats the file; a broken value is reported like a
    // config problem and the file's setting (or the default) is used.
    let env_terminal = Custom::from_env(std::env::var_os(terminal::ENV)).unwrap_or_else(|why| {
        warnings.push(Warning::new(terminal::ENV, why));
        None
    });
    let terminal = env_terminal.or(config.terminal.clone());
    // Declared before the terminal, so it is dropped (and writes) after the
    // terminal was restored, on every way out of `main`.
    let mut report = WarningReport::new(&warnings, io::stderr());
    theme::init(theme::build(&config.theme));

    // Load state before touching the terminal so startup errors print normally.
    // Starts in the configured `start_dir`, else in the home directory; the
    // home and then the current directory are the fallbacks.
    let home = dirs::home_dir();
    let start = config
        .start_dir
        .as_deref()
        .map(|dir| paths::expand_home(dir, home.as_deref()));
    let mut app = App::at_start(start, home, std::env::current_dir)?
        .with_bookmark_file(bookmarks::default_file())
        .with_behavior(config.behavior)
        .with_terminal(terminal)
        .with_system_clipboard(config.clipboard_command.clone());
    if config.behavior.git_status {
        let settings = gitstatus_io::Settings {
            untracked: config.behavior.git_untracked,
            timeout: gitstatus_io::STATUS_TIMEOUT,
        };
        app = app.with_git(
            gitstatus_io::Watch::with_settings(settings),
            gitstatus_io::LISTING_WAIT,
        );
    }
    let (mut app, displaced) = app.with_config_warnings(&warnings);
    report.push_note(displaced);

    // `init` enables raw mode + alternate screen and installs a panic hook
    // that restores the terminal before the panic message is printed.
    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app);
    ratatui::restore();
    result.map(|()| ExitCode::SUCCESS)
}

fn run(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    // Lives across editor sessions and the place views, so the list scroll
    // positions are kept.
    let mut list_states = ListStates::default();
    while !app.should_quit {
        app.set_viewport_height(terminal.size()?.height);
        // Copied text for the system clipboard (OSC 52): straight to the
        // terminal, between frames, so it never lands inside a drawn line.
        if let Some(sequence) = app.take_terminal_output() {
            let out = terminal.backend_mut();
            out.write_all(sequence.as_bytes())?;
            out.flush()?;
        }
        terminal.draw(|frame| ui::render(frame, app, &mut list_states))?;
        // Block on input unless a message has to disappear at some point.
        let event = match app.deadline() {
            None => Some(event::read()?),
            Some(deadline) => {
                let timeout = deadline.saturating_duration_since(Instant::now());
                if event::poll(timeout)? {
                    Some(event::read()?)
                } else {
                    None
                }
            }
        };
        if let Some(Event::Key(key)) = event
            && key.kind == KeyEventKind::Press
        {
            app.handle_key(key);
        }
        app.tick(Instant::now());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Exit code, stdout and stderr of `check_config`.
    fn check(choice: ConfigChoice, default: Option<PathBuf>) -> (u8, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = check_config(&choice, default, &mut out, &mut err).unwrap();
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn check_config_confirms_a_valid_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mine.toml");
        fs::write(&file, "[behavior]\ntab_width = 2\n").unwrap();
        let (code, out, err) = check(ConfigChoice::Argument(file.clone()), None);
        assert_eq!(code, 0);
        assert_eq!(out, format!("{}: OK\n", file.display()));
        assert_eq!(err, "");
    }

    #[test]
    fn check_config_lists_every_warning_on_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mine.toml");
        fs::write(
            &file,
            "[behavior]\ntab_width = 0\n[theme]\ntxt = { fg = \"red\" }\n",
        )
        .unwrap();
        let (code, out, err) = check(ConfigChoice::Env(file), None);
        assert_eq!(code, 1);
        assert_eq!(out, "");
        assert_eq!(
            err,
            "kiekin: config: [behavior] tab_width: must be between 1 and 16, got 0\n\
             kiekin: config: [theme] txt: unknown key\n"
        );
    }

    #[test]
    fn check_config_with_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.toml");
        let (code, out, err) = check(ConfigChoice::Argument(missing.clone()), None);
        assert_eq!(code, 1);
        assert_eq!(out, "");
        assert_eq!(
            err,
            format!(
                "kiekin: config: config file not found: {}\n",
                missing.display()
            )
        );

        // A missing default file is fine: the defaults apply.
        let (code, out, err) = check(ConfigChoice::Default, Some(missing.clone()));
        assert_eq!(code, 0);
        assert_eq!(
            out,
            format!(
                "no config file at {}, the defaults apply\n",
                missing.display()
            )
        );
        assert_eq!(err, "");
        let (code, out, _) = check(ConfigChoice::Default, None);
        assert_eq!(
            (code, out.as_str()),
            (0, "no config directory, the defaults apply\n")
        );
    }

    #[test]
    fn default_config_output_is_exactly_the_default_toml() {
        let mut out = Vec::new();
        write_default_config(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            config::default_toml(&Behavior::default(), &theme::default_specs())
        );
        text.parse::<toml::Table>().expect("valid TOML");
        let (config, warnings) = config::parse(&text, &theme::field_rules());
        assert_eq!(warnings, []);
        assert_eq!(config.behavior, Behavior::default());
        assert_eq!(theme::build(&config.theme), theme::DEFAULT);
    }

    fn sample() -> Vec<Warning> {
        vec![
            Warning::new("[theme] text.fg", "unknown color \"blu\""),
            Warning::new("line 3, column 1", "invalid TOML: x"),
        ]
    }

    #[test]
    fn report_writes_every_line_when_dropped() {
        let mut out = Vec::new();
        {
            let mut report = WarningReport::new(&sample(), &mut out);
            report.push_note(Some("Home directory unknown, started in /tmp".into()));
            report.push_note(None);
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "kiekin: config: [theme] text.fg: unknown color \"blu\"\n\
             kiekin: config: line 3, column 1: invalid TOML: x\n\
             kiekin: config: Home directory unknown, started in /tmp\n"
        );
    }

    #[test]
    fn report_is_written_on_an_error_and_while_unwinding() {
        fn failing(out: &mut Vec<u8>) -> Result<()> {
            let _report = WarningReport::new(&sample(), out);
            anyhow::bail!("terminal gone")
        }
        let mut out = Vec::new();
        assert!(failing(&mut out).is_err());
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 2);

        let mut out = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _report = WarningReport::new(&sample(), &mut out);
            panic!("boom");
        }));
        assert!(result.is_err());
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 2);
    }

    #[test]
    fn report_without_warnings_writes_nothing() {
        let mut out = Vec::new();
        drop(WarningReport::new(&[], &mut out));
        assert!(out.is_empty());
    }
}
