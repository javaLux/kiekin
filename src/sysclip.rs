//! Text copied or cut in the editor (^C/^X) also goes to the system
//! clipboard, so it can be pasted in other programs.
//!
//! Which command runs is decided here without side effects
//! ([`candidates`]), so every platform is tested on any host; only
//! [`copy_with`] starts processes.
//!
//! Decisions:
//! - No library: a clipboard program (`pbcopy`, `wl-copy`, `xclip`, `xsel`)
//!   gets the text on stdin, never as an argument (arguments are visible in
//!   `ps`), and no shell runs. Without one, or over SSH (the program would
//!   fill the remote machine's clipboard), the text goes to the terminal as
//!   an OSC 52 sequence, which the terminal puts into the clipboard of the
//!   machine in front of the user. Windows always uses OSC 52: `clip.exe`
//!   mangles UTF-8, Windows Terminal understands OSC 52.
//! - A command set by the user (`clipboard_command`) comes first; if it is
//!   missing that is an error, not a silent fallback.
//! - Nothing blocks: a thread writes the text and waits for the program (no
//!   zombies). A failure within [`EARLY_EXIT`] is shown; whether a terminal
//!   took an OSC 52 sequence cannot be known.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crate::fileops;
use crate::terminal::Platform;

/// Name of the setting with the user's command, in messages.
const COMMAND_KEY: &str = "config 'clipboard_command'";

/// What is suggested when a default fails.
const HINT: &str = "set config 'clipboard_command' or 'clipboard'";

/// A clipboard program that fails within this time counts as failed; one
/// still running after it is taken as done (`xclip` stays to serve the
/// selection).
pub const EARLY_EXIT: Duration = Duration::from_secs(2);

/// Largest text sent as OSC 52, in bytes. Terminals cut or drop longer
/// sequences, so a larger text is refused with a message instead.
pub const OSC52_LIMIT: usize = 1024 * 1024;

/// `[behavior] clipboard`: how copied text reaches the system clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A clipboard program, else OSC 52.
    Auto,
    /// Only OSC 52 (the terminal sets the clipboard).
    Osc52,
    /// Copied text stays in kiekin.
    Off,
}

/// Names of [`Mode`] in the configuration.
pub const MODES: [(Mode, &str); 3] = [
    (Mode::Auto, "auto"),
    (Mode::Osc52, "osc52"),
    (Mode::Off, "off"),
];

/// Clipboard programs on Linux under Wayland.
const WAYLAND: &[&[&str]] = &[&["wl-copy"]];

/// Clipboard programs on Linux under X11, in order.
const X11: &[&[&str]] = &[
    &["xclip", "-selection", "clipboard"],
    &["xsel", "--clipboard", "--input"],
];

/// The clipboard programs to try, in order: the user's command alone, else
/// the defaults of `platform`. Over SSH there are no defaults. `env` reads
/// environment variables (set and not empty counts).
pub fn candidates(
    platform: Platform,
    custom: Option<&[String]>,
    env: impl Fn(&str) -> Option<OsString>,
) -> Vec<Vec<String>> {
    if let Some(words) = custom {
        return vec![words.to_vec()];
    }
    let set = |name: &str| env(name).is_some_and(|value| !value.is_empty());
    if set("SSH_CONNECTION") || set("SSH_TTY") {
        return Vec::new();
    }
    let owned = |lists: &[&[&str]]| -> Vec<Vec<String>> {
        lists
            .iter()
            .map(|words| words.iter().map(|w| w.to_string()).collect())
            .collect()
    };
    match platform {
        Platform::MacOs => owned(&[&["pbcopy"]]),
        Platform::Windows => Vec::new(),
        Platform::Linux => {
            let mut lists = Vec::new();
            if set("WAYLAND_DISPLAY") {
                lists.extend(owned(WAYLAND));
            }
            if set("DISPLAY") {
                lists.extend(owned(X11));
            }
            lists
        }
    }
}

/// Standard base64 (RFC 4648) with padding.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 0x3f) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The OSC 52 sequence that puts `text` into the clipboard; `None` above
/// [`OSC52_LIMIT`].
pub fn osc52(text: &str) -> Option<String> {
    (text.len() <= OSC52_LIMIT).then(|| format!("\x1b]52;c;{}\x07", base64(text.as_bytes())))
}

/// How copied text is on its way to the clipboard.
#[derive(Debug)]
pub enum Delivery {
    /// Nothing to do (`clipboard = "off"`).
    Nothing,
    /// A clipboard program runs; watch it with [`Pending::poll`].
    Command(Pending),
    /// This sequence has to be written to the terminal.
    Terminal(String),
}

/// Sends `text` to the system clipboard the way `mode` says, with the
/// candidates of the running system.
pub fn copy(mode: Mode, custom: Option<&[String]>, text: &str) -> Result<Delivery, String> {
    let candidates = candidates(Platform::current(), custom, |name| std::env::var_os(name));
    copy_with(mode, &candidates, custom.is_some(), text)
}

