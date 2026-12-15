//! Opening a terminal window in a directory ('t').
//!
//! Which command runs is decided here without side effects
//! ([`candidates`]), so every platform is tested on any host; only
//! [`spawn`] starts processes.
//!
//! Decisions:
//! - Order: `KIEKIN_TERMINAL` (empty counts as not set) > `[behavior]
//!   terminal` > the platform's default candidates.
//! - A command is one string, split into words without a shell: `"…"` and
//!   `'…'` group words, there are no escapes (so Windows paths work as they
//!   are). `{dir}` is replaced by the directory, also inside a word. The
//!   process always starts in the directory, so `{dir}` is only needed by
//!   launchers like `open -a iTerm {dir}`.
//! - The terminal is detached: no stdio, its own process group (Unix) or a
//!   new console (Windows), so it neither writes into the TUI nor gets its
//!   signals, and it keeps running after kiekin quits.
//! - Nothing blocks: a thread waits for the process (no zombies) and reports
//!   its exit. A failure within [`EARLY_EXIT`] (e.g. `open -a WrongApp`) is
//!   shown, a later exit is the user closing the window.

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crate::fileops;

/// Environment variable with the terminal command; overrides the config.
pub const ENV: &str = "KIEKIN_TERMINAL";

/// Name of the setting in messages.
const CONFIG_KEY: &str = "config 'terminal'";

/// Replaced by the directory in a terminal command.
pub const DIR_PLACEHOLDER: &str = "{dir}";

/// A terminal that fails within this time after the start counts as not
/// started (e.g. `open -a WrongApp` exits at once with an error).
pub const EARLY_EXIT: Duration = Duration::from_secs(2);

/// The operating system, for the default candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Linux and the other Unix systems with X11 or Wayland.
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    /// The platform kiekin runs on.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// Where a user-defined terminal command comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Env,
    Config,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Env => ENV,
            Self::Config => CONFIG_KEY,
        }
    }
}

/// A terminal command set by the user, split into words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Custom {
    pub words: Vec<String>,
    pub source: Source,
}

impl Custom {
    /// The command in `text`; `None` when it is empty (not set).
    pub fn parse(text: &str, source: Source) -> Result<Option<Self>, String> {
        if text.trim().is_empty() {
            return Ok(None);
        }
        let words = split_command(text)?;
        match words.first() {
            Some(program) if !program.is_empty() => Ok(Some(Self { words, source })),
            _ => Err("the program name is empty".to_string()),
        }
    }

    /// The value of `KIEKIN_TERMINAL`; unset and empty mean not set.
    pub fn from_env(value: Option<OsString>) -> Result<Option<Self>, String> {
        let Some(value) = value else {
            return Ok(None);
        };
        let text = value
            .into_string()
            .map_err(|_| "not valid UTF-8".to_string())?;
        Self::parse(&text, Source::Env)
    }
}

/// Splits `text` into words at whitespace; `"…"` and `'…'` keep whitespace
/// (and the other quote) inside a word. No escapes. An unclosed quote is an
/// error.
pub fn split_command(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    // A word was started, even if it is empty so far (`""`).
    let mut in_word = false;
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                in_word = true;
            }
            None if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            None => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if let Some(q) = quote {
        return Err(format!("unclosed quote {q}"));
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// One way to start a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: OsString,
    pub args: Vec<OsString>,
}

impl Launch {
    /// The launch of `words` with `{dir}` replaced by `dir`.
    fn new<S: AsRef<str>>(words: &[S], dir: &Path) -> Option<Self> {
        let (program, args) = words.split_first()?;
        Some(Self {
            program: substitute(program.as_ref(), dir.as_os_str()),
            args: args
                .iter()
                .map(|arg| substitute(arg.as_ref(), dir.as_os_str()))
                .collect(),
        })
    }

    /// The program as shown in messages.
    fn name(&self) -> String {
        self.program.to_string_lossy().into_owned()
    }
}

/// `word` with every `{dir}` replaced by `dir` (which may not be UTF-8).
fn substitute(word: &str, dir: &OsStr) -> OsString {
    let mut out = OsString::new();
    for (i, part) in word.split(DIR_PLACEHOLDER).enumerate() {
        if i > 0 {
            out.push(dir);
        }
        out.push(part);
    }
    out
}

