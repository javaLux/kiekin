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

![kiekin demo: browsing, previews, filter and editor](docs/demo.gif)

> The demo shows the Dracula theme from `example.config.toml`.

## Features

- **Two panes**: directory list and preview; Tab switches the focus.
- **Preview** of text, directories and binaries (hexdump like `hexdump -C`, colored by byte class).
- **Background loading**: slow network shares never block the list.
- **Built-in editor** for UTF-8 text: line numbers, atomic saving (keeps LF/CRLF), search, soft wrapping, copy to the system clipboard.
- **Filter** the list by name, by text or by regular expression.
- **History** of the session's directories and **bookmarks** that persist across sessions.
- **File management**: create (several at once, separated by `;`), rename, delete with confirmation.
- **Copy and move** via a clipboard across directories; pasting runs in the background, cancellable.
- **Terminal here**: `t` opens a new terminal window in the current directory,
  or in the selected bookmark or history entry.
- **Git status** of the current directory on the file list frame, like the
  fish shell prompt: branch, ahead/behind, staged, changed, conflicts, untracked.
- **Safe by design**: nothing is ever overwritten, symlinks are never followed.
- **Context help** on F1, generated from the actual key bindings.
- **Configurable** behavior and colors through an optional TOML file.

## Installation

### Quick start

With a Rust toolchain (1.91 or newer) installed via [rustup](https://rustup.rs):

```sh
cargo install kiekin
```

### Prebuilt binaries

Archives for `macos-universal`, `linux-x86_64` and `linux-arm64` are on the
[releases page](https://github.com/javaLux/kiekin/releases). For example,
version 0.1.0 on Linux (x86_64):

```sh
curl -LO https://github.com/javaLux/kiekin/releases/download/v0.1.0/kiekin-v0.1.0-linux-x86_64.tar.gz
tar xzf kiekin-v0.1.0-linux-x86_64.tar.gz
mv kiekin-v0.1.0-linux-x86_64/kiekin ~/.local/bin/   # or any directory in your PATH
```

The Linux binaries are statically linked (musl) and run on any distribution.
Checksum verification and the macOS Gatekeeper note are in
[docs/installation.md](docs/installation.md).

### From source

```sh
cargo install --git https://github.com/javaLux/kiekin
```

To clone and build it yourself, see [docs/installation.md](docs/installation.md#from-source).

## Usage

```sh
kiekin
```

kiekin starts in your home directory, or in `start_dir` from the
[configuration](docs/configuration.md#behavior). Select an entry with the arrow keys
or `j`/`k`, open it with Enter, go up with Backspace, and press **F1** at
any time for the key bindings of the current view. `q` quits.

| Option | Description |
|---|---|
| `-h`, `--help` | Print the help and exit: `-h` the options only, `--help` also the configuration file. |
| `-V`, `--version` | Print the version and exit. |
| `--config <PATH>` | Read the configuration from `PATH` (also `--config=PATH`). |
| `--check-config` | Check the configuration file and exit: 0 without problems, 1 with warnings (listed on stderr). |
| `--print-default-config` | Print the default configuration as TOML and exit. |

## Tested platforms

kiekin is tested by hand on these systems:

| Operating system | Architecture | Terminal |
|---|---|---|
| macOS 27 Golden Gate | Apple Silicon (arm64) | Terminal.app, iTerm2 |
| CachyOS (Arch Linux) | x86_64 | Konsole (KDE) |

Other terminals and distributions should work too. If something looks
wrong, please open an [issue](https://github.com/javaLux/kiekin/issues).

> [!NOTE]
> Windows is untested, so there are no prebuilt Windows binaries. It may build
> with `cargo install kiekin`; feedback via GitHub Issues is welcome.

## Documentation

- [Key bindings](docs/keybindings.md): all keys per view, terminal quirks and good-to-know behavior
- [Configuration](docs/configuration.md): config file location, `[behavior]` settings, terminal, bookmarks
- [Themes](docs/themes.md): the Dracula theme, single colors and color formats
- [Installation](docs/installation.md): checksums, macOS Gatekeeper, building from source

## Contributing

Feedback, suggestions and bug reports are welcome. Before opening a pull
request, check your changes with `cargo fmt`, `cargo clippy` and `cargo test`,
as the CI does. Details are in [CONTRIBUTING.md](CONTRIBUTING.md).

## License

kiekin is licensed under the [MIT License](LICENSE).