/// [`copy`] with the given `candidates`; `custom` says they are the user's
/// command (a missing one is then an error). Returns the message for the
/// status bar on failure.
pub fn copy_with(
    mode: Mode,
    candidates: &[Vec<String>],
    custom: bool,
    text: &str,
) -> Result<Delivery, String> {
    let terminal = || {
        osc52(text)
            .map(Delivery::Terminal)
            .ok_or_else(|| "Clipboard failed: too large for the terminal (OSC 52)".to_string())
    };
    match mode {
        Mode::Off => Ok(Delivery::Nothing),
        Mode::Osc52 => terminal(),
        Mode::Auto => {
            for words in candidates {
                let Some((program, args)) = words.split_first() else {
                    continue;
                };
                match start(program, args) {
                    Ok(child) => {
                        return Ok(Delivery::Command(Pending::feed(
                            child,
                            program.clone(),
                            text.as_bytes().to_vec(),
                            custom,
                        )));
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound && !custom => {}
                    Err(err) => return Err(describe(&Error::Spawn(program.clone(), err), custom)),
                }
            }
            terminal()
        }
    }
}

/// Starts `program` with a pipe as stdin and no other stdio.
fn start(program: &str, args: &[String]) -> io::Result<Child> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Why the clipboard program failed.
#[derive(Debug)]
enum Error {
    /// It could not be started.
    Spawn(String, io::Error),
    /// It did not take the text.
    Write(String, io::Error),
    /// It failed right after the start.
    Exited(String, ExitStatus),
}

/// The status bar message for `err`, with what the user can do about it.
fn describe(err: &Error, custom: bool) -> String {
    let hint = if custom {
        format!("check {COMMAND_KEY}")
    } else {
        HINT.to_string()
    };
    let reason = match err {
        Error::Spawn(program, err) => match err.kind() {
            ErrorKind::NotFound => format!("'{program}' not found"),
            _ => format!("'{program}' {}", fileops::describe(err)),
        },
        Error::Write(program, err) => format!("'{program}' {}", fileops::describe(err)),
        Error::Exited(program, status) => match status.code() {
            Some(code) => format!("'{program}' exited with code {code}"),
            None => format!("'{program}' was stopped"),
        },
    };
    format!("Clipboard failed: {reason} – {hint}")
}

/// A started clipboard program, watched for an early failure.
#[derive(Debug)]
pub struct Pending {
    /// What the thread found and when.
    done: Receiver<(Option<Error>, Instant)>,
    until: Instant,
    custom: bool,
}

/// What [`Pending::poll`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    /// Still within [`EARLY_EXIT`] and running.
    Waiting,
    /// Took the text (or still runs after [`EARLY_EXIT`]).
    Done,
    /// Failed: the message for the status bar.
    Failed(String),
}

impl Pending {
    /// Writes `text` to the stdin of `child` in a thread and waits for it.
    fn feed(mut child: Child, program: String, text: Vec<u8>, custom: bool) -> Self {
        let (tx, done) = mpsc::channel();
        let until = Instant::now() + EARLY_EXIT;
        thread::spawn(move || {
            // Dropping stdin after writing closes it, so the program sees
            // the end of the text.
            let written = child
                .stdin
                .take()
                .map_or(Ok(()), |mut stdin| stdin.write_all(&text));
            let error = match (written, child.wait()) {
                (_, Ok(status)) if !status.success() => Some(Error::Exited(program, status)),
                (Err(err), _) => Some(Error::Write(program, err)),
                (Ok(()), Err(err)) => Some(Error::Write(program, err)),
                (Ok(()), Ok(_)) => None,
            };
            // The receiver may be gone by then.
            let _ = tx.send((error, Instant::now()));
        });
        Self {
            done,
            until,
            custom,
        }
    }