/// Why no terminal was opened.
#[derive(Debug)]
pub enum Error {
    /// Linux without `DISPLAY` and `WAYLAND_DISPLAY` (e.g. over SSH).
    NoDisplay,
    /// The directory is gone.
    NoDirectory,
    /// None of the default candidates is installed.
    NotFound,
    /// The program could not be started.
    Spawn { program: String, err: io::Error },
    /// The program failed right after the start.
    Exited { program: String, status: ExitStatus },
}

/// Default terminals on Linux, in order, after `$TERMINAL`. Each one is
/// told the directory where it has an option for it; the working directory
/// of the process is the directory in any case.
const LINUX_TERMINALS: &[&[&str]] = &[
    &["x-terminal-emulator"],
    &["gnome-terminal", "--working-directory={dir}"],
    &["konsole", "--workdir", "{dir}"],
    &["xfce4-terminal", "--working-directory={dir}"],
    &["kitty", "--directory", "{dir}"],
    &["alacritty", "--working-directory", "{dir}"],
    &["wezterm", "start", "--cwd", "{dir}"],
    &["foot", "--working-directory={dir}"],
    &["xterm"],
];

/// The terminals to try in `dir`, in order: the user's command alone, else
/// the defaults of `platform`. `env` reads environment variables.
pub fn candidates(
    platform: Platform,
    custom: Option<&Custom>,
    env: impl Fn(&str) -> Option<OsString>,
    dir: &Path,
) -> Result<Vec<Launch>, Error> {
    if let Some(custom) = custom {
        return Ok(Launch::new(&custom.words, dir).into_iter().collect());
    }
    let launches = match platform {
        Platform::MacOs => Launch::new(&["open", "-a", "Terminal", "{dir}"], dir)
            .into_iter()
            .collect(),
        Platform::Windows => [&["wt.exe", "-d", "{dir}"][..], &["cmd.exe"]]
            .iter()
            .filter_map(|words| Launch::new(words, dir))
            .collect(),
        Platform::Linux => {
            let set = |name: &str| env(name).is_some_and(|value| !value.is_empty());
            if !set("DISPLAY") && !set("WAYLAND_DISPLAY") {
                return Err(Error::NoDisplay);
            }
            // The common convention of window managers; a value that cannot
            // be split is skipped like a missing program.
            let preferred = env("TERMINAL")
                .and_then(|value| value.into_string().ok())
                .and_then(|text| split_command(&text).ok())
                .and_then(|words| Launch::new(&words, dir));
            preferred
                .into_iter()
                .chain(LINUX_TERMINALS.iter().filter_map(|w| Launch::new(w, dir)))
                .collect()
        }
    };
    Ok(launches)
}

/// Starts the first of `launches` that exists, detached, in `dir`. A missing
/// program moves on to the next one; any other error stops.
pub fn spawn(launches: &[Launch], dir: &Path, source: Option<Source>) -> Result<Pending, Error> {
    if !dir.is_dir() {
        return Err(Error::NoDirectory);
    }
    let mut missing = None;
    for launch in launches {
        match start(launch, dir) {
            Ok(child) => return Ok(Pending::watch(child, launch.name(), source)),
            Err(err) if err.kind() == ErrorKind::NotFound => missing = Some((launch, err)),
            Err(err) => {
                return Err(Error::Spawn {
                    program: launch.name(),
                    err,
                });
            }
        }
    }
    match missing {
        // A single command (the user's) names what is missing.
        Some((launch, err)) if launches.len() == 1 => Err(Error::Spawn {
            program: launch.name(),
            err,
        }),
        _ => Err(Error::NotFound),
    }
}

/// Starts `launch` in `dir` without stdio and detached from kiekin's
/// terminal.
fn start(launch: &Launch, dir: &Path) -> io::Result<Child> {
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: Ctrl+C or a hangup of kiekin's terminal
        // does not reach it.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        // A console program (cmd.exe) gets its own window; GUI programs
        // (wt.exe) ignore the flag.
        command.creation_flags(CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP);
    }
    command.spawn()
}

/// A started terminal, watched for an early failure.
#[derive(Debug)]
pub struct Pending {
    /// Exit status and time, sent by the thread that waits for the process.
    exited: Receiver<(ExitStatus, Instant)>,
    until: Instant,
    program: String,
    source: Option<Source>,
}

