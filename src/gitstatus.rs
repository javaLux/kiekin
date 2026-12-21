//! Git status of `cwd` for the bottom of the file list frame, in the style
//! of the fish shell prompt: `main|MERGING ↑1 ↓2 ●3 ✚1 ✖1 …2`. Pure: parsing
//! of git's output and the label; `gitstatus_io.rs` runs git.
//!
//! Decisions:
//! - The data comes from `git status --porcelain=v2 --branch -z` (a stable
//!   machine format), not from a git library: no heavy dependency, and
//!   whatever the user's git understands (config, worktrees, …) just works.
//! - Counts are shown only when greater than 0; a clean repository shows
//!   only the branch. Ahead/behind alone do not make it "dirty".
//! - The symbols are plain Unicode from the standard blocks (arrows,
//!   geometric shapes, dingbats), no Nerd Font glyphs; `Symbols::Ascii`
//!   is for terminals or fonts without them.

use std::path::PathBuf;

use unicode_width::UnicodeWidthStr;

use crate::statusbar::shorten_middle;

/// Which characters mark the counts (`[behavior] git_symbols`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Symbols {
    #[default]
    Unicode,
    Ascii,
}

/// The names in the configuration.
pub const SYMBOLS: [(Symbols, &str); 2] =
    [(Symbols::Unicode, "unicode"), (Symbols::Ascii, "ascii")];

/// One character per count, in the order they are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymbolSet {
    pub ahead: char,
    pub behind: char,
    pub staged: char,
    pub changed: char,
    pub conflicts: char,
    pub untracked: char,
}

const UNICODE: SymbolSet = SymbolSet {
    ahead: '↑',
    behind: '↓',
    staged: '●',
    changed: '✚',
    conflicts: '✖',
    untracked: '…',
};

const ASCII: SymbolSet = SymbolSet {
    ahead: '^',
    behind: 'v',
    staged: '+',
    changed: '*',
    conflicts: '!',
    untracked: '?',
};

impl Symbols {
    pub fn set(self) -> SymbolSet {
        match self {
            Self::Unicode => UNICODE,
            Self::Ascii => ASCII,
        }
    }
}

/// What HEAD points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    /// A branch, also one without commits yet.
    Branch(String),
    /// A commit (detached HEAD): its abbreviated name.
    Detached(String),
}

/// Characters of an abbreviated commit name.
const SHORT_OID: usize = 7;

impl Head {
    fn label(&self) -> String {
        match self {
            Self::Branch(name) => name.clone(),
            Self::Detached(oid) => format!(":{oid}"),
        }
    }

    /// A detached HEAD from a full commit name.
    fn detached(oid: &str) -> Self {
        Self::Detached(oid.chars().take(SHORT_OID).collect())
    }
}

/// An operation in progress that the user has to finish or abort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Rebase,
    /// `git am` (applying patches from a mailbox).
    Am,
    Merge,
    CherryPick,
    Revert,
    Bisect,
}

impl Operation {
    fn label(self) -> &'static str {
        match self {
            Self::Rebase => "REBASE",
            Self::Am => "AM",
            Self::Merge => "MERGING",
            Self::CherryPick => "CHERRY-PICKING",
            Self::Revert => "REVERTING",
            Self::Bisect => "BISECTING",
        }
    }
}

/// Numbers of the porcelain output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Commits the upstream branch does not have.
    pub ahead: usize,
    /// Commits of the upstream branch not merged yet.
    pub behind: usize,
    /// Paths with changes in the index.
    pub staged: usize,
    /// Paths with changes in the working tree not in the index.
    pub changed: usize,
    /// Paths with merge conflicts.
    pub conflicts: usize,
    /// Untracked paths (directories count once, as git lists them).
    pub untracked: usize,
}

/// The state of the repository `cwd` belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatus {
    /// Top directory of the working tree (canonical, as git reports it).
    pub root: PathBuf,
    pub head: Head,
    pub operation: Option<Operation>,
    /// `None` when `git status` took too long (only the branch is known).
    pub counts: Option<Counts>,
}