    /// Whether the program failed, as of `now`.
    pub fn poll(&self, now: Instant) -> Poll {
        match self.done.try_recv() {
            Ok((Some(err), at)) if at <= self.until => Poll::Failed(describe(&err, self.custom)),
            Ok(_) | Err(TryRecvError::Disconnected) => Poll::Done,
            Err(TryRecvError::Empty) if now >= self.until => Poll::Done,
            Err(TryRecvError::Empty) => Poll::Waiting,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn programs(lists: &[Vec<String>]) -> Vec<&str> {
        lists.iter().map(|words| words[0].as_str()).collect()
    }

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected, "{input:?}");
        }
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
        assert_eq!(base64("ä€".as_bytes()), "w6Tigqw=");
    }

    #[test]
    fn osc52_wraps_the_text_and_refuses_too_much() {
        assert_eq!(osc52("hi\n").unwrap(), "\x1b]52;c;aGkK\x07");
        assert!(osc52(&"a".repeat(OSC52_LIMIT)).is_some());
        assert_eq!(osc52(&"a".repeat(OSC52_LIMIT + 1)), None);
    }

    #[test]
    fn macos_uses_pbcopy_and_windows_nothing() {
        assert_eq!(
            programs(&candidates(Platform::MacOs, None, env(&[]))),
            ["pbcopy"]
        );
        assert!(candidates(Platform::Windows, None, env(&[("DISPLAY", ":0")])).is_empty());
    }

    #[test]
    fn linux_depends_on_the_display() {
        let linux = |vars: &[(&str, &str)]| candidates(Platform::Linux, None, env(vars));
        assert!(linux(&[]).is_empty());
        assert!(linux(&[("DISPLAY", "")]).is_empty(), "empty is not set");
        assert_eq!(programs(&linux(&[("DISPLAY", ":0")])), ["xclip", "xsel"]);
        assert_eq!(
            linux(&[("DISPLAY", ":0")])[0],
            ["xclip", "-selection", "clipboard"]
        );
        assert_eq!(programs(&linux(&[("WAYLAND_DISPLAY", "w-0")])), ["wl-copy"]);
        assert_eq!(
            programs(&linux(&[("WAYLAND_DISPLAY", "w-0"), ("DISPLAY", ":0")])),
            ["wl-copy", "xclip", "xsel"]
        );
    }

    #[test]
    fn ssh_skips_the_defaults_but_not_the_users_command() {
        for var in ["SSH_CONNECTION", "SSH_TTY"] {
            let vars = [(var, "x"), ("DISPLAY", ":0")];
            assert!(candidates(Platform::Linux, None, env(&vars)).is_empty());
            assert!(candidates(Platform::MacOs, None, env(&vars)).is_empty());
        }
        let custom = ["my-copy".to_string(), "--in".to_string()];
        assert_eq!(
            candidates(
                Platform::MacOs,
                Some(&custom),
                env(&[("SSH_TTY", "/dev/ttys1")])
            ),
            [custom.to_vec()]
        );
    }

    #[test]
    fn off_and_osc52_start_nothing() {
        let never = [vec!["/nonexistent/kiekin-test".to_string()]];
        assert!(matches!(
            copy_with(Mode::Off, &never, false, "x"),
            Ok(Delivery::Nothing)
        ));
        match copy_with(Mode::Osc52, &never, false, "x") {
            Ok(Delivery::Terminal(seq)) => assert_eq!(seq, "\x1b]52;c;eA==\x07"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            copy_with(Mode::Osc52, &[], false, &"a".repeat(OSC52_LIMIT + 1)).unwrap_err(),
            "Clipboard failed: too large for the terminal (OSC 52)"
        );
    }

    #[test]
    fn missing_defaults_fall_back_to_osc52() {
        let missing = [
            vec!["/nonexistent/kiekin-a".to_string()],
            vec!["/nonexistent/kiekin-b".to_string()],
        ];
        assert!(matches!(
            copy_with(Mode::Auto, &missing, false, "x"),
            Ok(Delivery::Terminal(_))
        ));
        assert!(matches!(
            copy_with(Mode::Auto, &[], false, "x"),
            Ok(Delivery::Terminal(_))
        ));
    }

    #[test]
    fn a_missing_custom_command_is_an_error() {
        let missing = [vec!["/nonexistent/kiekin-copy".to_string()]];
        assert_eq!(
            copy_with(Mode::Auto, &missing, true, "x").unwrap_err(),
            "Clipboard failed: '/nonexistent/kiekin-copy' not found – check config \
             'clipboard_command'"
        );
    }

    /// Polls `pending` until it is no longer waiting.
    #[cfg(unix)]
    fn settle(pending: &Pending) -> Poll {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match pending.poll(Instant::now().min(pending.until - Duration::from_millis(1))) {
                Poll::Waiting if Instant::now() < end => {
                    thread::sleep(Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_command_gets_the_text_on_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let script = format!("cat > '{}'", out.display());
        let command = vec!["sh".to_string(), "-c".to_string(), script];
        let missing = vec!["/nonexistent/kiekin-copy".to_string()];
        let text = "one\ntwo ä\n";
        match copy_with(Mode::Auto, &[missing, command], false, text) {
            Ok(Delivery::Command(pending)) => assert_eq!(settle(&pending), Poll::Done),
            other => panic!("{other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&out).unwrap(), text);
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_command_is_reported() {
        let failing = [vec!["false".to_string()]];
        match copy_with(Mode::Auto, &failing, false, "x") {
            Ok(Delivery::Command(pending)) => assert_eq!(
                settle(&pending),
                Poll::Failed(format!(
                    "Clipboard failed: 'false' exited with code 1 – {HINT}"
                ))
            ),
            other => panic!("{other:?}"),
        }
        match copy_with(Mode::Auto, &failing, true, "x") {
            Ok(Delivery::Command(pending)) => match settle(&pending) {
                Poll::Failed(message) => {
                    assert!(message.ends_with("check config 'clipboard_command'"))
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_still_running_after_the_early_exit_counts_as_done() {
        // Does not read stdin and keeps running; only the time decides.
        let slow = [vec!["sleep".to_string(), "5".to_string()]];
        match copy_with(Mode::Auto, &slow, false, "x") {
            Ok(Delivery::Command(pending)) => {
                assert_eq!(pending.poll(Instant::now()), Poll::Waiting);
                assert_eq!(pending.poll(pending.until), Poll::Done);
            }
            other => panic!("{other:?}"),
        }
    }
}
