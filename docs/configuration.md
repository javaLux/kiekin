# Configuration

[← Back to the README](../README.md)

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

## Behavior

```toml
[behavior]
show_hidden = false     # list dotfiles from the start ('.' toggles them)
history_size = 50       # directories kept in the session history, 1 to 1000
tab_width = 4           # spaces per tab in preview and editor, 1 to 16
wrap = "none"           # soft wrapping in the editor: "none", "word" or "glyph"
line_numbers = true     # line numbers in the editor
max_edit_mb = 5         # largest file the editor opens, in MB, 1 to 20
confirm_delete = true   # ask before deleting; false deletes at once
start_dir = "~/projects" # directory to start in; not set: the home directory
```

`start_dir` takes an absolute path or one starting with `~`; an empty
string counts as not set. If the directory cannot be opened, kiekin starts
in the home directory instead, or in the current directory as a last
resort, and says why in the status bar.

## Theme

Colors are set under `[theme]`; see [Themes](themes.md).

## Bookmarks

Bookmarks are stored next to the configuration, in `bookmarks` (one path
per line).