/// What the frame shows for `cwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitInfo {
    Repo(GitStatus),
    /// `cwd` is inside a `.git` directory or a bare repository: there is no
    /// working tree to report on.
    GitDir,
}

/// Picks the color of the label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Nothing to commit (ahead/behind may be non-zero).
    Clean,
    /// Changes or untracked files.
    Dirty,
    /// Conflicts or an operation in progress.
    Conflict,
    /// No counts known (slow repository, inside `.git`).
    Unknown,
}

/// Shown instead of the counts when `git status` took too long.
const UNKNOWN_COUNTS: &str = "(?)";
/// Shown for `GitInfo::GitDir`.
const GIT_DIR: &str = "(git dir)";
/// Smallest width worth showing (without the padding spaces): a shortened
/// branch below this is no longer recognizable.
const MIN_WIDTH: usize = 4;

impl GitInfo {
    pub fn tone(&self) -> Tone {
        let GitInfo::Repo(status) = self else {
            return Tone::Unknown;
        };
        let Some(counts) = status.counts else {
            return Tone::Unknown;
        };
        if counts.conflicts > 0 || status.operation.is_some() {
            Tone::Conflict
        } else if counts.staged + counts.changed + counts.untracked > 0 {
            Tone::Dirty
        } else {
            Tone::Clean
        }
    }

    /// The head ("main|MERGING") and the counts ("↑1", "●3"), each shown
    /// only when not 0.
    fn parts(&self, symbols: Symbols) -> (String, Vec<String>) {
        let status = match self {
            GitInfo::GitDir => return (GIT_DIR.to_string(), Vec::new()),
            GitInfo::Repo(status) => status,
        };
        let mut head = status.head.label();
        if let Some(operation) = status.operation {
            head.push('|');
            head.push_str(operation.label());
        }
        let Some(counts) = status.counts else {
            return (head, vec![UNKNOWN_COUNTS.to_string()]);
        };
        let set = symbols.set();
        let items = [
            (set.ahead, counts.ahead),
            (set.behind, counts.behind),
            (set.staged, counts.staged),
            (set.changed, counts.changed),
            (set.conflicts, counts.conflicts),
            (set.untracked, counts.untracked),
        ]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(symbol, count)| format!("{symbol}{count}"))
        .collect();
        (head, items)
    }

    /// The label for the frame, with a space on each side like the other
    /// titles, at most `width` cells wide. When space is short the counts
    /// go first (from the end), then the head is shortened in the middle;
    /// `None` when not even a short head fits.
    pub fn label(&self, symbols: Symbols, width: usize) -> Option<String> {
        let room = width.checked_sub(2)?;
        let (head, mut items) = self.parts(symbols);
        loop {
            let text = std::iter::once(head.as_str())
                .chain(items.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            if text.width() <= room {
                return Some(format!(" {text} "));
            }
            if items.pop().is_none() {
                break;
            }
        }
        (room >= MIN_WIDTH).then(|| format!(" {} ", shorten_middle(&head, room)))
    }
}

/// Reads the output of `git status --porcelain=v2 --branch -z`: the head
/// and the counts. Records end with NUL; a renamed or copied path (`2`) is
/// followed by one more record with its original path.
pub fn parse_porcelain(output: &[u8]) -> Result<(Head, Counts), String> {
    let mut counts = Counts::default();
    let mut branch = None;
    let mut oid = None;
    let mut records = output.split(|&b| b == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        let text = String::from_utf8_lossy(record);
        if let Some(header) = text.strip_prefix("# ") {
            let (key, value) = header.split_once(' ').unwrap_or((header, ""));
            match key {
                "branch.oid" => oid = Some(value.to_string()),
                "branch.head" => branch = Some(value.to_string()),
                "branch.ab" => {
                    let mut parts = value.split(' ');
                    let mut number = |sign: char| {
                        parts
                            .next()
                            .and_then(|part| part.strip_prefix(sign))
                            .and_then(|digits| digits.parse().ok())
                            .ok_or_else(|| format!("unexpected branch.ab: {value}"))
                    };
                    counts.ahead = number('+')?;
                    counts.behind = number('-')?;
                }
                _ => {}
            }
            continue;
        }
        let (kind, rest) = text.split_once(' ').unwrap_or((&text, ""));
        match kind {
            "1" | "2" => {
                let xy = rest.as_bytes();
                if xy.len() < 2 {
                    return Err(format!("unexpected entry: {text}"));
                }
                if xy[0] != b'.' {
                    counts.staged += 1;
                }
                if xy[1] != b'.' {
                    counts.changed += 1;
                }
                if kind == "2" {
                    // The original path of the rename or copy.
                    records.next();
                }
            }
            "u" => counts.conflicts += 1,
            "?" => counts.untracked += 1,
            "!" => {}
            _ => return Err(format!("unexpected entry: {text}")),
        }
    }
    let head = match branch.as_deref() {
        Some("(detached)") => match oid.as_deref() {
            Some(oid) if oid != "(initial)" => Head::detached(oid),
            _ => return Err("detached head without commit".to_string()),
        },
        Some(name) => Head::Branch(name.to_string()),
        None => return Err("no branch.head".to_string()),
    };
    Ok((head, counts))
}

