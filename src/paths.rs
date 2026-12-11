//! Where the tool keeps its files: one directory below the user's
//! configuration directory, shared by the bookmarks and the config file.

use std::path::{Path, PathBuf};

/// `path` with the leading `from` replaced by `to`, if `path` is `from` or
/// lies below it; `None` otherwise. Compared by components, not as text:
/// "/a/foo" is no prefix of "/a/foobar". Used when a directory is renamed,
/// to move bookmarks and history entries along.
pub fn replace_prefix(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// The file `name` in the tool's directory below the configuration directory
/// `config`, or below `~/.config` if there is none; `None` without either.
pub fn file_in(config: Option<PathBuf>, home: Option<PathBuf>, name: &str) -> Option<PathBuf> {
    config
        .or_else(|| home.map(|home| home.join(".config")))
        .map(|dir| dir.join(env!("CARGO_PKG_NAME")).join(name))
}

/// The file `name` of the user: `<config dir>/kiekin/<name>`
/// (`dirs::config_dir`, e.g. `~/.config` on Linux, `~/Library/Application
/// Support` on macOS), falling back to `~/.config/kiekin/<name>`.
pub fn config_file(name: &str) -> Option<PathBuf> {
    file_in(dirs::config_dir(), dirs::home_dir(), name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_lies_in_the_tool_directory_below_the_config_directory() {
        assert_eq!(
            file_in(Some("/cfg".into()), Some("/home/u".into()), "config.toml"),
            Some(PathBuf::from("/cfg/kiekin/config.toml"))
        );
    }

    #[test]
    fn falls_back_to_dot_config_in_home() {
        assert_eq!(
            file_in(None, Some("/home/u".into()), "config.toml"),
            Some(PathBuf::from("/home/u/.config/kiekin/config.toml"))
        );
        assert_eq!(file_in(None, None, "config.toml"), None);
    }

    #[test]
    fn replace_prefix_works_on_components() {
        let (from, to) = (Path::new("/a/foo"), Path::new("/a/bar"));
        let replace = |p: &str| replace_prefix(Path::new(p), from, to);
        assert_eq!(replace("/a/foo"), Some(PathBuf::from("/a/bar")));
        assert_eq!(replace("/a/foo/"), Some(PathBuf::from("/a/bar")));
        assert_eq!(replace("/a/foo/x/y"), Some(PathBuf::from("/a/bar/x/y")));
        assert_eq!(replace("/a/foobar"), None, "no text prefix");
        assert_eq!(replace("/a"), None);
        assert_eq!(replace("/b/foo"), None);
    }
}
