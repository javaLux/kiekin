# Changelog

All notable changes to kiekin are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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

[0.2.0]: https://github.com/javaLux/kiekin/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/javaLux/kiekin/releases/tag/v0.1.0