/// Reads the `HEAD` file of a git directory: "ref: refs/heads/main" or a
/// commit name. Used when `git status` takes too long, so at least the
/// branch can be shown.
pub fn parse_head_file(text: &str) -> Option<Head> {
    let text = text.trim();
    if let Some(target) = text.strip_prefix("ref:") {
        let target = target.trim();
        let name = target.strip_prefix("refs/heads/").unwrap_or(target);
        return (!name.is_empty()).then(|| Head::Branch(name.to_string()));
    }
    let is_oid = matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit());
    is_oid.then(|| Head::detached(text))
}

/// The operation in progress, from what `exists` says about the files in
/// the git directory (relative names). Same order as git's own prompt
/// script: a rebase wins over the others.
pub fn operation(exists: impl Fn(&str) -> bool) -> Option<Operation> {
    if exists("rebase-merge") {
        Some(Operation::Rebase)
    } else if exists("rebase-apply") {
        Some(if exists("rebase-apply/applying") {
            Operation::Am
        } else {
            Operation::Rebase
        })
    } else if exists("MERGE_HEAD") {
        Some(Operation::Merge)
    } else if exists("CHERRY_PICK_HEAD") {
        Some(Operation::CherryPick)
    } else if exists("REVERT_HEAD") {
        Some(Operation::Revert)
    } else if exists("BISECT_LOG") {
        Some(Operation::Bisect)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(head: &str, counts: Option<Counts>) -> GitInfo {
        GitInfo::Repo(GitStatus {
            root: PathBuf::from("/repo"),
            head: Head::Branch(head.to_string()),
            operation: None,
            counts,
        })
    }

    fn all_counts() -> Counts {
        Counts {
            ahead: 1,
            behind: 2,
            staged: 3,
            changed: 4,
            conflicts: 5,
            untracked: 6,
        }
    }

    /// Porcelain records joined with NUL, as `-z` writes them.
    fn porcelain(records: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for record in records {
            out.extend_from_slice(record.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn parses_branch_and_counts() {
        let output = porcelain(&[
            "# branch.oid 1234567890abcdef1234567890abcdef12345678",
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +3 -1",
            "1 M. N... 100644 100644 100644 aaa bbb staged.rs",
            "1 .M N... 100644 100644 100644 aaa bbb changed.rs",
            "1 MM N... 100644 100644 100644 aaa bbb both.rs",
            "2 R. N... 100644 100644 100644 aaa bbb R100 new name.rs",
            "old name.rs",
            "u UU N... 100644 100644 100644 100644 aaa bbb ccc conflict.rs",
            "? new.txt",
            "? dir/",
            "! ignored.log",
        ]);
        let (head, counts) = parse_porcelain(&output).unwrap();
        assert_eq!(head, Head::Branch("main".to_string()));
        assert_eq!(
            counts,
            Counts {
                ahead: 3,
                behind: 1,
                staged: 3,
                changed: 2,
                conflicts: 1,
                untracked: 2,
            }
        );
    }

    #[test]
    fn rename_skips_the_original_path_even_if_it_looks_like_an_entry() {
        // The original path is its own record; it must not be read as one.
        let output = porcelain(&[
            "# branch.oid abc",
            "# branch.head main",
            "2 R. N... 100644 100644 100644 aaa bbb R100 new",
            "? looks-untracked",
        ]);
        let (_, counts) = parse_porcelain(&output).unwrap();
        assert_eq!(counts.staged, 1);
        assert_eq!(counts.untracked, 0);
    }

    #[test]
    fn parses_detached_head_and_new_branch() {
        let output = porcelain(&[
            "# branch.oid 1234567890abcdef1234567890abcdef12345678",
            "# branch.head (detached)",
        ]);
        let (head, counts) = parse_porcelain(&output).unwrap();
        assert_eq!(head, Head::Detached("1234567".to_string()));
        assert_eq!(counts, Counts::default());

        // No commit yet, no upstream: no branch.ab line.
        let output = porcelain(&["# branch.oid (initial)", "# branch.head main", "? a"]);
        let (head, counts) = parse_porcelain(&output).unwrap();
        assert_eq!(head, Head::Branch("main".to_string()));
        assert_eq!(counts.untracked, 1);
        assert_eq!((counts.ahead, counts.behind), (0, 0));
    }

    #[test]
    fn rejects_unexpected_output() {
        assert!(parse_porcelain(b"").is_err(), "no head");
        assert!(parse_porcelain(&porcelain(&["# branch.head main", "x what"])).is_err());
        assert!(parse_porcelain(&porcelain(&["# branch.head main", "# branch.ab 3 1"])).is_err());
        assert!(parse_porcelain(&porcelain(&["# branch.head (detached)"])).is_err());
    }

    #[test]
    fn parses_head_file() {
        assert_eq!(
            parse_head_file("ref: refs/heads/feature/x\n"),
            Some(Head::Branch("feature/x".to_string()))
        );
        let oid = "1234567890abcdef1234567890abcdef12345678";
        assert_eq!(
            parse_head_file(&format!("{oid}\n")),
            Some(Head::Detached("1234567".to_string()))
        );
        let sha256 = "a".repeat(64);
        assert_eq!(
            parse_head_file(&sha256),
            Some(Head::Detached("aaaaaaa".to_string()))
        );
        assert_eq!(parse_head_file("ref: "), None);
        assert_eq!(parse_head_file("garbage"), None);
    }

    #[test]
    fn operation_follows_gits_order() {
        let with = |names: &'static [&'static str]| operation(move |name| names.contains(&name));
        assert_eq!(with(&[]), None);
        assert_eq!(
            with(&["rebase-merge", "MERGE_HEAD"]),
            Some(Operation::Rebase)
        );
        assert_eq!(with(&["rebase-apply"]), Some(Operation::Rebase));
        assert_eq!(
            with(&["rebase-apply", "rebase-apply/applying"]),
            Some(Operation::Am)
        );
        assert_eq!(with(&["MERGE_HEAD"]), Some(Operation::Merge));
        assert_eq!(with(&["CHERRY_PICK_HEAD"]), Some(Operation::CherryPick));
        assert_eq!(with(&["REVERT_HEAD"]), Some(Operation::Revert));
        assert_eq!(with(&["BISECT_LOG"]), Some(Operation::Bisect));
    }

    #[test]
    fn label_shows_only_counts_above_zero() {
        assert_eq!(
            status("main", Some(Counts::default())).label(Symbols::Unicode, 80),
            Some(" main ".to_string())
        );
        assert_eq!(
            status("main", Some(all_counts())).label(Symbols::Unicode, 80),
            Some(" main ↑1 ↓2 ●3 ✚4 ✖5 …6 ".to_string())
        );
        assert_eq!(
            status("main", Some(all_counts())).label(Symbols::Ascii, 80),
            Some(" main ^1 v2 +3 *4 !5 ?6 ".to_string())
        );
        let counts = Counts {
            changed: 2,
            untracked: 1,
            ..Counts::default()
        };
        assert_eq!(
            status("main", Some(counts)).label(Symbols::Unicode, 80),
            Some(" main ✚2 …1 ".to_string())
        );
    }

    #[test]
    fn label_of_operation_detached_unknown_and_git_dir() {
        let info = GitInfo::Repo(GitStatus {
            root: PathBuf::from("/repo"),
            head: Head::Detached("abcdef1".to_string()),
            operation: Some(Operation::Rebase),
            counts: Some(Counts::default()),
        });
        assert_eq!(
            info.label(Symbols::Unicode, 80),
            Some(" :abcdef1|REBASE ".to_string())
        );
        assert_eq!(info.tone(), Tone::Conflict);
        let slow = status("main", None);
        assert_eq!(
            slow.label(Symbols::Unicode, 80),
            Some(" main (?) ".to_string())
        );
        assert_eq!(slow.tone(), Tone::Unknown);
        assert_eq!(
            GitInfo::GitDir.label(Symbols::Unicode, 80),
            Some(" (git dir) ".to_string())
        );
        assert_eq!(GitInfo::GitDir.tone(), Tone::Unknown);
    }

    #[test]
    fn tone_by_counts() {
        assert_eq!(status("m", Some(Counts::default())).tone(), Tone::Clean);
        let ahead = Counts {
            ahead: 2,
            behind: 1,
            ..Counts::default()
        };
        assert_eq!(status("m", Some(ahead)).tone(), Tone::Clean);
        for counts in [
            Counts {
                staged: 1,
                ..Counts::default()
            },
            Counts {
                changed: 1,
                ..Counts::default()
            },
            Counts {
                untracked: 1,
                ..Counts::default()
            },
        ] {
            assert_eq!(status("m", Some(counts)).tone(), Tone::Dirty);
        }
        let conflicts = Counts {
            conflicts: 1,
            changed: 1,
            ..Counts::default()
        };
        assert_eq!(status("m", Some(conflicts)).tone(), Tone::Conflict);
    }

    #[test]
    fn label_drops_counts_from_the_end_then_shortens_the_head() {
        let info = status("feature-branch", Some(all_counts()));
        let full = info.label(Symbols::Unicode, 80).unwrap();
        assert_eq!(full.width(), 34);
        assert_eq!(info.label(Symbols::Unicode, 34), Some(full));
        assert_eq!(
            info.label(Symbols::Unicode, 33),
            Some(" feature-branch ↑1 ↓2 ●3 ✚4 ✖5 ".to_string())
        );
        assert_eq!(
            info.label(Symbols::Unicode, 20),
            Some(" feature-branch ↑1 ".to_string())
        );
        assert_eq!(
            info.label(Symbols::Unicode, 16),
            Some(" feature-branch ".to_string())
        );
        assert_eq!(
            info.label(Symbols::Unicode, 10),
            Some(" feat…nch ".to_string())
        );
        assert_eq!(info.label(Symbols::Unicode, 6), Some(" fe…h ".to_string()));
        assert_eq!(info.label(Symbols::Unicode, 5), None);
        assert_eq!(info.label(Symbols::Unicode, 0), None);
        for width in 0..40 {
            if let Some(label) = info.label(Symbols::Unicode, width) {
                assert!(label.width() <= width, "{width}: {label}");
            }
        }
    }

    #[test]
    fn symbols_are_one_cell_wide_and_ascii_is_ascii() {
        for (symbols, _) in SYMBOLS {
            let set = symbols.set();
            let all = [
                set.ahead,
                set.behind,
                set.staged,
                set.changed,
                set.conflicts,
                set.untracked,
            ];
            for symbol in all {
                assert_eq!(symbol.to_string().width(), 1, "{symbol}");
                // No Private Use Area (Nerd Font) glyphs.
                assert!(!('\u{E000}'..='\u{F8FF}').contains(&symbol), "{symbol}");
            }
            let mut unique = all.to_vec();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), all.len(), "{symbols:?}: symbols differ");
        }
        let ascii = status("main", Some(all_counts()))
            .label(Symbols::Ascii, 80)
            .unwrap();
        assert!(ascii.is_ascii(), "{ascii}");
    }
}
