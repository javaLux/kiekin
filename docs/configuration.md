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
git_status = true       # git status on the bottom of the file list
git_untracked = true    # count untracked files; false is faster in huge repositories
git_symbols = "unicode" # symbols of the git status: "unicode" or "ascii"
start_dir = "~/projects" # directory to start in; not set: the home directory
terminal = "open -a iTerm {dir}" # terminal for 't'; not set: the default
clipboard = "auto"      # editor ^C/^X to the system clipboard: "auto", "osc52" or "off"
clipboard_command = "wl-copy" # clipboard program for "auto"; not set: the default
```

`start_dir` takes an absolute path or one starting with `~`; an empty
string counts as not set. If the directory cannot be opened, kiekin starts
in the home directory instead, or in the current directory as a last
resort, and says why in the status bar.

## Git status

Inside a git repository the bottom right of the file list frame shows the
state of the current directory's repository, like the fish shell prompt:

```text
main|MERGING ↑1 ↓2 ●3 ✚4 ✖5 …6
```

| Part | `unicode` | `ascii` | Meaning |
|---|---|---|---|
| `main` | | | branch; `:a1b2c3d` for a detached HEAD |
| `\|MERGING` | | | operation in progress (also `REBASE`, `AM`, `CHERRY-PICKING`, `REVERTING`, `BISECTING`) |
| | `↑` | `^` | commits ahead of the upstream branch |
| | `↓` | `v` | commits behind the upstream branch |
| | `●` | `+` | staged paths |
| | `✚` | `*` | changed paths, not staged |
| | `✖` | `!` | paths with conflicts |
| | `…` | `?` | untracked paths |

Counts are shown only when they are not 0, so a clean repository shows just
the branch. The color says it at a glance: green (`git_clean`) for nothing to
commit, yellow (`git_dirty`) for changes, red (`git_conflict`) for conflicts
or an operation in progress. When space is short, the counts go first, then
the branch is shortened in the middle.

kiekin runs your `git` (no git library): after every change of directory,
F5, file operation, paste and closing the editor; never on its own in the
background. If `git status` takes longer than 2 seconds, only the branch is
shown, followed by `(?)`. Without git, outside a repository or if git
fails, nothing is shown. Inside a `.git` directory it says `(git dir)`.
`git_untracked = false` skips untracked files, which is much faster in very
large working trees. The symbols are plain Unicode (no Nerd Font needed);
`git_symbols = "ascii"` is for fonts without them.

## Terminal

`t` opens a new terminal window in the current directory. The terminal
runs on its own: kiekin keeps running, and closing kiekin does not close the
terminal. kiekin uses the first of:

1. the environment variable `KIEKIN_TERMINAL`, if set and not empty
2. `terminal` in the `[behavior]` section
3. the default for your system:
   - macOS: Terminal.app (`open -a Terminal {dir}`)
   - Linux: `$TERMINAL`, then `x-terminal-emulator`, `gnome-terminal`,
     `konsole`, `xfce4-terminal`, `kitty`, `alacritty`, `wezterm`, `foot`
     and `xterm`, whichever is installed first (needs a graphical session)
   - Windows: Windows Terminal (`wt.exe`), else `cmd.exe`

The value is a command line. `{dir}` is replaced by the directory, also
inside a word. The terminal always starts in the directory, so `{dir}` is
only needed when the program is told the directory in an argument. Words
are separated by spaces; `"…"` or `'…'` keep spaces in a word. There is no
shell, and backslashes are kept as they are.

```toml
terminal = "open -a iTerm {dir}"                       # macOS: iTerm2
terminal = "open -a Ghostty {dir}"                     # macOS: Ghostty
terminal = "kitty --directory {dir}"                   # Linux
terminal = "alacritty --working-directory {dir}"       # Linux
terminal = "wt.exe -d {dir} pwsh"                      # Windows: PowerShell in Windows Terminal
terminal = '"C:\Program Files\Alacritty\alacritty.exe"' # Windows: path with spaces
```

To try a command before writing it into the file:

```sh
KIEKIN_TERMINAL="open -a iTerm {dir}" kiekin
```

If no terminal can be started, the status bar says why and whether to set
one or to check the one set. An invalid `KIEKIN_TERMINAL` is reported like a
configuration problem and is ignored.

## Clipboard

Text copied or cut in the editor with `Ctrl+C` / `Ctrl+X` stays in kiekin
until it quits, so `Ctrl+Y` pastes it into another file as well. It also
goes to the system clipboard, so other programs can paste it. `clipboard`
in the `[behavior]` section decides how:

- `"auto"` (default): a clipboard program gets the text on stdin:
  `clipboard_command` if set, else `pbcopy` (macOS), `wl-copy` (Wayland), or
  `xclip` / `xsel` (X11). If none is installed, on Windows and over SSH
  (`SSH_CONNECTION` or `SSH_TTY` set), kiekin sends the text to the
  terminal as an OSC 52 sequence instead. The terminal then sets the
  clipboard of the computer you are sitting at.
- `"osc52"`: always OSC 52. It works in iTerm2, kitty, WezTerm, Alacritty,
  foot, Ghostty and Windows Terminal, but not in macOS Terminal.app. Inside
  tmux it needs `set -g set-clipboard on`. Texts above 1 MiB are refused.
- `"off"`: the system clipboard is left alone.

```toml
clipboard_command = "wl-copy"                   # Wayland
clipboard_command = "xclip -selection clipboard" # X11
```

Only `Ctrl+C` and `Ctrl+X` reach the system clipboard. Deleting with
`Ctrl+K`, `Ctrl+J` or by word only fills kiekin's own buffer for `Ctrl+Y`.
The text goes to the program on stdin, never as an argument, and no shell
is involved. Keep in mind that other programs and clipboard managers can
read the system clipboard; use `"off"` for sensitive files. If the program
fails, the editor says why.

## Theme

Colors are set under `[theme]`; see [Themes](themes.md).

## Bookmarks

Bookmarks are stored next to the configuration, in `bookmarks` (one path
per line).
