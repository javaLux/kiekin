//! Single source of truth for key bindings. Key handling (`App::handle_key`,
//! `Editor::handle_key`, the help page) and all help texts (hint lines, help
//! page, confirmation popup) are derived from the tables here.
//!
//! Bindings are grouped per [`Mode`]; a new mode gets its own variant and
//! table without changing the structure. A mode may also use a table shared
//! with other modes (the two viewer modes share [`VIEWER_SHARED`]). The
//! [`GLOBAL`] table (F1 for the help page) applies to every mode and is mixed
//! into its hints and help page automatically.
//!
//! Besides the binding tables there are display-only *widget hints*: help
//! entries for keys the editor widget handles itself (e.g. undo). They have no
//! keys and no action, are never matched by [`action_for`], and only show up
//! in the help texts, after the mode's own bindings.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Input mode; each mode has its own binding table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// File tree and preview, the file list has the focus.
    ViewerList,
    /// File tree and preview, the preview has the focus (it scrolls).
    ViewerPreview,
    /// Full-screen text editor. Unbound keys go to the editor widget.
    Editor,
    /// "Unsaved changes" popup on top of the editor. Unbound keys are ignored.
    ConfirmClose,
    /// Search field above the editor text. Unbound keys go to the search
    /// field (never to the document).
    Search,
    /// Full-screen help page on top of any other mode. Unbound keys are
    /// ignored; nothing reaches the mode below.
    Help,
    /// "Reload from disk?" popup on top of the editor (reload with unsaved
    /// changes). Unbound keys are ignored.
    ConfirmReload,
    /// Filter field below the viewer's file list ("/"). Unbound keys go to
    /// the field (never to the list).
    Filter,
    /// Recently visited places shown in the viewer's list pane ('H').
    /// Unbound keys are ignored.
    History,
    /// Bookmarked places shown in the viewer's list pane ('B'). Unbound
    /// keys are ignored.
    Bookmarks,
    /// Name field below the file list (new file 'n', new directory 'N',
    /// rename 'r'). Unbound keys go to the field.
    NameInput,
    /// "Delete …? (y/N)" in the status bar ('d'). Every unbound key cancels.
    ConfirmDelete,
    /// "Paste in progress. Cancel and quit? (y/N)" in the status bar ('q'
    /// while a paste runs). Every unbound key cancels.
    ConfirmQuit,
}

impl Mode {
    /// Name of the mode, e.g. in the help page title ("Help – Viewer").
    pub fn title(self) -> &'static str {
        match self {
            Mode::ViewerList => "Viewer",
            Mode::ViewerPreview => "Preview",
            Mode::Editor => "Editor",
            Mode::ConfirmClose => "Unsaved changes",
            Mode::Search => "Search",
            Mode::Help => "Help",
            Mode::ConfirmReload => "Reload from disk?",
            Mode::Filter => "Filter",
            Mode::History => "History",
            Mode::Bookmarks => "Bookmarks",
            Mode::NameInput => "Name input",
            Mode::ConfirmDelete => "Delete?",
            Mode::ConfirmQuit => "Quit?",
        }
    }
}

/// All modes, used by tests to check every table.
#[cfg(test)]
const MODES: &[Mode] = &[
    Mode::ViewerList,
    Mode::ViewerPreview,
    Mode::Editor,
    Mode::ConfirmClose,
    Mode::Search,
    Mode::Help,
    Mode::ConfirmReload,
    Mode::Filter,
    Mode::History,
    Mode::Bookmarks,
    Mode::NameInput,
    Mode::ConfirmDelete,
    Mode::ConfirmQuit,
];

/// What a key press does, independent of the key that triggered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Moves the focus between the viewer's file list and preview (Tab).
    ToggleFocus,
    /// Enter in the viewer: goes into the selected directory or opens the
    /// selected file in the editor. In a place view: goes to the place.
    Open,
    Parent,
    Refresh,
    /// Shows or hides entries whose name starts with a dot (viewer list).
    ToggleHidden,
    Quit,
    Save,
    Close,
    ConfirmSave,
    ConfirmDiscard,
    ConfirmCancel,
    OpenSearch,
    /// Selects the whole editor text (Ctrl+A, instead of the widget's
    /// "start of line").
    SelectAll,
    /// Copies the editor selection (^C), also to the system clipboard.
    CopySelection,
    /// Cuts the editor selection (^X), also to the system clipboard.
    CutSelection,
    /// Reloads the file in the editor (asks first if there are changes).
    Reload,
    /// Confirms "Reload from disk?" and discards the changes.
    ConfirmReload,
    SearchNext,
    SearchPrev,
    SearchClose,
    SearchToggleMode,
    /// Opens the filter field of the viewer's file list ("/"), or edits the
    /// applied filter again.
    FilterStart,
    /// Stops editing the filter; it stays applied (Enter).
    FilterApply,
    /// Drops the filter and shows the full list again (Esc).
    FilterCancel,
    /// Empties the input field: filter or name (Ctrl+U).
    ClearField,
    /// Switches the filter between text and regex (Tab).
    FilterToggleMode,
    /// Shows the recently visited places in the list pane, or the files of
    /// the current directory again ('H').
    ToggleHistory,
    /// Shows the bookmarks in the list pane, or the files of the current
    /// directory again ('B').
    ToggleBookmarks,
    /// Sets or removes the bookmark of the current directory (file list) or
    /// of the selected place (history view) ('m').
    ToggleBookmark,
    /// Removes the selected bookmark in the bookmark view ('d').
    RemoveBookmark,
    /// Opens a new terminal window in `cwd` ('t').
    OpenTerminal,
    /// Esc in the history or bookmark view: drops an applied filter, else
    /// goes back to the files.
    Back,
    /// Asks for the name of a new file in `cwd` ('n').
    NewFile,
    /// Asks for the name of a new directory in `cwd` ('N').
    NewDir,
    /// Asks for a new name of the selected entry ('r').
    Rename,
    /// Deletes the selected entry, after asking unless configured off ('d').
    Delete,
    /// Enter in the name field: create or rename.
    NameSubmit,
    /// Esc in the name field: back to the list, nothing changes.
    NameCancel,
    /// 'y' to "Delete …? (y/N)".
    DeleteConfirm,
    /// Adds the selected entry to the clipboard for copying, or takes it out
    /// again ('c').
    CopyMark,
    /// Adds the selected entry to the clipboard for moving, or takes it out
    /// again ('x').
    CutMark,
    /// Copies or moves the clipboard entries into `cwd` ('p').
    Paste,
    /// 'y' to "Paste in progress. Cancel and quit? (y/N)".
    QuitConfirm,
    /// Empties the clipboard (Esc in the file list); while a paste runs,
    /// cancels it instead.
    ClearClipboard,
    /// Opens the help page, or closes it when it is open (global, F1).
    ToggleHelp,
    /// Moving by one line, one page, to the top or bottom. On the help page
    /// and in the viewer's preview they scroll, in the file list they move
    /// the selection. In the editor only top/bottom are bound: they move the
    /// cursor to the start of the first or last line.
    ScrollDown,
    ScrollUp,
    PageDown,
    PageUp,
    ScrollTop,
    ScrollBottom,
    HelpClose,
}

/// Which modifiers a [`Key`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modifiers {
    /// Any modifiers (the viewer's historical behavior).
    Any,
    /// Neither Control nor Alt (Shift is part of the character).
    Plain,
    /// Control must be held.
    Ctrl,
}

/// A key as written in a binding table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub code: KeyCode,
    pub modifiers: Modifiers,
}

impl Key {
    /// `code` with any modifiers.
    pub const fn any(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: Modifiers::Any,
        }
    }

    /// `code` without Control or Alt.
    pub const fn plain(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: Modifiers::Plain,
        }
    }

    /// Control + `c`.
    pub const fn ctrl(c: char) -> Self {
        Self::ctrl_code(KeyCode::Char(c))
    }

    /// Control + `code`, for keys that are not characters (e.g. Home).
    pub const fn ctrl_code(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: Modifiers::Ctrl,
        }
    }

    pub fn matches(&self, event: &KeyEvent) -> bool {
        let held = event.modifiers;
        self.code == event.code
            && match self.modifiers {
                Modifiers::Any => true,
                Modifiers::Plain => !held.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT),
                Modifiers::Ctrl => held.contains(KeyModifiers::CONTROL),
            }
    }
}

/// Help entry of a binding as shown in the hint line and on the help page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Help {
    /// Key label, e.g. "Enter".
    pub keys: &'static str,
    pub description: &'static str,
    /// Also shown in the mode's hint line (the help page shows every entry).
    pub hint: bool,
}

/// One action and the keys that trigger it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub action: Action,
    pub keys: &'static [Key],
    /// `None` when the binding is described by another entry's help.
    pub help: Option<Help>,
}

/// A rendered help item: `(key label, description)`.
pub type HelpItem = (&'static str, &'static str);

/// Bindings that apply in every mode. They are looked up after the mode's own
/// table and appended to its hints and help page (except on the help page
/// itself, where F1 means "close" and is not advertised as "help").
const GLOBAL: &[Binding] = &[Binding {
    action: Action::ToggleHelp,
    keys: &[Key::any(KeyCode::F(1))],
    help: Some(Help {
        keys: "F1",
        description: "help",
        hint: true,
    }),
}];