/// What [`Pending::poll`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    /// Still within [`EARLY_EXIT`] and running.
    Waiting,
    /// Started fine (or ended well); nothing more to watch.
    Done,
    /// Failed right after the start: the message for the status bar.
    Failed(String),
}

impl Pending {
    fn watch(mut child: Child, program: String, source: Option<Source>) -> Self {
        let (tx, exited) = mpsc::channel();
        let until = Instant::now() + EARLY_EXIT;
        // Waits as long as the terminal runs, so it never stays a zombie;
        // the receiver may be gone by then.
        thread::spawn(move || {
            if let Ok(status) = child.wait() {
                let _ = tx.send((status, Instant::now()));
            }
        });
        Self {
            exited,
            until,
            program,
            source,
        }
    }

    /// Whether the terminal failed at once, as of `now`.
    pub fn poll(&self, now: Instant) -> Poll {
        match self.exited.try_recv() {
            Ok((status, at)) if !status.success() && at <= self.until => {
                let err = Error::Exited {
                    program: self.program.clone(),
                    status,
                };
                Poll::Failed(describe(&err, self.source))
            }
            Ok(_) | Err(TryRecvError::Disconnected) => Poll::Done,
            Err(TryRecvError::Empty) if now >= self.until => Poll::Done,
            Err(TryRecvError::Empty) => Poll::Waiting,
        }
    }
}

