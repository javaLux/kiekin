//! End-to-end test of `--print-default-config` with the real binary. The TUI
//! path is not started here: without a terminal `ratatui::init` could take
//! over the terminal of the test run.

use std::fs;
use std::process::Command;

#[test]
fn print_default_config_writes_only_toml_and_reads_no_config() {
    let home = tempfile::tempdir().unwrap();
    let xdg = home.path().join("xdg");
    // A broken config at every place the program could look: printing the
    // defaults must not read it (no warning on stderr).
    for dir in [
        home.path().join("Library/Application Support/kiekin"),
        home.path().join(".config/kiekin"),
        xdg.join("kiekin"),
    ] {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), "[behavior\nnot toml").unwrap();
    }

    let output = Command::new(env!("CARGO_BIN_EXE_kiekin"))
        .arg("--print-default-config")
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", &xdg)
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let table: toml::Table = stdout.parse().expect("stdout is valid TOML");
    assert!(table["behavior"].is_table());
    assert!(table["theme"].is_table());
    assert!(stdout.starts_with("# kiekin configuration"), "{stdout}");
}

/// A home directory with a broken `config.toml` at every default location.
struct Env {
    home: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        for dir in [
            "Library/Application Support/kiekin",
            ".config/kiekin",
            "xdg/kiekin",
        ] {
            let dir = home.path().join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("config.toml"), "[behavior\nnot toml").unwrap();
        }
        Self { home }
    }

    /// Runs the binary with `args` and `KIEKIN_CONFIG` set to `config`
    /// (removed for `None`). Returns exit code, stdout and stderr.
    fn run(&self, args: &[&str], config: Option<&str>) -> (i32, String, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kiekin"));
        command
            .args(args)
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join("xdg"))
            .env_remove("KIEKIN_CONFIG");
        if let Some(value) = config {
            command.env("KIEKIN_CONFIG", value);
        }
        let output = command.output().unwrap();
        (
            output.status.code().unwrap(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    /// A config file in the temporary home with `content`.
    fn file(&self, name: &str, content: &str) -> String {
        let path = self.home.path().join(name);
        fs::write(&path, content).unwrap();
        path.to_str().unwrap().to_string()
    }
}

#[test]
fn help_and_version_print_to_stdout_only() {
    let env = Env::new();
    let (code, out, err) = env.run(&["--help"], None);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(out.contains("Usage: kiekin [OPTIONS]"), "{out}");
    assert!(out.contains("--print-default-config >"), "{out}");

    let (code, out, err) = env.run(&["-h"], None);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(out.contains("Usage: kiekin [OPTIONS]"), "{out}");
    assert!(!out.contains("--print-default-config >"), "{out}");
    assert!(out.contains("Run 'kiekin --help'"), "{out}");
    for args in [&["--version"][..], &["-V"]] {
        let (code, out, err) = env.run(args, None);
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}");
        assert!(
            out.starts_with(&format!("kiekin {}\n", env!("CARGO_PKG_VERSION"))),
            "{out}"
        );
    }
}

#[test]
fn argument_errors_exit_with_2_without_starting() {
    let env = Env::new();
    let (code, out, err) = env.run(&["--hepl"], None);
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.contains("unknown option '--hepl'"), "{err}");
    assert!(err.contains("--help"), "{err}");

    let (code, out, err) = env.run(&["--config"], None);
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.contains("option '--config' requires a value"), "{err}");
}

#[test]
fn check_config_reads_the_file_given_by_argument_or_variable() {
    let env = Env::new();
    let valid = env.file("valid.toml", "[behavior]\nshow_hidden = true\n");
    let invalid = env.file("invalid.toml", "[theme]\ndir_entry = { fg = \"blu\" }\n");

    let (code, out, err) = env.run(&["--config", &valid, "--check-config"], None);
    assert_eq!((code, err.as_str()), (0, ""));
    assert_eq!(out, format!("{valid}: OK\n"));

    let config = format!("--config={invalid}");
    let (code, out, err) = env.run(&["--check-config", &config], Some(&valid));
    assert_eq!(
        (code, out.as_str()),
        (1, ""),
        "the argument beats the variable"
    );
    assert!(
        err.contains("[theme] dir_entry.fg: unknown color \"blu\""),
        "{err}"
    );

    let (code, out, _) = env.run(&["--check-config"], Some(&valid));
    assert_eq!((code, out), (0, format!("{valid}: OK\n")));

    // An empty variable counts as not set: the (broken) default file.
    let (code, _, err) = env.run(&["--check-config"], Some(""));
    assert_eq!(code, 1);
    assert!(err.contains("invalid TOML"), "{err}");
    assert!(err.contains("line 1, column"), "{err}");

    let missing = env.home.path().join("missing.toml");
    let missing = missing.to_str().unwrap();
    let (code, _, err) = env.run(&["--check-config", "--config", missing], None);
    assert_eq!(code, 1);
    assert!(
        err.contains(&format!("config file not found: {missing}")),
        "{err}"
    );
}

#[test]
fn print_default_config_ignores_the_config_choice() {
    let env = Env::new();
    let (_, expected, _) = env.run(&["--print-default-config"], None);
    let valid = env.file("valid.toml", "[behavior]\nshow_hidden = true\n");
    let (code, out, err) = env.run(
        &["--config", &valid, "--print-default-config"],
        Some(&valid),
    );
    assert_eq!((code, err.as_str()), (0, ""));
    assert_eq!(out, expected);
}