// Keys of `pane_movement`, as constants so they are `'static` inside the
// `const fn`.
const KEYS_DOWN: &[Key] = &[Key::any(KeyCode::Char('j')), Key::any(KeyCode::Down)];
const KEYS_UP: &[Key] = &[Key::any(KeyCode::Char('k')), Key::any(KeyCode::Up)];
const KEYS_PAGE_DOWN: &[Key] = &[Key::any(KeyCode::PageDown)];
const KEYS_PAGE_UP: &[Key] = &[Key::any(KeyCode::PageUp)];
const KEYS_HOME: &[Key] = &[Key::any(KeyCode::Home)];
const KEYS_END: &[Key] = &[Key::any(KeyCode::End)];

/// Movement keys of a viewer pane, with the help descriptions of that pane.
/// The actions are the same in both panes: `App::apply` moves the selection
/// in the file list and scrolls the preview.
const fn pane_movement(line: &'static str, page: &'static str, ends: &'static str) -> [Binding; 6] {
    [
        Binding {
            action: Action::ScrollDown,
            keys: KEYS_DOWN,
            help: Some(Help {
                keys: "j/k ↑/↓",
                description: line,
                hint: false,
            }),
        },
        Binding {
            action: Action::ScrollUp,
            keys: KEYS_UP,
            // Described together with `ScrollDown`.
            help: None,
        },
        Binding {
            action: Action::PageDown,
            keys: KEYS_PAGE_DOWN,
            help: Some(Help {
                keys: "PgUp/PgDn",
                description: page,
                hint: false,
            }),
        },
        Binding {
            action: Action::PageUp,
            keys: KEYS_PAGE_UP,
            help: None,
        },
        Binding {
            action: Action::ScrollTop,
            keys: KEYS_HOME,
            help: Some(Help {
                keys: "Home/End",
                description: ends,
                hint: false,
            }),
        },
        Binding {
            action: Action::ScrollBottom,
            keys: KEYS_END,
            help: None,
        },
    ]
}

/// Movement in the file list (focus on the list).
const LIST_MOVEMENT: &[Binding] = &pane_movement("move", "page", "first/last");

/// Scrolling of the preview (focus on the preview).
const PREVIEW_MOVEMENT: &[Binding] = &pane_movement("scroll", "page", "top/bottom");

/// Enter in the viewer, with either pane focused: into a directory, or the
/// file into the editor. Its own table so it follows the movement keys on
/// both help pages.
const VIEWER_OPEN: &[Binding] = &[Binding {
    action: Action::Open,
    keys: &[Key::any(KeyCode::Enter)],
    help: Some(Help {
        keys: "Enter",
        description: "open dir / edit file",
        hint: false,
    }),
}];

/// Viewer bindings that only apply while the file list has the focus.
const VIEWER_LIST: &[Binding] = &[
    Binding {
        action: Action::Parent,
        keys: &[Key::any(KeyCode::Backspace)],
        help: Some(Help {
            keys: "Backspace",
            description: "up",
            hint: false,
        }),
    },
    Binding {
        action: Action::ToggleHidden,
        keys: &[Key::any(KeyCode::Char('.'))],
        help: Some(Help {
            keys: ".",
            description: "show/hide hidden",
            hint: false,
        }),
    },
    Binding {
        action: Action::FilterStart,
        keys: &[Key::any(KeyCode::Char('/'))],
        help: Some(Help {
            keys: "/",
            description: "filter by name",
            hint: false,
        }),
    },
    Binding {
        action: Action::ToggleHistory,
        // Shift is part of the character; caps lock sends 'H' too.
        keys: &[Key::any(KeyCode::Char('H'))],
        help: Some(Help {
            keys: "H",
            description: "recent places",
            hint: false,
        }),
    },
    Binding {
        action: Action::ToggleBookmarks,
        keys: &[Key::any(KeyCode::Char('B'))],
        help: Some(Help {
            keys: "B",
            description: "bookmarks",
            hint: false,
        }),
    },
    Binding {
        action: Action::ToggleBookmark,
        keys: &[Key::any(KeyCode::Char('m'))],
        help: Some(Help {
            keys: "m",
            description: "bookmark cwd",
            hint: false,
        }),
    },
    // File management. Plain: Ctrl/Alt combinations never change files
    // (Shift is part of the character, so 'N' works).
    Binding {
        action: Action::NewFile,
        keys: &[Key::plain(KeyCode::Char('n'))],
        help: Some(Help {
            keys: "n",
            description: "new file",
            hint: false,
        }),
    },
    Binding {
        action: Action::NewDir,
        keys: &[Key::plain(KeyCode::Char('N'))],
        help: Some(Help {
            keys: "N",
            description: "new directory",
            hint: false,
        }),
    },
    Binding {
        action: Action::Rename,
        keys: &[Key::plain(KeyCode::Char('r'))],
        help: Some(Help {
            keys: "r",
            description: "rename",
            hint: false,
        }),
    },
    Binding {
        action: Action::Delete,
        keys: &[Key::plain(KeyCode::Char('d'))],
        help: Some(Help {
            keys: "d",
            description: "delete",
            hint: false,
        }),
    },
    Binding {
        action: Action::CopyMark,
        keys: &[Key::plain(KeyCode::Char('c'))],
        help: Some(Help {
            keys: "c",
            description: "mark for copy",
            hint: false,
        }),
    },
    Binding {
        action: Action::CutMark,
        keys: &[Key::plain(KeyCode::Char('x'))],
        help: Some(Help {
            keys: "x",
            description: "mark for move",
            hint: false,
        }),
    },
    // Hinted only while the clipboard holds entries (`clipboard_hints`).
    Binding {
        action: Action::Paste,
        keys: &[Key::plain(KeyCode::Char('p'))],
        help: Some(Help {
            keys: "p",
            description: "paste here",
            hint: false,
        }),
    },
    Binding {
        action: Action::ClearClipboard,
        keys: &[Key::plain(KeyCode::Esc)],
        help: Some(Help {
            keys: "Esc",
            description: "clear clipboard",
            hint: false,
        }),
    },
];

/// Text of the Esc hint while a paste runs (`transfer_hints`). The help
/// page keeps "clear clipboard": the hint itself says it while it applies,
/// and the clipboard hint stays short.
const CANCEL_PASTE: &str = "cancel paste";

/// The actions `clipboard_hints` shows.
const CLIPBOARD_HINT_ACTIONS: [Action; 2] = [Action::Paste, Action::ClearClipboard];

/// Keys shared by the place views in the list pane (history 'H',
/// bookmarks 'B'). Keys that act on files or the current directory
/// (Backspace, ".", Tab, e, F5) are left out on purpose: they do nothing
/// there. 't' opens the terminal in the selected place, not in `cwd`.
const PLACES: &[Binding] = &[
    Binding {
        action: Action::Open,
        keys: &[Key::any(KeyCode::Enter)],
        help: Some(Help {
            keys: "Enter",
            description: "go to",
            hint: true,
        }),
    },
    Binding {
        action: Action::Back,
        keys: &[Key::any(KeyCode::Esc)],
        help: Some(Help {
            keys: "Esc",
            description: "back",
            hint: true,
        }),
    },
    Binding {
        action: Action::FilterStart,
        keys: &[Key::any(KeyCode::Char('/'))],
        help: Some(Help {
            keys: "/",
            description: "filter by path",
            hint: false,
        }),
    },
    Binding {
        action: Action::OpenTerminal,
        // Plain like in the file list: Ctrl/Alt combinations start nothing.
        keys: &[Key::plain(KeyCode::Char('t'))],
        help: Some(Help {
            keys: "t",
            description: "open terminal in selected place",
            hint: false,
        }),
    },
];

/// The history view in the list pane ('H'). 'B' is unbound: the bookmarks
/// open from the file list only.
const HISTORY: &[Binding] = &[
    Binding {
        action: Action::ToggleHistory,
        keys: &[Key::any(KeyCode::Char('H'))],
        help: Some(Help {
            keys: "H",
            description: "close",
            hint: false,
        }),
    },
    Binding {
        action: Action::ToggleBookmark,
        keys: &[Key::any(KeyCode::Char('m'))],
        help: Some(Help {
            keys: "m",
            description: "bookmark selected",
            hint: false,
        }),
    },
];

/// The bookmark view in the list pane ('B'). 'H' is unbound (no direct
/// switch to the history), and so is 'm': every entry is a bookmark already,
/// removing is 'd'.
const BOOKMARKS: &[Binding] = &[
    Binding {
        action: Action::RemoveBookmark,
        keys: &[Key::any(KeyCode::Char('d'))],
        help: Some(Help {
            keys: "d",
            description: "remove",
            // The view's only destructive key, without confirmation.
            hint: true,
        }),
    },
    Binding {
        action: Action::ToggleBookmarks,
        keys: &[Key::any(KeyCode::Char('B'))],
        help: Some(Help {
            keys: "B",
            description: "close",
            hint: false,
        }),
    },
];

