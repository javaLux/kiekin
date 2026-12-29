# Changelog

All notable changes to kiekin are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.1] - 2026-12-29

### Added

- Text copied or cut in the editor (`Ctrl+C` / `Ctrl+X`) also goes to the
  system clipboard: through `pbcopy`, `wl-copy`, `xclip` or `xsel`, else
  (and over SSH, and on Windows) through the terminal as OSC 52. No new
  dependencies.
- `clipboard` (`"auto"`, `"osc52"` or `"off"`) and `clipboard_command` in
  the `[behavior]` section of `config.toml`.
- Documentation: a new “Clipboard” section in
  [docs/configuration.md](docs/configuration.md#clipboard).

### Fixed

- Copied text is no longer lost when the editor closes or reloads (F5):
  `Ctrl+Y` pastes it into the next file opened in the session.

## [0.4.0] - 2026-12-21

### Added

- Git status of the current directory on the bottom right of the file list
  frame, in the style of the fish shell prompt: branch (or `:a1b2c3d` when
  detached), an operation in progress (`|MERGING`, `|REBASE`, …), ahead/behind,
  staged, changed, conflicts and untracked files, colored by state. It is read
  in the background by running `git` after every directory change, F5, file
  operation, paste and closing the editor.
- `git_status`, `git_untracked` and `git_symbols` (`"unicode"` or `"ascii"`)
  in the `[behavior]` section of `config.toml`, and the theme fields
  `git_clean`, `git_dirty` and `git_conflict`.
- Documentation: a new “Git status” section in
  [docs/configuration.md](docs/configuration.md#git-status).

### Changed

- The editor's help lists `Shift+arrows` for selecting text instead of
  only `Shift+←/→`.
- Documentation: “Terminal quirks” in [docs/keybindings.md](docs/keybindings.md)
  explains how to make Shift+↑/↓ work in macOS Terminal.app.

## [0.3.0] - 2026-12-15

### Added

- `t` opens a new terminal window in the current directory (file list and
  preview), or in the selected place in the bookmark and history views,
  which stay open. It runs on its own: kiekin keeps running and may quit first.
  Defaults: Terminal.app on macOS; `$TERMINAL` or the first installed known
  terminal on Linux; Windows Terminal or `cmd.exe` on Windows.
- `terminal` in the `[behavior]` section of `config.toml` and the
  environment variable `KIEKIN_TERMINAL` (wins over the file) set the
  terminal command; `{dir}` is replaced by the directory. If no terminal
  starts, the status bar says why and what to set.
- `--print-default-config` lists `terminal` as a commented-out example, and
  `--help` mentions `KIEKIN_TERMINAL`.
- Documentation: a new “Terminal” section in
  [docs/configuration.md](docs/configuration.md#terminal) with examples for
  macOS, Linux and Windows.

## [0.2.0] - 2026-12-12

### Added

- Configurable start directory: `start_dir` in the `[behavior]` section of
  `config.toml`, an absolute path or one starting with `~`. If it cannot be
  opened, kiekin falls back to the home directory, then to the current
  directory, and shows why in the status bar.
- `--print-default-config` lists `start_dir` as a commented-out example.
- Demo GIF in the README.

### Changed

- The README is shorter; the reference sections moved to
  [docs/](docs/): key bindings, configuration, themes and installation.
- Contribution guidelines moved to [CONTRIBUTING.md](CONTRIBUTING.md).

## [0.1.0] - 2026-12-12

First release.

### Added

- Two panes: directory list and live preview of text, directories and
  binaries (hexdump like `hexdump -C`), loaded in the background.
- Built-in editor for UTF-8 text with line numbers, atomic saving (keeps
  LF/CRLF), text or regex search and soft wrapping.
- Filter by name, text or regular expression.
- Session history and persistent bookmarks.
- File management: create (several names separated by `;`), rename and
  delete with confirmation.
- Copy and move through a clipboard across directories, pasting in the
  background with a progress bar.
- Context help on F1, generated from the key bindings.
- Optional TOML configuration for behavior and theme, with
  `--config`, `KIEKIN_CONFIG`, `--check-config` and `--print-default-config`.
- Prebuilt binaries for macOS (universal) and Linux (static, x86_64 and
  arm64), published on GitHub Releases and crates.io.

[0.3.0]: https://github.com/javaLux/kiekin/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/javaLux/kiekin/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/javaLux/kiekin/releases/tag/v0.1.0
