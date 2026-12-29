# Key bindings

[← Back to the README](../README.md)

The most important keys at a glance. **F1** shows the complete list for the
current view.

![File list with a hexdump preview](kiekin-viewer.png)

![Context help (F1)](kiekin-viewer-help.png)

## File list and preview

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
| `t` | Open a new terminal window in the current directory ([which terminal](configuration.md#terminal)) |
| `q` | Quit |

## History and bookmarks

| Key | Action |
|---|---|
| `H` | Show the history of this session |
| `B` | Show the bookmarks |
| `m` | Bookmark the current directory or remove the bookmark (in the history: the selected one) |
| `d` | Remove a bookmark (in the bookmark view) |
| `Enter` / `Esc` | Go to the selected place / back to the file list |
| `t` | Open a new terminal window in the selected place (the view stays open) |

## File management

| Key | Action |
|---|---|
| `n` / `N` | New file / new directory (several names: `a.txt; b.txt`) |
| `r` | Rename |
| `d` | Delete, after a `y/N` confirmation |
| `c` / `x` | Mark for copying / moving (press again to unmark) |
| `p` | Paste the marked entries into the current directory |
| `Esc` | Clear the clipboard, or cancel a running paste |

## Editor

| Key | Action |
|---|---|
| `Ctrl+S` | Save |
| `Esc` | Close (asks if there are unsaved changes) |
| `Ctrl+G` | Search (Tab switches text and regex, Enter/`↓`/`↑` jump) |
| `Ctrl+A` | Select all |
| `Ctrl+C` / `Ctrl+X` | Copy / cut the selection, also to the system clipboard ([setup](configuration.md#clipboard)) |
| `Ctrl+Y` | Paste the copied text, also in another file opened later |
| `Ctrl+T` / `Ctrl+L` | Go to the first / last line (also `Ctrl+Home` / `Ctrl+End`) |
| `F5` | Reload from disk |

## Terminal quirks

Some terminals catch keys before kiekin sees them: GNOME Terminal and Xfce
may take **F1** (on macOS you may need **Fn+F1**), and `screen` or some
`tmux` setups use **Ctrl+A** as their prefix.

The macOS **Terminal.app** sends **Shift+↑** and **Shift+↓** as plain
arrow keys, so selecting text line by line in the editor does not work
there (Shift+← and Shift+→ do). To fix it, open Settings › Profiles ›
Keyboard, click **+** and add two keys: ↑ with Shift, action “Send Text”,
`\033[1;2A`; ↓ with Shift, `\033[1;2B`. iTerm2 and most Linux terminals
send them without any setup.

## Good to know

- **Nothing is overwritten.** Creating, renaming, copying and moving stop
  with “already exists” instead. A copy into the same directory gets a free
  name such as `notes-copy.txt`.
- **There is no trash.** Deleting is final, like `rm`. That is why kiekin
  asks first and, for a directory, shows how many entries it contains.
- **Symlinks are never followed** when copying or deleting; only the link
  itself is affected.
- **The preview reads at most 64 KiB** of a file, so even huge files open
  instantly. The editor opens UTF-8 text up to `max_edit_mb` (see
  [Configuration](configuration.md#behavior)).