/// Filter field bindings. Every other key edits the field, so plain
/// characters (including j/k, e, q, ".") are filter text.
const FILTER: &[Binding] = &[
    Binding {
        action: Action::FilterApply,
        keys: &[Key::plain(KeyCode::Enter)],
        help: Some(Help {
            keys: "Enter",
            description: "keep",
            hint: true,
        }),
    },
    Binding {
        action: Action::FilterCancel,
        keys: &[Key::plain(KeyCode::Esc)],
        help: Some(Help {
            keys: "Esc",
            description: "discard",
            hint: true,
        }),
    },
    Binding {
        action: Action::ScrollDown,
        keys: &[Key::plain(KeyCode::Down)],
        help: Some(Help {
            keys: "↑/↓",
            description: "move",
            hint: false,
        }),
    },
    Binding {
        action: Action::ScrollUp,
        keys: &[Key::plain(KeyCode::Up)],
        // Described together with `ScrollDown`.
        help: None,
    },
    Binding {
        action: Action::FilterToggleMode,
        keys: &[Key::plain(KeyCode::Tab)],
        help: Some(Help {
            keys: "Tab",
            description: "text/regex",
            hint: false,
        }),
    },
];

/// Keys shared by the single-line input fields below the file list (filter,
/// name).
const INPUT_FIELD: &[Binding] = &[Binding {
    action: Action::ClearField,
    // Caught here, so the widget's Ctrl+U ("undo") never runs.
    keys: &[Key::ctrl('u')],
    help: Some(Help {
        keys: "^U",
        description: "clear",
        hint: false,
    }),
}];

/// Name field (new file, new directory, rename). Every other key edits the
/// field, so plain characters (including n, r, d, q) are name text.
const NAME_INPUT: &[Binding] = &[
    Binding {
        action: Action::NameSubmit,
        keys: &[Key::plain(KeyCode::Enter)],
        help: Some(Help {
            keys: "Enter",
            description: "ok",
            hint: true,
        }),
    },
    Binding {
        action: Action::NameCancel,
        keys: &[Key::plain(KeyCode::Esc)],
        help: Some(Help {
            keys: "Esc",
            description: "cancel",
            hint: true,
        }),
    },
];

/// "Delete …? (y/N)". Only 'y' deletes; n, N and Esc cancel, and so does
/// every unbound key (`App::handle_key`). F1 (global) still opens the help.
const CONFIRM_DELETE: &[Binding] = &[
    Binding {
        action: Action::DeleteConfirm,
        // Caps lock sends 'Y'.
        keys: &[
            Key::plain(KeyCode::Char('y')),
            Key::plain(KeyCode::Char('Y')),
        ],
        help: Some(Help {
            keys: "y",
            description: "delete",
            hint: true,
        }),
    },
    Binding {
        action: Action::ConfirmCancel,
        keys: &[
            Key::plain(KeyCode::Char('n')),
            Key::plain(KeyCode::Char('N')),
            Key::plain(KeyCode::Esc),
        ],
        help: Some(Help {
            keys: "n/Esc",
            description: "cancel",
            hint: true,
        }),
    },
];

/// "Paste in progress. Cancel and quit? (y/N)". Like [`CONFIRM_DELETE`]:
/// only 'y' quits, every other key keeps the paste running.
const CONFIRM_QUIT: &[Binding] = &[
    Binding {
        action: Action::QuitConfirm,
        keys: &[
            Key::plain(KeyCode::Char('y')),
            Key::plain(KeyCode::Char('Y')),
        ],
        help: Some(Help {
            keys: "y",
            description: "cancel paste and quit",
            hint: true,
        }),
    },
    Binding {
        action: Action::ConfirmCancel,
        keys: &[
            Key::plain(KeyCode::Char('n')),
            Key::plain(KeyCode::Char('N')),
            Key::plain(KeyCode::Esc),
        ],
        help: Some(Help {
            keys: "n/Esc",
            description: "keep running",
            hint: true,
        }),
    },
];

/// Viewer bindings that apply with either pane focused (not in the history
/// view). Not in [`GLOBAL`]: in the editor these keys are text (Tab) or mean
/// something else (F5).
const VIEWER_SHARED: &[Binding] = &[
    Binding {
        action: Action::ToggleFocus,
        keys: &[Key::any(KeyCode::Tab)],
        help: Some(Help {
            keys: "Tab",
            description: "switch pane",
            hint: false,
        }),
    },
    Binding {
        action: Action::Refresh,
        keys: &[Key::any(KeyCode::F(5))],
        help: Some(Help {
            keys: "F5",
            description: "refresh",
            hint: false,
        }),
    },
    Binding {
        action: Action::OpenTerminal,
        // Plain like the file keys: Ctrl/Alt combinations start nothing.
        keys: &[Key::plain(KeyCode::Char('t'))],
        help: Some(Help {
            keys: "t",
            description: "open terminal in cwd",
            hint: false,
        }),
    },
];

/// Quitting, in both viewer panes and the history view. Not in [`GLOBAL`]:
/// in the editor and the input fields "q" is text.
const VIEWER_QUIT: &[Binding] = &[Binding {
    action: Action::Quit,
    keys: &[Key::any(KeyCode::Char('q'))],
    help: Some(Help {
        keys: "q",
        description: "quit",
        hint: true,
    }),
}];

/// Editor bindings. These are handled before the editor widget sees the key;
/// every other key is passed to the widget unchanged.
const EDITOR: &[Binding] = &[
    Binding {
        action: Action::Save,
        keys: &[Key::ctrl('s')],
        help: Some(Help {
            keys: "^S",
            description: "save",
            hint: true,
        }),
    },
    Binding {
        action: Action::Close,
        keys: &[Key::plain(KeyCode::Esc)],
        help: Some(Help {
            keys: "Esc",
            description: "close",
            hint: true,
        }),
    },
    Binding {
        action: Action::OpenSearch,
        keys: &[Key::ctrl('g')],
        help: Some(Help {
            keys: "^G",
            description: "search",
            hint: false,
        }),
    },
    Binding {
        action: Action::SelectAll,
        // Caught here, so the widget's Ctrl+A ("start of line") never runs;
        // Home still moves to the start of the line.
        keys: &[Key::ctrl('a')],
        help: Some(Help {
            keys: "^A",
            description: "select all",
            hint: false,
        }),
    },
    Binding {
        action: Action::CopySelection,
        // Instead of the widget's ^C, so the text also reaches the system
        // clipboard (the editor calls the widget's copy itself).
        keys: &[Key::ctrl('c')],
        help: Some(Help {
            keys: "^C",
            description: "copy selected text to clipboard",
            hint: false,
        }),
    },
    Binding {
        action: Action::CutSelection,
        keys: &[Key::ctrl('x')],
        help: Some(Help {
            keys: "^X",
            description: "cut selected text to clipboard",
            hint: false,
        }),
    },
    Binding {
        action: Action::Reload,
        keys: &[Key::plain(KeyCode::F(5))],
        help: Some(Help {
            keys: "F5",
            description: "reload",
            hint: false,
        }),
    },
    Binding {
        action: Action::ScrollTop,
        // Plain Home/End stay with the widget (start/end of the line).
        // ^T/^L work in every terminal; ^Home/^End are the usual keys but
        // some terminals (e.g. macOS Terminal.app) do not send them.
        keys: &[Key::ctrl('t'), Key::ctrl_code(KeyCode::Home)],
        help: Some(Help {
            keys: "^T/^L ^Home/^End",
            description: "top/bottom of file",
            hint: false,
        }),
    },
    Binding {
        action: Action::ScrollBottom,
        keys: &[Key::ctrl('l'), Key::ctrl_code(KeyCode::End)],
        // Described together with `ScrollTop`.
        help: None,
    },
];

/// Search bindings. Every other key edits the search field, so plain
/// characters (including j/k) are search text.
const SEARCH: &[Binding] = &[
    Binding {
        action: Action::SearchNext,
        keys: &[Key::plain(KeyCode::Enter), Key::plain(KeyCode::Down)],
        help: Some(Help {
            keys: "Enter/↓",
            description: "next",
            hint: true,
        }),
    },
    Binding {
        action: Action::SearchPrev,
        keys: &[Key::plain(KeyCode::Up)],
        help: Some(Help {
            keys: "↑",
            description: "prev",
            hint: false,
        }),
    },
    Binding {
        action: Action::SearchToggleMode,
        keys: &[Key::plain(KeyCode::Tab)],
        help: Some(Help {
            keys: "Tab",
            description: "mode",
            hint: false,
        }),
    },
    Binding {
        action: Action::SearchClose,
        keys: &[Key::plain(KeyCode::Esc)],
        help: Some(Help {
            keys: "Esc",
            description: "close",
            hint: true,
        }),
    },
    Binding {
        action: Action::Save,
        keys: &[Key::ctrl('s')],
        help: Some(Help {
            keys: "^S",
            description: "save",
            hint: false,
        }),
    },
];

/// Bindings of the "unsaved changes" popup. All other keys are ignored.
const CONFIRM_CLOSE: &[Binding] = &[
    Binding {
        action: Action::ConfirmSave,
        keys: &[Key::plain(KeyCode::Char('s'))],
        help: Some(Help {
            keys: "s",
            description: "save",
            hint: true,
        }),
    },
    Binding {
        action: Action::ConfirmDiscard,
        keys: &[Key::plain(KeyCode::Char('d'))],
        help: Some(Help {
            keys: "d",
            description: "discard",
            hint: true,
        }),
    },
    Binding {
        action: Action::ConfirmCancel,
        keys: &[Key::plain(KeyCode::Char('c'))],
        help: Some(Help {
            keys: "c",
            description: "cancel",
            hint: true,
        }),
    },
];

