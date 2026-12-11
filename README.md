# kiekin

[![CI](https://github.com/javaLux/kiekin/actions/workflows/ci.yml/badge.svg)](https://github.com/javaLux/kiekin/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/kiekin.svg)](https://crates.io/crates/kiekin)
[![dependency status](https://deps.rs/repo/github/javaLux/kiekin/status.svg)](https://deps.rs/repo/github/javaLux/kiekin)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

> *„kiek in!“* is Low German for *“take a look inside!”*

**kiekin** is a fast, keyboard-driven file viewer for the terminal. It shows a
directory list on the left and a live preview on the right: text, directory
contents or a hexdump. A built-in editor, a filter, bookmarks, a history and
copy/move/rename/delete are all one key away. It is a single small binary
written in Rust, with no runtime dependencies.

## Table of Contents

- [Screenshots](#screenshots)
- [Features](#features)
- [Installation](#installation)
  - [Prebuilt binaries](#prebuilt-binaries)
  - [From crates.io](#from-cratesio)
  - [From source](#from-source)
- [Tested platforms](#tested-platforms)
- [Usage](#usage)
  - [Command line options](#command-line-options)
- [Key bindings](#key-bindings)
- [Configuration](#configuration)
- [Themes](#themes)
- [Good to know](#good-to-know)
- [Development](#development)
- [Collaboration](#collaboration)
- [License](#license)

## Screenshots

![File list with a hexdump preview](docs/kiekin-viewer.png)
<br>
![Context help (F1)](docs/kiekin-viewer-help.png)
<br>

> The screenshots show the Dracula theme from `example.config.toml`.

## Features

- **Two panes**: the directory list and a preview. Tab switches the focus.
- **Preview** of text files, directories and binary files (hexdump in the
  style of `hexdump -C`, colored by byte class). Loaded in the background, so
  slow network shares never block the list.
- **Built-in editor** for UTF-8 text with line numbers, atomic saving (LF or
  CRLF is kept), text or regex search and soft wrapping.
- **Filter** the list by name, by text or by regular expression.
- **History** of the directories visited in the session and **bookmarks**
  that persist across sessions.
- **File management**: create files and directories (several at once,
  separated by `;`), rename and delete, with a confirmation before deleting.
- **Copy and move** through a clipboard that collects entries from several
  directories. Pasting runs in the background with a progress bar and can
  be cancelled.
- **Safe by design**: nothing is ever overwritten, and symlinks are never
  followed.
- **Context help** on F1, generated from the actual key bindings.
- **Configurable** behavior and colors through an optional TOML file.
- **Prebuilt binaries** for macOS (universal) and Linux (static, x86_64 and
  arm64).

## Installation

### Prebuilt binaries

Download the archive for your platform from the
[releases page](https://github.com/javaLux/kiekin/releases). Archives are
available for `macos-universal`, `linux-x86_64` and `linux-arm64`. For
example, version 0.1.0 on macOS:

```sh
curl -LO https://github.com/javaLux/kiekin/releases/download/v0.1.0/kiekin-v0.1.0-macos-universal.tar.gz
curl -LO https://github.com/javaLux/kiekin/releases/download/v0.1.0/SHA256SUMS
shasum -a 256 -c SHA256SUMS --ignore-missing
tar xzf kiekin-v0.1.0-macos-universal.tar.gz
mv kiekin-v0.1.0-macos-universal/kiekin ~/.local/bin/   # or any directory in your PATH
```

The Linux binaries are statically linked (musl) and run on any distribution.

> **macOS: “kiekin cannot be verified”.** The macOS binary is not notarized
> by Apple yet. Downloaded with `curl` (as above) it runs as is. A browser
> marks the download as quarantined, and Gatekeeper blocks it. Remove the
> mark once:
>
> ```sh
> xattr -dr com.apple.quarantine kiekin-v0.1.0-macos-universal
> ```
>
> Or allow it under *System Settings → Privacy & Security → Open Anyway*.

### From crates.io

With a Rust toolchain (1.91 or newer) installed via
[rustup](https://rustup.rs):

```sh
cargo install kiekin
```

### From source

```sh
cargo install --git https://github.com/javaLux/kiekin
```

Or clone and build it yourself:

```sh
git clone https://github.com/javaLux/kiekin.git
cd kiekin
cargo build --release   # the binary is target/release/kiekin
```

## Tested platforms

kiekin is tested by hand on these systems:

| Operating system | Architecture | Terminal |
|---|---|---|
| macOS 27 Golden Gate | Apple Silicon (arm64) | Terminal.app, iTerm2 |
| CachyOS (Arch Linux) | x86_64 | Konsole (KDE) |

Other terminals and distributions should work too. If something looks wrong, please open an
[issue](https://github.com/javaLux/kiekin/issues).

> [!NOTE]
> kiekin has not been tested on Windows yet, so there are no prebuilt
> Windows binaries. It may build with `cargo install kiekin`, but this is
> untested. Feedback via GitHub Issues is welcome.

## Usage

```sh
kiekin
```

kiekin starts in your home directory. Select an entry with the arrow keys
or `j`/`k`, open it with Enter, go up with Backspace, and press **F1** at
any time for the key bindings of the current view. `q` quits.

### Command line options

| Option | Description |
|---|---|
| `-h`, `--help` | Print the help and exit: `-h` the options only, `--help` also the configuration file. |
| `-V`, `--version` | Print the version and exit. |
| `--config <PATH>` | Read the configuration from `PATH` (also `--config=PATH`). |
| `--check-config` | Check the configuration file and exit: 0 without problems, 1 with warnings (listed on stderr). |
| `--print-default-config` | Print the default configuration as TOML and exit. |

## Key bindings

The most important keys at a glance. **F1** shows the complete list for the
current view.

### File list and preview

| Key | Action |
|---|---|
| `j`/`k`, `↑`/`↓` | Move the selection (in the preview: scroll) |
| `PgUp`/`PgDn`, `Home`/`End` | Page, first/last entry |
| `Tab` | Switch focus between list and preview |
| `Enter` | Open: enter a directory, edit a file |
| `Backspace` | Go up one directory |
| `/` | Filter the list (Tab switches name, text and regex) |
| `.` | Show or hide dotfiles |
| `F5` | Reload the directory |
| `q` | Quit |

### History and bookmarks

| Key | Action |
|---|---|
| `H` | Show the history of this session |
| `B` | Show the bookmarks |
| `m` | Bookmark the current directory or remove the bookmark (in the history: the selected one) |
| `d` | Remove a bookmark (in the bookmark view) |
| `Enter` / `Esc` | Go to the selected place / back to the file list |

### File management

| Key | Action |
|---|---|
| `n` / `N` | New file / new directory (several names: `a.txt; b.txt`) |
| `r` | Rename |
| `d` | Delete, after a `y/N` confirmation |
| `c` / `x` | Mark for copying / moving (press again to unmark) |
| `p` | Paste the marked entries into the current directory |
| `Esc` | Clear the clipboard, or cancel a running paste |

### Editor

| Key | Action |
|---|---|
| `Ctrl+S` | Save |
| `Esc` | Close (asks if there are unsaved changes) |
| `Ctrl+G` | Search (Tab switches text and regex, Enter/`↓`/`↑` jump) |
| `Ctrl+A` | Select all |
| `Ctrl+T` / `Ctrl+L` | Go to the first / last line (also `Ctrl+Home` / `Ctrl+End`) |
| `F5` | Reload from disk |

> Some terminals catch keys before kiekin sees them: GNOME Terminal and Xfce
> may take **F1** (on macOS you may need **Fn+F1**), and `screen` or some
> `tmux` setups use **Ctrl+A** as their prefix.

## Configuration

kiekin works without any configuration. To change its behavior or colors,
create a TOML file. kiekin reads it once at startup and uses the first
match of:

1. `--config <PATH>`
2. the environment variable `KIEKIN_CONFIG`, if set and not empty
3. the default file:
   - Linux: `~/.config/kiekin/config.toml` (or `$XDG_CONFIG_HOME/kiekin/config.toml`)
   - macOS: `~/Library/Application Support/kiekin/config.toml`

The easiest start is the commented file with all defaults (paths for macOS;
`kiekin --help` prints the commands for your system):

```sh
mkdir -p ~/Library/Application\ Support/kiekin
kiekin --print-default-config > ~/Library/Application\ Support/kiekin/config.toml
```

Every key is optional. Invalid values and unknown keys never stop kiekin
from starting: they are reported in the status bar and on exit, and the
affected setting keeps its default. Run `kiekin --check-config` to check a
file.

### Behavior

```toml
[behavior]
show_hidden = false     # list dotfiles from the start ('.' toggles them)
history_size = 50       # directories kept in the session history, 1 to 1000
tab_width = 4           # spaces per tab in preview and editor, 1 to 16
wrap = "none"           # soft wrapping in the editor: "none", "word" or "glyph"
line_numbers = true     # line numbers in the editor
max_edit_mb = 5         # largest file the editor opens, in MB, 1 to 20
confirm_delete = true   # ask before deleting; false deletes at once
```

Bookmarks are stored next to the configuration, in `bookmarks` (one path
per line).

## Themes

> [!TIP]
> **The default theme was made for the macOS Terminal.app (with zsh and its
> default profile).** It is built from the terminal's standard colors, so
> in other terminals or color schemes some contrasts can be weak. For a
> clear, high-contrast look everywhere, use the **Dracula theme** from
> [`example.config.toml`](example.config.toml).

To use it, copy the file to your configuration path (macOS shown here; on
Linux use `~/.config/kiekin/`):

```sh
mkdir -p ~/Library/Application\ Support/kiekin
curl -L https://raw.githubusercontent.com/javaLux/kiekin/main/example.config.toml \
  -o ~/Library/Application\ Support/kiekin/config.toml
```

The panes use the terminal's own background, so it looks best with a
[Dracula profile](https://draculatheme.com) in your terminal as well.

You can also change single elements. Every entry under `[theme]` is
optional and takes a foreground, a background and modifiers:

```toml
[theme]
key   = { fg = "#ff79c6", bg = "#44475a", modifiers = ["bold"] }
title = { fg = "light_cyan" }
```

Colors are names (`red`, `light_blue`, `dark_gray`, …), `"#rrggbb"` or an
index from 0 to 255; `"none"` lets the color underneath show through.
`kiekin --print-default-config` lists every element with its default.

## Good to know

- **Nothing is overwritten.** Creating, renaming, copying and moving stop
  with “already exists” instead. A copy into the same directory gets a free
  name such as `notes-copy.txt`.
- **There is no trash.** Deleting is final, like `rm`. That is why kiekin
  asks first and, for a directory, shows how many entries it contains.
- **Symlinks are never followed** when copying or deleting; only the link
  itself is affected.
- **The preview reads at most 64 KiB** of a file, so even huge files open
  instantly. The editor opens UTF-8 text up to `max_edit_mb`.

## Development

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
```

CI runs formatting, clippy and the tests on Linux and macOS for every push
to `main` and every pull request. Pushing a tag `vX.Y.Z` that matches the
version in `Cargo.toml` builds the release archives.

## Collaboration

I welcome feedback, suggestions, and bug reports! Your input helps make kiekin better.

### How to Contribute

1. **Fork** this repository.
2. **Create a new branch** for your changes.
3. Make your changes, ensuring they are clean and well-documented.
4. **Check** them with `cargo fmt`, `cargo clippy --all-targets -- -D warnings`
   and `cargo test`, as the CI does.
5. **Commit** your changes with a meaningful message.
6. **Push** your branch to your fork.
7. Open a pull request from your branch to the main repository.

### Found a Bug?

- Report issues or suggestions via [GitHub Issues](https://github.com/javaLux/kiekin/issues).

## License

kiekin is licensed under the [MIT License](LICENSE).
