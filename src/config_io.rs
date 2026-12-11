//! Reading the configuration file. Read once at startup, never written. The
//! file is a parameter, so tests use a temporary directory and never the
//! real configuration.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::cli::ConfigChoice;
use crate::config::{self, Config, Warning};
use crate::{paths, theme};

/// File name of the configuration inside the tool's configuration directory.
const FILE_NAME: &str = "config.toml";

/// The configuration file of the user: `<config dir>/kiekin/config.toml`
/// (see `paths::config_file`).
pub fn default_file() -> Option<PathBuf> {
    paths::config_file(FILE_NAME)
}

/// Reads the configuration from `file`. Never fails: a missing file gives
/// the defaults without a warning; a file that cannot be read gives the
/// defaults and a warning; otherwise `config::parse` decides. The program
/// uses `load_choice`.
#[cfg(test)]
pub fn load(file: &Path) -> (Config, Vec<Warning>) {
    let loaded = read(file, false);
    (loaded.config, loaded.warnings)
}

/// The outcome of `load_choice`.
#[derive(Debug)]
pub struct Loaded {
    /// The file chosen; `None` without a default location.
    pub file: Option<PathBuf>,
    /// The file exists (it was read, possibly with warnings).
    pub found: bool,
    pub config: Config,
    pub warnings: Vec<Warning>,
}

/// Reads the configuration chosen on the command line (`cli::ConfigChoice`);
/// `default` is the default file (`default_file`). A file named explicitly
/// (argument or variable) that does not exist is a warning, a missing
/// default file is not.
pub fn load_choice(choice: &ConfigChoice, default: Option<PathBuf>) -> Loaded {
    match choice {
        ConfigChoice::Argument(file) | ConfigChoice::Env(file) => read(file, true),
        ConfigChoice::Default => match default {
            Some(file) => read(&file, false),
            None => Loaded {
                file: None,
                found: false,
                config: Config::default(),
                warnings: Vec::new(),
            },
        },
    }
}

fn read(file: &Path, explicit: bool) -> Loaded {
    let loaded = |found, (config, warnings)| Loaded {
        file: Some(file.to_path_buf()),
        found,
        config,
        warnings,
    };
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let warnings = if explicit {
                vec![Warning::new(
                    "config file not found",
                    file.display().to_string(),
                )]
            } else {
                Vec::new()
            };
            return loaded(false, (Config::default(), warnings));
        }
        Err(err) => {
            return loaded(
                true,
                (Config::default(), vec![unreadable(file, &err.to_string())]),
            );
        }
    };
    match String::from_utf8(bytes) {
        Ok(text) => loaded(true, config::parse(&text, &theme::field_rules())),
        Err(_) => loaded(
            true,
            (Config::default(), vec![unreadable(file, "not valid UTF-8")]),
        ),
    }
}

fn unreadable(file: &Path, reason: &str) -> Warning {
    Warning::new(
        file.display().to_string(),
        format!("cannot read ({reason}), using the defaults"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_gives_the_defaults_silently() {
        let dir = tempfile::tempdir().unwrap();
        let (config, warnings) = load(&dir.path().join("nope/config.toml"));
        assert_eq!(config, Config::default());
        assert_eq!(warnings, []);
    }

    #[test]
    fn unreadable_file_gives_the_defaults_and_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::create_dir(&file).unwrap();
        let (config, warnings) = load(&file);
        assert_eq!(config, Config::default());
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].location, file.display().to_string());
        assert!(
            warnings[0].reason.starts_with("cannot read ("),
            "{warnings:?}"
        );
    }

    #[test]
    fn invalid_utf8_gives_the_defaults_and_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, b"[behavior]\nshow_hidden = true # \xff\n").unwrap();
        let (config, warnings) = load(&file);
        assert_eq!(config, Config::default());
        assert_eq!(
            warnings[0].reason,
            "cannot read (not valid UTF-8), using the defaults"
        );
    }

    #[test]
    fn valid_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(
            &file,
            "[behavior]\ntab_width = 8\n[theme]\ndir_entry = { fg = \"red\" }\n",
        )
        .unwrap();
        let (config, warnings) = load(&file);
        assert_eq!(warnings, []);
        assert_eq!(config.behavior.tab_width, 8);
        assert!(config.theme.contains_key("dir_entry"));
    }

    #[test]
    fn default_file_is_called_config_toml() {
        if let Some(file) = default_file() {
            assert!(file.ends_with("kiekin/config.toml"), "{file:?}");
        }
    }

    #[test]
    fn explicitly_named_missing_file_is_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.toml");
        for choice in [
            ConfigChoice::Argument(missing.clone()),
            ConfigChoice::Env(missing.clone()),
        ] {
            let loaded = load_choice(&choice, None);
            assert_eq!(loaded.file.as_deref(), Some(missing.as_path()));
            assert!(!loaded.found);
            assert_eq!(loaded.config, Config::default());
            assert_eq!(
                loaded
                    .warnings
                    .iter()
                    .map(Warning::to_string)
                    .collect::<Vec<_>>(),
                [format!("config file not found: {}", missing.display())]
            );
        }
    }

    #[test]
    fn missing_default_file_is_no_warning() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("config.toml");
        let loaded = load_choice(&ConfigChoice::Default, Some(missing.clone()));
        assert_eq!(loaded.file, Some(missing));
        assert!(!loaded.found);
        assert_eq!(loaded.warnings, []);

        let loaded = load_choice(&ConfigChoice::Default, None);
        assert_eq!(loaded.file, None);
        assert_eq!(loaded.warnings, []);
    }

    #[test]
    fn explicitly_named_file_is_read_instead_of_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine.toml");
        fs::write(&mine, "[behavior]\nhistory_size = 9\n").unwrap();
        let default = dir.path().join("default.toml");
        fs::write(&default, "[behavior]\nhistory_size = 3\n").unwrap();

        let loaded = load_choice(&ConfigChoice::Argument(mine.clone()), Some(default.clone()));
        assert!(loaded.found);
        assert_eq!(loaded.warnings, []);
        assert_eq!(loaded.config.behavior.history_size, 9);

        let loaded = load_choice(&ConfigChoice::Default, Some(default));
        assert_eq!(loaded.config.behavior.history_size, 3);
    }
}