/// Bindings of the "Reload from disk?" popup. All other keys are ignored.
const CONFIRM_RELOAD: &[Binding] = &[
    Binding {
        action: Action::ConfirmReload,
        keys: &[Key::plain(KeyCode::Char('r'))],
        help: Some(Help {
            keys: "r",
            description: "reload",
            hint: true,
        }),
    },
    Binding {
        action: Action::ConfirmCancel,
        // Esc cancels too but is not part of the label.
        keys: &[Key::plain(KeyCode::Char('c')), Key::plain(KeyCode::Esc)],
        help: Some(Help {
            keys: "c",
            description: "cancel",
            hint: true,
        }),
    },
];

/// Bindings of the help page. All other keys are ignored.
const HELP: &[Binding] = &[
    Binding {
        action: Action::ScrollDown,
        keys: &[Key::any(KeyCode::Char('j')), Key::any(KeyCode::Down)],
        help: Some(Help {
            keys: "j/k ↑/↓",
            description: "scroll",
            hint: true,
        }),
    },
    Binding {
        action: Action::ScrollUp,
        keys: &[Key::any(KeyCode::Char('k')), Key::any(KeyCode::Up)],
        // Described together with `ScrollDown`.
        help: None,
    },
    Binding {
        action: Action::PageDown,
        keys: &[Key::any(KeyCode::PageDown)],
        help: Some(Help {
            keys: "PgUp/PgDn",
            description: "page",
            hint: false,
        }),
    },
    Binding {
        action: Action::PageUp,
        keys: &[Key::any(KeyCode::PageUp)],
        help: None,
    },
    Binding {
        action: Action::ScrollTop,
        keys: &[Key::any(KeyCode::Home)],
        help: Some(Help {
            keys: "Home/End",
            description: "top/bottom",
            hint: false,
        }),
    },
    Binding {
        action: Action::ScrollBottom,
        keys: &[Key::any(KeyCode::End)],
        help: None,
    },
    Binding {
        action: Action::HelpClose,
        keys: &[Key::any(KeyCode::Esc)],
        help: Some(Help {
            keys: "Esc",
            description: "close",
            hint: true,
        }),
    },
];

/// Display-only hints for keys the `ratatui-textarea` widget handles with its
/// default key map (see its README / `TextArea::input`). They must match the
/// widget's keys; nothing here changes how a key is handled.
const EDITOR_WIDGET_HINTS: &[Help] = &[
    // The widget's ^A ("start of line") is taken by `SelectAll`, and its ^E
    // ("end of line") is left out to keep the pair symmetric; Home/End do both.
    Help {
        keys: "Home/End",
        description: "start/end of line",
        hint: false,
    },
    Help {
        keys: "^U",
        description: "undo",
        hint: false,
    },
    Help {
        keys: "^R",
        description: "redo",
        hint: false,
    },
    Help {
        keys: "Shift+arrows",
        description: "select text",
        hint: false,
    },
    Help {
        keys: "^Y",
        description: "paste copied text (also in another file)",
        hint: false,
    },
    Help {
        keys: "^K",
        description: "delete to end of line",
        hint: false,
    },
    Help {
        keys: "^J",
        description: "delete to start of line",
        hint: false,
    },
];

/// The tables that make up `mode`, in help order (without the global
/// bindings). The viewer modes combine their own tables with
/// [`VIEWER_SHARED`].
fn tables(mode: Mode) -> &'static [&'static [Binding]] {
    match mode {
        Mode::ViewerList => &[
            LIST_MOVEMENT,
            VIEWER_OPEN,
            VIEWER_LIST,
            VIEWER_SHARED,
            VIEWER_QUIT,
        ],
        Mode::ViewerPreview => &[PREVIEW_MOVEMENT, VIEWER_OPEN, VIEWER_SHARED, VIEWER_QUIT],
        Mode::History => &[LIST_MOVEMENT, PLACES, HISTORY, VIEWER_QUIT],
        Mode::Bookmarks => &[LIST_MOVEMENT, PLACES, BOOKMARKS, VIEWER_QUIT],
        Mode::Editor => &[EDITOR],
        Mode::ConfirmClose => &[CONFIRM_CLOSE],
        Mode::Search => &[SEARCH],
        Mode::Help => &[HELP],
        Mode::ConfirmReload => &[CONFIRM_RELOAD],
        Mode::Filter => &[FILTER, INPUT_FIELD],
        Mode::NameInput => &[NAME_INPUT, INPUT_FIELD],
        Mode::ConfirmDelete => &[CONFIRM_DELETE],
        Mode::ConfirmQuit => &[CONFIRM_QUIT],
    }
}

/// The bindings of `mode` in help order (without the global bindings).
pub fn bindings(mode: Mode) -> impl Iterator<Item = &'static Binding> {
    tables(mode).iter().flat_map(|table| table.iter())
}

/// Display-only help entries of `mode` for keys handled by a widget.
pub fn widget_hints(mode: Mode) -> &'static [Help] {
    match mode {
        Mode::Editor => EDITOR_WIDGET_HINTS,
        Mode::ViewerList
        | Mode::ViewerPreview
        | Mode::ConfirmClose
        | Mode::Search
        | Mode::Help
        | Mode::ConfirmReload
        | Mode::Filter
        | Mode::History
        | Mode::Bookmarks
        | Mode::NameInput
        | Mode::ConfirmDelete
        | Mode::ConfirmQuit => &[],
    }
}

/// Global bindings whose help is shown in `mode` (all of them work in every
/// mode regardless).
fn advertised_globals(mode: Mode) -> &'static [Binding] {
    match mode {
        Mode::Help => &[],
        Mode::ViewerList
        | Mode::ViewerPreview
        | Mode::Editor
        | Mode::ConfirmClose
        | Mode::Search
        | Mode::ConfirmReload
        | Mode::Filter
        | Mode::History
        | Mode::Bookmarks
        | Mode::NameInput
        | Mode::ConfirmDelete
        | Mode::ConfirmQuit => GLOBAL,
    }
}

/// The action bound to `event` in `mode`, if any: the mode's own bindings
/// first, then the global bindings.
pub fn action_for(mode: Mode, event: &KeyEvent) -> Option<Action> {
    bindings(mode)
        .chain(GLOBAL)
        .find(|binding| binding.keys.iter().any(|key| key.matches(event)))
        .map(|binding| binding.action)
}

/// Whether the text widget would insert a line break for `event` (Enter with
/// any modifiers, Ctrl+M). Single-line fields such as the search field drop
/// these keys.
pub fn inserts_newline(event: &KeyEvent) -> bool {
    event.code == KeyCode::Enter || Key::ctrl('m').matches(event)
}

/// Help of the mode's table, then its widget hints (no globals).
fn own_help(mode: Mode) -> impl Iterator<Item = Help> {
    bindings(mode)
        .filter_map(|binding| binding.help)
        .chain(widget_hints(mode).iter().copied())
}

/// Everything shown for `mode`: its own help, then the advertised globals.
fn all_help(mode: Mode) -> impl Iterator<Item = Help> {
    own_help(mode).chain(
        advertised_globals(mode)
            .iter()
            .filter_map(|binding| binding.help),
    )
}

fn item(help: Help) -> HelpItem {
    (help.keys, help.description)
}

/// Every help entry of `mode` in table order, then widget hints, then the
/// global entries (F1). This is the content of the help page.
pub fn entries(mode: Mode) -> Vec<HelpItem> {
    all_help(mode).map(item).collect()
}

/// The entries of `mode` marked as `hint`, in the same order: the hint line.
pub fn hints(mode: Mode) -> Vec<HelpItem> {
    all_help(mode).filter(|h| h.hint).map(item).collect()
}

/// Extra hints of the file list while the clipboard holds entries
/// ("p paste here · Esc clear clipboard"), taken from its table.
pub fn clipboard_hints() -> Vec<HelpItem> {
    VIEWER_LIST
        .iter()
        .filter(|binding| CLIPBOARD_HINT_ACTIONS.contains(&binding.action))
        .filter_map(|binding| binding.help)
        .map(item)
        .collect()
}

/// Extra hint of the file list while a paste runs ("Esc cancel paste"):
/// the key of the clipboard's Esc binding, which then cancels.
pub fn transfer_hints() -> Vec<HelpItem> {
    VIEWER_LIST
        .iter()
        .filter(|binding| binding.action == Action::ClearClipboard)
        .filter_map(|binding| binding.help)
        .map(|help| (help.keys, CANCEL_PASTE))
        .collect()
}