/// The status bar message for `err`, with what the user can do about it:
/// set a terminal (defaults) or check the one set (`source`).
pub fn describe(err: &Error, source: Option<Source>) -> String {
    let hint = match source {
        None => format!("set {ENV} or {CONFIG_KEY}"),
        Some(source) => format!("check {}", source.name()),
    };
    let reason = match err {
        Error::NoDisplay => "no display".to_string(),
        Error::NoDirectory => return "Terminal failed: directory no longer exists".to_string(),
        Error::NotFound => return format!("No terminal found – {hint}"),
        Error::Spawn { program, err } => {
            let why = match err.kind() {
                ErrorKind::NotFound => "not found".to_string(),
                _ => fileops::describe(err),
            };
            format!("'{program}' {why}")
        }
        Error::Exited { program, status } => match status.code() {
            Some(code) => format!("'{program}' exited with code {code}"),
            None => format!("'{program}' was stopped"),
        },
    };
    format!("Terminal failed: {reason} – {hint}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn words(text: &str) -> Vec<String> {
        split_command(text).unwrap()
    }

    #[test]
    fn commands_split_at_whitespace_and_keep_quoted_words() {
        assert_eq!(
            words("open -a iTerm {dir}"),
            ["open", "-a", "iTerm", "{dir}"]
        );
        assert_eq!(words("  xterm\t-e   bash "), ["xterm", "-e", "bash"]);
        assert_eq!(
            words(r#""C:\Program Files\Alacritty\alacritty.exe" --working-directory {dir}"#),
            [
                r"C:\Program Files\Alacritty\alacritty.exe",
                "--working-directory",
                "{dir}"
            ]
        );
        assert_eq!(words(r#"a 'it"s' "it's""#), ["a", "it\"s", "it's"]);
        // Quotes inside a word join its parts; an empty pair is a word.
        assert_eq!(words(r#"--title="My Term" x"#), ["--title=My Term", "x"]);
        assert_eq!(words(r#"a "" b"#), ["a", "", "b"]);
        assert!(words("   ").is_empty());
    }

    #[test]
    fn unclosed_quotes_are_errors() {
        assert_eq!(split_command("open \"x").unwrap_err(), "unclosed quote \"");
        assert_eq!(split_command("'x").unwrap_err(), "unclosed quote '");
    }

    #[test]
    fn custom_commands_need_a_program() {
        let parse = |text| Custom::parse(text, Source::Config);
        assert_eq!(parse("").unwrap(), None);
        assert_eq!(parse("  ").unwrap(), None);
        assert_eq!(
            parse("kitty -1").unwrap(),
            Some(Custom {
                words: vec!["kitty".into(), "-1".into()],
                source: Source::Config,
            })
        );
        assert_eq!(parse("\"\" x").unwrap_err(), "the program name is empty");
        assert_eq!(parse("'x").unwrap_err(), "unclosed quote '");
    }

    #[test]
    fn the_env_value_counts_only_when_set_and_not_empty() {
        assert_eq!(Custom::from_env(None).unwrap(), None);
        assert_eq!(Custom::from_env(Some("".into())).unwrap(), None);
        let custom = Custom::from_env(Some("foot".into())).unwrap().unwrap();
        assert_eq!(custom.source, Source::Env);
        assert_eq!(custom.words, ["foot"]);
        assert!(Custom::from_env(Some("'foot".into())).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn env_values_must_be_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let value = OsString::from_vec(vec![b'x', 0xff]);
        assert_eq!(
            Custom::from_env(Some(value)).unwrap_err(),
            "not valid UTF-8"
        );
    }

    fn launch(words: &[&str]) -> Launch {
        Launch {
            program: words[0].into(),
            args: words[1..].iter().map(OsString::from).collect(),
        }
    }

    fn no_env(_: &str) -> Option<OsString> {
        None
    }

    fn x11(name: &str) -> Option<OsString> {
        (name == "DISPLAY").then(|| ":0".into())
    }

    const DIR: &str = "/home/u/my dir";

    #[test]
    fn the_directory_replaces_every_placeholder() {
        let custom = Custom::parse("term --cwd={dir} -T '{dir} – x' {dir}", Source::Env)
            .unwrap()
            .unwrap();
        let found = candidates(Platform::Linux, Some(&custom), no_env, Path::new(DIR)).unwrap();
        assert_eq!(
            found,
            [launch(&[
                "term",
                "--cwd=/home/u/my dir",
                "-T",
                "/home/u/my dir – x",
                "/home/u/my dir"
            ])]
        );
    }

    #[test]
    fn a_custom_command_is_the_only_candidate_on_every_platform() {
        let custom = Custom::parse("my-term", Source::Config).unwrap().unwrap();
        for platform in [Platform::Linux, Platform::MacOs, Platform::Windows] {
            // Also without a display: the user knows their setup.
            let found = candidates(platform, Some(&custom), no_env, Path::new(DIR)).unwrap();
            assert_eq!(found, [launch(&["my-term"])], "{platform:?}");
        }
    }

    #[test]
    fn macos_opens_terminal_app() {
        let found = candidates(Platform::MacOs, None, no_env, Path::new(DIR)).unwrap();
        assert_eq!(found, [launch(&["open", "-a", "Terminal", DIR])]);
    }

    #[test]
    fn windows_tries_windows_terminal_then_cmd() {
        let found = candidates(Platform::Windows, None, no_env, Path::new(DIR)).unwrap();
        assert_eq!(
            found,
            [launch(&["wt.exe", "-d", DIR]), launch(&["cmd.exe"])]
        );
    }

    #[test]
    fn linux_needs_a_graphical_session() {
        let found = candidates(Platform::Linux, None, no_env, Path::new(DIR));
        assert!(matches!(found, Err(Error::NoDisplay)));
        let empty = |name: &str| (name == "DISPLAY").then(OsString::new);
        let found = candidates(Platform::Linux, None, empty, Path::new(DIR));
        assert!(matches!(found, Err(Error::NoDisplay)));
        let wayland = |name: &str| (name == "WAYLAND_DISPLAY").then(|| "wayland-0".into());
        assert!(candidates(Platform::Linux, None, wayland, Path::new(DIR)).is_ok());
    }

    #[test]
    fn linux_tries_the_known_terminals_with_the_directory() {
        let found = candidates(Platform::Linux, None, x11, Path::new(DIR)).unwrap();
        let programs: Vec<_> = found.iter().map(|l| l.program.clone()).collect();
        assert_eq!(programs.first().unwrap(), "x-terminal-emulator");
        assert_eq!(programs.last().unwrap(), "xterm");
        assert_eq!(found.len(), LINUX_TERMINALS.len());
        assert!(found.contains(&launch(&[
            "gnome-terminal",
            "--working-directory=/home/u/my dir"
        ])));
        assert!(found.contains(&launch(&["wezterm", "start", "--cwd", DIR])));
    }

    #[test]
    fn linux_prefers_the_terminal_variable() {
        let env = |name: &str| match name {
            "DISPLAY" => Some(":0".into()),
            "TERMINAL" => Some("kitty -1".into()),
            _ => None,
        };
        let found = candidates(Platform::Linux, None, env, Path::new(DIR)).unwrap();
        assert_eq!(found[0], launch(&["kitty", "-1"]));
        assert_eq!(found.len(), LINUX_TERMINALS.len() + 1);
        // Unusable values are skipped.
        for value in ["", "'kitty"] {
            let env = |name: &str| match name {
                "DISPLAY" => Some(":0".into()),
                "TERMINAL" => Some(value.into()),
                _ => None,
            };
            let found = candidates(Platform::Linux, None, env, Path::new(DIR)).unwrap();
            assert_eq!(found.len(), LINUX_TERMINALS.len(), "{value:?}");
        }
    }

    fn dir() -> PathBuf {
        std::env::temp_dir()
    }

    #[test]
    fn a_missing_directory_starts_nothing() {
        let gone = dir().join("kiekin-terminal-test-no-such-dir");
        let err = spawn(&[launch(&["true"])], &gone, None).unwrap_err();
        assert!(matches!(err, Error::NoDirectory));
    }

    #[test]
    fn a_missing_custom_program_is_named() {
        let launches = [launch(&["kiekin-no-such-terminal"])];
        let err = spawn(&launches, &dir(), Some(Source::Env)).unwrap_err();
        assert_eq!(
            describe(&err, Some(Source::Env)),
            "Terminal failed: 'kiekin-no-such-terminal' not found – check KIEKIN_TERMINAL"
        );
    }

    #[test]
    fn missing_defaults_mean_no_terminal_found() {
        let launches = [launch(&["kiekin-no-such-a"]), launch(&["kiekin-no-such-b"])];
        let err = spawn(&launches, &dir(), None).unwrap_err();
        assert!(matches!(err, Error::NotFound));
        assert_eq!(
            describe(&err, None),
            "No terminal found – set KIEKIN_TERMINAL or config 'terminal'"
        );
    }

    /// Polls `pending` until it is no longer waiting.
    fn settle(pending: &Pending) -> Poll {
        loop {
            match pending.poll(Instant::now()) {
                Poll::Waiting => thread::sleep(Duration::from_millis(5)),
                done => return done,
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_first_existing_candidate_starts() {
        let launches = [launch(&["kiekin-no-such-terminal"]), launch(&["true"])];
        let pending = spawn(&launches, &dir(), None).unwrap();
        assert_eq!(pending.program, "true");
        assert_eq!(settle(&pending), Poll::Done);
    }

    #[cfg(unix)]
    #[test]
    fn an_early_failure_is_reported() {
        let pending = spawn(&[launch(&["false"])], &dir(), Some(Source::Config)).unwrap();
        assert_eq!(
            settle(&pending),
            Poll::Failed(
                "Terminal failed: 'false' exited with code 1 – check config 'terminal'".into()
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_after_the_start_window_is_not_reported() {
        let pending = spawn(&[launch(&["false"])], &dir(), None).unwrap();
        // Wait for the exit, then pretend it happened after the window.
        let (status, _) = pending.exited.recv().unwrap();
        let (tx, exited) = mpsc::channel();
        tx.send((status, pending.until + Duration::from_millis(1)))
            .unwrap();
        let late = Pending { exited, ..pending };
        assert_eq!(late.poll(Instant::now()), Poll::Done);
    }

    #[test]
    fn a_running_terminal_is_done_after_the_start_window() {
        let (_tx, exited) = mpsc::channel();
        let now = Instant::now();
        let pending = Pending {
            exited,
            until: now + EARLY_EXIT,
            program: "term".into(),
            source: None,
        };
        assert_eq!(pending.poll(now), Poll::Waiting);
        assert_eq!(pending.poll(now + EARLY_EXIT), Poll::Done);
    }

    #[test]
    fn messages_say_what_to_set() {
        assert_eq!(
            describe(&Error::NoDisplay, None),
            "Terminal failed: no display – set KIEKIN_TERMINAL or config 'terminal'"
        );
        let denied = Error::Spawn {
            program: "term".into(),
            err: io::Error::from(ErrorKind::PermissionDenied),
        };
        assert_eq!(
            describe(&denied, Some(Source::Config)),
            "Terminal failed: 'term' permission denied – check config 'terminal'"
        );
    }
}
