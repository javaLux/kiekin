//! Metadata of a directory entry for the status line, and its text formatting.
//! Contains no rendering code so it can be tested without a terminal.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    /// A symbolic link and the path it points to.
    Symlink(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// Size of a file in bytes.
    Bytes(u64),
    /// Number of direct entries of a directory.
    Entries(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    pub kind: Kind,
    /// `None` for symlinks.
    pub size: Option<Size>,
    /// `None` if the platform does not provide a modification time.
    pub modified: Option<DateTime<Local>>,
    /// Unix permission bits; `None` on non-unix platforms.
    pub permissions: Option<u32>,
}

/// Info about the currently selected entry, as shown in the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfoState {
    /// Nothing is selected.
    None,
    Available(FileInfo),
    /// Reading the metadata failed (e.g. missing permissions).
    Unavailable,
    /// Being read in the background (`loader.rs`), e.g. on a slow network
    /// share.
    Loading,
}

/// Reads the metadata of `path` without following symlinks.
pub fn read_info(path: &Path) -> Result<FileInfo> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("cannot read metadata of {}", path.display()))?;
    let file_type = meta.file_type();
    let (kind, size) = if file_type.is_symlink() {
        let target =
            fs::read_link(path).with_context(|| format!("cannot read link {}", path.display()))?;
        (Kind::Symlink(target), None)
    } else if file_type.is_dir() {
        let count = fs::read_dir(path)
            .with_context(|| format!("cannot read directory {}", path.display()))?
            .count();
        (Kind::Directory, Some(Size::Entries(count)))
    } else {
        (Kind::File, Some(Size::Bytes(meta.len())))
    };

    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode())
    };
    #[cfg(not(unix))]
    let permissions = None;

    Ok(FileInfo {
        kind,
        size,
        modified: meta.modified().ok().map(DateTime::<Local>::from),
        permissions,
    })
}

/// Text parts of the file info, before layout and styling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoFields {
    /// Entry type label: "File", "Directory" or "Symlink".
    pub kind: &'static str,
    /// Rest of the type field, e.g. " → /target" for symlinks; may be empty.
    pub kind_suffix: String,
    /// Further fields in display order: size, modification time, permissions.
    /// When space is short the status line drops them from the end.
    pub details: Vec<String>,
}

/// Splits `info` into the text fields shown in the status line.
pub fn info_fields(info: &FileInfo) -> InfoFields {
    let (kind, kind_suffix) = match &info.kind {
        Kind::File => ("File", String::new()),
        Kind::Directory => ("Directory", String::new()),
        Kind::Symlink(target) => ("Symlink", format!(" → {}", target.display())),
    };
    let mut details = Vec::new();
    if let Some(size) = info.size {
        details.push(match size {
            Size::Bytes(bytes) => format_size(bytes),
            Size::Entries(1) => "1 entry".to_string(),
            Size::Entries(n) => format!("{n} entries"),
        });
    }
    if let Some(modified) = info.modified {
        details.push(modified.format("%Y-%m-%d %H:%M").to_string());
    }
    if let Some(mode) = info.permissions {
        details.push(format_permissions(mode));
    }
    InfoFields {
        kind,
        kind_suffix,
        details,
    }
}

/// Human-readable size with base 1024 and one decimal, e.g. "2.3 MB".
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // Switch units also when rounding to one decimal would show "1024.0".
    while unit + 1 < UNITS.len() && (value * 10.0).round() / 10.0 >= 1024.0 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Unix-style permission string of the lower nine mode bits, e.g. "rwxr-xr-x".
#[cfg_attr(not(unix), allow(dead_code))]
pub fn format_permissions(mode: u32) -> String {
    const FLAGS: [char; 3] = ['r', 'w', 'x'];
    (0..9)
        .map(|i| {
            if mode & (1 << (8 - i)) != 0 {
                FLAGS[i % 3]
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn file_info() -> FileInfo {
        FileInfo {
            kind: Kind::File,
            size: Some(Size::Bytes(2048)),
            modified: Local.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).single(),
            permissions: Some(0o644),
        }
    }

    #[test]
    fn size_in_bytes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
    }

    #[test]
    fn size_in_larger_units() {
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536 * 1024), "1.5 MB");
        assert_eq!(
            format_size(5 * 1024 * 1024 * 1024 + 512 * 1024 * 1024),
            "5.5 GB"
        );
        assert_eq!(format_size(3 * 1024 * 1024 * 1024 * 1024), "3072.0 GB");
    }

    #[test]
    fn size_rounding_moves_to_next_unit() {
        assert_eq!(format_size(1024 * 1024 - 1), "1.0 MB");
    }

    #[test]
    fn permissions_unix_style() {
        assert_eq!(format_permissions(0o755), "rwxr-xr-x");
        assert_eq!(format_permissions(0o644), "rw-r--r--");
        assert_eq!(format_permissions(0o100600), "rw-------");
        assert_eq!(format_permissions(0), "---------");
    }

    #[test]
    fn info_with_all_fields() {
        assert_eq!(
            info_fields(&file_info()),
            InfoFields {
                kind: "File",
                kind_suffix: String::new(),
                details: vec![
                    "2.0 KB".into(),
                    "2026-03-04 05:06".into(),
                    "rw-r--r--".into()
                ],
            }
        );
    }

    #[test]
    fn directory_and_symlink_labels() {
        let dir = FileInfo {
            kind: Kind::Directory,
            size: Some(Size::Entries(1)),
            modified: None,
            permissions: None,
        };
        let fields = info_fields(&dir);
        assert_eq!(fields.kind, "Directory");
        assert_eq!(fields.details, ["1 entry"]);
        let link = FileInfo {
            kind: Kind::Symlink(PathBuf::from("/tmp/target")),
            size: None,
            modified: None,
            permissions: None,
        };
        let fields = info_fields(&link);
        assert_eq!(fields.kind, "Symlink");
        assert_eq!(fields.kind_suffix, " → /tmp/target");
        assert!(fields.details.is_empty());
    }

    #[test]
    fn reads_file_directory_and_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "hello").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();

        let info = read_info(&file).unwrap();
        assert_eq!(info.kind, Kind::File);
        assert_eq!(info.size, Some(Size::Bytes(5)));
        assert!(info.modified.is_some());

        let info = read_info(dir.path()).unwrap();
        assert_eq!(info.kind, Kind::Directory);
        assert_eq!(info.size, Some(Size::Entries(2)));

        assert!(read_info(&dir.path().join("missing")).is_err());

        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            let info = read_info(&link).unwrap();
            assert_eq!(info.kind, Kind::Symlink(file.clone()));
            assert_eq!(info.size, None);
        }
    }
}