/// The entries of the mode's own table and widget hints, without globals,
/// e.g. the choices listed in the confirmation popup.
pub fn own_entries(mode: Mode) -> Vec<HelpItem> {
    own_help(mode).map(item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn help_text(items: &[HelpItem]) -> String {
        items
            .iter()
            .map(|(keys, description)| format!("{keys} {description}"))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn plain(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn keys_map_to_actions() {
        let cases = [
            (KeyCode::Char('j'), Action::ScrollDown),
            (KeyCode::Down, Action::ScrollDown),
            (KeyCode::Char('k'), Action::ScrollUp),
            (KeyCode::Up, Action::ScrollUp),
            (KeyCode::Enter, Action::Open),
            (KeyCode::Backspace, Action::Parent),
            (KeyCode::Char('.'), Action::ToggleHidden),
            (KeyCode::Tab, Action::ToggleFocus),
            (KeyCode::F(5), Action::Refresh),
            (KeyCode::Char('q'), Action::Quit),
            (KeyCode::F(1), Action::ToggleHelp),
        ];
        for (code, action) in cases {
            assert_eq!(
                action_for(Mode::ViewerList, &plain(code)),
                Some(action),
                "{code:?}"
            );
        }
    }

    #[test]
    fn editor_ctrl_home_and_end_jump_but_plain_keys_stay_with_the_widget() {
        let ctrl_key = |code| KeyEvent::new(code, KeyModifiers::CONTROL);
        assert_eq!(
            action_for(Mode::Editor, &ctrl_key(KeyCode::Home)),
            Some(Action::ScrollTop)
        );
        assert_eq!(
            action_for(Mode::Editor, &ctrl_key(KeyCode::End)),
            Some(Action::ScrollBottom)
        );
        assert_eq!(
            action_for(Mode::Editor, &ctrl('t')),
            Some(Action::ScrollTop)
        );
        assert_eq!(
            action_for(Mode::Editor, &ctrl('l')),
            Some(Action::ScrollBottom)
        );
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::Home)), None);
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::End)), None);
    }

    #[test]
    fn viewer_ignores_modifiers() {
        for mode in VIEWER_MODES {
            assert_eq!(action_for(mode, &ctrl('q')), Some(Action::Quit));
        }
    }

    const VIEWER_MODES: [Mode; 2] = [Mode::ViewerList, Mode::ViewerPreview];

    #[test]
    fn both_panes_move_with_the_same_keys() {
        let cases = [
            (KeyCode::Char('j'), Action::ScrollDown),
            (KeyCode::Down, Action::ScrollDown),
            (KeyCode::Char('k'), Action::ScrollUp),
            (KeyCode::Up, Action::ScrollUp),
            (KeyCode::PageDown, Action::PageDown),
            (KeyCode::PageUp, Action::PageUp),
            (KeyCode::Home, Action::ScrollTop),
            (KeyCode::End, Action::ScrollBottom),
        ];
        for mode in VIEWER_MODES {
            for (code, action) in cases {
                assert_eq!(
                    action_for(mode, &plain(code)),
                    Some(action),
                    "{mode:?} {code:?}"
                );
            }
        }
    }

    #[test]
    fn backspace_only_works_in_the_list() {
        assert_eq!(
            action_for(Mode::ViewerList, &plain(KeyCode::Backspace)),
            Some(Action::Parent)
        );
        assert_eq!(
            action_for(Mode::ViewerPreview, &plain(KeyCode::Backspace)),
            None
        );
    }

    #[test]
    fn e_is_unbound_in_the_viewer() {
        // Enter opens files; 'e' no longer does.
        for mode in VIEWER_MODES {
            assert_eq!(
                action_for(mode, &plain(KeyCode::Char('e'))),
                None,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn dot_toggles_hidden_only_in_the_list() {
        let dot = plain(KeyCode::Char('.'));
        for &mode in MODES {
            let expected = (mode == Mode::ViewerList).then_some(Action::ToggleHidden);
            assert_eq!(action_for(mode, &dot), expected, "{mode:?}");
        }
        // Defined once, in the list table only.
        let defined = |table: &[Binding]| {
            table
                .iter()
                .filter(|b| b.action == Action::ToggleHidden)
                .count()
        };
        assert_eq!(defined(VIEWER_LIST), 1);
        assert_eq!(defined(VIEWER_SHARED), 0);
        assert_eq!(defined(GLOBAL), 0);
        assert!(entries(Mode::ViewerList).contains(&(".", "show/hide hidden")));
        assert!(!entries(Mode::ViewerPreview).contains(&(".", "show/hide hidden")));
        assert!(!hints(Mode::ViewerList).contains(&(".", "show/hide hidden")));
    }

    #[test]
    fn shared_viewer_keys_work_in_both_panes_but_not_globally() {
        let cases = [
            (KeyCode::Enter, Action::Open, VIEWER_OPEN),
            (KeyCode::Tab, Action::ToggleFocus, VIEWER_SHARED),
            (KeyCode::F(5), Action::Refresh, VIEWER_SHARED),
            (KeyCode::Char('t'), Action::OpenTerminal, VIEWER_SHARED),
            (KeyCode::Char('q'), Action::Quit, VIEWER_QUIT),
        ];
        for (code, action, table) in cases {
            for mode in VIEWER_MODES {
                assert_eq!(
                    action_for(mode, &plain(code)),
                    Some(action),
                    "{mode:?} {code:?}"
                );
            }
            // Defined once (in its shared table), never in `GLOBAL`.
            let defined = table.iter().filter(|b| b.action == action).count();
            assert_eq!(defined, 1, "{action:?}");
            assert!(GLOBAL.iter().all(|b| b.action != action), "{action:?}");
        }
    }

    #[test]
    fn t_opens_a_terminal_in_the_viewer_and_the_place_views_only() {
        let t = plain(KeyCode::Char('t'));
        for &mode in MODES {
            let expected = matches!(
                mode,
                Mode::ViewerList | Mode::ViewerPreview | Mode::History | Mode::Bookmarks
            )
            .then_some(Action::OpenTerminal);
            assert_eq!(action_for(mode, &t), expected, "{mode:?}");
            // Ctrl+T is the editor's "top of file", never a terminal.
            assert_ne!(
                action_for(
                    mode,
                    &KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)
                ),
                Some(Action::OpenTerminal),
                "{mode:?}"
            );
        }
        let defined = |table: &[Binding]| {
            table
                .iter()
                .filter(|b| b.action == Action::OpenTerminal)
                .count()
        };
        assert_eq!(defined(VIEWER_SHARED), 1);
        assert_eq!(defined(PLACES), 1);
        assert_eq!(defined(HISTORY), 0);
        assert_eq!(defined(BOOKMARKS), 0);
        assert_eq!(defined(GLOBAL), 0);
    }

    #[test]
    fn q_quits_in_the_viewer_and_the_place_views_only() {
        let q = plain(KeyCode::Char('q'));
        for &mode in MODES {
            let expected = matches!(
                mode,
                Mode::ViewerList | Mode::ViewerPreview | Mode::History | Mode::Bookmarks
            )
            .then_some(Action::Quit);
            assert_eq!(action_for(mode, &q), expected, "{mode:?}");
        }
    }

    #[test]
    fn capital_h_toggles_the_history_only_in_the_list_and_the_history() {
        // Shift is part of the character; caps lock sends no modifier.
        for event in [
            plain(KeyCode::Char('H')),
            KeyEvent::new(KeyCode::Char('H'), KeyModifiers::SHIFT),
        ] {
            for &mode in MODES {
                let expected = matches!(mode, Mode::ViewerList | Mode::History)
                    .then_some(Action::ToggleHistory);
                // Editor, search and filter field take it as text, the help
                // page and the popups ignore it.
                assert_eq!(action_for(mode, &event), expected, "{mode:?}");
            }
        }
        // Lowercase h is not bound anywhere.
        for &mode in MODES {
            assert_eq!(
                action_for(mode, &plain(KeyCode::Char('h'))),
                None,
                "{mode:?}"
            );
        }
        assert!(entries(Mode::ViewerList).contains(&("H", "recent places")));
        assert!(entries(Mode::History).contains(&("H", "close")));
        // The viewer hint line stays "q quit · F1 help".
        assert!(!hints(Mode::ViewerList).contains(&("H", "recent places")));
    }

    #[test]
    fn history_view_keys() {
        let cases = [
            (KeyCode::Enter, Some(Action::Open)),
            (KeyCode::Esc, Some(Action::Back)),
            (KeyCode::Char('/'), Some(Action::FilterStart)),
            (KeyCode::Char('j'), Some(Action::ScrollDown)),
            (KeyCode::Up, Some(Action::ScrollUp)),
            (KeyCode::PageDown, Some(Action::PageDown)),
            (KeyCode::Home, Some(Action::ScrollTop)),
            (KeyCode::End, Some(Action::ScrollBottom)),
            (KeyCode::Char('m'), Some(Action::ToggleBookmark)),
            // In the selected place, not in `cwd`.
            (KeyCode::Char('t'), Some(Action::OpenTerminal)),
            // Keys that act on files or on `cwd` do nothing here.
            (KeyCode::Backspace, None),
            (KeyCode::Char('.'), None),
            (KeyCode::Tab, None),
            (KeyCode::Char('e'), None),
            (KeyCode::F(5), None),
            // No direct switch to the bookmarks; history entries can't be
            // removed by hand.
            (KeyCode::Char('B'), None),
            (KeyCode::Char('d'), None),
        ];
        for (code, expected) in cases {
            assert_eq!(
                action_for(Mode::History, &plain(code)),
                expected,
                "{code:?}"
            );
        }
        assert_eq!(
            help_text(&entries(Mode::History)),
            "j/k ↑/↓ move · PgUp/PgDn page · Home/End first/last · Enter go to · \
             Esc back · / filter by path · t open terminal in selected place · H close · \
             m bookmark selected · q quit · F1 help"
        );
        // Esc in the normal list only clears the clipboard.
        assert_eq!(
            action_for(Mode::ViewerList, &plain(KeyCode::Esc)),
            Some(Action::ClearClipboard)
        );
    }

    #[test]
    fn bookmark_view_keys() {
        let cases = [
            (KeyCode::Enter, Some(Action::Open)),
            (KeyCode::Esc, Some(Action::Back)),
            (KeyCode::Char('/'), Some(Action::FilterStart)),
            (KeyCode::Char('d'), Some(Action::RemoveBookmark)),
            (KeyCode::Char('B'), Some(Action::ToggleBookmarks)),
            (KeyCode::Char('j'), Some(Action::ScrollDown)),
            (KeyCode::Down, Some(Action::ScrollDown)),
            (KeyCode::Char('k'), Some(Action::ScrollUp)),
            (KeyCode::PageUp, Some(Action::PageUp)),
            (KeyCode::Home, Some(Action::ScrollTop)),
            (KeyCode::End, Some(Action::ScrollBottom)),
            (KeyCode::Char('q'), Some(Action::Quit)),
            (KeyCode::F(1), Some(Action::ToggleHelp)),
            // Unbound on purpose (see the `BOOKMARKS` table).
            (KeyCode::Backspace, None),
            (KeyCode::Char('.'), None),
            (KeyCode::Tab, None),
            (KeyCode::Char('e'), None),
            (KeyCode::F(5), None),
            (KeyCode::Char('t'), Some(Action::OpenTerminal)),
            (KeyCode::Char('H'), None),
            (KeyCode::Char('m'), None),
        ];
        for (code, expected) in cases {
            assert_eq!(
                action_for(Mode::Bookmarks, &plain(code)),
                expected,
                "{code:?}"
            );
        }
        assert_eq!(
            help_text(&entries(Mode::Bookmarks)),
            "j/k ↑/↓ move · PgUp/PgDn page · Home/End first/last · Enter go to · \
             Esc back · / filter by path · t open terminal in selected place · d remove · \
             B close · q quit · F1 help"
        );
        assert_eq!(Mode::Bookmarks.title(), "Bookmarks");
    }

    #[test]
    fn bookmark_keys_work_only_where_intended() {
        let shift = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT);
        for &mode in MODES {
            let b = matches!(mode, Mode::ViewerList | Mode::Bookmarks)
                .then_some(Action::ToggleBookmarks);
            assert_eq!(
                action_for(mode, &plain(KeyCode::Char('B'))),
                b,
                "B {mode:?}"
            );
            assert_eq!(action_for(mode, &shift('B')), b, "Shift+B {mode:?}");
            let m =
                matches!(mode, Mode::ViewerList | Mode::History).then_some(Action::ToggleBookmark);
            assert_eq!(
                action_for(mode, &plain(KeyCode::Char('m'))),
                m,
                "m {mode:?}"
            );
            // 'd' is "discard" in the close popup, "delete" in the file
            // list, else only the bookmark view.
            let d = match mode {
                Mode::Bookmarks => Some(Action::RemoveBookmark),
                Mode::ConfirmClose => Some(Action::ConfirmDiscard),
                Mode::ViewerList => Some(Action::Delete),
                _ => None,
            };
            assert_eq!(
                action_for(mode, &plain(KeyCode::Char('d'))),
                d,
                "d {mode:?}"
            );
            // Lowercase b and capital M/D are not bound anywhere.
            for c in ['b', 'M', 'D'] {
                assert_eq!(
                    action_for(mode, &plain(KeyCode::Char(c))),
                    None,
                    "{c} {mode:?}"
                );
            }
        }
        // Editor, search, filter and name field get B/m/d as text: unbound
        // there.
        for mode in [
            Mode::Editor,
            Mode::Search,
            Mode::Filter,
            Mode::Help,
            Mode::NameInput,
        ] {
            for c in ['B', 'm', 'd'] {
                assert_eq!(
                    action_for(mode, &plain(KeyCode::Char(c))),
                    None,
                    "{c} {mode:?}"
                );
            }
        }
        assert!(entries(Mode::ViewerList).contains(&("B", "bookmarks")));
        assert!(entries(Mode::ViewerList).contains(&("m", "bookmark cwd")));
        assert!(entries(Mode::History).contains(&("m", "bookmark selected")));
        // The viewer hint line stays "q quit · F1 help".
        assert_eq!(hints(Mode::ViewerList), [("q", "quit"), ("F1", "help")]);
    }

    #[test]
    fn file_management_keys_work_only_in_the_file_list() {
        let cases = [
            ('n', Action::NewFile),
            ('N', Action::NewDir),
            ('r', Action::Rename),
            ('d', Action::Delete),
            ('c', Action::CopyMark),
            ('x', Action::CutMark),
            ('p', Action::Paste),
        ];
        for (c, action) in cases {
            for &mode in MODES {
                let found = action_for(mode, &plain(KeyCode::Char(c)));
                if mode == Mode::ViewerList {
                    assert_eq!(found, Some(action), "{c}");
                } else {
                    assert_ne!(found, Some(action), "{c} {mode:?}");
                }
            }
            // Not with Control or Alt.
            for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
                let event = KeyEvent::new(KeyCode::Char(c), modifiers);
                assert_eq!(action_for(Mode::ViewerList, &event), None, "{c}");
            }
            // Defined once, never in a shared or global table.
            let defined = VIEWER_LIST.iter().filter(|b| b.action == action).count();
            assert_eq!(defined, 1, "{action:?}");
            for table in [VIEWER_SHARED, VIEWER_QUIT, LIST_MOVEMENT, PLACES, GLOBAL] {
                assert!(table.iter().all(|b| b.action != action), "{action:?}");
            }
        }
        // Shift+N is 'N'.
        let shift_n = KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT);
        assert_eq!(action_for(Mode::ViewerList, &shift_n), Some(Action::NewDir));
        // On the help page, not in the hint line.
        for item in [
            ("n", "new file"),
            ("N", "new directory"),
            ("r", "rename"),
            ("d", "delete"),
            ("c", "mark for copy"),
            ("x", "mark for move"),
            ("p", "paste here"),
            ("Esc", "clear clipboard"),
        ] {
            assert!(entries(Mode::ViewerList).contains(&item), "{item:?}");
            assert!(!hints(Mode::ViewerList).contains(&item), "{item:?}");
        }
    }

    #[test]
    fn clipboard_hints_come_from_the_list_table() {
        assert_eq!(
            clipboard_hints(),
            [("p", "paste here"), ("Esc", "clear clipboard")]
        );
        // Esc clears only in the file list; elsewhere it keeps its meaning.
        for &mode in MODES {
            let found = action_for(mode, &plain(KeyCode::Esc));
            if mode == Mode::ViewerList {
                assert_eq!(found, Some(Action::ClearClipboard));
            } else {
                assert_ne!(found, Some(Action::ClearClipboard), "{mode:?}");
            }
        }
    }

    #[test]
    fn name_input_keys() {
        let cases = [
            (plain(KeyCode::Enter), Some(Action::NameSubmit)),
            (plain(KeyCode::Esc), Some(Action::NameCancel)),
            (ctrl('u'), Some(Action::ClearField)),
            (plain(KeyCode::F(1)), Some(Action::ToggleHelp)),
        ];
        for (event, action) in cases {
            assert_eq!(action_for(Mode::NameInput, &event), action, "{event:?}");
        }
        // Everything else is name text (or a cursor key for the widget).
        for code in [
            KeyCode::Char('n'),
            KeyCode::Char('r'),
            KeyCode::Char('d'),
            KeyCode::Char('q'),
            KeyCode::Char('j'),
            KeyCode::Char('/'),
            KeyCode::Char('.'),
            KeyCode::Backspace,
            KeyCode::Left,
            KeyCode::Home,
            KeyCode::F(5),
        ] {
            assert_eq!(action_for(Mode::NameInput, &plain(code)), None, "{code:?}");
        }
        assert_eq!(Mode::NameInput.title(), "Name input");
        // ^U is defined once, in the table shared by both fields.
        let clear = |table: &[Binding]| {
            table
                .iter()
                .filter(|b| b.action == Action::ClearField)
                .count()
        };
        assert_eq!(clear(INPUT_FIELD), 1);
        assert_eq!(clear(FILTER), 0);
        assert_eq!(clear(NAME_INPUT), 0);
    }

    #[test]
    fn confirm_delete_keys() {
        let cases = [
            (plain(KeyCode::Char('y')), Some(Action::DeleteConfirm)),
            (plain(KeyCode::Char('Y')), Some(Action::DeleteConfirm)),
            (
                KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT),
                Some(Action::DeleteConfirm),
            ),
            (plain(KeyCode::Char('n')), Some(Action::ConfirmCancel)),
            (plain(KeyCode::Char('N')), Some(Action::ConfirmCancel)),
            (plain(KeyCode::Esc), Some(Action::ConfirmCancel)),
            (plain(KeyCode::F(1)), Some(Action::ToggleHelp)),
            // Unbound: `App` cancels on these.
            (ctrl('y'), None),
            (plain(KeyCode::Enter), None),
            (plain(KeyCode::Char('d')), None),
            (plain(KeyCode::Char('x')), None),
        ];
        for (event, action) in cases {
            assert_eq!(action_for(Mode::ConfirmDelete, &event), action, "{event:?}");
        }
        assert_eq!(Mode::ConfirmDelete.title(), "Delete?");
    }

    #[test]
    fn confirm_quit_keys() {
        let cases = [
            (plain(KeyCode::Char('y')), Some(Action::QuitConfirm)),
            (plain(KeyCode::Char('Y')), Some(Action::QuitConfirm)),
            (plain(KeyCode::Char('n')), Some(Action::ConfirmCancel)),
            (plain(KeyCode::Esc), Some(Action::ConfirmCancel)),
            (plain(KeyCode::F(1)), Some(Action::ToggleHelp)),
            // Unbound: `App` cancels the question on these.
            (plain(KeyCode::Char('q')), None),
            (plain(KeyCode::Enter), None),
        ];
        for (event, action) in cases {
            assert_eq!(action_for(Mode::ConfirmQuit, &event), action, "{event:?}");
        }
        assert_eq!(Mode::ConfirmQuit.title(), "Quit?");
    }

    #[test]
    fn transfer_hint_uses_the_clear_clipboard_key() {
        assert_eq!(transfer_hints(), [("Esc", "cancel paste")]);
        assert_eq!(
            action_for(Mode::ViewerList, &plain(KeyCode::Esc)),
            Some(Action::ClearClipboard)
        );
    }

    #[test]
    fn viewer_hint_line_is_the_same_in_both_panes() {
        for mode in VIEWER_MODES {
            assert_eq!(hints(mode), [("q", "quit"), ("F1", "help")], "{mode:?}");
        }
    }

    #[test]
    fn unbound_keys_map_to_nothing() {
        for mode in VIEWER_MODES {
            for code in [KeyCode::Char('z'), KeyCode::Char('Q')] {
                assert_eq!(action_for(mode, &plain(code)), None, "{mode:?} {code:?}");
            }
        }
        // Esc only clears the clipboard in the list.
        assert_eq!(action_for(Mode::ViewerPreview, &plain(KeyCode::Esc)), None);
    }

    #[test]
    fn editor_save_needs_control() {
        assert_eq!(action_for(Mode::Editor, &ctrl('s')), Some(Action::Save));
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::Char('s'))), None);
        assert_eq!(
            action_for(Mode::Editor, &plain(KeyCode::Esc)),
            Some(Action::Close)
        );
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::Char('q'))), None);
    }

    #[test]
    fn widget_hints_are_not_bound() {
        // Home/End, undo/redo, paste, line deletion and selection must
        // reach the widget, so the editor keymap leaves them alone. ^C/^X
        // are bound: the editor copies to the system clipboard too.
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::Home)), None);
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::End)), None);
        assert_eq!(
            action_for(Mode::Editor, &ctrl('c')),
            Some(Action::CopySelection)
        );
        assert_eq!(
            action_for(Mode::Editor, &ctrl('x')),
            Some(Action::CutSelection)
        );
        for c in ['u', 'r', 'y', 'k', 'j'] {
            assert_eq!(action_for(Mode::Editor, &ctrl(c)), None, "^{c}");
        }
        for code in [KeyCode::Left, KeyCode::Right] {
            let shifted = KeyEvent::new(code, KeyModifiers::SHIFT);
            assert_eq!(action_for(Mode::Editor, &shifted), None, "{code:?}");
        }
    }

    #[test]
    fn widget_hint_labels_differ_from_binding_labels() {
        for &mode in MODES {
            let bound: Vec<&str> = bindings(mode)
                .chain(GLOBAL)
                .filter_map(|b| b.help.map(|h| h.keys))
                .collect();
            for hint in widget_hints(mode) {
                assert!(
                    !bound.contains(&hint.keys),
                    "{} is both bound and a widget hint in {mode:?}",
                    hint.keys
                );
            }
        }
    }

    #[test]
    fn confirm_keys() {
        let cases = [
            ('s', Action::ConfirmSave),
            ('d', Action::ConfirmDiscard),
            ('c', Action::ConfirmCancel),
        ];
        for (c, action) in cases {
            assert_eq!(
                action_for(Mode::ConfirmClose, &plain(KeyCode::Char(c))),
                Some(action)
            );
        }
        assert_eq!(action_for(Mode::ConfirmClose, &plain(KeyCode::Esc)), None);
        // Ctrl+S in the popup is not "s".
        assert_eq!(action_for(Mode::ConfirmClose, &ctrl('s')), None);
    }

    #[test]
    fn no_duplicate_keys_within_a_mode() {
        for &mode in MODES {
            // Global keys count as part of every mode.
            let keys: Vec<Key> = bindings(mode)
                .chain(GLOBAL)
                .flat_map(|b| b.keys.iter().copied())
                .collect();
            for (i, key) in keys.iter().enumerate() {
                assert!(
                    !keys[i + 1..].contains(key),
                    "{key:?} bound twice in {mode:?}"
                );
            }
        }
    }

    #[test]
    fn every_binding_has_keys_and_each_action_appears_once() {
        for &mode in MODES {
            let table: Vec<&Binding> = bindings(mode).chain(GLOBAL).collect();
            for (i, binding) in table.iter().enumerate() {
                assert!(!binding.keys.is_empty(), "{binding:?}");
                assert!(
                    table[i + 1..].iter().all(|b| b.action != binding.action),
                    "{:?} listed twice in {mode:?}",
                    binding.action
                );
            }
            assert!(!hints(mode).is_empty(), "no hints in {mode:?}");
        }
    }

    #[test]
    fn hint_lines() {
        let line = |mode| help_text(&hints(mode));
        assert_eq!(line(Mode::ViewerList), "q quit · F1 help");
        assert_eq!(line(Mode::ViewerPreview), "q quit · F1 help");
        assert_eq!(line(Mode::Editor), "^S save · Esc close · F1 help");
        assert_eq!(line(Mode::Search), "Enter/↓ next · Esc close · F1 help");
        assert_eq!(
            line(Mode::ConfirmClose),
            "s save · d discard · c cancel · F1 help"
        );
        assert_eq!(line(Mode::Help), "j/k ↑/↓ scroll · Esc close");
        assert_eq!(line(Mode::ConfirmReload), "r reload · c cancel · F1 help");
        assert_eq!(line(Mode::Filter), "Enter keep · Esc discard · F1 help");
        assert_eq!(line(Mode::NameInput), "Enter ok · Esc cancel · F1 help");
        assert_eq!(
            line(Mode::ConfirmDelete),
            "y delete · n/Esc cancel · F1 help"
        );
        assert_eq!(
            line(Mode::History),
            "Enter go to · Esc back · q quit · F1 help"
        );
        let bookmarks = line(Mode::Bookmarks);
        assert_eq!(
            bookmarks,
            "Enter go to · Esc back · d remove · q quit · F1 help"
        );
        // Leaves room for the file info at 80 columns.
        assert!(bookmarks.chars().count() <= 52, "{bookmarks}");
    }

    #[test]
    fn slash_starts_the_filter_only_in_the_list() {
        let slash = plain(KeyCode::Char('/'));
        for &mode in MODES {
            let expected = matches!(mode, Mode::ViewerList | Mode::History | Mode::Bookmarks)
                .then_some(Action::FilterStart);
            assert_eq!(action_for(mode, &slash), expected, "{mode:?}");
        }
        // Defined once for the files and once for the place views.
        let defined = |table: &[Binding]| {
            table
                .iter()
                .filter(|b| b.action == Action::FilterStart)
                .count()
        };
        assert_eq!(defined(VIEWER_LIST), 1);
        assert_eq!(defined(PLACES), 1);
        assert_eq!(defined(HISTORY), 0);
        assert_eq!(defined(BOOKMARKS), 0);
        assert_eq!(defined(VIEWER_SHARED), 0);
        assert_eq!(defined(GLOBAL), 0);
        assert_eq!(defined(FILTER), 0);
        assert!(entries(Mode::ViewerList).contains(&("/", "filter by name")));
        assert!(!entries(Mode::ViewerPreview).contains(&("/", "filter by name")));
        // The viewer hint line stays as it is.
        assert!(!hints(Mode::ViewerList).contains(&("/", "filter by name")));
    }

    #[test]
    fn filter_keys() {
        let cases = [
            (plain(KeyCode::Enter), Some(Action::FilterApply)),
            (plain(KeyCode::Esc), Some(Action::FilterCancel)),
            (plain(KeyCode::Down), Some(Action::ScrollDown)),
            (plain(KeyCode::Up), Some(Action::ScrollUp)),
            (plain(KeyCode::Tab), Some(Action::FilterToggleMode)),
            (ctrl('u'), Some(Action::ClearField)),
            (plain(KeyCode::F(1)), Some(Action::ToggleHelp)),
        ];
        for (event, action) in cases {
            assert_eq!(action_for(Mode::Filter, &event), action, "{event:?}");
        }
        // List keys are filter text here.
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('k'),
            KeyCode::Char('e'),
            KeyCode::Char('q'),
            KeyCode::Char('.'),
            KeyCode::Char('/'),
            KeyCode::Char('u'),
            KeyCode::Backspace,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageDown,
            KeyCode::F(5),
        ] {
            assert_eq!(action_for(Mode::Filter, &plain(code)), None, "{code:?}");
        }
        assert_eq!(Mode::Filter.title(), "Filter");
    }

    #[test]
    fn hints_are_exactly_the_marked_entries_in_table_order() {
        for &mode in MODES {
            let marked: Vec<HelpItem> = bindings(mode)
                .filter_map(|b| b.help)
                .chain(widget_hints(mode).iter().copied())
                .chain(advertised_globals(mode).iter().filter_map(|b| b.help))
                .filter(|h| h.hint)
                .map(item)
                .collect();
            assert_eq!(hints(mode), marked, "{mode:?}");
        }
    }

    #[test]
    fn help_page_lists_every_entry_plus_f1() {
        for &mode in MODES {
            let page = entries(mode);
            for help in bindings(mode).filter_map(|b| b.help) {
                assert!(page.contains(&item(help)), "{help:?} missing in {mode:?}");
            }
            for &help in widget_hints(mode) {
                assert!(page.contains(&item(help)), "{help:?} missing in {mode:?}");
            }
            let has_f1 = page.contains(&("F1", "help"));
            assert_eq!(has_f1, mode != Mode::Help, "{mode:?}");
        }
        assert_eq!(
            help_text(&entries(Mode::ViewerList)),
            "j/k ↑/↓ move · PgUp/PgDn page · Home/End first/last · Enter open dir / edit file · \
             Backspace up · . show/hide hidden · / filter by name · H recent places · \
             B bookmarks · m bookmark cwd · n new file · N new directory · r rename · \
             d delete · c mark for copy · x mark for move · p paste here · \
             Esc clear clipboard · Tab switch pane · F5 refresh · t open terminal in cwd · \
             q quit · F1 help"
        );
        assert_eq!(
            help_text(&entries(Mode::NameInput)),
            "Enter ok · Esc cancel · ^U clear · F1 help"
        );
        assert_eq!(
            help_text(&entries(Mode::ConfirmDelete)),
            "y delete · n/Esc cancel · F1 help"
        );
        assert_eq!(
            help_text(&entries(Mode::Filter)),
            "Enter keep · Esc discard · ↑/↓ move · Tab text/regex · ^U clear · F1 help"
        );
        assert_eq!(
            help_text(&entries(Mode::ViewerPreview)),
            "j/k ↑/↓ scroll · PgUp/PgDn page · Home/End top/bottom · \
             Enter open dir / edit file · Tab switch pane · F5 refresh · \
             t open terminal in cwd · q quit · F1 help"
        );
        assert_eq!(
            help_text(&entries(Mode::Editor)),
            "^S save · Esc close · ^G search · ^A select all · \
             ^C copy selected text to clipboard · ^X cut selected text to clipboard · F5 reload · \
             ^T/^L ^Home/^End top/bottom of file · Home/End start/end of line · ^U undo · ^R redo · \
             Shift+arrows select text · ^Y paste copied text (also in another file) · \
             ^K delete to end of line · ^J delete to start of line · F1 help"
        );
    }

    #[test]
    fn own_entries_leave_out_globals() {
        assert_eq!(
            help_text(&own_entries(Mode::ConfirmClose)),
            "s save · d discard · c cancel"
        );
        assert_eq!(
            help_text(&own_entries(Mode::ConfirmReload)),
            "r reload · c cancel"
        );
    }

    #[test]
    fn confirm_reload_keys() {
        let cases = [
            (plain(KeyCode::Char('r')), Some(Action::ConfirmReload)),
            (plain(KeyCode::Char('c')), Some(Action::ConfirmCancel)),
            (plain(KeyCode::Esc), Some(Action::ConfirmCancel)),
            (plain(KeyCode::Char('s')), None),
            (plain(KeyCode::Char('d')), None),
            (plain(KeyCode::Enter), None),
            (ctrl('r'), None),
            (plain(KeyCode::F(5)), None),
        ];
        for (event, action) in cases {
            assert_eq!(action_for(Mode::ConfirmReload, &event), action, "{event:?}");
        }
        assert_eq!(Mode::ConfirmReload.title(), "Reload from disk?");
    }

    #[test]
    fn f1_toggles_help_in_every_mode() {
        for &mode in MODES {
            assert_eq!(
                action_for(mode, &plain(KeyCode::F(1))),
                Some(Action::ToggleHelp),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn question_mark_is_not_a_help_key() {
        for &mode in MODES {
            assert_eq!(
                action_for(mode, &plain(KeyCode::Char('?'))),
                None,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn help_page_keys() {
        let cases = [
            (KeyCode::Char('j'), Action::ScrollDown),
            (KeyCode::Down, Action::ScrollDown),
            (KeyCode::Char('k'), Action::ScrollUp),
            (KeyCode::Up, Action::ScrollUp),
            (KeyCode::PageDown, Action::PageDown),
            (KeyCode::PageUp, Action::PageUp),
            (KeyCode::Home, Action::ScrollTop),
            (KeyCode::End, Action::ScrollBottom),
            (KeyCode::Esc, Action::HelpClose),
        ];
        for (code, action) in cases {
            assert_eq!(
                action_for(Mode::Help, &plain(code)),
                Some(action),
                "{code:?}"
            );
        }
        for code in [KeyCode::Char('q'), KeyCode::Enter, KeyCode::F(5)] {
            assert_eq!(action_for(Mode::Help, &plain(code)), None, "{code:?}");
        }
    }

    #[test]
    fn mode_titles() {
        assert_eq!(Mode::ViewerList.title(), "Viewer");
        assert_eq!(Mode::ViewerPreview.title(), "Preview");
        assert_eq!(Mode::Editor.title(), "Editor");
        assert_eq!(Mode::History.title(), "History");
        assert_eq!(Mode::Bookmarks.title(), "Bookmarks");
    }

    #[test]
    fn search_keys() {
        let cases = [
            (plain(KeyCode::Enter), Some(Action::SearchNext)),
            (plain(KeyCode::Down), Some(Action::SearchNext)),
            (plain(KeyCode::Up), Some(Action::SearchPrev)),
            (plain(KeyCode::Esc), Some(Action::SearchClose)),
            (plain(KeyCode::Tab), Some(Action::SearchToggleMode)),
            (ctrl('s'), Some(Action::Save)),
            // j/k are search text, not navigation.
            (plain(KeyCode::Char('j')), None),
            (plain(KeyCode::Char('k')), None),
            (plain(KeyCode::Char('s')), None),
            (plain(KeyCode::Backspace), None),
        ];
        for (event, action) in cases {
            assert_eq!(action_for(Mode::Search, &event), action, "{event:?}");
        }
    }

    #[test]
    fn ctrl_g_opens_search_only_in_the_editor() {
        assert_eq!(
            action_for(Mode::Editor, &ctrl('g')),
            Some(Action::OpenSearch)
        );
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::Char('g'))), None);
        for mode in [
            Mode::ViewerList,
            Mode::ViewerPreview,
            Mode::ConfirmClose,
            Mode::Search,
            Mode::Help,
        ] {
            assert_ne!(action_for(mode, &ctrl('g')), Some(Action::OpenSearch));
        }
    }

    #[test]
    fn tab_switches_panes_in_the_viewer_and_the_mode_in_search() {
        for mode in VIEWER_MODES {
            assert_eq!(
                action_for(mode, &plain(KeyCode::Tab)),
                Some(Action::ToggleFocus),
                "{mode:?}"
            );
        }
        assert_eq!(
            action_for(Mode::Search, &plain(KeyCode::Tab)),
            Some(Action::SearchToggleMode)
        );
        // In the editor Tab goes to the text widget; popups and the help page
        // ignore it.
        for mode in [
            Mode::Editor,
            Mode::ConfirmClose,
            Mode::ConfirmReload,
            Mode::Help,
        ] {
            assert_eq!(action_for(mode, &plain(KeyCode::Tab)), None, "{mode:?}");
        }
    }

    #[test]
    fn f5_refreshes_the_viewer_and_reloads_the_editor() {
        for mode in VIEWER_MODES {
            assert_eq!(
                action_for(mode, &plain(KeyCode::F(5))),
                Some(Action::Refresh)
            );
        }
        assert_eq!(
            action_for(Mode::Editor, &plain(KeyCode::F(5))),
            Some(Action::Reload)
        );
        for mode in [
            Mode::ConfirmClose,
            Mode::Search,
            Mode::Help,
            Mode::ConfirmReload,
        ] {
            assert_eq!(action_for(mode, &plain(KeyCode::F(5))), None, "{mode:?}");
        }
        // Other function keys stay unbound.
        assert_eq!(action_for(Mode::ViewerList, &plain(KeyCode::F(6))), None);
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::F(6))), None);
        // On the help pages, not in the hint lines.
        assert!(entries(Mode::ViewerList).contains(&("F5", "refresh")));
        assert!(!hints(Mode::ViewerList).contains(&("F5", "refresh")));
        assert!(entries(Mode::Editor).contains(&("F5", "reload")));
        assert!(!hints(Mode::Editor).contains(&("F5", "reload")));
    }

    #[test]
    fn ctrl_a_selects_all_only_in_the_editor() {
        assert_eq!(
            action_for(Mode::Editor, &ctrl('a')),
            Some(Action::SelectAll)
        );
        // Plain "a" is text; Home goes to the widget (start of line).
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::Char('a'))), None);
        assert_eq!(action_for(Mode::Editor, &plain(KeyCode::Home)), None);
        for &mode in MODES.iter().filter(|&&m| m != Mode::Editor) {
            assert_ne!(
                action_for(mode, &ctrl('a')),
                Some(Action::SelectAll),
                "{mode:?}"
            );
        }
        // In the search Ctrl+A goes to the search field; elsewhere it is
        // unbound.
        for mode in [
            Mode::ViewerList,
            Mode::ViewerPreview,
            Mode::Search,
            Mode::ConfirmClose,
            Mode::ConfirmReload,
            Mode::Help,
        ] {
            assert_eq!(action_for(mode, &ctrl('a')), None, "{mode:?}");
        }
        // On the help page, not in the hint line.
        assert!(entries(Mode::Editor).contains(&("^A", "select all")));
        assert!(!hints(Mode::Editor).contains(&("^A", "select all")));
    }
}
