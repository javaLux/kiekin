//! Application state and navigation logic. Deliberately free of any rendering
//! code so it can be tested without a terminal.

use std::borrow::Borrow;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::mem;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossterm::event::KeyEvent;
use ratatui::text::{Line, Span};
use walkdir::WalkDir;

use crate::bookmarks::{self, Bookmarks, Toggled};
use crate::clipboard::{self, Clipboard, Op};
use crate::config::{Behavior, Warning};
use crate::content;
use crate::editor::{Editor, EditorSettings, Outcome};
use crate::editor_io::LoadError;
use crate::fileinfo::{InfoState, format_size};
use crate::filename;
use crate::fileops::{self, DirContents, Kind};
use crate::filter::{FILTER_BOX_HEIGHT, Filter, filter_view};
use crate::gitstatus::{GitInfo, Tone};
use crate::gitstatus_io::{Done, Watch};
use crate::help::{self, HelpPage};
use crate::hexdump::hexdump;
use crate::history::{History, display_path};
use crate::keymap::{self, Action, Mode};
use crate::loader::{Loaded, Loader};
use crate::prompt::{DeleteQuestion, NameInput, Prompt, Purpose};
use crate::search::SearchMode;
use crate::statusbar::MessageKind;
use crate::sysclip::{self, Delivery};
use crate::terminal::{self, Platform, Poll};
use crate::theme;
use crate::transfer::{Event, Job, Progress, Transfer};

/// Maximum number of bytes read from a file for the preview.
pub const PREVIEW_LIMIT: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    /// Text content of a file (possibly truncated to `PREVIEW_LIMIT`).
    Text(String),
    /// Hexdump lines of a binary file (see `content::is_binary`), colored by
    /// byte class; built once when the preview is loaded, never per frame.
    Hex(Vec<Line<'static>>),
    /// Names of the entries of a directory (filtered like the list), and how
    /// many hidden entries were left out.
    Directory { names: Vec<String>, hidden: usize },
    /// FIFO, socket, device, …: never opened, reading could block or never end.
    NotRegularFile,
    /// The preview could not be produced.
    Error(String),
    /// Nothing is selected (the current directory is empty).
    Empty,
    /// Nothing is selected: the directory has entries, but the filter lets
    /// none of them through.
    NoSelection,
    /// Being read in the background (`loader.rs`), e.g. on a slow network
    /// share.
    Loading,
}

impl Preview {
    /// Number of scrollable lines. Messages (errors, "no preview", empty
    /// directory, nothing selected) have none.
    pub fn line_count(&self) -> usize {
        match self {
            // `str::lines`, like ratatui's `Text::raw`.
            Self::Text(text) => text.lines().count(),
            Self::Hex(lines) => lines.len(),
            Self::Directory { names, .. } => names.len(),
            Self::NotRegularFile
            | Self::Error(_)
            | Self::Empty
            | Self::NoSelection
            | Self::Loading => 0,
        }
    }

    /// Up to `count` lines starting at line `offset`, ready to draw. They
    /// borrow from the preview: no text is copied per frame.
    pub fn visible_lines(&self, offset: usize, count: usize) -> Vec<Line<'_>> {
        match self {
            Self::Text(text) => text
                .lines()
                .skip(offset)
                .take(count)
                .map(Line::raw)
                .collect(),
            Self::Hex(lines) => lines
                .iter()
                .skip(offset)
                .take(count)
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| Span::styled(span.content.as_ref(), span.style))
                        .collect()
                })
                .collect(),
            Self::Directory { names, .. } => names
                .iter()
                .skip(offset)
                .take(count)
                .map(|name| Line::raw(name.as_str()))
                .collect(),
            Self::NotRegularFile
            | Self::Error(_)
            | Self::Empty
            | Self::NoSelection
            | Self::Loading => Vec::new(),
        }
    }
}

/// The preview shows only the start of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Truncated {
    /// Bytes shown (`PREVIEW_LIMIT`).
    pub shown: u64,
    /// Size of the whole file.
    pub total: u64,
}

impl Truncated {
    /// Hint for the preview border, e.g. "first 64.0 KB of 2.3 MB".
    pub fn label(&self) -> String {
        format!(
            "first {} of {}",
            format_size(self.shown),
            format_size(self.total)
        )
    }
}

/// The viewer pane that gets the movement keys and has the highlighted
/// border. Tab switches between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The file list: movement keys change the selection.
    List,
    /// The preview: movement keys scroll it, the selection stays.
    Preview,
}

/// What is on screen and receives the keys.
#[derive(Debug)]
pub enum Screen {
    /// File tree, preview and status bar.
    Viewer,
    /// Full-screen editor for one file. The viewer state is kept untouched in
    /// the `App` meanwhile.
    Editor(Box<Editor>),
}

#[derive(Debug)]
pub struct App {
    pub cwd: PathBuf,
    /// All listed children of `cwd` (after the hidden-entries filter). The
    /// name filter never changes it; it only decides about `view`.
    pub entries: Vec<Entry>,
    /// Indices into `entries` of the entries shown in the list, i.e. those
    /// the name filter lets through (all of them without a filter). Only
    /// computed by `update_view`.
    view: Vec<usize>,
    /// Name filter of the list ("/"). Belongs to `cwd`: dropped when the
    /// directory changes, kept on refresh and when toggling hidden entries.
    pub filter: Option<Filter>,
    /// Text or regex filter; kept for the session (the filter text is not).
    pub filter_mode: SearchMode,
    /// Show entries whose name starts with a dot (toggled with "."). Kept
    /// for the whole session, across directory changes.
    pub show_hidden: bool,
    /// Number of hidden entries of `cwd` left out of `entries` (0 while
    /// `show_hidden` is on).
    pub hidden: usize,
    /// Index of the selected entry in the list as shown (`view`).
    pub selected: usize,
    pub preview: Preview,
    /// Set when `preview` shows only the start of the selected file.
    pub truncated: Option<Truncated>,
    /// Metadata of the selected entry for the status line.
    pub info: InfoState,
    /// Short message shown in the viewer status bar instead of the file info
    /// until the next key press; set through `show_info`/`show_error`.
    pub status_message: Option<StatusMessage>,
    pub screen: Screen,
    /// Help page shown on top of `screen`. While it is open it gets every
    /// key; `screen` stays untouched and is shown again when it closes.
    pub help: Option<HelpPage>,
    /// Terminal height in rows, for scrolling the help page and the preview
    /// by pages.
    viewport_height: u16,
    /// The viewer pane with the focus. Kept while the editor is open.
    pub focus: Focus,
    /// Index of the first preview line shown.
    pub preview_offset: usize,
    /// The file or directory `preview_offset` and `focus` belong to:
    /// reloading the same entry keeps both, another entry starts at the top
    /// with the focus back on the list.
    preview_path: Option<PathBuf>,
    /// Recently visited directories of the session (canonical `cwd`s,
    /// newest first), including the start directory. Recorded only in
    /// `App::new` and `change_dir`.
    history: History,
    /// Defaults from the configuration (`with_behavior`); `App::new` uses
    /// `Behavior::default()`.
    behavior: Behavior,
    /// Bookmarked directories ('m'), in the order they were added.
    bookmarks: Bookmarks,
    /// Where `bookmarks` are saved after every change.
    bookmark_file: BookmarkFile,
    /// `Some` while a place view (history 'H', bookmarks 'B') is open: the
    /// list fields (`entries`, `view`, `selected`, `filter`, `hidden`) then
    /// hold the places, and this holds the file list of `cwd` as it was, to
    /// be put back unchanged on Esc/H/B. All list logic (moving, filter,
    /// preview, drawing) thus works on the places without a copy.
    places: Option<PlacesView>,
    /// Home directory (canonical), shown as "~" in the place views.
    home: Option<PathBuf>,
    /// Open input of the file management: the name field below the list
    /// ('n', 'N', 'r') or the delete question ('d'). Only opened from the
    /// file list (not in a place view, the preview or the editor).
    pub prompt: Option<Prompt>,
    /// Entries marked with 'c' (copy) or 'x' (move), pasted into `cwd` with
    /// 'p'. Lasts across directory changes, place views and the editor;
    /// `None` when empty.
    pub clipboard: Option<Clipboard>,
    /// The paste running in the background ('p'), if any. While it runs the
    /// file management keys are blocked (one paste at a time).
    paste_job: Option<Box<PasteJob>>,
    /// Quit as soon as the running paste has ended ("Cancel and quit?").
    quit_after_paste: bool,
    /// The parked file list of a place view missed a reload after a paste;
    /// it is read again when the view closes.
    files_stale: bool,
    /// Reads preview and file info of the selection in the background.
    loader: Loader,
    /// How long a selection change waits for its preview before showing
    /// "loading…" (`PREVIEW_WAIT`).
    preview_wait: Duration,
    /// The user's terminal command ('t'); `None` uses the defaults.
    terminal: Option<terminal::Custom>,
    /// The terminal opened last, watched until it is clearly running.
    terminal_launch: Option<terminal::Pending>,
    /// Where text copied in the editor goes besides the yank buffer; `None`
    /// keeps it in kiekin (`App::new`, so tests never touch the real
    /// clipboard).
    system_clipboard: Option<SystemClipboard>,
    /// The editor's yank buffer (^C/^X/^K…) while no editor is open, so ^Y
    /// pastes it into the next file. Only in memory, for this session.
    yank: String,
    /// The clipboard program started last, watched for an early failure.
    clipboard_launch: Option<sysclip::Pending>,
    /// An OSC 52 sequence the main loop writes to the terminal
    /// (`take_terminal_output`).
    terminal_output: Option<String>,
    /// Git status of `cwd` for the file list frame; `None` while switched
    /// off (`App::new`, `git_status = false`).
    git: Option<GitView>,
    pub should_quit: bool,
}

/// The system clipboard for text copied in the editor (`with_system_clipboard`).
#[derive(Debug)]
struct SystemClipboard {
    /// The user's clipboard program (config `clipboard_command`); `None`
    /// tries the platform's defaults.
    command: Option<Vec<String>>,
}

/// Git status of `cwd`: the runs in the background and what is shown.
#[derive(Debug)]
struct GitView {
    watch: Watch,
    /// How long a new listing waits for its git status before going on
    /// without (the old status stays meanwhile if it is the same repository).
    wait: Duration,
    info: Option<GitInfo>,
}

/// How long a selection change waits for preview and file info before
/// showing "loading…": a local read is done long before, so nothing
/// flickers. The tests wait for every result, so they see what is read.
#[cfg(not(test))]
const PREVIEW_WAIT: Duration = Duration::from_millis(30);
#[cfg(test)]
const PREVIEW_WAIT: Duration = Duration::from_secs(10);

/// How often the main loop looks for a preview read in the background.
const PREVIEW_TICK: Duration = Duration::from_millis(50);

/// How often the main loop checks a just opened terminal or clipboard
/// program for an early failure.
const TERMINAL_TICK: Duration = Duration::from_millis(100);

/// A paste running in the background and what it has done so far; the
/// message at the end is built from it (`App::finish_paste`).
#[derive(Debug)]
struct PasteJob {
    transfer: Transfer,
    progress: Progress,
    /// The directory pasted into (`cwd` at the start).
    dest: PathBuf,
    started: Instant,
    /// Entries in the clipboard at the start.
    total: usize,
    /// Entries to move that were already in `dest` (not part of the job).
    here: usize,
    pasted: Vec<PathBuf>,
    failed: usize,
    first_failure: Option<(io::Error, String)>,
    /// Note about updated bookmarks, and whether saving them failed.
    places: String,
    places_failed: bool,
}

/// How often the main loop looks at a running paste.
const PASTE_TICK: Duration = Duration::from_millis(100);

/// A paste shows its progress only after this long, so short ones do not
/// flicker in the status bar.
const SHOW_PROGRESS_AFTER: Duration = Duration::from_millis(250);

/// Message for the file management keys while a paste runs.
const BUSY: &str = "Busy: paste in progress";

/// The question of 'q' while a paste runs.
pub const QUIT_QUESTION: &str = "Paste in progress. Cancel and quit? (y/N)";

/// A message in the viewer status bar; the kind picks the color (only
/// errors are red).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusMessage {
    pub text: String,
    pub kind: MessageKind,
}

/// Which places the list pane shows instead of the files of `cwd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Places {
    History,
    Bookmarks,
}

/// An open place view and the file list it replaced.
#[derive(Debug)]
struct PlacesView {
    kind: Places,
    files: SavedFiles,
}

/// Where the bookmarks are kept.
#[derive(Debug)]
enum BookmarkFile {
    /// Not saved; the text says why (shown when a change is not saved).
    SessionOnly(String),
    File(PathBuf),
}

/// The file list of `cwd`, parked while a place view is open.
#[derive(Debug)]
struct SavedFiles {
    entries: Vec<Entry>,
    view: Vec<usize>,
    selected: usize,
    filter: Option<Filter>,
    hidden: usize,
    preview_path: Option<PathBuf>,
    preview_offset: usize,
}

/// Terminal height assumed until the first `set_viewport_height`.
const DEFAULT_VIEWPORT_HEIGHT: u16 = 24;

/// Preview text of a history view without other places than `cwd`.
pub const NO_PLACES: &str = "(no other places yet)";

/// Preview text of an empty bookmark view.
pub const NO_BOOKMARKS: &str = "(no bookmarks yet – m adds this dir)";

impl App {
    /// The app at its start directory: the first directory that can be
    /// opened of `start` (configured `start_dir`, already expanded; `None`
    /// when not set), `home` (the user's home directory) and the directory
    /// from `current_dir`. A fallback shows a red message with the first
    /// reason, the one of the user's own setting if there is one.
    /// `current_dir` is only asked on the last fallback, so a deleted working
    /// directory does not matter when an earlier one works.
    pub fn at_start(
        start: Option<PathBuf>,
        home: Option<PathBuf>,
        current_dir: impl FnOnce() -> std::io::Result<PathBuf>,
    ) -> Result<Self> {
        let mut first_why = None;
        if let Some(start) = start {
            match Self::open_start("Start", Some(start)) {
                Ok(app) => return Ok(app),
                Err(why) => first_why = Some(why),
            }
        }
        let app = match Self::open_start("Home", home) {
            Ok(app) => app,
            Err(why) => {
                first_why.get_or_insert(why);
                let dir = current_dir().context("cannot determine the current directory")?;
                Self::new(dir)?
            }
        };
        Ok(match first_why {
            Some(why) => {
                let mut app = app;
                app.show_error(format!("{why}, started in {}", app.cwd.display()));
                app
            }
            None => app,
        })
    }

    /// The app in `dir`, the `what` ("Start", "Home") directory, or the
    /// reason why it cannot be used, e.g. "Home directory not available (…)".
    fn open_start(what: &str, dir: Option<PathBuf>) -> Result<Self, String> {
        match dir {
            None => Err(format!("{what} directory unknown")),
            Some(dir) if !dir.is_dir() => Err(format!(
                "{what} directory not available ({})",
                dir.display()
            )),
            Some(dir) => Self::new(&dir)
                .map_err(|err| format!("Cannot open {} directory: {err:#}", what.to_lowercase())),
        }
    }

    pub fn new(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        let cwd = dir
            .canonicalize()
            .with_context(|| format!("cannot resolve directory {}", dir.display()))?;
        let show_hidden = false;
        let listing = load_entries(&cwd, show_hidden)?;
        let mut app = Self {
            cwd,
            entries: Vec::new(),
            view: Vec::new(),
            filter: None,
            filter_mode: SearchMode::default(),
            show_hidden,
            hidden: 0,
            selected: 0,
            preview: Preview::Empty,
            truncated: None,
            info: InfoState::None,
            status_message: None,
            screen: Screen::Viewer,
            help: None,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            focus: Focus::List,
            preview_offset: 0,
            preview_path: None,
            history: History::default(),
            behavior: Behavior::default(),
            bookmarks: Bookmarks::default(),
            bookmark_file: BookmarkFile::SessionOnly("no bookmark file".to_string()),
            places: None,
            // Canonical like the recorded places, so "~" also works when the
            // home path contains a symlink.
            home: std::env::home_dir().map(|home| home.canonicalize().unwrap_or(home)),
            prompt: None,
            clipboard: None,
            paste_job: None,
            quit_after_paste: false,
            files_stale: false,
            loader: Loader::default(),
            preview_wait: PREVIEW_WAIT,
            terminal: None,
            terminal_launch: None,
            system_clipboard: None,
            yank: String::new(),
            clipboard_launch: None,
            terminal_output: None,
            git: None,
            should_quit: false,
        };
        // The start directory is a visited place too, so the way back to
        // it is in the history after the first change.
        app.history.record(&app.cwd);
        app.set_listing(listing);
        app.refresh_preview();
        Ok(app)
    }

    /// Uses the configured defaults: dotfiles listed from the start, the
    /// history size, the tab width of the preview and the editor settings.
    /// The places already visited (the start directory) stay in the history.
    pub fn with_behavior(mut self, behavior: Behavior) -> Self {
        self.behavior = behavior;
        let mut history = History::with_limit(behavior.history_size);
        for place in self.history.iter().rev() {
            history.record(place);
        }
        self.history = history;
        if behavior.show_hidden != self.show_hidden {
            self.show_hidden = behavior.show_hidden;
            match load_entries(&self.cwd, self.show_hidden) {
                Ok(listing) => {
                    self.set_listing(listing);
                    self.selected = 0;
                }
                Err(err) => self.fall_back_to_ancestor(&err),
            }
        }
        // The text preview depends on the tab width.
        self.refresh_preview();
        self
    }

    /// Uses `custom` to open terminals ('t'), from `KIEKIN_TERMINAL` or the
    /// configuration; `None` tries the platform's defaults.
    pub fn with_terminal(mut self, custom: Option<terminal::Custom>) -> Self {
        self.terminal = custom;
        self
    }

    /// Sends text copied in the editor (^C/^X) to the system clipboard as
    /// `[behavior] clipboard` says, with `command` (config
    /// `clipboard_command`) or the platform's defaults. Without this call
    /// copied text stays in kiekin.
    pub fn with_system_clipboard(mut self, command: Option<Vec<String>>) -> Self {
        self.system_clipboard = Some(SystemClipboard { command });
        self
    }

    /// The OSC 52 sequence to write to the terminal, once.
    pub fn take_terminal_output(&mut self) -> Option<String> {
        self.terminal_output.take()
    }

    /// Shows the git status of `cwd` in the file list frame, read by
    /// `watch` whenever the list is read anew; a new listing waits up to
    /// `wait` for it. Without this call no git status is shown.
    pub fn with_git(mut self, watch: Watch, wait: Duration) -> Self {
        self.git = Some(GitView {
            watch,
            wait,
            info: None,
        });
        self.request_git();
        self
    }

    /// Asks for the git status of `cwd`. Until it is there the old one
    /// stays if `cwd` is still in its working tree, so moving around in a
    /// repository does not flicker; elsewhere nothing is shown.
    fn request_git(&mut self) {
        let Some(git) = &mut self.git else {
            return;
        };
        let same_repo = matches!(
            &git.info,
            Some(GitInfo::Repo(status)) if self.cwd.starts_with(&status.root)
        );
        if !same_repo {
            git.info = None;
        }
        git.watch.request(&self.cwd);
        if let Some(done) = git.watch.wait_for_latest(git.wait) {
            self.apply_git(done);
        }
    }

    /// Takes over a git status if it is the one of `cwd`.
    fn apply_git(&mut self, done: Done) {
        if let Some(git) = &mut self.git
            && done.dir == self.cwd
        {
            git.info = done.info;
        }
    }

    /// The git status label for the file list frame, at most `width` cells,
    /// and its tone; `None` outside a repository, while switched off or
    /// when it does not fit.
    pub fn git_label(&self, width: usize) -> Option<(String, Tone)> {
        let info = self.git.as_ref()?.info.as_ref()?;
        let label = info.label(self.behavior.git_symbols, width)?;
        Some((label, info.tone()))
    }

    /// Shows the first configuration warning in the status bar, e.g.
    /// "Config (+2 more): [theme] text.fg: unknown color \"blu\"", in place
    /// of a startup message (home fallback, bookmark file). That message is
    /// counted in "+N more" and returned, so the caller can report it with
    /// the other warnings; the config warning wins because it points at the
    /// user's own file, while the fallback directory shows in the list title.
    pub fn with_config_warnings(mut self, warnings: &[Warning]) -> (Self, Option<String>) {
        let Some(first) = warnings.first() else {
            return (self, None);
        };
        let displaced = self.status_message.take().map(|message| message.text);
        let more = warnings.len() - 1 + usize::from(displaced.is_some());
        self.show_error(config_message(first, more));
        (self, displaced)
    }

    /// Loads the bookmarks from `file` and saves every change there. Without
    /// a file (no configuration directory) they last for the session only.
    /// Problems are shown as the start message. A file that exists but
    /// cannot be read is never written, so it cannot be replaced by a list
    /// that does not know its content.
    pub fn with_bookmark_file(mut self, file: Option<PathBuf>) -> Self {
        let Some(file) = file else {
            self.bookmark_file = BookmarkFile::SessionOnly("no config directory".to_string());
            self.show_error("No config directory, bookmarks are not saved".into());
            return self;
        };
        match bookmarks::load(&file) {
            Ok((bookmarks, skipped)) => {
                self.bookmarks = bookmarks;
                self.bookmark_file = BookmarkFile::File(file);
                if skipped > 0 {
                    let lines = if skipped == 1 { "line" } else { "lines" };
                    self.show_error(format!("Bookmarks: skipped {skipped} unreadable {lines}"));
                }
            }
            Err(err) => {
                self.bookmark_file =
                    BookmarkFile::SessionOnly("bookmark file could not be read".to_string());
                self.show_error(format!("Cannot read bookmarks: {err:#}"));
            }
        }
        self
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.view
            .get(self.selected)
            .and_then(|&index| self.entries.get(index))
    }

    fn selected_path(&self) -> Option<PathBuf> {
        self.selected_entry().map(|entry| entry.path.clone())
    }

    /// The entries shown in the list, in order (all of `entries` without a
    /// filter).
    pub fn visible_entries(&self) -> impl Iterator<Item = &Entry> {
        self.view
            .iter()
            .filter_map(|&index| self.entries.get(index))
    }

    /// Number of entries shown in the list.
    pub fn visible_len(&self) -> usize {
        self.view.len()
    }

    fn visible(&self) -> Vec<&Entry> {
        self.visible_entries().collect()
    }

    /// Remembers the terminal height (called before every draw).
    pub fn set_viewport_height(&mut self, height: u16) {
        self.viewport_height = height;
    }

    /// The keymap mode of what is on screen below a possible help page.
    pub fn current_mode(&self) -> Mode {
        match &self.screen {
            Screen::Viewer => match self.focus {
                _ if matches!(self.prompt, Some(Prompt::Name(_))) => Mode::NameInput,
                _ if matches!(self.prompt, Some(Prompt::ConfirmDelete(_))) => Mode::ConfirmDelete,
                _ if matches!(self.prompt, Some(Prompt::ConfirmQuit)) => Mode::ConfirmQuit,
                Focus::List if self.filter.as_ref().is_some_and(Filter::is_editing) => Mode::Filter,
                // The place views keep the focus on the list (Tab is
                // unbound there); checked first to be safe.
                _ if self.places_open() == Some(Places::History) => Mode::History,
                _ if self.places_open() == Some(Places::Bookmarks) => Mode::Bookmarks,
                Focus::List => Mode::ViewerList,
                Focus::Preview => Mode::ViewerPreview,
            },
            Screen::Editor(editor) => editor.keymap_mode(),
        }
    }

    /// Dispatches a key press. An open help page takes every key. Otherwise
    /// the global help key (F1) opens the help of the current mode before
    /// anything else sees it; all other keys go to the current screen: in the
    /// viewer they are translated via the viewer keymap (unbound keys are
    /// ignored), in the editor they go to the editor.
    pub fn handle_key(&mut self, key: impl Into<KeyEvent>) {
        let key = key.into();
        if let Some(help) = &mut self.help {
            match keymap::action_for(Mode::Help, &key) {
                Some(Action::ToggleHelp | Action::HelpClose) => self.help = None,
                Some(action) => help.scroll(action, help::visible_rows(self.viewport_height)),
                None => {}
            }
            return;
        }
        let mode = self.current_mode();
        if keymap::action_for(mode, &key) == Some(Action::ToggleHelp) {
            self.help = Some(HelpPage::new(mode));
            return;
        }
        match &mut self.screen {
            Screen::Viewer => {
                self.status_message = None;
                match keymap::action_for(mode, &key) {
                    Some(action) => self.apply(action),
                    // Unbound keys are filter text while the field is open.
                    None if mode == Mode::Filter => self.filter_input(key),
                    None if mode == Mode::NameInput => {
                        if let Some(Prompt::Name(input)) = &mut self.prompt {
                            input.input(key);
                        }
                    }
                    // Only 'y' deletes; any other key just closes the
                    // question.
                    None if mode == Mode::ConfirmDelete || mode == Mode::ConfirmQuit => {
                        self.prompt = None;
                    }
                    None => {}
                }
            }
            Screen::Editor(editor) => {
                let outcome = editor.handle_key(key);
                if let Some(text) = editor.take_copied() {
                    self.copy_to_system(&text);
                }
                if outcome == Outcome::Close {
                    self.close_editor();
                }
            }
        }
    }

    /// Sends text copied in the editor to the system clipboard, as
    /// `[behavior] clipboard` says. Success is silent (like the copy
    /// itself); a failure shows in the editor.
    fn copy_to_system(&mut self, text: &str) {
        let Some(system) = &self.system_clipboard else {
            return;
        };
        let delivery = sysclip::copy(self.behavior.clipboard, system.command.as_deref(), text);
        match delivery {
            Ok(Delivery::Nothing) => {}
            Ok(Delivery::Command(pending)) => self.clipboard_launch = Some(pending),
            Ok(Delivery::Terminal(sequence)) => self.terminal_output = Some(sequence),
            Err(message) => self.show_clipboard_error(message),
        }
    }

    /// A clipboard failure in the editor if it is open, else in the status
    /// bar.
    fn show_clipboard_error(&mut self, message: String) {
        match &mut self.screen {
            Screen::Editor(editor) => editor.show_error(&message),
            Screen::Viewer => self.show_error(message),
        }
    }

    /// Applies a viewer action. Editor actions are handled by the editor.
    pub fn apply(&mut self, action: Action) {
        match action {
            // A running paste asks first ("Cancel and quit?").
            Action::Quit if self.paste_job.is_some() => self.prompt = Some(Prompt::ConfirmQuit),
            Action::Quit => self.should_quit = true,
            Action::QuitConfirm => {
                self.prompt = None;
                match &self.paste_job {
                    // Quits once the thread has cleaned up (`finish_paste`).
                    Some(job) => {
                        job.transfer.cancel();
                        self.quit_after_paste = true;
                        self.show_info("Cancelling paste…".into());
                    }
                    // Ended while the question was open.
                    None => self.should_quit = true,
                }
            }
            Action::ToggleFocus => {
                self.focus = match self.focus {
                    Focus::List => Focus::Preview,
                    Focus::Preview => Focus::List,
                };
            }
            Action::Open if self.places_open().is_some() => self.go_to_place(),
            Action::Open => self.open(),
            Action::ToggleHistory => self.toggle_places(Places::History),
            Action::ToggleBookmarks => self.toggle_places(Places::Bookmarks),
            Action::ToggleBookmark => self.toggle_bookmark(),
            Action::RemoveBookmark => self.remove_bookmark(),
            // Esc in a place view: first the filter, then the view.
            Action::Back if self.filter.is_some() => self.cancel_filter(),
            Action::Back => self.close_places(),
            Action::Parent => self.parent(),
            Action::Refresh => self.refresh(),
            Action::OpenTerminal => self.open_terminal(),
            Action::ToggleHidden => self.toggle_hidden(),
            Action::FilterStart => self.start_filter(),
            Action::FilterApply => self.apply_filter(),
            Action::FilterCancel => self.cancel_filter(),
            Action::ClearField => {
                if let Some(Prompt::Name(input)) = &mut self.prompt {
                    input.clear();
                } else if let Some(filter) = &mut self.filter {
                    filter.clear();
                    self.update_view(None);
                }
            }
            Action::NewFile => self.start_name_input(Purpose::NewFile),
            Action::NewDir => self.start_name_input(Purpose::NewDir),
            Action::Rename => {
                if let Some(entry) = self.selected_entry() {
                    let from = entry.path.clone();
                    self.start_name_input(Purpose::Rename { from });
                }
            }
            Action::Delete => self.start_delete(),
            Action::NameSubmit => self.submit_name(),
            // Esc in the name field or the question: back to the list,
            // nothing else changes.
            Action::NameCancel | Action::ConfirmCancel => self.prompt = None,
            Action::DeleteConfirm => {
                // Only what the question showed: a directory that was empty
                // then and has contents now fails with "directory not empty".
                if let Some(Prompt::ConfirmDelete(question)) = self.prompt.take() {
                    let contents = if question.contents.is_some() {
                        DirContents::Delete
                    } else {
                        DirContents::Keep
                    };
                    self.delete(&question.path, &question.name, contents);
                }
            }
            Action::CopyMark => self.mark(Op::Copy),
            Action::CutMark => self.mark(Op::Cut),
            Action::Paste => self.paste(),
            Action::ClearClipboard if self.paste_job.is_some() => {
                if let Some(job) = &self.paste_job {
                    job.transfer.cancel();
                }
                self.show_info("Cancelling paste…".into());
            }
            Action::ClearClipboard => {
                if self.clipboard.take().is_some() {
                    self.show_info("Clipboard cleared".into());
                }
            }
            Action::FilterToggleMode => {
                if let Some(filter) = &mut self.filter {
                    filter.toggle_mode();
                    self.filter_mode = filter.mode();
                    self.update_view(None);
                }
            }
            Action::ScrollDown
            | Action::ScrollUp
            | Action::PageDown
            | Action::PageUp
            | Action::ScrollTop
            | Action::ScrollBottom => match self.focus {
                Focus::List => self.move_selection(action),
                Focus::Preview => self.scroll_preview(action),
            },
            Action::Save
            | Action::Close
            | Action::ConfirmSave
            | Action::ConfirmDiscard
            | Action::OpenSearch
            | Action::SelectAll
            | Action::CopySelection
            | Action::CutSelection
            | Action::Reload
            | Action::ConfirmReload
            | Action::SearchNext
            | Action::SearchPrev
            | Action::SearchClose
            | Action::SearchToggleMode
            | Action::ToggleHelp
            | Action::HelpClose => {}
        }
    }

    /// Moves the selection by a line, a page of visible list rows, or to the
    /// first/last entry of the list as shown.
    fn move_selection(&mut self, action: Action) {
        let page = list_visible_rows(self.viewport_height, self.bottom_box_shown());
        if let Some(target) = step(self.selected, action, page) {
            self.select(target.min(self.visible_len().saturating_sub(1)));
        }
    }

    /// Opens the filter field ("/"). An applied filter is edited again with
    /// its text; a new one starts empty in the session's mode and remembers
    /// the current selection for Esc.
    fn start_filter(&mut self) {
        match &mut self.filter {
            Some(filter) => filter.edit(),
            None => self.filter = Some(Filter::new(self.filter_mode, self.selected_path())),
        }
    }

    /// Enter in the filter field: the filter stays applied and the list keys
    /// work again. An invalid regex keeps the field open (the text would not
    /// match the filter in effect); an empty field removes the filter.
    fn apply_filter(&mut self) {
        let Some(filter) = &mut self.filter else {
            return;
        };
        if !filter.is_valid() {
            return;
        }
        if filter.is_active() {
            filter.stop_editing();
        } else {
            self.filter = None;
            self.update_view(None);
        }
    }

    /// Esc in the filter field: drops the filter, shows the full list and
    /// selects the entry that was selected when the filter was opened (or
    /// keeps the current one if that entry is gone).
    fn cancel_filter(&mut self) {
        if let Some(filter) = self.filter.take() {
            self.update_view(filter.restore().cloned());
        }
    }

    /// Passes an unbound key to the filter field and filters again if the
    /// text changed.
    fn filter_input(&mut self, key: KeyEvent) {
        if let Some(filter) = &mut self.filter
            && filter.input(key)
        {
            self.update_view(None);
        }
    }

    /// Applies the name filter to `entries` again after the filter changed.
    /// The selection goes to `prefer` if it is listed, else stays on the
    /// selected entry if it is still listed, else the first entry. The
    /// preview is only reloaded if the selected entry changed.
    fn update_view(&mut self, prefer: Option<PathBuf>) {
        let current = self.selected_path();
        self.view = filter_view(&self.entries, self.filter.as_ref());
        let index = [prefer.as_deref(), current.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|path| self.visible_entries().position(|e| e.path == path))
            .unwrap_or(0);
        self.selected = index;
        if self.selected_path() != current {
            self.refresh_preview();
        }
    }

    /// Selects entry `index` and reloads the preview, if it changed.
    fn select(&mut self, index: usize) {
        if index != self.selected {
            self.selected = index;
            self.refresh_preview();
        }
    }

    /// Scrolls the preview by a line, a page or to its top/bottom, never past
    /// the point where its last line is at the bottom of the pane.
    fn scroll_preview(&mut self, action: Action) {
        let visible = pane_visible_rows(self.viewport_height);
        if let Some(offset) = scrolled(
            self.preview_offset,
            action,
            self.preview.line_count(),
            visible,
        ) {
            self.preview_offset = offset;
        }
    }

    /// Opens the selected file in the editor, or explains in the status bar
    /// why it cannot be edited.
    fn open_editor(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let result = if entry.is_dir {
            Err(LoadError::Directory)
        } else {
            Editor::open_with(&entry.path, EditorSettings::from(&self.behavior))
        };
        match result {
            Ok(mut editor) => {
                // Text copied in another file can be pasted here with ^Y.
                editor.textarea.set_yank_text(self.yank.as_str());
                self.screen = Screen::Editor(Box::new(editor));
            }
            Err(err) => {
                self.show_error(format!("Cannot edit file ({})", err.reason()));
            }
        }
    }

    /// Whether a box (filter or name field) takes rows below the file list.
    pub fn bottom_box_shown(&self) -> bool {
        self.filter.is_some() || matches!(self.prompt, Some(Prompt::Name(_)))
    }

    /// Whether the file management keys act: the files of `cwd` are listed
    /// with the focus on the list and nothing else is open. The keymap only
    /// binds them there; this guards `apply` called directly.
    fn files_editable(&self) -> bool {
        matches!(self.screen, Screen::Viewer)
            && self.places.is_none()
            && self.focus == Focus::List
            && self.prompt.is_none()
    }

    /// `files_editable` and no paste running; a key that would act while a
    /// paste runs says "Busy" instead.
    fn file_ops_ready(&mut self) -> bool {
        if !self.files_editable() {
            return false;
        }
        if self.paste_job.is_some() {
            self.show_error(BUSY.into());
            return false;
        }
        true
    }

    /// 'n', 'N', 'r': opens the name field below the list (for 'r' holding
    /// the current name).
    fn start_name_input(&mut self, purpose: Purpose) {
        if !self.file_ops_ready() {
            return;
        }
        let input = match purpose {
            Purpose::Rename { from } => NameInput::rename(&from),
            purpose => NameInput::new(purpose),
        };
        self.prompt = Some(Prompt::Name(Box::new(input)));
    }

    /// 'd': asks "Delete …? (y/N)" for the selected entry (for a directory
    /// with contents also how many entries go with it), or deletes it at
    /// once, with all contents, if `confirm_delete` is off.
    fn start_delete(&mut self) {
        if !self.file_ops_ready() {
            return;
        }
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        if !self.behavior.confirm_delete {
            self.delete(&entry.path, &entry.name, DirContents::Delete);
            return;
        }
        let question = fileops::kind_of(&entry.path).and_then(|kind| {
            let contents = match kind {
                Kind::Dir => {
                    let count = fileops::count_entries(&entry.path, fileops::COUNT_LIMIT)?;
                    (!count.is_empty()).then_some(count)
                }
                Kind::File | Kind::Link => None,
            };
            Ok(DeleteQuestion {
                path: entry.path.clone(),
                name: entry.name.clone(),
                kind,
                contents,
            })
        });
        match question {
            Ok(question) => self.prompt = Some(Prompt::ConfirmDelete(question)),
            Err(err) => self.report_failure("Delete", &err, &entry.name),
        }
    }

    /// Deletes `path` (shown as `name`), a directory with its contents only
    /// for `DirContents::Delete`. The list is read again; the selection
    /// stays at the same position, so the next entry moves up into it (the
    /// previous one for the last entry). A directory that failed half-way
    /// and is still there may have lost part of its contents; the message
    /// says so.
    fn delete(&mut self, path: &Path, name: &str, contents: DirContents) {
        match fileops::delete(path, contents) {
            Ok(kind) => {
                self.edit_clipboard(|clip| clip.remove_below(path));
                self.refresh();
                self.show_info(format!("Deleted {} '{name}'", kind.label()));
            }
            Err(err) => {
                let partly = contents == DirContents::Delete
                    && matches!(fileops::kind_of(path), Ok(Kind::Dir));
                let shown = if partly {
                    format!("{name} (may be partly deleted)")
                } else {
                    name.to_string()
                };
                self.report_failure("Delete", &err, &shown);
            }
        }
    }

    /// Enter in the name field: checks the name, then creates or renames.
    /// On success the field closes and the new entry is selected. A name
    /// the check rejects, or an error such as "already exists", keeps the
    /// field open to correct it; an entry or directory that vanished
    /// closes it. New files and directories may be several names
    /// (`create_entries`).
    fn submit_name(&mut self) {
        let Some(Prompt::Name(input)) = &self.prompt else {
            return;
        };
        let name = input.query().to_string();
        let from = match input.purpose().clone() {
            Purpose::NewFile => return self.create_entries(Kind::File, &name),
            Purpose::NewDir => return self.create_entries(Kind::Dir, &name),
            Purpose::Rename { from } => from,
        };
        if from.file_name() == Some(OsStr::new(&name)) {
            self.prompt = None;
            return;
        }
        if let Err(why) = filename::validate(&name) {
            self.show_error(why.message());
            return;
        }
        let was_dir = matches!(fileops::kind_of(&from), Ok(Kind::Dir));
        match fileops::rename(&from, &name) {
            Ok(to) => {
                self.edit_clipboard(|clip| clip.replace_prefix(&from, &to));
                let (places, failed) = if was_dir {
                    self.move_places(&from, &to)
                } else {
                    Default::default()
                };
                self.prompt = None;
                let unlisted = usize::from(!self.reload_selecting(&to));
                let hidden = hidden_note(unlisted, 1);
                let text = format!("Renamed to '{name}'{hidden}{places}");
                if failed {
                    self.show_error(text);
                } else {
                    self.show_info(text);
                }
            }
            Err(err) => {
                if err.kind() == io::ErrorKind::NotFound {
                    self.prompt = None;
                }
                // "Already exists" is about the new name, everything else
                // about the entry or the directory.
                let shown = if err.kind() == io::ErrorKind::AlreadyExists {
                    name
                } else {
                    file_name(&from).unwrap_or_default()
                };
                self.report_failure("Rename", &err, &shown);
            }
        }
    }

    /// Enter in the field for new files ('n', `kind` File) or directories
    /// ('N'): `input` may hold several names separated by ';'. All names are
    /// checked first; one that is invalid or given twice creates nothing.
    /// Then they are created one after the other, a failure does not stop
    /// the others. The field closes when all were created; otherwise it
    /// keeps only the names that failed, and the message names the first
    /// failure. The last new entry is selected.
    fn create_entries(&mut self, kind: Kind, input: &str) {
        let names = filename::split_names(input);
        if let Err(why) = filename::validate_names(&names) {
            self.show_error(why);
            return;
        }
        let total = names.len();
        let mut created: Vec<PathBuf> = Vec::new();
        let mut failed: Vec<&str> = Vec::new();
        let mut first_failure: Option<(io::Error, &str)> = None;
        for &name in &names {
            let result = match kind {
                Kind::Dir => fileops::create_dir(&self.cwd, name),
                Kind::File | Kind::Link => fileops::create_file(&self.cwd, name),
            };
            match result {
                Ok(path) => created.push(path),
                Err(err) => {
                    if err.kind() == io::ErrorKind::NotFound {
                        self.prompt = None;
                    }
                    failed.push(name);
                    first_failure.get_or_insert((err, name));
                }
            }
        }
        let unlisted = self.reload_selecting_all(&created);
        if let Some((err, name)) = first_failure {
            if let Some(Prompt::Name(field)) = &mut self.prompt {
                field.set_query(&failed.join("; "));
            }
            if total == 1 {
                self.report_failure("Create", &err, name);
                return;
            }
            if created.is_empty() {
                self.refresh();
            }
            // A message of the refresh (directory gone, moved up) wins.
            if self.status_message.is_none() {
                let reason = fileops::describe(&err);
                let count = failed.len();
                self.show_error(format!(
                    "Create failed ({count} of {total}): {reason}: {name}"
                ));
            }
            return;
        }
        self.prompt = None;
        let what = match (names.as_slice(), kind) {
            ([name], Kind::Dir) => format!("Created directory '{name}'"),
            ([name], _) => format!("Created file '{name}'"),
            (_, Kind::Dir) => format!("Created {total} directories"),
            (_, _) => format!("Created {total} files"),
        };
        let hidden = hidden_note(unlisted, total);
        self.show_info(format!("{what}{hidden}"));
    }

    /// After renaming the directory `from` to `to`: moves the bookmarks and
    /// history places at or below it along and saves the bookmarks. Returns
    /// a note for the message and whether saving failed.
    fn move_places(&mut self, from: &Path, to: &Path) -> (String, bool) {
        self.history.rename_prefix(from, to);
        match self.bookmarks.rename_prefix(from, to) {
            0 => (String::new(), false),
            n => {
                let what = if n == 1 { "bookmark" } else { "bookmarks" };
                let saved = self.save_bookmarks();
                (format!(" ({n} {what} updated){saved}"), !saved.is_empty())
            }
        }
    }

    /// Changes the clipboard, if there is one; an empty one is dropped.
    fn edit_clipboard(&mut self, change: impl FnOnce(&mut Clipboard)) {
        if let Some(clip) = &mut self.clipboard {
            change(clip);
            if clip.is_empty() {
                self.clipboard = None;
            }
        }
    }

    /// 'c' / 'x': adds the selected entry to the clipboard for `op`, or
    /// takes it out if it is already marked for `op`. Marking for the other
    /// operation starts a new clipboard.
    fn mark(&mut self, op: Op) {
        if !self.file_ops_ready() {
            return;
        }
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        let toggled = match &mut self.clipboard {
            Some(clip) => clip.toggle(op, &entry.path),
            None => {
                self.clipboard = Some(Clipboard::new(op, entry.path.clone()));
                clipboard::Toggled::Added
            }
        };
        self.edit_clipboard(|_| {});
        let verb = match toggled {
            clipboard::Toggled::Added => "added",
            clipboard::Toggled::Removed => "removed",
        };
        self.show_info(format!("{}: {verb} '{}'", op.label(), entry.name));
    }

    /// 'p': starts copying or moving every clipboard entry into `cwd` in a
    /// background thread (`transfer.rs`) and returns at once; the events
    /// are taken in by `tick`. A failure does not stop the others. A copy
    /// of an entry of `cwd` itself gets a free name ("x-copy"); an entry to
    /// move that is already here stays. Moved entries leave the clipboard
    /// (directories take bookmarks and history along), copied ones stay for
    /// pasting again; vanished ones are dropped (`record_paste`). At the
    /// end the last new entry is selected; the message names the first
    /// failure (`finish_paste`).
    fn paste(&mut self) {
        if !self.file_ops_ready() {
            return;
        }
        let Some(clip) = &self.clipboard else {
            return;
        };
        let op = clip.op();
        let total = clip.paths().len();
        let sources: Vec<PathBuf> = clip
            .paths()
            .iter()
            .filter(|from| op == Op::Copy || from.parent() != Some(self.cwd.as_path()))
            .cloned()
            .collect();
        if sources.is_empty() {
            self.refresh();
            self.show_info("Nothing to move: already in this directory".into());
            return;
        }
        let count = sources.len();
        let job = Job {
            op,
            sources,
            dest: self.cwd.clone(),
        };
        self.paste_job = Some(Box::new(PasteJob {
            transfer: Transfer::start(job),
            progress: Progress::new(op, count),
            dest: self.cwd.clone(),
            started: Instant::now(),
            total,
            here: total - count,
            pasted: Vec::new(),
            failed: 0,
            first_failure: None,
            places: String::new(),
            places_failed: false,
        }));
    }

    /// Takes in the events of a running paste.
    fn take_paste_events(&mut self, events: Vec<Event>) {
        for event in events {
            if let Some(job) = &mut self.paste_job {
                job.progress.apply(&event);
            }
            match event {
                Event::Done { from, result } => self.record_paste(&from, result),
                Event::Finished { cancelled } => self.finish_paste(cancelled),
                Event::Counting
                | Event::Counted { .. }
                | Event::Started { .. }
                | Event::Bytes(_) => {}
            }
        }
    }

    /// One entry of the running paste is done: a moved entry leaves the
    /// clipboard and takes bookmarks and history along, a vanished one is
    /// dropped from it; the rest is noted for the final message.
    fn record_paste(&mut self, from: &Path, result: io::Result<(PathBuf, Kind)>) {
        let Some(op) = self.paste_job.as_ref().map(|job| job.progress.op) else {
            return;
        };
        match result {
            Ok((to, kind)) => {
                let mut places = None;
                if op == Op::Cut {
                    self.edit_clipboard(|c| {
                        c.remove(from);
                        c.replace_prefix(from, &to);
                    });
                    if kind == Kind::Dir {
                        places = Some(self.move_places(from, &to));
                    }
                }
                if let Some(job) = &mut self.paste_job {
                    if let Some((note, note_failed)) = places
                        && !note.is_empty()
                    {
                        job.places = note;
                        job.places_failed |= note_failed;
                    }
                    job.pasted.push(to);
                }
            }
            Err(err) => {
                if err.kind() == io::ErrorKind::NotFound {
                    self.edit_clipboard(|c| {
                        c.remove(from);
                    });
                }
                if let Some(job) = &mut self.paste_job {
                    job.failed += 1;
                    if job.first_failure.is_none() {
                        job.first_failure = Some((err, file_name(from).unwrap_or_default()));
                    }
                }
            }
        }
    }

    /// The paste has ended: reads the list again (selecting the last new
    /// entry if `cwd` is still where it pasted into) and says what
    /// happened. After "Cancel and quit?" it quits instead.
    fn finish_paste(&mut self, cancelled: bool) {
        let Some(job) = self.paste_job.take() else {
            return;
        };
        if self.quit_after_paste {
            self.should_quit = true;
            return;
        }
        let PasteJob {
            progress,
            dest,
            total,
            here,
            pasted,
            failed,
            first_failure,
            places,
            places_failed,
            ..
        } = *job;
        let op = progress.op;
        let listed = if self.places.is_some() {
            // The list of a place view is not the file list: read it when
            // the view closes.
            self.files_stale = true;
            true
        } else {
            match pasted.last() {
                Some(last) if dest == self.cwd => self.reload_selecting(last),
                _ => {
                    self.refresh();
                    true
                }
            }
        };
        if cancelled {
            let failed = if failed > 0 {
                format!(", {failed} failed")
            } else {
                String::new()
            };
            let done = pasted.len();
            self.show_info(format!("Paste cancelled ({done} of {total} done{failed})"));
            return;
        }
        if let Some((err, name)) = first_failure {
            // A message of the refresh (directory gone, moved up) wins.
            if self.status_message.is_none() {
                let what = match (total, op) {
                    (1, Op::Copy) => "Copy failed".to_string(),
                    (1, Op::Cut) => "Move failed".to_string(),
                    _ => format!("Paste failed ({failed} of {total})"),
                };
                self.show_error(format!("{what}: {}: {name}", fileops::describe(&err)));
            }
            return;
        }
        let what = match (pasted.as_slice(), op) {
            ([], _) => return,
            ([to], Op::Copy) => format!("Copied '{}'", file_name(to).unwrap_or_default()),
            ([to], Op::Cut) => format!("Moved '{}'", file_name(to).unwrap_or_default()),
            (all, _) => format!("Pasted {} entries", all.len()),
        };
        let hidden = hidden_note(usize::from(!listed), 1);
        let here = if here > 0 {
            format!(" ({here} already here)")
        } else {
            String::new()
        };
        let text = format!("{what}{hidden}{here}{places}");
        if places_failed {
            self.show_error(text);
        } else {
            self.show_info(text);
        }
    }

    /// Reads `cwd` again after a create or rename and selects `path`;
    /// `false` if it is a hidden dotfile (see `reload_selecting_all`).
    fn reload_selecting(&mut self, path: &Path) -> bool {
        self.reload_selecting_all(&[path.to_path_buf()]) == 0
    }

    /// Reads `cwd` again after creating `paths` and selects the last of
    /// them that is listed. A filter that hides one of them is dropped (it
    /// belongs to this directory only, and the new entries are what matters
    /// now). Hidden dotfiles stay hidden (a session setting): returns how
    /// many of `paths` are not listed; if none is, the selection goes to
    /// the nearest entry. A `cwd` that cannot be read moves up to the
    /// nearest readable ancestor. Without `paths` nothing happens.
    fn reload_selecting_all(&mut self, paths: &[PathBuf]) -> usize {
        if paths.is_empty() {
            return 0;
        }
        let listing = match load_entries(&self.cwd, self.show_hidden) {
            Ok(listing) => listing,
            Err(err) => {
                self.fall_back_to_ancestor(&err);
                return 0;
            }
        };
        let old: Vec<Entry> = self.visible_entries().cloned().collect();
        self.set_listing(listing);
        let listed: Vec<&PathBuf> = paths
            .iter()
            .filter(|path| self.entries.iter().any(|e| e.path == **path))
            .collect();
        let filtered_out = listed
            .iter()
            .any(|path| !self.visible_entries().any(|e| e.path == **path));
        if filtered_out {
            self.filter = None;
            self.view = filter_view(&self.entries, None);
        }
        let found = listed
            .iter()
            .rev()
            .find_map(|path| self.visible_entries().position(|e| e.path == **path));
        let index = found.unwrap_or_else(|| reselect_nearest(&old, self.selected, &self.visible()));
        self.selected = index;
        self.refresh_preview();
        paths.len() - listed.len()
    }

    /// A failed file operation: reads the list again (the entry may have
    /// vanished or appeared) and says why in red, the reason first so it
    /// stays visible in a short status bar: "Delete failed: directory not
    /// empty: name". A message of the refresh (directory gone, moved up)
    /// takes precedence.
    fn report_failure(&mut self, verb: &str, err: &io::Error, name: &str) {
        self.refresh();
        if self.status_message.is_none() {
            self.show_error(format!("{verb} failed: {}: {name}", fileops::describe(err)));
        }
    }

    /// Returns to the viewer with the same directory and selection, and
    /// reloads preview and file info (the file may have been saved).
    fn close_editor(&mut self) {
        if let Screen::Editor(editor) = &self.screen {
            self.yank = editor.textarea.yank_text();
        }
        self.screen = Screen::Viewer;
        self.refresh_preview();
        self.request_git();
    }

    /// When the screen needs to be updated without input (expiring message,
    /// progress of a running paste).
    pub fn deadline(&self) -> Option<Instant> {
        let editor = match &self.screen {
            Screen::Viewer => None,
            Screen::Editor(editor) => editor.deadline(),
        };
        let paste = self.paste_job.as_ref().map(|_| Instant::now() + PASTE_TICK);
        let preview = self
            .loader
            .is_waiting()
            .then(|| Instant::now() + PREVIEW_TICK);
        let terminal = self
            .terminal_launch
            .as_ref()
            .map(|_| Instant::now() + TERMINAL_TICK);
        let clipboard = self
            .clipboard_launch
            .as_ref()
            .map(|_| Instant::now() + TERMINAL_TICK);
        let git = self
            .git
            .as_ref()
            .filter(|git| git.watch.is_waiting())
            .map(|_| Instant::now() + PREVIEW_TICK);
        editor
            .into_iter()
            .chain(paste)
            .chain(preview)
            .chain(terminal)
            .chain(clipboard)
            .chain(git)
            .min()
    }

    /// Lets time-based state (messages) expire and takes in what a running
    /// paste has done and a preview read in the background.
    pub fn tick(&mut self, now: Instant) {
        if let Screen::Editor(editor) = &mut self.screen {
            editor.tick(now);
        }
        if let Some(job) = &mut self.paste_job {
            let events = job.transfer.poll();
            self.take_paste_events(events);
        }
        if let Some(loaded) = self.loader.poll() {
            self.apply_loaded(loaded);
        }
        if let Some(done) = self.git.as_mut().and_then(|git| git.watch.poll()) {
            self.apply_git(done);
        }
        if let Some(launch) = &self.terminal_launch {
            match launch.poll(now) {
                Poll::Waiting => {}
                Poll::Done => self.terminal_launch = None,
                Poll::Failed(message) => {
                    self.terminal_launch = None;
                    self.show_error(message);
                }
            }
        }
        if let Some(launch) = &self.clipboard_launch {
            match launch.poll(now) {
                sysclip::Poll::Waiting => {}
                sysclip::Poll::Done => self.clipboard_launch = None,
                sysclip::Poll::Failed(message) => {
                    self.clipboard_launch = None;
                    self.show_clipboard_error(message);
                }
            }
        }
    }

    /// Opens a terminal window ('t'), detached: kiekin keeps running.
    /// Whether it failed right after the start shows in `tick`. In the file
    /// list and the preview it opens in `cwd`; in a place view in the
    /// selected place, and the view stays open. A place that cannot be
    /// opened is only reported (removing it is Enter's job): starting a
    /// terminal there would blame the terminal for it.
    fn open_terminal(&mut self) {
        let dir = match self.places_open() {
            None => self.cwd.clone(),
            Some(_) => {
                let Some(entry) = self.selected_entry() else {
                    return;
                };
                if fs::read_dir(&entry.path).is_err() {
                    let message = format!("Not available: {}", entry.name);
                    self.show_error(message);
                    return;
                }
                entry.path.clone()
            }
        };
        let source = self.terminal.as_ref().map(|custom| custom.source);
        let started = terminal::candidates(
            Platform::current(),
            self.terminal.as_ref(),
            |name| std::env::var_os(name),
            &dir,
        )
        .and_then(|launches| terminal::spawn(&launches, &dir, source));
        match started {
            Ok(pending) => {
                self.terminal_launch = Some(pending);
                let shown = display_path(&dir, self.home.as_deref());
                self.show_info(format!("Opened terminal in {shown}"));
            }
            Err(err) => self.show_error(terminal::describe(&err, source)),
        }
    }

    /// Whether a paste runs in the background.
    pub fn paste_running(&self) -> bool {
        self.paste_job.is_some()
    }

    /// The progress of a running paste for the status bar, once it has run
    /// for `SHOW_PROGRESS_AFTER` at `now`.
    pub fn paste_progress(&self, now: Instant) -> Option<&Progress> {
        self.paste_job
            .as_ref()
            .filter(|job| now.saturating_duration_since(job.started) >= SHOW_PROGRESS_AFTER)
            .map(|job| &job.progress)
    }

    /// Whether the running paste is being cancelled.
    pub fn paste_cancelling(&self) -> bool {
        self.paste_job
            .as_ref()
            .is_some_and(|job| job.transfer.is_cancelling())
    }

    /// Waits for a running paste to end and takes in all its events.
    #[cfg(test)]
    pub fn wait_for_paste(&mut self) {
        if let Some(job) = &mut self.paste_job {
            let events = job.transfer.wait();
            self.take_paste_events(events);
        }
    }

    /// The place view shown in the list pane instead of `cwd`, if any.
    pub fn places_open(&self) -> Option<Places> {
        self.places.as_ref().map(|places| places.kind)
    }

    /// Whether the list pane shows the history view.
    #[cfg(test)]
    pub fn history_open(&self) -> bool {
        self.places_open() == Some(Places::History)
    }

    /// 'H' / 'B': opens that place view from the file list, or closes it
    /// when it is the one open. There is no direct switch from one view to
    /// the other (the keymap does not offer it either).
    fn toggle_places(&mut self, kind: Places) {
        match self.places_open() {
            None => self.open_places(kind),
            Some(open) if open == kind => self.close_places(),
            Some(_) => {}
        }
    }

    /// Shows the places of `kind` in the list pane with the first one
    /// selected: for the history the most recent other place (like `cd -`),
    /// for the bookmarks the oldest one. The file list is parked as it is,
    /// its filter included; the view starts without one.
    fn open_places(&mut self, kind: Places) {
        if self.places.is_some() {
            return;
        }
        let files = SavedFiles {
            entries: mem::take(&mut self.entries),
            view: mem::take(&mut self.view),
            selected: mem::replace(&mut self.selected, 0),
            filter: self.filter.take(),
            hidden: mem::replace(&mut self.hidden, 0),
            preview_path: self.preview_path.clone(),
            preview_offset: self.preview_offset,
        };
        self.places = Some(PlacesView { kind, files });
        self.focus = Focus::List;
        self.entries = self.place_entries(kind);
        self.view = filter_view(&self.entries, None);
        self.refresh_preview();
    }

    /// Esc/H/B: puts the file list back exactly as it was (entries,
    /// selection, filter, preview offset); the view's filter is dropped. The
    /// directory is not read again.
    fn close_places(&mut self) {
        let Some(PlacesView { files, .. }) = self.places.take() else {
            return;
        };
        self.entries = files.entries;
        self.view = files.view;
        self.selected = files.selected;
        self.filter = files.filter;
        self.hidden = files.hidden;
        // Same entry as before, so `refresh_preview` keeps the offset.
        self.preview_path = files.preview_path;
        self.preview_offset = files.preview_offset;
        if mem::take(&mut self.files_stale) {
            // A paste ended while the view was open.
            self.refresh();
        } else {
            self.refresh_preview();
        }
    }

    /// The places of `kind` as list entries: the visited places except
    /// `cwd`, most recent first, or all bookmarks (`cwd` included, marked
    /// when drawn) in the order they were added. The name is the displayed
    /// path, so the filter matches what is shown.
    fn place_entries(&self, kind: Places) -> Vec<Entry> {
        let paths: Vec<&Path> = match kind {
            Places::History => self
                .history
                .iter()
                .filter(|path| *path != self.cwd)
                .collect(),
            Places::Bookmarks => self.bookmarks.iter().collect(),
        };
        paths
            .into_iter()
            .map(|path| Entry {
                name: display_path(path, self.home.as_deref()),
                path: path.to_path_buf(),
                is_dir: true,
            })
            .collect()
    }

    /// Builds the entries of the open place view again after its places
    /// changed. The view's filter stays; the selection stays on the same
    /// place if it is still listed, else goes to the next neighbor (the last
    /// one, or 0 for an empty list).
    fn reload_places(&mut self) {
        let Some(kind) = self.places_open() else {
            return;
        };
        let old: Vec<Entry> = self.visible_entries().cloned().collect();
        self.entries = self.place_entries(kind);
        self.view = filter_view(&self.entries, self.filter.as_ref());
        self.selected = reselect_nearest(&old, self.selected, &self.visible());
        self.refresh_preview();
    }

    /// Enter in a place view: goes to the selected place through
    /// `change_dir` (which records it in the history) and closes the view.
    /// The bookmark of `cwd` itself just closes the view, keeping the file
    /// list's filter and selection. A place that cannot be opened (gone, no
    /// permission) is removed from the history or the bookmarks; the view
    /// stays open with the next neighbor selected and a message.
    fn go_to_place(&mut self) {
        let Some(kind) = self.places_open() else {
            return;
        };
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        if entry.path == self.cwd {
            self.close_places();
            return;
        }
        if self.change_dir(&entry.path, None).is_ok() {
            // `change_dir` replaced the list and dropped the view's filter.
            self.places = None;
            return;
        }
        let message = match kind {
            Places::History => {
                self.history.remove(&entry.path);
                format!("Not available, removed from history: {}", entry.name)
            }
            Places::Bookmarks => {
                self.bookmarks.remove(&entry.path);
                format!(
                    "Not available, removed from bookmarks: {}{}",
                    entry.name,
                    self.save_bookmarks()
                )
            }
        };
        self.reload_places();
        self.show_error(message);
    }

    /// 'm': sets or removes the bookmark of `cwd` (file list) or of the
    /// selected place (history view). Unbound in the bookmark view, where
    /// this does nothing. The change is saved at once and reported in the
    /// status bar; a path that cannot be stored is rejected.
    fn toggle_bookmark(&mut self) {
        let path = match self.places_open() {
            None => self.cwd.clone(),
            Some(Places::History) => match self.selected_entry() {
                Some(entry) => entry.path.clone(),
                None => return,
            },
            Some(Places::Bookmarks) => return,
        };
        let shown = display_path(&path, self.home.as_deref());
        match self.bookmarks.toggle(&path) {
            Ok(Toggled::Added) => self.show_saved(format!("Bookmarked {shown}")),
            Ok(Toggled::Removed) => self.show_saved(format!("Bookmark removed: {shown}")),
            Err(why) => self.show_error(format!("Cannot bookmark: {}", why.reason())),
        }
    }

    /// 'd' in the bookmark view: removes the selected bookmark without
    /// asking, saves, and selects its next neighbor.
    fn remove_bookmark(&mut self) {
        if self.places_open() != Some(Places::Bookmarks) {
            return;
        }
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.bookmarks.remove(&entry.path);
        self.reload_places();
        self.show_saved(format!("Bookmark removed: {}", entry.name));
    }

    /// Saves the bookmarks and shows `text`: green, or red with the reason
    /// appended when saving failed (the change stays for the session).
    fn show_saved(&mut self, text: String) {
        match self.save_bookmarks().as_str() {
            "" => self.show_info(text),
            note => self.show_error(format!("{text}{note}")),
        }
    }

    /// Green status message: an operation succeeded or a state changed.
    fn show_info(&mut self, text: String) {
        self.status_message = Some(StatusMessage {
            text,
            kind: MessageKind::Info,
        });
    }

    /// Red status message: something failed or is not available.
    fn show_error(&mut self, text: String) {
        self.status_message = Some(StatusMessage {
            text,
            kind: MessageKind::Error,
        });
    }

    /// Text of the current status message, if any.
    #[cfg(test)]
    pub fn status_text(&self) -> Option<&str> {
        self.status_message.as_ref().map(|m| m.text.as_str())
    }

    /// Writes the bookmarks to their file. Returns "" on success, else a
    /// note for the status message; the change stays for the session either
    /// way.
    fn save_bookmarks(&self) -> String {
        let result = match &self.bookmark_file {
            BookmarkFile::File(file) => bookmarks::save(file, &self.bookmarks),
            BookmarkFile::SessionOnly(why) => Err(anyhow::anyhow!("{why}")),
        };
        match result {
            Ok(()) => String::new(),
            Err(err) => format!(" (not saved: {err:#})"),
        }
    }

    /// Enter: goes into the selected directory, or opens the selected file in
    /// the editor. Nothing selected: nothing happens.
    pub fn open(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !entry.is_dir {
            self.open_editor();
            return;
        }
        let path = entry.path.clone();
        if let Err(err) = self.change_dir(&path, None) {
            self.show_preview_error(&err);
        }
    }

    /// Replaces the preview with an error (and drops a truncation hint). The
    /// focus goes back to the list, like for a new selection.
    fn show_preview_error(&mut self, err: &anyhow::Error) {
        // A preview still being read must not replace the error.
        self.loader.invalidate();
        self.preview = Preview::Error(format!("{err:#}"));
        self.truncated = None;
        self.preview_offset = 0;
        self.focus = Focus::List;
    }

    /// Goes to the parent directory and selects the directory we came from.
    pub fn parent(&mut self) {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else {
            return;
        };
        let came_from = file_name(&self.cwd);
        if let Err(err) = self.change_dir(&parent, came_from.as_deref()) {
            self.show_preview_error(&err);
        }
    }

    /// Switches to `dir`. On error the current state is left untouched.
    /// The only place where `cwd` changes after the start (Enter, Backspace,
    /// fallback to an ancestor), so it is also the only place that records
    /// the history; it does so only after the directory could be read.
    fn change_dir(&mut self, dir: &Path, select: Option<&str>) -> Result<()> {
        let cwd = dir
            .canonicalize()
            .with_context(|| format!("cannot resolve directory {}", dir.display()))?;
        let listing = load_entries(&cwd, self.show_hidden)?;
        self.cwd = cwd;
        // Canonical: "/a/b/", "/a/../a/b" and symlinks are one place.
        self.history.record(&self.cwd);
        // The filter belongs to the directory it was typed in.
        self.filter = None;
        self.set_listing(listing);
        let index = reselect(&self.visible(), select, 0);
        self.selected = index;
        self.refresh_preview();
        Ok(())
    }

    /// Takes over the entries of `cwd` and applies the name filter to them
    /// (the caller sets `selected`). Pipeline: `load_entries` (reading,
    /// hidden entries) → `entries` → name filter → `view`. A new listing
    /// may mean a new git status (other directory, changed files), so it is
    /// asked for too.
    fn set_listing(&mut self, listing: Listing) {
        self.entries = listing.entries;
        self.hidden = listing.hidden;
        self.view = filter_view(&self.entries, self.filter.as_ref());
        self.request_git();
    }

    /// Shows or hides dotfiles in the list (and in directory previews). The
    /// selection stays on the same entry if it is still listed; a hidden
    /// entry that disappears passes the selection to its next visible
    /// neighbor (see `reselect_nearest`), and `refresh_preview` then resets
    /// the preview offset and the focus as for any new selection.
    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        match load_entries(&self.cwd, self.show_hidden) {
            Ok(listing) => {
                // Compared on the lists as shown, i.e. with the name filter.
                let old: Vec<Entry> = self.visible_entries().cloned().collect();
                self.set_listing(listing);
                let index = reselect_nearest(&old, self.selected, &self.visible());
                self.selected = index;
                self.refresh_preview();
                self.show_info(toggle_message(self.show_hidden, self.hidden));
            }
            Err(err) => self.fall_back_to_ancestor(&err),
        }
    }

    /// Re-reads the current directory to pick up changes made from outside.
    /// The selection follows the entry's name; if that entry is gone, the
    /// same position is kept (clamped to the new length). If the directory
    /// itself is gone or unreadable, moves up to the nearest readable
    /// ancestor and says so in the status bar.
    pub fn refresh(&mut self) {
        match load_entries(&self.cwd, self.show_hidden) {
            Ok(listing) => {
                let name = self.selected_entry().map(|e| e.name.clone());
                self.set_listing(listing);
                let index = reselect(&self.visible(), name.as_deref(), self.selected);
                self.selected = index;
                self.refresh_preview();
            }
            Err(err) => self.fall_back_to_ancestor(&err),
        }
    }

    /// Switches to the nearest ancestor of `cwd` that can be read, selecting
    /// the directory we came from if it still exists. Keeps the current state
    /// if no ancestor is readable. `err` is why `cwd` could not be read.
    fn fall_back_to_ancestor(&mut self, err: &anyhow::Error) {
        let old = self.cwd.clone();
        let mut came_from = file_name(&old);
        for ancestor in old.ancestors().skip(1) {
            if self.change_dir(ancestor, came_from.as_deref()).is_ok() {
                self.show_error(format!(
                    "Directory unavailable, moved up to {}",
                    self.cwd.display()
                ));
                return;
            }
            came_from = file_name(ancestor);
        }
        self.show_error(format!("Cannot refresh: {err:#}"));
    }

    /// Reloads preview and file info of the selected entry. Called on every
    /// selection change, never on redraw. The reading happens in the
    /// background (`loader.rs`): this waits up to `preview_wait` for it,
    /// then shows "loading…" for another entry (the same entry keeps what
    /// it shows) and `tick` takes the result in later.
    pub fn refresh_preview(&mut self) {
        let selected = self
            .selected_entry()
            .map(|entry| (entry.path.clone(), entry.is_dir));
        let path = selected.as_ref().map(|(path, _)| path.clone());
        let same = path == self.preview_path;
        if !same {
            // Another selection or directory: the focus goes back to the
            // list and the preview starts at the top.
            self.preview_offset = 0;
            self.focus = Focus::List;
        }
        self.preview_path = path;
        let Some((path, is_dir)) = selected else {
            // Nothing to read; a request still running is not needed.
            self.loader.invalidate();
            self.info = InfoState::None;
            self.truncated = None;
            self.preview = if self.entries.is_empty() {
                Preview::Empty
            } else {
                // The filter lets nothing through.
                Preview::NoSelection
            };
            return;
        };
        self.loader
            .request(path, is_dir, self.show_hidden, self.behavior.tab_width);
        match self.loader.wait_for_latest(self.preview_wait) {
            Some(loaded) => self.apply_loaded(loaded),
            None if same => {}
            None => {
                self.info = InfoState::Loading;
                self.preview = Preview::Loading;
                self.truncated = None;
            }
        }
    }

    /// Shows the preview and file info read for the selected entry. The
    /// offset stays (same entry reloaded, or scrolled while loading), but
    /// not past the end of a file that got shorter.
    fn apply_loaded(&mut self, loaded: Loaded) {
        self.info = loaded.info;
        self.preview = loaded.preview;
        self.truncated = loaded.truncated;
        self.preview_offset = clamp_scroll_offset(
            self.preview_offset,
            self.preview.line_count(),
            pane_visible_rows(self.viewport_height),
        );
    }

    /// Preview reading with `load` and no waiting, for tests that look at
    /// the "loading…" state.
    #[cfg(test)]
    pub fn set_loader(&mut self, load: crate::loader::LoadFn, wait: Duration) {
        self.loader = Loader::with_load(load);
        self.preview_wait = wait;
    }
}

/// Number of rows inside a viewer pane (file list or preview) on a screen
/// `height` rows high: minus the status bar and the pane's top and bottom
/// border.
pub fn pane_visible_rows(height: u16) -> usize {
    usize::from(height.saturating_sub(3))
}

/// Number of entry rows of the file list: the pane's rows, minus the filter
/// box below the list while a filter is shown.
pub fn list_visible_rows(height: u16, filter_shown: bool) -> usize {
    let filter_rows = if filter_shown { FILTER_BOX_HEIGHT } else { 0 };
    pane_visible_rows(height).saturating_sub(usize::from(filter_rows))
}

/// Target after the movement `action` (one line, one page of `page` rows,
/// top, bottom) from `offset`, before any clamping; the bottom is
/// `usize::MAX`. `None` for actions that do not move.
pub fn step(offset: usize, action: Action, page: usize) -> Option<usize> {
    let page = page.max(1);
    Some(match action {
        Action::ScrollDown => offset.saturating_add(1),
        Action::ScrollUp => offset.saturating_sub(1),
        Action::PageDown => offset.saturating_add(page),
        Action::PageUp => offset.saturating_sub(page),
        Action::ScrollTop => 0,
        Action::ScrollBottom => usize::MAX,
        _ => return None,
    })
}

/// Offset after the scroll `action` for `len` lines with `visible` rows
/// (`step` clamped by `clamp_scroll_offset`). `None` for actions that do not
/// scroll. Shared by the help page and the preview.
pub fn scrolled(offset: usize, action: Action, len: usize, visible: usize) -> Option<usize> {
    step(offset, action, visible).map(|target| clamp_scroll_offset(target, len, visible))
}

/// Scroll position for a frame border, e.g. " 21–40 / 4096 " (1-based,
/// inclusive), when `len` lines do not fit into `visible` rows.
pub fn position_label(offset: usize, visible: usize, len: usize) -> Option<String> {
    if visible == 0 || len <= visible {
        return None;
    }
    let last = (offset + visible).min(len);
    Some(format!(" {}–{} / {} ", offset + 1, last, len))
}

/// Index to select after the list changed: the entry called `name` if it
/// still exists, otherwise `old_index` clamped to the new length (0 for an
/// empty list).
fn reselect<E: Borrow<Entry>>(entries: &[E], name: Option<&str>, old_index: usize) -> usize {
    name.and_then(|name| entries.iter().position(|e| e.borrow().name == name))
        .unwrap_or_else(|| old_index.min(entries.len().saturating_sub(1)))
}

/// Index to select after showing or hiding dotfiles (`old` → `new`, both
/// sorted the same way): the entry at `old_index` if `new` still has it
/// (compared by path), otherwise its next neighbor that is still listed,
/// i.e. as many entries down as stayed above it; the last entry if there is
/// no next one, 0 for an empty list.
fn reselect_nearest<A: Borrow<Entry>, B: Borrow<Entry>>(
    old: &[A],
    old_index: usize,
    new: &[B],
) -> usize {
    let listed = |entry: &A| {
        new.iter()
            .position(|e| e.borrow().path == entry.borrow().path)
    };
    if let Some(index) = old.get(old_index).and_then(listed) {
        return index;
    }
    let above = old
        .iter()
        .take(old_index)
        .filter(|e| listed(e).is_some())
        .count();
    above.min(new.len().saturating_sub(1))
}

/// Whether `name` counts as hidden: it starts with a dot. "." and ".." never
/// do (the list has no such entries, this only guards against them). There
/// is deliberately no check of platform attributes (Windows "hidden", macOS
/// `UF_HIDDEN`).
pub fn is_hidden(name: &str) -> bool {
    name.starts_with('.') && name != "." && name != ".."
}

/// Marker for the bottom of the list frame: how many entries are hidden, or
/// that hidden entries are shown. `None` when there is nothing to say.
pub fn hidden_label(show_hidden: bool, hidden: usize) -> Option<String> {
    if show_hidden {
        Some(" hidden shown ".to_string())
    } else if hidden > 0 {
        Some(format!(" {hidden} hidden "))
    } else {
        None
    }
}

/// Text for a directory without listed entries, mentioning the hidden ones
/// so a directory with only dotfiles does not look empty.
pub fn empty_label(hidden: usize) -> String {
    if hidden == 0 {
        "(empty directory)".to_string()
    } else {
        format!("(empty directory, {hidden} hidden)")
    }
}

/// Status message after toggling hidden entries.
fn toggle_message(show_hidden: bool, hidden: usize) -> String {
    match (show_hidden, hidden) {
        (true, _) => "Showing hidden files".to_string(),
        (false, 0) => "Hiding hidden files".to_string(),
        (false, n) => format!("Hiding hidden files ({n})"),
    }
}

/// Scroll offset for a list of `len` entries with `visible` rows: never
/// scrolled further than needed to show the last entry, so a list that got
/// shorter (e.g. after a refresh) fills the view again instead of leaving
/// empty rows below while entries above are hidden.
pub fn clamp_scroll_offset(offset: usize, len: usize, visible: usize) -> usize {
    offset.min(len.saturating_sub(visible))
}

/// Last component of `path` as a string (`None` for the root).
fn file_name(path: &Path) -> Option<String> {
    path.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Note for a message when `unlisted` of `total` new entries are hidden
/// dotfiles: "" for none, " (hidden, '.' shows it)" when the one entry is,
/// " (2 hidden, '.' shows it)" for several.
fn hidden_note(unlisted: usize, total: usize) -> String {
    match (unlisted, total) {
        (0, _) => String::new(),
        (_, 1) => " (hidden, '.' shows it)".to_string(),
        (n, _) => format!(" ({n} hidden, '.' shows it)"),
    }
}

/// The listed children of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Hidden entries left out (always 0 with `show_hidden`).
    pub hidden: usize,
}

/// Lists the direct children of `dir`: directories first, then files, each
/// sorted case-insensitively by name. Hidden entries (`is_hidden`) only with
/// `show_hidden`; otherwise they are only counted. The one place where the
/// filter is applied: the list (start, enter, parent, refresh, toggle) and
/// directory previews all load through here.
pub fn load_entries(dir: &Path, show_hidden: bool) -> Result<Listing> {
    let mut entries = Vec::new();
    let mut hidden = 0;
    for item in WalkDir::new(dir)
        .min_depth(1)
        .max_depth(1)
        .follow_links(false)
    {
        let entry = match item {
            Ok(entry) => entry,
            // An error on the root means the directory itself is unreadable.
            Err(err) if err.depth() == 0 => {
                bail!("cannot read directory {}: {err}", dir.display())
            }
            // Skip individual entries we cannot inspect.
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && is_hidden(&name) {
            hidden += 1;
            continue;
        }
        let file_type = entry.file_type();
        let is_dir = if file_type.is_symlink() {
            entry.path().is_dir()
        } else {
            file_type.is_dir()
        };
        entries.push(Entry {
            name,
            path: entry.into_path(),
            is_dir,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(Listing { entries, hidden })
}

/// Reads up to `PREVIEW_LIMIT` bytes of a file and turns them into a preview,
/// plus a truncation hint if the file is longer. Symlinks are followed. Only
/// regular files are opened: FIFOs, sockets and devices could block or never
/// end. (A FIFO swapped in between the check and the open would still block;
/// avoiding that needs `O_NONBLOCK`.) Tabs become `tab_width` spaces.
pub(crate) fn read_preview_with(
    path: &Path,
    tab_width: u8,
) -> Result<(Preview, Option<Truncated>)> {
    let meta = fs::metadata(path)
        .with_context(|| format!("cannot read metadata of {}", path.display()))?;
    if !meta.is_file() {
        return Ok((Preview::NotRegularFile, None));
    }
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let meta = file
        .metadata()
        .with_context(|| format!("cannot read metadata of {}", path.display()))?;
    if !meta.is_file() {
        return Ok((Preview::NotRegularFile, None));
    }
    let mut buf = Vec::new();
    // One byte more than shown tells whether the file goes on.
    file.take(PREVIEW_LIMIT + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let read = buf.len() as u64;
    let truncated = (read > PREVIEW_LIMIT).then(|| Truncated {
        shown: PREVIEW_LIMIT,
        // The file may have grown since `metadata`.
        total: meta.len().max(read),
    });
    buf.truncate(PREVIEW_LIMIT as usize);
    Ok((
        preview_from_bytes(&buf, truncated.is_some(), tab_width),
        truncated,
    ))
}

/// `read_preview_with` and the default tab width.
#[cfg(test)]
fn read_preview(path: &Path) -> Result<(Preview, Option<Truncated>)> {
    read_preview_with(path, crate::config::DEFAULT_TAB_WIDTH)
}

/// The status message for configuration warnings: the first one, and how
/// many more there are, in front, so cutting a long line at its end only
/// shortens the reason.
fn config_message(first: &Warning, more: usize) -> String {
    let count = if more > 0 {
        format!(" (+{more} more)")
    } else {
        String::new()
    };
    format!("Config{count}: {first}")
}

/// Preview of the (first) bytes of a file: a hexdump for binary content,
/// otherwise the sanitized text. `truncated`: `buf` is only the start of the
/// file, so a multi-byte character cut off at its end is dropped instead of
/// making the file look binary.
fn preview_from_bytes(buf: &[u8], truncated: bool, tab_width: u8) -> Preview {
    if content::is_binary(buf, truncated) {
        Preview::Hex(hexdump(buf, theme::current()))
    } else {
        Preview::Text(sanitize(content::utf8_prefix(buf), tab_width))
    }
}

/// Makes text safe for terminal rendering: expands each tab to `tab_width`
/// spaces (not to tab stops: the same width as the editor's tab, without
/// changing how the preview looked before the setting existed), drops
/// carriage returns and other control characters that would garble the
/// display.
fn sanitize(text: &str, tab_width: u8) -> String {
    let tab = " ".repeat(usize::from(tab_width));
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str(&tab),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileinfo::Size;
    use crate::theme::THEME;
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::fs;
    use std::sync::Arc;
    use tempfile::TempDir;

    /// The text of `lines`, without styles.
    fn line_texts(lines: &[Line]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    /// Creates a temp dir with: `beta/` (containing `inner.txt`), `Alpha/`,
    /// `b.txt`, `A.txt`.
    fn fixture() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("beta")).unwrap();
        fs::write(dir.path().join("beta/inner.txt"), "inner").unwrap();
        fs::create_dir(dir.path().join("Alpha")).unwrap();
        fs::write(dir.path().join("b.txt"), "hello\tworld\r\n").unwrap();
        fs::write(dir.path().join("A.txt"), "a").unwrap();
        dir
    }

    fn names(app: &App) -> Vec<&str> {
        app.entries.iter().map(|e| e.name.as_str()).collect()
    }

    fn dir_preview(names: &[&str], hidden: usize) -> Preview {
        Preview::Directory {
            names: names.iter().map(|n| n.to_string()).collect(),
            hidden,
        }
    }

    #[test]
    fn sorts_directories_first_case_insensitive() {
        let dir = fixture();
        let app = App::new(dir.path()).unwrap();
        assert_eq!(names(&app), ["Alpha", "beta", "A.txt", "b.txt"]);
    }

    #[test]
    fn navigation_is_clamped() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('k'));
        assert_eq!(app.selected, 0);
        for _ in 0..10 {
            app.handle_key(KeyCode::Down);
        }
        assert_eq!(app.selected, 3);
        app.handle_key(KeyCode::Up);
        assert_eq!(app.selected, 2);
    }

    #[test]
    fn enter_and_parent_restore_selection() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('j')); // beta
        assert_eq!(app.preview, dir_preview(&["inner.txt"], 0));
        app.handle_key(KeyCode::Enter);
        assert_eq!(names(&app), ["inner.txt"]);
        assert_eq!(app.preview, Preview::Text("inner".into()));
        app.handle_key(KeyCode::Backspace);
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
        assert_eq!(app.selected_entry().unwrap().name, "beta");
    }

    fn history(app: &App) -> Vec<PathBuf> {
        app.history.iter().map(Path::to_path_buf).collect()
    }

    #[test]
    fn history_starts_with_the_start_directory() {
        let dir = fixture();
        let app = App::new(dir.path().join("beta/")).unwrap();
        assert_eq!(
            history(&app),
            [dir.path().join("beta").canonicalize().unwrap()]
        );
    }

    #[test]
    fn history_records_enter_and_backspace() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        assert_eq!(history(&app), [root.join("beta"), root.clone()]);
        app.handle_key(KeyCode::Backspace);
        // The start directory moves to the front, no duplicate.
        assert_eq!(history(&app), [root.clone(), root.join("beta")]);
    }

    #[test]
    fn history_stores_one_canonical_entry_per_place() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.change_dir(&dir.path().join("beta/../beta/"), None)
            .unwrap();
        app.change_dir(dir.path(), None).unwrap();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        assert_eq!(history(&app), [root.join("beta"), root]);
    }

    #[cfg(unix)]
    #[test]
    fn history_stores_the_target_of_a_symlink() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        std::os::unix::fs::symlink(root.join("beta"), root.join("link")).unwrap();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "link");
        app.handle_key(KeyCode::Enter);
        app.change_dir(&root.join("beta"), None).unwrap();
        assert_eq!(history(&app), [root.join("beta"), root]);
    }

    #[cfg(unix)]
    #[test]
    fn failed_directory_change_records_nothing() {
        use std::os::unix::fs::PermissionsExt;

        let dir = fixture();
        let locked = dir.path().join("beta");
        let mut app = App::new(dir.path()).unwrap();
        let before = history(&app);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(&locked).is_ok(); // e.g. running as root
        if !readable {
            select(&mut app, "beta");
            app.handle_key(KeyCode::Enter);
        }
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            return;
        }

        assert!(
            matches!(app.preview, Preview::Error(_)),
            "{:?}",
            app.preview
        );
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
        assert_eq!(history(&app), before);
    }

    #[test]
    fn refresh_and_hidden_toggle_record_nothing() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        let before = history(&app);
        app.handle_key(KeyCode::F(5));
        app.handle_key(KeyCode::Char('.'));
        app.handle_key(KeyCode::Char('.'));
        app.handle_key(KeyCode::F(5));
        assert_eq!(history(&app), before);
    }

    #[test]
    fn fallback_to_an_ancestor_is_recorded() {
        let dir = fixture();
        let beta = dir.path().join("beta").canonicalize().unwrap();
        fs::create_dir(beta.join("deep")).unwrap();
        let mut app = App::new(beta.join("deep")).unwrap();
        fs::remove_dir(beta.join("deep")).unwrap();
        app.handle_key(KeyCode::F(5));
        // The vanished directory stays; the ancestor is a real change.
        assert_eq!(history(&app), [beta.clone(), beta.join("deep")]);
    }

    #[test]
    fn enter_on_file_does_nothing() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.selected = 2;
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
    }

    #[test]
    fn text_preview_is_sanitized() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.selected = 3; // b.txt
        app.refresh_preview();
        assert_eq!(app.preview, Preview::Text("hello    world\n".into()));
    }

    #[test]
    fn binary_files_show_a_hexdump() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("bin"), [0x7f, b'E', b'L', b'F', 0, 1]).unwrap();
        let app = App::new(dir.path()).unwrap();
        match &app.preview {
            Preview::Hex(lines) => {
                assert_eq!(
                    line_texts(lines),
                    ["00000000  7f 45 4c 46 00 01                                 |.ELF..|"]
                );
                // Colored by byte class, from the theme.
                assert_eq!(*lines, hexdump(&[0x7f, b'E', b'L', b'F', 0, 1], &THEME));
            }
            other => panic!("unexpected preview: {other:?}"),
        }
        assert_eq!(app.truncated, None);
    }

    #[test]
    fn large_files_are_truncated() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big.txt"), "x".repeat(200 * 1024)).unwrap();
        let app = App::new(dir.path()).unwrap();
        match &app.preview {
            Preview::Text(text) => assert_eq!(text.len() as u64, PREVIEW_LIMIT),
            other => panic!("unexpected preview: {other:?}"),
        }
        let truncated = app.truncated.unwrap();
        assert_eq!(
            truncated,
            Truncated {
                shown: PREVIEW_LIMIT,
                total: 200 * 1024
            }
        );
        assert_eq!(truncated.label(), "first 64.0 KB of 200.0 KB");
    }

    #[test]
    fn large_binary_files_show_a_truncated_hexdump() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big.bin"), vec![0u8; 3 * 1024 * 1024]).unwrap();
        let app = App::new(dir.path()).unwrap();
        match &app.preview {
            Preview::Hex(lines) => {
                assert_eq!(lines.len(), 4096);
                assert!(lines[4095].to_string().starts_with("0000fff0  00 00"));
            }
            other => panic!("unexpected preview: {other:?}"),
        }
        assert_eq!(app.truncated.unwrap().label(), "first 64.0 KB of 3.0 MB");
    }

    #[test]
    fn file_of_exactly_the_limit_is_not_truncated() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("f.txt"), "x".repeat(PREVIEW_LIMIT as usize)).unwrap();
        let app = App::new(dir.path()).unwrap();
        assert!(matches!(app.preview, Preview::Text(_)));
        assert_eq!(app.truncated, None);
    }

    #[test]
    fn character_cut_at_the_limit_keeps_a_text_preview() {
        let dir = tempfile::tempdir().unwrap();
        let mut text = "x".repeat(PREVIEW_LIMIT as usize - 1);
        text.push_str("€ and more text");
        fs::write(dir.path().join("f.txt"), &text).unwrap();
        let app = App::new(dir.path()).unwrap();
        match &app.preview {
            Preview::Text(shown) => {
                assert_eq!(shown.len() as u64, PREVIEW_LIMIT - 1);
                assert!(!shown.contains('\u{fffd}'));
            }
            other => panic!("unexpected preview: {other:?}"),
        }
        assert!(app.truncated.is_some());
    }

    #[test]
    fn hexdump_in_viewer_means_editor_rejects() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("latin1.txt"), b"Gr\xf6\xdfe\n").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        assert!(matches!(app.preview, Preview::Hex(_)), "{:?}", app.preview);
        app.handle_key(KeyCode::Enter);
        assert!(!is_editing(&app));
        assert_eq!(app.status_text(), Some("Cannot edit file (binary file)"));
    }

    #[test]
    fn utf16_files_show_a_hexdump() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("u16.txt"), [0xff, 0xfe, b'H', 0, b'i', 0]).unwrap();
        let app = App::new(dir.path()).unwrap();
        assert!(matches!(app.preview, Preview::Hex(_)), "{:?}", app.preview);
    }

    #[test]
    fn empty_file_stays_an_empty_text_preview() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("empty"), "").unwrap();
        let app = App::new(dir.path()).unwrap();
        assert_eq!(app.preview, Preview::Text(String::new()));
        assert_eq!(app.truncated, None);
    }

    #[test]
    fn selecting_a_small_file_clears_the_truncation_hint() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "x".repeat(100 * 1024)).unwrap();
        fs::write(dir.path().join("b.txt"), "small").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        assert!(app.truncated.is_some());
        app.handle_key(KeyCode::Down);
        assert_eq!(app.truncated, None);
    }

    /// Runs `App::new` in a thread so a preview that blocks (e.g. on opening
    /// a FIFO) fails the test instead of hanging it.
    #[cfg(unix)]
    fn preview_without_blocking(dir: &Path) -> Preview {
        let dir = dir.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(App::new(&dir).map(|app| app.preview));
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("preview blocked")
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn fifo_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            preview_without_blocking(dir.path()),
            Preview::NotRegularFile
        );
    }

    #[cfg(unix)]
    #[test]
    fn socket_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(dir.path().join("sock")).unwrap();
        assert_eq!(
            preview_without_blocking(dir.path()),
            Preview::NotRegularFile
        );
    }

    #[cfg(unix)]
    #[test]
    fn devices_are_never_read() {
        // Reading /dev/zero would give 64 KiB of zeros, i.e. a hexdump.
        let (preview, truncated) = read_preview(Path::new("/dev/zero")).unwrap();
        assert_eq!(preview, Preview::NotRegularFile);
        assert_eq!(truncated, None);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_fifo_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        std::os::unix::fs::symlink(&fifo, dir.path().join("link")).unwrap();
        let (preview, _) = read_preview(&dir.path().join("link")).unwrap();
        assert_eq!(preview, Preview::NotRegularFile);
    }

    #[test]
    fn empty_directory_is_handled() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(dir.path()).unwrap();
        assert!(app.entries.is_empty());
        assert_eq!(app.preview, Preview::Empty);
        app.handle_key(KeyCode::Down);
        app.handle_key(KeyCode::Up);
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.selected, 0);
    }

    fn info_size(app: &App) -> Option<Size> {
        match &app.info {
            InfoState::Available(info) => info.size,
            other => panic!("unexpected info: {other:?}"),
        }
    }

    #[test]
    fn info_follows_selection() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        assert_eq!(info_size(&app), Some(Size::Entries(0))); // Alpha/
        app.handle_key(KeyCode::Down);
        assert_eq!(info_size(&app), Some(Size::Entries(1))); // beta/
        app.handle_key(KeyCode::Down);
        assert_eq!(info_size(&app), Some(Size::Bytes(1))); // A.txt
    }

    #[test]
    fn info_is_empty_without_selection() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(dir.path()).unwrap();
        assert_eq!(app.info, InfoState::None);
    }

    #[test]
    fn q_quits() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        assert!(!app.should_quit);
        app.handle_key(KeyCode::Char('q'));
        assert!(app.should_quit);
    }

    fn select(app: &mut App, name: &str) {
        app.selected = app.entries.iter().position(|e| e.name == name).unwrap();
        app.refresh_preview();
    }

    fn is_editing(app: &App) -> bool {
        matches!(app.screen, Screen::Editor(_))
    }

    #[test]
    fn enter_opens_the_selected_file_in_the_editor() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        match &app.screen {
            Screen::Editor(editor) => assert_eq!(editor.textarea.lines(), ["a"]),
            Screen::Viewer => panic!("editor not opened"),
        }
        // Viewer keys are now text for the editor.
        app.handle_key(KeyCode::Char('q'));
        assert!(!app.should_quit);
    }

    #[test]
    fn uneditable_entries_show_a_message() {
        let dir = fixture();
        fs::write(dir.path().join("bin"), [b'x', 0]).unwrap();
        fs::write(
            dir.path().join("big.txt"),
            vec![b'x'; crate::editor_io::MAX_EDIT_SIZE as usize + 1],
        )
        .unwrap();
        let mut app = App::new(dir.path()).unwrap();
        let cases = [
            ("bin", "Cannot edit file (binary file)"),
            ("big.txt", "Cannot edit file (larger than 5 MB)"),
        ];
        for (name, message) in cases {
            select(&mut app, name);
            app.handle_key(KeyCode::Enter);
            assert!(!is_editing(&app), "{name}");
            assert_eq!(app.status_text(), Some(message));
        }
        // The next key clears the message.
        app.handle_key(KeyCode::Char('z'));
        assert_eq!(app.status_message, None);
    }

    #[cfg(unix)]
    #[test]
    fn enter_on_a_symlink_to_a_directory_goes_into_it() {
        let dir = fixture();
        std::os::unix::fs::symlink(dir.path().join("beta"), dir.path().join("link")).unwrap();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "link");
        app.handle_key(KeyCode::Enter);
        assert!(!is_editing(&app));
        assert_eq!(app.cwd, dir.path().join("beta").canonicalize().unwrap());
    }

    #[test]
    fn closing_the_editor_keeps_selection_and_refreshes_info() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        let selected = app.selected;
        assert_eq!(info_size(&app), Some(Size::Bytes(1)));

        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('x'));
        app.handle_key(KeyCode::Char('y'));
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.deadline().is_some(), "\"Saved\" message expires");
        app.handle_key(KeyCode::Esc);

        assert!(!is_editing(&app));
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
        assert_eq!(app.selected, selected);
        assert_eq!(info_size(&app), Some(Size::Bytes(3)));
        assert_eq!(app.preview, Preview::Text("xya".into()));
        assert_eq!(app.deadline(), None);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_directory_counts_as_directory() {
        let dir = fixture();
        std::os::unix::fs::symlink(dir.path().join("beta"), dir.path().join("link")).unwrap();
        let app = App::new(dir.path()).unwrap();
        let link = app.entries.iter().find(|e| e.name == "link").unwrap();
        assert!(link.is_dir);
    }

    // --- preview scrolling ---

    #[test]
    fn scrolled_respects_the_bounds() {
        let (len, visible) = (12, 5);
        let max = len - visible;
        assert_eq!(scrolled(0, Action::ScrollUp, len, visible), Some(0));
        assert_eq!(scrolled(0, Action::ScrollDown, len, visible), Some(1));
        assert_eq!(scrolled(max, Action::ScrollDown, len, visible), Some(max));
        assert_eq!(scrolled(1, Action::PageDown, len, visible), Some(6));
        assert_eq!(scrolled(6, Action::PageDown, len, visible), Some(max));
        assert_eq!(scrolled(6, Action::PageUp, len, visible), Some(1));
        assert_eq!(scrolled(3, Action::PageUp, len, visible), Some(0));
        assert_eq!(scrolled(3, Action::ScrollTop, len, visible), Some(0));
        assert_eq!(scrolled(0, Action::ScrollBottom, len, visible), Some(max));
        // An offset from before a change is clamped on the next scroll.
        assert_eq!(scrolled(100, Action::ScrollUp, len, visible), Some(max));
    }

    #[test]
    fn scrolled_is_a_noop_when_everything_fits() {
        for action in [Action::ScrollDown, Action::PageDown, Action::ScrollBottom] {
            assert_eq!(scrolled(0, action, 5, 5), Some(0), "{action:?}");
            assert_eq!(scrolled(0, action, 0, 5), Some(0), "{action:?}");
        }
        // No visible rows: no panic, a page is still one line.
        assert_eq!(scrolled(0, Action::PageDown, 3, 0), Some(1));
    }

    #[test]
    fn scrolled_ignores_other_actions() {
        assert_eq!(scrolled(2, Action::Quit, 10, 3), None);
        assert_eq!(scrolled(2, Action::ToggleFocus, 10, 3), None);
        assert_eq!(step(2, Action::Open, 3), None);
    }

    #[test]
    fn position_label_only_when_not_everything_fits() {
        assert_eq!(position_label(0, 5, 5), None);
        assert_eq!(position_label(0, 5, 3), None);
        assert_eq!(position_label(0, 0, 3), None);
        assert_eq!(position_label(0, 5, 12).as_deref(), Some(" 1–5 / 12 "));
        assert_eq!(position_label(7, 5, 12).as_deref(), Some(" 8–12 / 12 "));
    }

    #[test]
    fn preview_rows_leave_room_for_status_bar_and_borders() {
        assert_eq!(pane_visible_rows(24), 21);
        assert_eq!(pane_visible_rows(3), 0);
        assert_eq!(pane_visible_rows(0), 0);
    }

    #[test]
    fn preview_lines_of_each_kind() {
        let text = Preview::Text("a\nb\nc\n".into());
        assert_eq!(text.line_count(), 3);
        assert_eq!(line_texts(&text.visible_lines(1, 5)), ["b", "c"]);
        let hex = Preview::Hex(hexdump(&[b'x'; 20], &THEME));
        assert_eq!(hex.line_count(), 2);
        let visible = hex.visible_lines(1, 5);
        assert_eq!(
            visible,
            hexdump(&[b'x'; 20], &THEME)[1..],
            "styles are kept"
        );
        let dir = dir_preview(&["d/"], 0);
        assert_eq!(line_texts(&dir.visible_lines(0, 3)), ["d/"]);
        for preview in [
            Preview::Text(String::new()),
            Preview::NotRegularFile,
            Preview::Error("e".into()),
            Preview::Empty,
        ] {
            assert_eq!(preview.line_count(), 0, "{preview:?}");
            assert!(preview.visible_lines(0, 5).is_empty(), "{preview:?}");
        }
    }

    /// Viewer with `long.txt` (100 lines "line 0" … "line 99") and
    /// `short.txt`, 24 rows high (21 rows per pane).
    fn scroll_fixture() -> (TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.path().join("long.txt"), text).unwrap();
        fs::write(dir.path().join("short.txt"), "short").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.set_viewport_height(24);
        (dir, app)
    }

    // --- focus (Tab) ---

    #[test]
    fn tab_switches_the_focus_and_the_keymap_mode() {
        let (_dir, mut app) = scroll_fixture();
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.current_mode(), Mode::ViewerList);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Preview);
        assert_eq!(app.current_mode(), Mode::ViewerPreview);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.current_mode(), Mode::ViewerList);
    }

    #[test]
    fn tab_works_without_anything_to_scroll() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(dir.path()).unwrap();
        assert_eq!(app.preview, Preview::Empty);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Preview);
        for key in [KeyCode::Down, KeyCode::PageDown, KeyCode::End] {
            app.handle_key(key);
            assert_eq!(app.preview_offset, 0, "{key:?}");
        }
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::List);
    }

    #[cfg(unix)]
    #[test]
    fn tab_works_on_a_message_preview() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(dir.path().join("pipe"))
            .status()
            .unwrap();
        assert!(status.success());
        let mut app = App::new(dir.path()).unwrap();
        assert_eq!(app.preview, Preview::NotRegularFile);
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::End);
        assert_eq!(app.focus, Focus::Preview);
        assert_eq!(app.preview_offset, 0);
    }

    #[test]
    fn keys_scroll_the_preview_within_its_bounds() {
        let (_dir, mut app) = scroll_fixture();
        assert_eq!(selected_name(&app), Some("long.txt"));
        app.handle_key(KeyCode::Tab);
        let max = 100 - 21;
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Down);
        assert_eq!(app.preview_offset, 2);
        app.handle_key(KeyCode::Char('k'));
        assert_eq!(app.preview_offset, 1);
        app.handle_key(KeyCode::PageDown);
        assert_eq!(app.preview_offset, 22);
        app.handle_key(KeyCode::End);
        assert_eq!(app.preview_offset, max);
        app.handle_key(KeyCode::Down);
        assert_eq!(app.preview_offset, max);
        app.handle_key(KeyCode::PageUp);
        assert_eq!(app.preview_offset, max - 21);
        app.handle_key(KeyCode::Home);
        assert_eq!(app.preview_offset, 0);
        app.handle_key(KeyCode::Up);
        assert_eq!(app.preview_offset, 0);
        // Scrolling never changes the selection or the focus.
        assert_eq!(selected_name(&app), Some("long.txt"));
        assert_eq!(app.focus, Focus::Preview);
    }

    #[test]
    fn backspace_does_nothing_in_the_preview() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        assert_eq!(selected_name(&app), Some("Alpha"));
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Backspace);
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
        assert_eq!(selected_name(&app), Some("Alpha"));
        assert_eq!(app.focus, Focus::Preview);
    }

    #[test]
    fn enter_in_the_preview_opens_like_in_the_list() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        // A file: into the editor, the focus stays on the preview.
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Enter);
        assert!(is_editing(&app));
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.focus, Focus::Preview);
        // A directory: into it, the focus goes back to the list.
        select(&mut app, "beta");
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Preview);
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.cwd, dir.path().join("beta").canonicalize().unwrap());
        assert_eq!(app.focus, Focus::List);
    }

    #[test]
    fn e_does_nothing_in_the_viewer() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        for focus in [Focus::List, Focus::Preview] {
            app.focus = focus;
            app.handle_key(KeyCode::Char('e'));
            assert!(!is_editing(&app), "{focus:?}");
            assert_eq!(app.status_message, None, "{focus:?}");
        }
    }

    #[test]
    fn hexdump_and_directories_scroll_too() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("many")).unwrap();
        for i in 0..30 {
            fs::write(dir.path().join(format!("many/{i:02}")), "").unwrap();
        }
        fs::write(dir.path().join("z.bin"), vec![0u8; 4096]).unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.set_viewport_height(24);
        assert_eq!(selected_name(&app), Some("many"));
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::End);
        assert_eq!(app.preview_offset, 30 - 21);
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Down); // z.bin: 256 hexdump lines
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::End);
        assert_eq!(app.preview_offset, 256 - 21);
    }

    #[test]
    fn short_previews_do_not_scroll() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Down); // short.txt
        app.handle_key(KeyCode::Tab);
        for key in [KeyCode::PageDown, KeyCode::End, KeyCode::Down] {
            app.handle_key(key);
            assert_eq!(app.preview_offset, 0, "{key:?}");
        }
    }

    #[test]
    fn list_keys_move_the_selection_by_lines_pages_and_to_the_ends() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..50 {
            fs::write(dir.path().join(format!("f{i:02}")), "").unwrap();
        }
        let mut app = App::new(dir.path()).unwrap();
        app.set_viewport_height(24); // 21 list rows per page
        let cases = [
            (KeyCode::PageDown, 21),
            (KeyCode::PageDown, 42),
            (KeyCode::PageDown, 49),
            (KeyCode::Down, 49),
            (KeyCode::PageUp, 28),
            (KeyCode::Char('k'), 27),
            (KeyCode::Home, 0),
            (KeyCode::Up, 0),
            (KeyCode::End, 49),
        ];
        for (key, selected) in cases {
            app.handle_key(key);
            assert_eq!(app.selected, selected, "{key:?}");
            assert_eq!(app.preview_offset, 0, "{key:?}");
        }
        assert_eq!(selected_name(&app), Some("f49"));
    }

    #[test]
    fn list_keys_on_an_empty_directory_do_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(dir.path()).unwrap();
        for key in [KeyCode::PageDown, KeyCode::End, KeyCode::Home] {
            app.handle_key(key);
            assert_eq!(app.selected, 0, "{key:?}");
        }
    }

    #[test]
    fn another_selection_starts_at_the_top() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        assert_ne!(app.preview_offset, 0);
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Down);
        assert_eq!(app.preview_offset, 0);
        app.handle_key(KeyCode::Up); // back to long.txt: top again
        assert_eq!(app.preview_offset, 0);
    }

    #[test]
    fn reloading_the_same_file_keeps_offset_and_focus() {
        let (dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        assert_eq!(app.preview_offset, 21);
        app.handle_key(KeyCode::F(5));
        assert_eq!(app.preview_offset, 21);
        assert_eq!(app.focus, Focus::Preview);

        // The file got shorter: the offset is clamped to its new end.
        let text: String = (0..30).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.path().join("long.txt"), text).unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(app.preview_offset, 30 - 21);
        assert_eq!(app.focus, Focus::Preview);
    }

    #[test]
    fn focus_falls_back_to_the_list_when_the_selection_changes() {
        let (dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        fs::remove_file(dir.path().join("long.txt")).unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(selected_name(&app), Some("short.txt"));
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.preview_offset, 0);
    }

    #[test]
    fn focus_falls_back_to_the_list_when_the_directory_vanishes() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Preview);
        fs::remove_dir_all(dir.path().join("beta")).unwrap();
        app.handle_key(KeyCode::F(5));
        assert!(
            app.status_text()
                .is_some_and(|m| m.starts_with("Directory unavailable")),
            "{:?}",
            app.status_message
        );
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.preview_offset, 0);
    }

    #[test]
    fn closing_the_editor_keeps_offset_and_focus() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        app.handle_key(KeyCode::Enter);
        assert!(is_editing(&app));
        app.handle_key(KeyCode::Esc);
        assert!(!is_editing(&app));
        assert_eq!(app.preview_offset, 21);
        assert_eq!(app.focus, Focus::Preview);
    }

    #[test]
    fn tab_does_not_switch_the_focus_in_the_editor() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Enter);

        // In the editor Tab is text.
        app.handle_key(KeyCode::Tab);
        assert_ne!(editor(&app).textarea.lines()[0], "line 0");
        assert_eq!(app.focus, Focus::Preview);

        // In the search it switches the search mode.
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        let mode = |app: &App| editor(app).search().map(crate::search::Search::mode);
        let before = mode(&app);
        app.handle_key(KeyCode::Tab);
        assert_ne!(mode(&app), before);
        app.handle_key(KeyCode::Esc);

        // The close popup and the help page ignore it.
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.current_mode(), Mode::ConfirmClose);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.current_mode(), Mode::ConfirmClose);
        app.handle_key(KeyCode::F(1));
        app.handle_key(KeyCode::Tab);
        assert!(app.help.is_some());
        app.handle_key(KeyCode::F(1));

        app.handle_key(KeyCode::Char('d')); // discard
        assert!(!is_editing(&app));
        assert_eq!(app.focus, Focus::Preview);
    }

    #[test]
    fn help_of_the_preview_focus_describes_scrolling() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::F(1));
        let page = app.help.as_ref().unwrap();
        assert_eq!(page.mode(), Mode::ViewerPreview);
        assert!(page.items().contains(&("j/k ↑/↓", "scroll")));
        assert!(page.items().contains(&("Enter", "open dir / edit file")));
        assert!(!page.items().iter().any(|(keys, _)| *keys == "Backspace"));
        // Keys go to the help page, the focus underneath stays.
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.focus, Focus::Preview);
    }

    // --- select all (Ctrl+A) ---

    #[test]
    fn ctrl_a_does_nothing_in_the_viewer() {
        let (_dir, mut app) = scroll_fixture();
        for focus in [Focus::List, Focus::Preview] {
            if app.focus != focus {
                app.handle_key(KeyCode::Tab);
                app.handle_key(KeyCode::Char('j')); // scrolled preview
            }
            let (selected, offset) = (app.selected, app.preview_offset);
            app.handle_key(ctrl('a'));
            assert_eq!(app.focus, focus);
            assert_eq!((app.selected, app.preview_offset), (selected, offset));
            assert!(!is_editing(&app));
        }
    }

    #[test]
    fn help_page_over_the_editor_ignores_ctrl_a() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Enter);
        let lines = editor(&app).textarea.lines().to_vec();
        app.handle_key(KeyCode::F(1));
        app.handle_key(ctrl('a'));
        assert!(app.help.is_some());
        app.handle_key(KeyCode::Esc);
        assert!(app.help.is_none());
        assert!(!editor(&app).textarea.is_selecting());
        assert_eq!(editor(&app).textarea.lines(), lines);
        assert!(!editor(&app).is_modified());

        // In the editor itself it selects.
        app.handle_key(ctrl('a'));
        assert!(editor(&app).textarea.is_selecting());
    }

    // --- refresh (F5) ---

    fn selected_name(app: &App) -> Option<&str> {
        app.selected_entry().map(|e| e.name.as_str())
    }

    fn entry(name: &str) -> Entry {
        Entry {
            name: name.into(),
            path: PathBuf::from(name),
            is_dir: false,
        }
    }

    #[test]
    fn reselect_prefers_the_name_then_clamps_the_index() {
        let entries = [entry("a"), entry("b"), entry("c")];
        assert_eq!(reselect(&entries, Some("c"), 0), 2);
        assert_eq!(reselect(&entries, Some("gone"), 1), 1);
        assert_eq!(reselect(&entries, Some("gone"), 7), 2);
        assert_eq!(reselect(&entries, None, 1), 1);
        assert_eq!(reselect::<Entry>(&[], Some("a"), 3), 0);
    }

    #[test]
    fn scroll_offset_is_clamped_to_fill_the_view() {
        assert_eq!(clamp_scroll_offset(20, 30, 6), 20);
        assert_eq!(clamp_scroll_offset(24, 30, 6), 24);
        assert_eq!(clamp_scroll_offset(25, 30, 6), 24);
        assert_eq!(clamp_scroll_offset(25, 3, 6), 0);
        assert_eq!(clamp_scroll_offset(5, 0, 6), 0);
        assert_eq!(clamp_scroll_offset(5, 10, 0), 5);
    }

    #[test]
    fn refresh_shows_new_entries() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        fs::create_dir(dir.path().join("gamma")).unwrap();
        fs::write(dir.path().join("c.txt"), "c").unwrap();
        assert_eq!(names(&app), ["Alpha", "beta", "A.txt", "b.txt"]);

        app.handle_key(KeyCode::F(5));
        assert_eq!(
            names(&app),
            ["Alpha", "beta", "gamma", "A.txt", "b.txt", "c.txt"]
        );
        assert_eq!(app.status_message, None);
    }

    #[test]
    fn refresh_drops_deleted_entries() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        fs::remove_dir_all(dir.path().join("beta")).unwrap();
        fs::remove_file(dir.path().join("A.txt")).unwrap();

        app.handle_key(KeyCode::F(5));
        assert_eq!(names(&app), ["Alpha", "b.txt"]);
    }

    #[test]
    fn refresh_keeps_selection_by_name() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "b.txt");
        assert_eq!(app.selected, 3);

        // One entry before b.txt disappears, two new ones appear before it.
        fs::remove_dir(dir.path().join("Alpha")).unwrap();
        fs::write(dir.path().join("a0.txt"), "").unwrap();
        fs::write(dir.path().join("a1.txt"), "").unwrap();
        app.handle_key(KeyCode::F(5));

        assert_eq!(names(&app), ["beta", "A.txt", "a0.txt", "a1.txt", "b.txt"]);
        assert_eq!(selected_name(&app), Some("b.txt"));
        assert_eq!(app.selected, 4);
        assert_eq!(app.preview, Preview::Text("hello    world\n".into()));
    }

    #[test]
    fn refresh_after_selected_entry_was_deleted() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();

        // Same position when possible.
        select(&mut app, "beta");
        fs::remove_dir_all(dir.path().join("beta")).unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(app.selected, 1);
        assert_eq!(selected_name(&app), Some("A.txt"));
        assert_eq!(app.preview, Preview::Text("a".into()));

        // The last entry goes: the selection moves to the new last entry.
        select(&mut app, "b.txt");
        fs::remove_file(dir.path().join("b.txt")).unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(selected_name(&app), Some("A.txt"));

        // Everything goes: empty list, nothing selected.
        fs::remove_dir(dir.path().join("Alpha")).unwrap();
        fs::remove_file(dir.path().join("A.txt")).unwrap();
        app.handle_key(KeyCode::F(5));
        assert!(app.entries.is_empty());
        assert_eq!(app.selected, 0);
        assert_eq!(app.preview, Preview::Empty);
        assert_eq!(app.info, InfoState::None);

        // Refreshing an empty directory again, and new content showing up.
        app.handle_key(KeyCode::F(5));
        fs::write(dir.path().join("new.txt"), "new").unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(selected_name(&app), Some("new.txt"));
        assert_eq!(app.preview, Preview::Text("new".into()));
    }

    #[test]
    fn refresh_updates_preview_and_info_of_the_selected_file() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        fs::write(dir.path().join("A.txt"), "changed").unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(app.preview, Preview::Text("changed".into()));
        assert_eq!(info_size(&app), Some(Size::Bytes(7)));
    }

    #[test]
    fn refresh_when_directory_was_deleted() {
        let dir = fixture();
        fs::create_dir_all(dir.path().join("beta/deep/deeper")).unwrap();
        let mut app = App::new(dir.path().join("beta/deep/deeper")).unwrap();

        // Two levels vanish: the nearest existing ancestor is used.
        fs::remove_dir_all(dir.path().join("beta/deep")).unwrap();
        app.handle_key(KeyCode::F(5));

        let beta = dir.path().join("beta").canonicalize().unwrap();
        assert_eq!(app.cwd, beta);
        assert_eq!(names(&app), ["inner.txt"]);
        assert_eq!(
            app.status_text(),
            Some(format!("Directory unavailable, moved up to {}", beta.display()).as_str())
        );
        assert_eq!(
            app.status_message.as_ref().map(|m| m.kind),
            Some(MessageKind::Error)
        );
        // The message goes away with the next key.
        app.handle_key(KeyCode::Char('z'));
        assert_eq!(app.status_message, None);
    }

    #[cfg(unix)]
    #[test]
    fn refresh_when_directory_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = fixture();
        let locked = dir.path().join("beta");
        let mut app = App::new(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(&locked).is_ok(); // e.g. running as root
        if !readable {
            app.handle_key(KeyCode::F(5));
        }
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            return;
        }

        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
        // The directory still exists, so it is selected.
        assert_eq!(selected_name(&app), Some("beta"));
        assert!(
            app.status_text()
                .is_some_and(|m| m.starts_with("Directory unavailable, moved up to ")),
            "{:?}",
            app.status_message
        );
    }

    #[test]
    fn f5_reloads_the_editor_but_not_the_viewer_and_is_a_noop_in_search() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        fs::write(dir.path().join("outside.txt"), "").unwrap();

        let editor_state = |app: &App| match &app.screen {
            Screen::Editor(editor) => (
                editor.textarea.lines().to_vec(),
                editor.is_modified(),
                editor.cursor_position(),
                editor.search().map(|s| s.query().to_string()),
            ),
            Screen::Viewer => panic!("editor closed"),
        };

        // In the editor F5 reloads the file (unchanged here).
        app.handle_key(KeyCode::F(5));
        assert_eq!(
            editor_state(&app),
            (vec!["a".to_string()], false, editor_cursor(1, 1), None)
        );
        assert_eq!(
            editor(&app).message().map(|m| m.text.as_str()),
            Some("Reloaded")
        );

        // In the search field F5 does nothing.
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        app.handle_key(KeyCode::Char('a'));
        let before = editor_state(&app);
        app.handle_key(KeyCode::F(5));
        assert_eq!(editor_state(&app), before);
        assert_eq!(before.3.as_deref(), Some("a"));
        assert!(editor(&app).message().is_none());

        // The viewer list was not reloaded behind the editor's back.
        assert!(!names(&app).contains(&"outside.txt"));
        app.handle_key(KeyCode::Esc); // close search
        app.handle_key(KeyCode::Esc); // close editor
        assert!(!is_editing(&app));
        app.handle_key(KeyCode::F(5));
        assert!(names(&app).contains(&"outside.txt"));
        assert_eq!(selected_name(&app), Some("A.txt"));
    }

    fn editor_cursor(line: usize, column: usize) -> crate::statusbar::CursorPosition {
        crate::statusbar::CursorPosition {
            line,
            column,
            total: 1,
        }
    }

    // --- help page (F1) ---

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn help_mode(app: &App) -> Option<Mode> {
        app.help.as_ref().map(HelpPage::mode)
    }

    fn editor(app: &App) -> &Editor {
        match &app.screen {
            Screen::Editor(editor) => editor,
            Screen::Viewer => panic!("editor closed"),
        }
    }

    // --- copied text: yank buffer across editors, system clipboard ---

    /// Opens `name` in the editor, selects everything and copies it (^C).
    fn copy_all_of(app: &mut App, name: &str) {
        select(app, name);
        app.handle_key(KeyCode::Enter);
        assert!(is_editing(app));
        app.handle_key(ctrl('a'));
        app.handle_key(ctrl('c'));
    }

    fn with_clipboard(app: App, mode: sysclip::Mode, command: Option<Vec<String>>) -> App {
        app.with_behavior(Behavior {
            clipboard: mode,
            ..Behavior::default()
        })
        .with_system_clipboard(command)
    }

    #[test]
    fn copied_text_is_pasted_into_the_next_file() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        copy_all_of(&mut app, "A.txt");
        app.handle_key(KeyCode::Esc);
        assert!(!is_editing(&app));

        select(&mut app, "b.txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(ctrl('y'));
        assert_eq!(editor(&app).textarea.lines()[0], "ahello\tworld");
        // `App::new` leaves the system clipboard alone.
        assert_eq!(app.take_terminal_output(), None);
        assert!(app.clipboard_launch.is_none());
    }

    #[test]
    fn osc52_sends_the_copied_text_to_the_terminal_once() {
        let dir = fixture();
        let mut app = with_clipboard(App::new(dir.path()).unwrap(), sysclip::Mode::Osc52, None);
        copy_all_of(&mut app, "A.txt");
        assert_eq!(
            app.take_terminal_output().as_deref(),
            Some("\x1b]52;c;YQ==\x07")
        );
        assert_eq!(app.take_terminal_output(), None);
        // Moving the cursor copies nothing.
        app.handle_key(KeyCode::Left);
        assert_eq!(app.take_terminal_output(), None);
    }

    #[test]
    fn clipboard_off_keeps_the_text_in_kiekin() {
        let dir = fixture();
        let command = vec!["/nonexistent/kiekin-copy".to_string()];
        let mut app = with_clipboard(
            App::new(dir.path()).unwrap(),
            sysclip::Mode::Off,
            Some(command),
        );
        copy_all_of(&mut app, "A.txt");
        assert_eq!(app.take_terminal_output(), None);
        assert!(app.clipboard_launch.is_none());
        assert_eq!(editor(&app).message(), None);
    }

    /// Ticks until the clipboard program is no longer watched.
    #[cfg(unix)]
    fn tick_until_copied(app: &mut App) {
        let end = Instant::now() + Duration::from_secs(10);
        while app.clipboard_launch.is_some() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            app.tick(Instant::now());
        }
        assert!(app.clipboard_launch.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn the_clipboard_command_gets_the_copied_text() {
        let dir = fixture();
        let out = tempfile::tempdir().unwrap();
        let file = out.path().join("clip");
        let command = vec![
            "sh".to_string(),
            "-c".to_string(),
            format!("cat > '{}'", file.display()),
        ];
        let mut app = with_clipboard(
            App::new(dir.path()).unwrap(),
            sysclip::Mode::Auto,
            Some(command),
        );
        copy_all_of(&mut app, "b.txt");
        tick_until_copied(&mut app);
        assert_eq!(fs::read_to_string(&file).unwrap(), "hello\tworld");
        assert_eq!(editor(&app).message(), None);
        assert_eq!(app.take_terminal_output(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_clipboard_command_shows_in_the_editor() {
        let dir = fixture();
        let mut app = with_clipboard(
            App::new(dir.path()).unwrap(),
            sysclip::Mode::Auto,
            Some(vec!["false".to_string()]),
        );
        copy_all_of(&mut app, "A.txt");
        tick_until_copied(&mut app);
        let message = editor(&app).message().unwrap();
        assert_eq!(message.kind, MessageKind::Error);
        assert_eq!(
            message.text,
            "Clipboard failed: 'false' exited with code 1 – check config 'clipboard_command'"
        );
    }

    /// Lines, modified flag, cursor, search (query and mode) and popup.
    type EditorSnapshot = (
        Vec<String>,
        bool,
        crate::statusbar::CursorPosition,
        Option<(String, crate::search::SearchMode)>,
        Option<crate::editor::Confirm>,
    );

    /// Everything about the editor that the help page must not change.
    fn editor_snapshot(app: &App) -> EditorSnapshot {
        let editor = editor(app);
        (
            editor.textarea.lines().to_vec(),
            editor.is_modified(),
            editor.cursor_position(),
            editor.search().map(|s| (s.query().to_string(), s.mode())),
            editor.confirm(),
        )
    }

    #[test]
    fn f1_opens_and_closes_help_in_the_viewer() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        let (selected, cwd) = (app.selected, app.cwd.clone());

        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), Some(Mode::ViewerList));
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), None);

        app.handle_key(KeyCode::F(1));
        app.handle_key(KeyCode::Esc);
        assert_eq!(help_mode(&app), None);
        assert!(matches!(app.screen, Screen::Viewer));
        assert_eq!((app.selected, &app.cwd), (selected, &cwd));
        assert_eq!(app.preview, Preview::Text("a".into()));
    }

    #[test]
    fn help_returns_to_the_editor_search_and_popup() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('x'));

        // Editor: Esc closes the help, not the editor.
        let before = editor_snapshot(&app);
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), Some(Mode::Editor));
        app.handle_key(KeyCode::Esc);
        assert_eq!(help_mode(&app), None);
        assert_eq!(editor_snapshot(&app), before);
        assert_eq!(app.current_mode(), Mode::Editor);

        // Search: query and mode survive.
        app.handle_key(ctrl('g'));
        app.handle_key(KeyCode::Char('x'));
        app.handle_key(KeyCode::Tab); // regex mode
        let before = editor_snapshot(&app);
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), Some(Mode::Search));
        app.handle_key(KeyCode::F(1));
        assert_eq!(app.current_mode(), Mode::Search);
        assert_eq!(editor_snapshot(&app), before);
        app.handle_key(KeyCode::Esc); // close search

        // Popup: still asking afterwards.
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.current_mode(), Mode::ConfirmClose);
        let before = editor_snapshot(&app);
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), Some(Mode::ConfirmClose));
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.current_mode(), Mode::ConfirmClose);
        assert_eq!(editor_snapshot(&app), before);
    }

    #[test]
    fn keys_do_not_reach_the_viewer_while_help_is_open() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        fs::write(dir.path().join("new.txt"), "").unwrap();
        app.handle_key(KeyCode::F(1));
        for key in [
            KeyCode::Char('q'),
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Char('e'),
            KeyCode::Enter,
            KeyCode::Backspace,
            KeyCode::F(5),
            KeyCode::Char('x'),
        ] {
            app.handle_key(key);
        }
        assert!(!app.should_quit);
        assert_eq!(help_mode(&app), Some(Mode::ViewerList));
        app.handle_key(KeyCode::Esc);
        assert!(matches!(app.screen, Screen::Viewer));
        assert_eq!(app.selected, 0);
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
        assert!(!names(&app).contains(&"new.txt"), "F5 was not applied");
    }

    #[test]
    fn keys_do_not_reach_the_editor_while_help_is_open() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::F(1));
        for key in [
            KeyEvent::from(KeyCode::Char('x')),
            KeyEvent::from(KeyCode::Char('?')),
            KeyEvent::from(KeyCode::Enter),
            KeyEvent::from(KeyCode::Backspace),
            KeyEvent::from(KeyCode::Tab),
            ctrl('s'),
            ctrl('g'),
            ctrl('u'),
        ] {
            app.handle_key(key);
        }
        app.handle_key(KeyCode::Esc);
        assert_eq!(
            editor_snapshot(&app),
            (
                vec!["a".to_string()],
                false,
                editor_cursor(1, 1),
                None,
                None
            )
        );
        assert_eq!(fs::read_to_string(dir.path().join("A.txt")).unwrap(), "a");
        assert!(editor(&app).message().is_none(), "nothing was saved");
    }

    #[test]
    fn help_scrolls_with_the_viewport() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.set_viewport_height(6); // 2 table rows of 22
        app.handle_key(KeyCode::F(1));
        let offset = |app: &App| app.help.as_ref().unwrap().offset();
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Down);
        assert_eq!(offset(&app), 2);
        app.handle_key(KeyCode::Up);
        app.handle_key(KeyCode::Char('k'));
        app.handle_key(KeyCode::Char('k'));
        assert_eq!(offset(&app), 0);
        app.handle_key(KeyCode::PageDown);
        assert_eq!(offset(&app), 2);
        app.handle_key(KeyCode::End);
        assert_eq!(offset(&app), 21);
        app.handle_key(KeyCode::Home);
        assert_eq!(offset(&app), 0);

        // A tall terminal: everything fits, scrolling does nothing.
        app.set_viewport_height(40);
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::End);
        assert_eq!(offset(&app), 0);

        // Reopening starts at the top.
        app.set_viewport_height(6);
        app.handle_key(KeyCode::End);
        app.handle_key(KeyCode::F(1));
        app.handle_key(KeyCode::F(1));
        assert_eq!(offset(&app), 0);
    }

    #[test]
    fn question_mark_is_text_in_editor_and_search() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('?'));
        assert_eq!(help_mode(&app), None);
        assert_eq!(editor(&app).textarea.lines(), ["?a"]);

        app.handle_key(ctrl('g'));
        app.handle_key(KeyCode::Char('?'));
        app.handle_key(KeyCode::Char('h'));
        assert_eq!(help_mode(&app), None);
        assert_eq!(editor(&app).search().unwrap().query(), "?h");
    }

    #[test]
    fn opening_help_keeps_the_viewer_message() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('.')); // "Showing hidden files"
        let message = app.status_message.clone();
        assert!(message.is_some());
        app.handle_key(KeyCode::F(1));
        app.handle_key(KeyCode::F(1));
        assert_eq!(app.status_message, message);
        // The next viewer key clears it as before.
        app.handle_key(KeyCode::Char('z'));
        assert_eq!(app.status_message, None);
    }

    // --- reload (F5 in the editor) ---

    #[test]
    fn f5_on_the_editor_help_page_does_nothing() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        fs::write(dir.path().join("A.txt"), "changed").unwrap();

        app.handle_key(KeyCode::F(1));
        app.handle_key(KeyCode::F(5));
        assert_eq!(help_mode(&app), Some(Mode::Editor));
        app.handle_key(KeyCode::Esc);
        assert_eq!(editor(&app).textarea.lines(), ["a"]);
        assert!(editor(&app).message().is_none());

        // Back in the editor, F5 works.
        app.handle_key(KeyCode::F(5));
        assert_eq!(editor(&app).textarea.lines(), ["changed"]);
    }

    #[test]
    fn f1_in_the_reload_popup_returns_to_the_popup() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('x'));
        fs::write(dir.path().join("A.txt"), "disk").unwrap();

        app.handle_key(KeyCode::F(5));
        assert_eq!(app.current_mode(), Mode::ConfirmReload);
        let before = editor_snapshot(&app);
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), Some(Mode::ConfirmReload));
        app.handle_key(KeyCode::Char('r')); // ignored on the help page
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.current_mode(), Mode::ConfirmReload);
        assert_eq!(editor_snapshot(&app), before);

        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.current_mode(), Mode::Editor);
        assert_eq!(editor(&app).textarea.lines(), ["disk"]);
        assert!(!editor(&app).is_modified());
    }

    // --- hidden entries (".") ---

    /// `fixture()` plus a hidden directory `.config/` and a hidden file
    /// `.hidden` (20 lines). All entries: `.config`, `Alpha`, `beta`,
    /// `.hidden`, `A.txt`, `b.txt`.
    fn hidden_fixture() -> TempDir {
        let dir = fixture();
        fs::create_dir(dir.path().join(".config")).unwrap();
        fs::write(dir.path().join(".hidden"), "line\n".repeat(20)).unwrap();
        dir
    }

    fn select_name(app: &mut App, name: &str) {
        app.handle_key(KeyCode::Home);
        while app.selected_entry().map(|e| e.name.as_str()) != Some(name) {
            let before = app.selected;
            app.handle_key(KeyCode::Down);
            assert_ne!(app.selected, before, "{name} not listed");
        }
    }

    #[test]
    fn hidden_entries_are_left_out_by_default() {
        let dir = hidden_fixture();
        let app = App::new(dir.path()).unwrap();
        assert!(!app.show_hidden);
        assert_eq!(names(&app), ["Alpha", "beta", "A.txt", "b.txt"]);
        assert_eq!(app.hidden, 2);
    }

    #[test]
    fn dot_shows_and_hides_hidden_entries() {
        let dir = hidden_fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('.'));
        assert!(app.show_hidden);
        assert_eq!(
            names(&app),
            [".config", "Alpha", "beta", ".hidden", "A.txt", "b.txt"]
        );
        assert_eq!(app.hidden, 0);
        assert_eq!(app.status_text(), Some("Showing hidden files"));

        app.handle_key(KeyCode::Char('.'));
        assert!(!app.show_hidden);
        assert_eq!(names(&app), ["Alpha", "beta", "A.txt", "b.txt"]);
        assert_eq!(app.hidden, 2);
        assert_eq!(app.status_text(), Some("Hiding hidden files (2)"));
        // Gone with the next key, like every status message.
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(app.status_message, None);
    }

    #[test]
    fn toggling_keeps_a_visible_selection() {
        let dir = hidden_fixture();
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(app.selected_entry().unwrap().name, "b.txt");
        assert_eq!(app.selected, 5);
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(app.selected_entry().unwrap().name, "b.txt");
        assert_eq!(app.selected, 3);
    }

    #[test]
    fn toggling_keeps_the_preview_of_the_same_entry() {
        let dir = hidden_fixture();
        let long: String = (0..40).map(|i| format!("{i}\n")).collect();
        fs::write(dir.path().join("b.txt"), long).unwrap();
        let mut app = App::new(dir.path()).unwrap();
        app.set_viewport_height(10);
        select_name(&mut app, "b.txt");
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        app.handle_key(KeyCode::Tab);
        let offset = app.preview_offset;
        assert!(offset > 0);
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(app.preview_offset, offset, "same file, same position");
    }

    #[test]
    fn hiding_the_selected_dotfile_selects_its_next_neighbor() {
        let dir = hidden_fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.set_viewport_height(10);
        app.handle_key(KeyCode::Char('.'));
        select_name(&mut app, ".hidden");
        // Scroll its preview, then back to the list for ".".
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        assert!(app.preview_offset > 0);
        app.handle_key(KeyCode::Tab);

        app.handle_key(KeyCode::Char('.'));
        assert_eq!(app.selected_entry().unwrap().name, "A.txt");
        assert_eq!(app.preview, Preview::Text("a".into()));
        assert_eq!(app.preview_offset, 0);
        assert_eq!(app.focus, Focus::List);

        // The first entry hidden: the next one takes its place.
        app.handle_key(KeyCode::Char('.'));
        app.handle_key(KeyCode::Home);
        assert_eq!(app.selected_entry().unwrap().name, ".config");
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(app.selected_entry().unwrap().name, "Alpha");
    }

    #[test]
    fn refresh_and_directory_changes_respect_the_filter() {
        let dir = hidden_fixture();
        fs::write(dir.path().join("beta/.secret"), "s").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "beta");
        assert_eq!(app.preview, dir_preview(&["inner.txt"], 1));
        app.handle_key(KeyCode::Enter);
        assert_eq!(names(&app), ["inner.txt"]);
        assert_eq!(app.hidden, 1);
        app.handle_key(KeyCode::Backspace);
        assert_eq!(app.selected_entry().unwrap().name, "beta");

        fs::write(dir.path().join(".new"), "").unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(names(&app), ["Alpha", "beta", "A.txt", "b.txt"]);
        assert_eq!(app.hidden, 3);

        // Shown hidden entries stay shown across directory changes.
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(app.preview, dir_preview(&[".secret", "inner.txt"], 0));
        app.handle_key(KeyCode::Enter);
        assert_eq!(names(&app), [".secret", "inner.txt"]);
        app.handle_key(KeyCode::Backspace);
        assert!(app.show_hidden);
        assert!(names(&app).contains(&".new"));
        app.handle_key(KeyCode::F(5));
        assert!(names(&app).contains(&".new"));
    }

    #[test]
    fn leaving_a_hidden_directory_with_the_filter_on_selects_the_first_entry() {
        let dir = hidden_fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('.'));
        select_name(&mut app, ".config");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('.'));
        app.handle_key(KeyCode::Backspace);
        // ".config" is not listed, so the selection falls back to index 0.
        assert_eq!(app.selected, 0);
        assert_eq!(app.selected_entry().unwrap().name, "Alpha");
    }

    #[test]
    fn directory_with_only_hidden_entries() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".a"), "a").unwrap();
        fs::write(dir.path().join(".b"), "b").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        assert!(app.entries.is_empty());
        assert_eq!(app.hidden, 2);
        assert_eq!(app.preview, Preview::Empty);
        assert_eq!(app.selected_entry(), None);

        app.handle_key(KeyCode::Char('.'));
        assert_eq!(names(&app), [".a", ".b"]);
        assert_eq!(app.preview, Preview::Text("a".into()));

        app.handle_key(KeyCode::Char('.'));
        assert!(app.entries.is_empty());
        assert_eq!(app.selected, 0);
        assert_eq!(app.preview, Preview::Empty);
    }

    #[test]
    fn dot_does_nothing_in_the_preview() {
        let dir = hidden_fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Char('.'));
        assert!(!app.show_hidden);
        assert_eq!(names(&app), ["Alpha", "beta", "A.txt", "b.txt"]);
        assert_eq!(app.focus, Focus::Preview);
        assert_eq!(app.status_message, None);
    }

    #[test]
    fn dot_is_text_in_the_editor_and_the_search() {
        let dir = hidden_fixture();
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(editor(&app).textarea.lines(), [".a"]);
        assert!(editor(&app).is_modified());

        app.handle_key(ctrl('g'));
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(
            editor(&app).search().map(crate::search::Search::query),
            Some(".")
        );
        assert!(!app.show_hidden);
    }

    fn entries_named(names: &[&str]) -> Vec<Entry> {
        names
            .iter()
            .map(|name| Entry {
                name: name.to_string(),
                path: PathBuf::from("/d").join(name),
                is_dir: false,
            })
            .collect()
    }

    #[test]
    fn reselect_nearest_keeps_the_entry_or_takes_the_next_one() {
        let all = entries_named(&[".a", "b", ".c", "d", ".e"]);
        let visible = entries_named(&["b", "d"]);
        // Still listed: same entry.
        assert_eq!(reselect_nearest(&all, 3, &visible), 1);
        assert_eq!(reselect_nearest(&visible, 1, &all), 3);
        // Gone: the next listed entry after it.
        assert_eq!(reselect_nearest(&all, 0, &visible), 0);
        assert_eq!(reselect_nearest(&all, 2, &visible), 1);
        // Gone and nothing listed after it: the last entry.
        assert_eq!(reselect_nearest(&all, 4, &visible), 1);
        // Nothing listed at all, or nothing selected before.
        assert_eq!(reselect_nearest::<_, Entry>(&all, 2, &[]), 0);
        assert_eq!(reselect_nearest::<Entry, _>(&[], 0, &visible), 0);
    }

    #[test]
    fn only_a_leading_dot_makes_an_entry_hidden() {
        for name in [".git", ".hidden", "..x", ".a.b"] {
            assert!(is_hidden(name), "{name}");
        }
        for name in [".", "..", "a.txt", "x.", "", "a..b"] {
            assert!(!is_hidden(name), "{name}");
        }
    }

    #[test]
    fn hidden_texts() {
        assert_eq!(hidden_label(false, 0), None);
        assert_eq!(hidden_label(false, 3).as_deref(), Some(" 3 hidden "));
        assert_eq!(hidden_label(true, 0).as_deref(), Some(" hidden shown "));
        assert_eq!(empty_label(0), "(empty directory)");
        assert_eq!(empty_label(2), "(empty directory, 2 hidden)");
        assert_eq!(toggle_message(true, 0), "Showing hidden files");
        assert_eq!(toggle_message(false, 0), "Hiding hidden files");
        assert_eq!(toggle_message(false, 4), "Hiding hidden files (4)");
    }

    // --- name filter ("/") ---

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle_key(KeyCode::Char(c));
        }
    }

    fn query(app: &App) -> Option<&str> {
        app.filter.as_ref().map(Filter::query)
    }

    fn visible_names(app: &App) -> Vec<&str> {
        app.visible_entries().map(|e| e.name.as_str()).collect()
    }

    const ALL: [&str; 4] = ["Alpha", "beta", "A.txt", "b.txt"];

    #[test]
    fn slash_opens_the_filter_and_typing_filters_live() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        assert_eq!(app.current_mode(), Mode::Filter);
        assert_eq!(query(&app), Some(""));
        assert_eq!(visible_names(&app), ALL, "empty field: no filter");

        app.handle_key(KeyCode::Char('b'));
        assert_eq!(visible_names(&app), ["beta", "b.txt"]);
        app.handle_key(KeyCode::Char('E'));
        assert_eq!(visible_names(&app), ["beta"], "case-insensitive");
        app.handle_key(KeyCode::Backspace);
        assert_eq!(visible_names(&app), ["beta", "b.txt"]);
        // The entries stay complete; the filter is only a view.
        assert_eq!(names(&app), ALL);
    }

    #[test]
    fn list_keys_are_filter_text() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "jke.q/");
        assert_eq!(query(&app), Some("jke.q/"));
        assert!(!app.should_quit);
        assert!(!is_editing(&app));
        assert!(!app.show_hidden);
        assert_eq!(app.current_mode(), Mode::Filter);
    }

    #[test]
    fn enter_keeps_the_filter_for_the_list_keys() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.current_mode(), Mode::ViewerList);
        assert_eq!(query(&app), Some("txt"));
        assert_eq!(visible_names(&app), ["A.txt", "b.txt"]);

        // j/k move within the matches, Enter edits the selected match.
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(selected_name(&app), Some("b.txt"));
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(selected_name(&app), Some("b.txt"), "clamped to the matches");
        app.handle_key(KeyCode::End);
        assert_eq!(app.selected, 1);
        app.handle_key(KeyCode::Enter);
        assert!(is_editing(&app));
        assert!(editor(&app).path.ends_with("b.txt"));
        // Closing the editor keeps the filter.
        app.handle_key(KeyCode::Esc);
        assert!(!is_editing(&app));
        assert_eq!(visible_names(&app), ["A.txt", "b.txt"]);
        assert_eq!(selected_name(&app), Some("b.txt"));
    }

    #[test]
    fn enter_on_a_matching_directory_opens_it_and_resets_the_filter() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "et");
        app.handle_key(KeyCode::Enter);
        assert_eq!(visible_names(&app), ["beta"]);
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.cwd, dir.path().join("beta").canonicalize().unwrap());
        assert!(app.filter.is_none());
        assert_eq!(visible_names(&app), ["inner.txt"]);
    }

    #[test]
    fn slash_edits_an_applied_filter_again() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "a");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('/'));
        assert_eq!(app.current_mode(), Mode::Filter);
        type_text(&mut app, ".");
        assert_eq!(query(&app), Some("a."));
        assert_eq!(visible_names(&app), ["A.txt"]);
    }

    #[test]
    fn esc_restores_the_full_list_and_the_selection_before_the_filter() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "a");
        assert_eq!(visible_names(&app), ["Alpha", "beta", "A.txt"]);
        assert_eq!(selected_name(&app), Some("Alpha"), "first match");
        // Applied, moved, edited again: Esc still goes back to b.txt.
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Char('/'));
        app.handle_key(KeyCode::Esc);
        assert!(app.filter.is_none());
        assert_eq!(app.current_mode(), Mode::ViewerList);
        assert_eq!(visible_names(&app), ALL);
        assert_eq!(selected_name(&app), Some("b.txt"));
    }

    #[test]
    fn esc_keeps_the_selection_when_the_old_one_is_gone() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "A.");
        app.handle_key(KeyCode::Enter);
        fs::remove_file(dir.path().join("b.txt")).unwrap();
        app.handle_key(KeyCode::F(5));
        app.handle_key(KeyCode::Char('/'));
        app.handle_key(KeyCode::Esc);
        assert_eq!(visible_names(&app), ["Alpha", "beta", "A.txt"]);
        assert_eq!(selected_name(&app), Some("A.txt"));
    }

    #[test]
    fn selection_stays_on_a_match_or_goes_to_the_first_one() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "t");
        assert_eq!(visible_names(&app), ["beta", "A.txt", "b.txt"]);
        assert_eq!(selected_name(&app), Some("A.txt"));
        assert_eq!(app.selected, 1, "index in the filtered list");
        type_text(&mut app, "x");
        assert_eq!(selected_name(&app), Some("A.txt"));
        assert_eq!(app.selected, 0);
        // A.txt drops out: the first match is selected.
        app.handle_key(ctrl('u'));
        type_text(&mut app, "b.");
        assert_eq!(visible_names(&app), ["b.txt"]);
        assert_eq!(selected_name(&app), Some("b.txt"));
        assert_eq!(app.preview, Preview::Text("hello    world\n".into()));
    }

    #[test]
    fn up_and_down_move_without_leaving_the_field() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "t");
        app.handle_key(KeyCode::Down);
        assert_eq!(selected_name(&app), Some("A.txt"));
        app.handle_key(KeyCode::Down);
        app.handle_key(KeyCode::Down);
        assert_eq!(selected_name(&app), Some("b.txt"));
        app.handle_key(KeyCode::Up);
        assert_eq!(selected_name(&app), Some("A.txt"));
        assert_eq!(app.current_mode(), Mode::Filter);
        assert_eq!(query(&app), Some("t"));
    }

    #[test]
    fn ctrl_u_clears_the_field_and_enter_on_an_empty_field_removes_the_filter() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "zzz");
        assert!(app.visible_entries().next().is_none());
        app.handle_key(ctrl('u'));
        assert_eq!(query(&app), Some(""));
        assert_eq!(visible_names(&app), ALL);
        assert_eq!(app.current_mode(), Mode::Filter);
        app.handle_key(KeyCode::Enter);
        assert!(app.filter.is_none());
        assert_eq!(app.current_mode(), Mode::ViewerList);
    }

    #[test]
    fn tab_switches_to_regex_and_the_mode_is_kept_for_the_session() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        assert_eq!(app.filter_mode, SearchMode::Text);
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "^a");
        assert!(app.visible_entries().next().is_none(), "'^' is literal");
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.filter_mode, SearchMode::Regex);
        assert_eq!(app.focus, Focus::List, "Tab does not switch panes here");
        assert_eq!(visible_names(&app), ["Alpha", "A.txt"], "applied at once");
        type_text(&mut app, "\\.");
        assert_eq!(visible_names(&app), ["A.txt"]);

        // The mode outlives Esc and directory changes; the text does not.
        app.handle_key(KeyCode::Esc);
        app.handle_key(KeyCode::Char('/'));
        assert_eq!(query(&app), Some(""));
        assert_eq!(
            app.filter.as_ref().map(Filter::mode),
            Some(SearchMode::Regex)
        );
        app.handle_key(KeyCode::Esc);
        select_name(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('/'));
        assert_eq!(
            app.filter.as_ref().map(Filter::mode),
            Some(SearchMode::Regex)
        );
        type_text(&mut app, "TXT$");
        assert_eq!(visible_names(&app), ["inner.txt"]);
    }

    #[test]
    fn invalid_regex_keeps_the_list_stable() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        app.handle_key(KeyCode::Tab);
        type_text(&mut app, "b");
        assert_eq!(visible_names(&app), ["beta", "b.txt"]);
        type_text(&mut app, "(");
        assert_eq!(visible_names(&app), ["beta", "b.txt"]);
        assert!(!app.filter.as_ref().unwrap().is_valid());
        type_text(&mut app, "[");
        assert_eq!(visible_names(&app), ["beta", "b.txt"]);
        // Enter keeps the field open while the regex is invalid.
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.current_mode(), Mode::Filter);
        app.handle_key(KeyCode::Backspace);
        type_text(&mut app, "e)");
        assert_eq!(query(&app), Some("b(e)"));
        assert_eq!(visible_names(&app), ["beta"]);
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.current_mode(), Mode::ViewerList);
    }

    #[test]
    fn no_matches_select_nothing() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "zzz");
        assert!(app.visible_entries().next().is_none());
        assert_eq!(app.selected_entry(), None);
        assert_eq!(app.preview, Preview::NoSelection);
        assert_eq!(app.info, InfoState::None);
        assert_eq!(app.truncated, None);

        // The list keys do nothing on an empty view.
        app.handle_key(KeyCode::Enter);
        for code in [
            KeyCode::Char('j'),
            KeyCode::End,
            KeyCode::Enter,
            KeyCode::Char('e'),
        ] {
            app.handle_key(code);
            assert_eq!(app.selected, 0, "{code:?}");
        }
        assert!(!is_editing(&app));
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());

        // Matches again: the first one is selected and previewed.
        app.handle_key(KeyCode::Char('/'));
        app.handle_key(ctrl('u'));
        assert_eq!(selected_name(&app), Some("Alpha"));
        assert_eq!(app.preview, dir_preview(&[], 0));
    }

    #[test]
    fn directory_changes_reset_the_filter() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "zzz");
        app.handle_key(KeyCode::Enter);
        // Backspace goes up: no filter there, the directory is selected.
        app.handle_key(KeyCode::Backspace);
        assert!(app.filter.is_none());
        assert_eq!(visible_names(&app), ALL);
        assert_eq!(selected_name(&app), Some("beta"));
    }

    #[test]
    fn falling_back_to_an_ancestor_resets_the_filter() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "inn");
        app.handle_key(KeyCode::Enter);
        fs::remove_dir_all(dir.path().join("beta")).unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
        assert!(app.filter.is_none());
        assert_eq!(visible_names(&app), ["Alpha", "A.txt", "b.txt"]);
    }

    #[test]
    fn refresh_keeps_and_reapplies_the_filter() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('j'));
        fs::write(dir.path().join("c.txt"), "c").unwrap();
        fs::write(dir.path().join("d.md"), "d").unwrap();
        app.handle_key(KeyCode::F(5));
        assert_eq!(query(&app), Some("txt"));
        assert_eq!(visible_names(&app), ["A.txt", "b.txt", "c.txt"]);
        assert_eq!(selected_name(&app), Some("b.txt"));
        assert_eq!(app.entries.len(), 6);
    }

    #[test]
    fn toggling_hidden_entries_keeps_and_reapplies_the_filter() {
        let dir = hidden_fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "h");
        app.handle_key(KeyCode::Enter);
        assert_eq!(visible_names(&app), ["Alpha"]);
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(query(&app), Some("h"));
        assert_eq!(visible_names(&app), ["Alpha", ".hidden"]);
        assert_eq!(selected_name(&app), Some("Alpha"));
        app.handle_key(KeyCode::Char('j'));
        // Hiding the selected dotfile: its nearest listed neighbor.
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(visible_names(&app), ["Alpha"]);
        assert_eq!(selected_name(&app), Some("Alpha"));
    }

    #[test]
    fn hidden_entries_are_only_found_when_shown() {
        let dir = hidden_fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, ".hid");
        assert!(app.visible_entries().next().is_none());
        assert_eq!(app.preview, Preview::NoSelection);
        assert_eq!(app.hidden, 2);
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(visible_names(&app), [".hidden"]);
        assert_eq!(selected_name(&app), Some(".hidden"));
    }

    #[test]
    fn filtering_keeps_offset_and_focus_of_the_same_entry() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.preview_offset, 21);
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "long");
        assert_eq!(selected_name(&app), Some("long.txt"));
        assert_eq!(app.preview_offset, 21, "same entry, not reloaded");
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.preview_offset, 21);
    }

    #[test]
    fn filtering_to_another_entry_starts_at_the_top() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "short");
        assert_eq!(selected_name(&app), Some("short.txt"));
        assert_eq!(app.preview_offset, 0);
        assert_eq!(app.focus, Focus::List);
        // Esc goes back to long.txt: a new selection, so from the top.
        app.handle_key(KeyCode::Esc);
        assert_eq!(selected_name(&app), Some("long.txt"));
        assert_eq!(app.preview_offset, 0);
    }

    #[test]
    fn tab_after_enter_switches_panes_with_the_filter_applied() {
        let (_dir, mut app) = scroll_fixture();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "long");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Preview);
        assert_eq!(app.current_mode(), Mode::ViewerPreview);
        app.handle_key(KeyCode::Char('/')); // unbound in the preview
        assert_eq!(app.current_mode(), Mode::ViewerPreview);
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(app.preview_offset, 1);
        assert_eq!(query(&app), Some("long"));
    }

    #[test]
    fn list_pages_are_shorter_while_the_filter_box_is_shown() {
        assert_eq!(list_visible_rows(24, false), 21);
        assert_eq!(list_visible_rows(24, true), 18);
        assert_eq!(list_visible_rows(4, true), 0);

        let dir = tempfile::tempdir().unwrap();
        for i in 0..40 {
            fs::write(dir.path().join(format!("f{i:02}.txt")), "x").unwrap();
        }
        let mut app = App::new(dir.path()).unwrap();
        app.set_viewport_height(24);
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "f");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::PageDown);
        assert_eq!(app.selected, 18);
    }

    #[test]
    fn f1_in_the_filter_shows_its_help_and_returns_to_the_field() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "a");
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), Some(Mode::Filter));
        app.handle_key(KeyCode::Char('x')); // ignored by the help page
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), None);
        assert_eq!(app.current_mode(), Mode::Filter);
        assert_eq!(query(&app), Some("a"));
    }

    // --- history view ("H") ---

    /// Viewer in the fixture root after visiting `Alpha` and `beta`:
    /// history `[root, beta, Alpha]`, no "~" shortening. Returns the
    /// canonical root.
    fn places_app(dir: &TempDir) -> (App, PathBuf) {
        let root = dir.path().canonicalize().unwrap();
        let mut app = App::new(&root).unwrap();
        app.home = None;
        for name in ["Alpha", "beta"] {
            select(&mut app, name);
            app.handle_key(KeyCode::Enter);
            app.handle_key(KeyCode::Backspace);
        }
        assert_eq!(
            history(&app),
            [root.clone(), root.join("beta"), root.join("Alpha")]
        );
        (app, root)
    }

    fn shown(path: &Path) -> String {
        path.display().to_string()
    }

    #[test]
    fn history_view_lists_the_other_places_newest_first() {
        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        app.handle_key(KeyCode::Char('H'));
        assert!(app.history_open());
        assert_eq!(app.current_mode(), Mode::History);
        // `cwd` (root) is left out; the last other place comes first.
        assert_eq!(
            visible_names(&app),
            [shown(&root.join("beta")), shown(&root.join("Alpha"))]
        );
        assert_eq!(app.selected, 0);
        // The preview shows the place's directory, like any directory.
        assert_eq!(app.preview, dir_preview(&["inner.txt"], 0));
        assert_eq!(app.cwd, root);
    }

    #[test]
    fn places_below_home_start_with_a_tilde() {
        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        app.home = Some(root);
        app.handle_key(KeyCode::Char('H'));
        assert_eq!(visible_names(&app), ["~/beta", "~/Alpha"]);
        // The filter matches the text as shown.
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "~/al");
        assert_eq!(visible_names(&app), ["~/Alpha"]);
    }

    #[test]
    fn esc_restores_the_file_list_as_it_was() {
        let dir = fixture();
        fs::write(
            dir.path().join("long.txt"),
            (0..100).map(|i| format!("line {i}\n")).collect::<String>(),
        )
        .unwrap();
        let (mut app, root) = places_app(&dir);
        app.set_viewport_height(24);
        // A filter on the files, a selection and a scrolled preview.
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        select_visible(&mut app, "long.txt");
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::PageDown);
        app.handle_key(KeyCode::Tab);
        let entries = app.entries.clone();
        let visible: Vec<String> = visible_names(&app).iter().map(|s| s.to_string()).collect();
        let (selected, offset, hidden) = (app.selected, app.preview_offset, app.hidden);
        assert!(offset > 0);

        app.handle_key(KeyCode::Char('H'));
        assert!(app.filter.is_none(), "the history starts without a filter");
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Esc);

        assert!(!app.history_open());
        assert_eq!(app.current_mode(), Mode::ViewerList);
        assert_eq!(app.cwd, root);
        assert_eq!(app.entries, entries);
        assert_eq!(visible_names(&app), visible);
        assert_eq!(app.selected, selected);
        assert_eq!(app.hidden, hidden);
        assert_eq!(query(&app), Some("txt"));
        assert!(!app.filter.as_ref().unwrap().is_editing());
        assert_eq!(selected_name(&app), Some("long.txt"));
        assert_eq!(app.preview_offset, offset);
        assert_eq!(history(&app).len(), 3, "looking is no visit");
    }

    /// Selects `name` in the list as shown (with a filter).
    fn select_visible(app: &mut App, name: &str) {
        let index = app.visible_entries().position(|e| e.name == name).unwrap();
        app.select(index);
    }

    #[test]
    fn capital_h_closes_the_view_and_drops_its_filter() {
        let dir = fixture();
        let (mut app, _root) = places_app(&dir);
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::Char('/'));
        // 'H' is text while typing the filter.
        type_text(&mut app, "aH");
        assert_eq!(query(&app), Some("aH"));
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('H'));
        assert!(!app.history_open());
        assert!(app.filter.is_none(), "the file list had no filter");
        assert_eq!(visible_names(&app), ALL);

        app.handle_key(KeyCode::Char('H'));
        assert!(app.filter.is_none(), "a new view starts without a filter");
    }

    #[test]
    fn esc_drops_the_filter_first_then_closes_the_view() {
        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        app.handle_key(KeyCode::Char('H'));
        // While typing: Esc discards the filter, the view stays.
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "alp");
        assert_eq!(app.current_mode(), Mode::Filter);
        app.handle_key(KeyCode::Esc);
        assert!(app.history_open());
        assert!(app.filter.is_none());
        assert_eq!(visible_names(&app).len(), 2);

        // Applied: Esc drops it, the selection returns to where it was.
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "alp");
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.current_mode(), Mode::History);
        assert_eq!(visible_names(&app), [shown(&root.join("Alpha"))]);
        app.handle_key(KeyCode::Esc);
        assert!(app.history_open());
        assert!(app.filter.is_none());
        assert_eq!(app.selected, 0);

        // No filter: Esc closes.
        app.handle_key(KeyCode::Esc);
        assert!(!app.history_open());
        assert_eq!(visible_names(&app), ALL);
    }

    #[test]
    fn history_filter_matches_the_path_case_insensitively() {
        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "ALPHA");
        assert_eq!(visible_names(&app), [shown(&root.join("Alpha"))]);
        // Regex mode matches the path text too, also case-insensitively.
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Char('U'));
        app.handle_key(KeyCode::Backspace);
        assert_eq!(app.filter.as_ref().unwrap().mode(), SearchMode::Regex);
        assert_eq!(visible_names(&app), [shown(&root.join("Alpha"))]);
        // Counter base: the places, not the files.
        assert_eq!(app.entries.len(), 2);
    }

    #[test]
    fn enter_goes_to_the_place_and_records_it() {
        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(app.preview, dir_preview(&[], 0), "Alpha is empty");
        app.handle_key(KeyCode::Enter);
        assert!(!app.history_open());
        assert_eq!(app.current_mode(), Mode::ViewerList);
        assert_eq!(app.cwd, root.join("Alpha"));
        assert!(app.filter.is_none());
        assert_eq!(
            history(&app),
            [root.join("Alpha"), root.clone(), root.join("beta")]
        );
        // 'H' again: the previous directory is first (like `cd -`).
        app.handle_key(KeyCode::Char('H'));
        assert_eq!(visible_names(&app)[0], shown(&root));
    }

    #[test]
    fn unreachable_place_is_removed_and_the_view_stays_open() {
        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        app.handle_key(KeyCode::Char('H'));
        // beta (selected first) vanishes.
        fs::remove_dir_all(root.join("beta")).unwrap();
        app.refresh_preview();
        assert!(
            matches!(app.preview, Preview::Error(_)),
            "{:?}",
            app.preview
        );
        app.handle_key(KeyCode::Enter);

        assert!(app.history_open());
        assert_eq!(app.cwd, root);
        assert_eq!(
            app.status_text(),
            Some(
                format!(
                    "Not available, removed from history: {}",
                    shown(&root.join("beta"))
                )
                .as_str()
            )
        );
        assert_eq!(history(&app), [root.clone(), root.join("Alpha")]);
        // The next neighbor is selected.
        assert_eq!(visible_names(&app), [shown(&root.join("Alpha"))]);
        assert_eq!(app.selected, 0);
        assert_eq!(app.preview, dir_preview(&[], 0));
        // The message goes away with the next key.
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(app.status_message, None);
    }

    #[cfg(unix)]
    #[test]
    fn place_without_permission_is_removed_too() {
        use std::os::unix::fs::PermissionsExt;

        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        let locked = root.join("beta");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(&locked).is_ok(); // e.g. running as root
        if !readable {
            app.handle_key(KeyCode::Char('H'));
            app.handle_key(KeyCode::Enter);
        }
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            return;
        }
        assert!(app.history_open());
        assert_eq!(app.cwd, root);
        assert_eq!(history(&app), [root.clone(), root.join("Alpha")]);
    }

    #[test]
    fn removing_the_last_place_leaves_an_empty_view_that_does_not_panic() {
        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        app.handle_key(KeyCode::Char('H'));
        // Remove the last entry first: the selection moves to the one before.
        app.handle_key(KeyCode::End);
        fs::remove_dir(root.join("Alpha")).unwrap();
        app.handle_key(KeyCode::Enter);
        assert_eq!(visible_names(&app), [shown(&root.join("beta"))]);
        assert_eq!(app.selected, 0);

        fs::remove_dir_all(root.join("beta")).unwrap();
        app.handle_key(KeyCode::Enter);
        assert!(app.history_open());
        assert_eq!(app.visible_len(), 0);
        assert_eq!(app.preview, Preview::Empty);
        assert_eq!(app.info, InfoState::None);
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('k'),
            KeyCode::PageDown,
            KeyCode::PageUp,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Enter,
        ] {
            app.handle_key(code);
            assert!(app.selected_entry().is_none(), "{code:?}");
        }
        assert_eq!(app.cwd, root);
        app.handle_key(KeyCode::Esc);
        assert!(!app.history_open());
        // The file list comes back as it was left (not read again), so the
        // deleted directories are still listed until F5.
        assert_eq!(names(&app), ALL);
        app.handle_key(KeyCode::F(5));
        assert_eq!(names(&app), ["A.txt", "b.txt"]);
    }

    #[test]
    fn history_with_only_the_current_directory_is_empty() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('H'));
        assert!(app.history_open());
        assert_eq!(app.visible_len(), 0);
        assert_eq!(app.preview, Preview::Empty);
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "x");
        assert_eq!(app.preview, Preview::Empty);
        app.handle_key(KeyCode::Esc);
        app.handle_key(KeyCode::Esc);
        assert!(!app.history_open());
        assert_eq!(names(&app), ALL);
    }

    #[test]
    fn file_keys_do_nothing_in_the_history_view() {
        let dir = fixture();
        let (mut app, root) = places_app(&dir);
        app.handle_key(KeyCode::Char('H'));
        let entries = app.entries.clone();
        for code in [
            KeyCode::Backspace,
            KeyCode::Char('.'),
            KeyCode::F(5),
            KeyCode::Tab,
            KeyCode::Char('e'),
        ] {
            app.handle_key(code);
            assert!(app.history_open(), "{code:?}");
            assert_eq!(app.cwd, root, "{code:?}");
            assert_eq!(app.entries, entries, "{code:?}");
            assert_eq!(app.focus, Focus::List, "{code:?}");
            assert!(!is_editing(&app), "{code:?}");
            assert_eq!(app.status_message, None, "{code:?}");
        }
        assert!(!app.show_hidden);
        assert_eq!(history(&app).len(), 3);
    }

    #[test]
    fn q_quits_from_the_history_view() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::Char('q'));
        assert!(app.should_quit);
    }

    #[test]
    fn f1_shows_the_history_help() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), Some(Mode::History));
        app.handle_key(KeyCode::Esc);
        assert!(app.history_open(), "Esc closes only the help page");
    }

    // --- bookmarks ("m", "B", "d") ---

    /// Viewer in the canonical fixture root with its bookmarks file in the
    /// temporary `config` directory (not created yet), no "~" shortening.
    fn bookmark_app(dir: &TempDir, config: &TempDir) -> (App, PathBuf, PathBuf) {
        let root = dir.path().canonicalize().unwrap();
        let file = config.path().join("cfg/tool/bookmarks");
        let mut app = App::new(&root)
            .unwrap()
            .with_bookmark_file(Some(file.clone()));
        app.home = None;
        assert_eq!(app.status_message, None, "missing file: no message");
        (app, root, file)
    }

    fn bookmarked(app: &App) -> Vec<PathBuf> {
        app.bookmarks.iter().map(Path::to_path_buf).collect()
    }

    /// The bookmarks file as paths, one per line.
    fn file_paths(file: &Path) -> Vec<PathBuf> {
        fs::read_to_string(file)
            .unwrap()
            .lines()
            .map(PathBuf::from)
            .collect()
    }

    /// Bookmarks the subdirectories `names` of the root in this order
    /// (Enter, 'm', Backspace), ending in the root.
    fn bookmark_dirs(app: &mut App, names: &[&str]) {
        for name in names {
            select(app, name);
            app.handle_key(KeyCode::Enter);
            app.handle_key(KeyCode::Char('m'));
            app.handle_key(KeyCode::Backspace);
        }
    }

    fn message(app: &App) -> &str {
        app.status_text().unwrap_or_default()
    }

    fn kind(app: &App) -> Option<MessageKind> {
        app.status_message.as_ref().map(|m| m.kind)
    }

    #[test]
    fn the_app_starts_in_the_home_directory() {
        let home = fixture();
        let app = App::at_start(None, Some(home.path().to_path_buf()), || {
            panic!("the current directory is only the fallback")
        })
        .unwrap();
        assert_eq!(app.cwd, home.path().canonicalize().unwrap());
        assert_eq!(app.status_message, None);
    }

    #[test]
    fn a_configured_start_directory_comes_before_home() {
        let (start, home) = (fixture(), fixture());
        let app = App::at_start(
            Some(start.path().join("beta")),
            Some(home.path().to_path_buf()),
            || panic!("the current directory is only the fallback"),
        )
        .unwrap();
        assert_eq!(app.cwd, start.path().join("beta").canonicalize().unwrap());
        assert_eq!(app.status_message, None);
    }

    #[test]
    fn home_is_the_fallback_for_the_start_directory() {
        use std::os::unix::fs::PermissionsExt;
        let (start, home) = (fixture(), fixture());
        let canonical_home = home.path().canonicalize().unwrap();
        let begin = |dir: PathBuf| {
            App::at_start(Some(dir), Some(home.path().to_path_buf()), || {
                panic!("home works")
            })
            .unwrap()
        };

        let missing = start.path().join("missing");
        let app = begin(missing.clone());
        assert_eq!(app.cwd, canonical_home);
        assert_eq!(
            message(&app),
            format!(
                "Start directory not available ({}), started in {}",
                missing.display(),
                canonical_home.display()
            )
        );
        assert_eq!(kind(&app), Some(MessageKind::Error));

        // A file is no start directory.
        let app = begin(start.path().join("b.txt"));
        assert_eq!(app.cwd, canonical_home);
        assert!(message(&app).starts_with("Start directory not available"));

        // A directory that cannot be read.
        let locked = start.path().join("beta");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let app = begin(locked.clone());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(app.cwd, canonical_home);
        assert!(
            message(&app).starts_with("Cannot open start directory: "),
            "{}",
            message(&app)
        );
    }

    #[test]
    fn without_start_and_home_the_current_directory_is_used() {
        let (start, cwd) = (fixture(), fixture());
        let missing = start.path().join("missing");
        let app =
            App::at_start(Some(missing.clone()), None, || Ok(cwd.path().to_path_buf())).unwrap();
        let canonical_cwd = cwd.path().canonicalize().unwrap();
        assert_eq!(app.cwd, canonical_cwd);
        // The reason of the user's own setting, not "Home directory unknown".
        assert_eq!(
            message(&app),
            format!(
                "Start directory not available ({}), started in {}",
                missing.display(),
                canonical_cwd.display()
            )
        );
    }

    #[test]
    fn the_current_directory_is_the_fallback_for_home() {
        use std::os::unix::fs::PermissionsExt;
        let (home, cwd) = (fixture(), fixture());
        let canonical_cwd = cwd.path().canonicalize().unwrap();
        let start = |home: Option<PathBuf>| {
            App::at_start(None, home, || Ok(cwd.path().to_path_buf())).unwrap()
        };

        let app = start(None);
        assert_eq!(app.cwd, canonical_cwd);
        assert!(message(&app).starts_with("Home directory unknown, started in "));
        assert_eq!(kind(&app), Some(MessageKind::Error));

        let app = start(Some(home.path().join("missing")));
        assert_eq!(app.cwd, canonical_cwd);
        assert!(
            message(&app).starts_with("Home directory not available"),
            "{}",
            message(&app)
        );

        // A file is no start directory.
        let app = start(Some(home.path().join("b.txt")));
        assert_eq!(app.cwd, canonical_cwd);
        assert!(message(&app).starts_with("Home directory not available"));

        // A directory that cannot be read.
        let locked = home.path().join("beta");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let app = start(Some(locked.clone()));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(app.cwd, canonical_cwd);
        assert!(
            message(&app).starts_with("Cannot open home directory: "),
            "{}",
            message(&app)
        );
    }

    #[test]
    fn without_home_and_current_directory_the_start_fails() {
        let result = App::at_start(None, None, || Err(std::io::Error::other("gone")));
        let err = result.err().map(|e| format!("{e:#}"));
        assert_eq!(
            err.as_deref(),
            Some("cannot determine the current directory: gone")
        );
    }

    // --- configuration ---

    #[test]
    fn default_behavior_changes_nothing() {
        let dir = fixture();
        fs::write(dir.path().join(".hidden"), "x").unwrap();
        let plain = App::new(dir.path()).unwrap();
        let configured = App::new(dir.path())
            .unwrap()
            .with_behavior(Behavior::default());
        assert_eq!(names(&configured), names(&plain));
        assert_eq!(configured.hidden, plain.hidden);
        assert_eq!(configured.preview, plain.preview);
        assert_eq!(history(&configured), history(&plain));
        assert_eq!(configured.status_message, None);
    }

    #[test]
    fn configured_dotfiles_are_listed_from_the_start() {
        let dir = fixture();
        fs::write(dir.path().join(".hidden"), "x").unwrap();
        let app = App::new(dir.path()).unwrap().with_behavior(Behavior {
            show_hidden: true,
            ..Behavior::default()
        });
        assert!(app.show_hidden);
        assert!(names(&app).contains(&".hidden"), "{:?}", names(&app));
        assert_eq!(app.hidden, 0);
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn configured_tab_width_applies_to_preview_and_editor() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap().with_behavior(Behavior {
            tab_width: 2,
            ..Behavior::default()
        });
        select_name(&mut app, "b.txt");
        assert_eq!(app.preview, Preview::Text("hello  world\n".into()));
        app.handle_key(KeyCode::Enter);
        let Screen::Editor(editor) = &app.screen else {
            panic!("editor not open");
        };
        assert_eq!(editor.textarea.tab_length(), 2);
    }

    #[test]
    fn configured_edit_size_limit_applies_when_opening() {
        let dir = fixture();
        fs::write(dir.path().join("big.txt"), "x".repeat(2 * 1024 * 1024)).unwrap();
        let mut app = App::new(dir.path()).unwrap().with_behavior(Behavior {
            max_edit_mb: 1,
            ..Behavior::default()
        });
        select_name(&mut app, "big.txt");
        app.handle_key(KeyCode::Enter);
        assert!(matches!(app.screen, Screen::Viewer));
        assert_eq!(message(&app), "Cannot edit file (larger than 1 MB)");

        // With the default (5 MB) the same file opens.
        let mut app = App::new(dir.path()).unwrap();
        select_name(&mut app, "big.txt");
        app.handle_key(KeyCode::Enter);
        assert!(matches!(app.screen, Screen::Editor(_)));
    }

    #[test]
    fn configured_wrap_and_line_numbers_reach_the_editor() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap().with_behavior(Behavior {
            wrap: crate::config::Wrap::Glyph,
            line_numbers: false,
            ..Behavior::default()
        });
        select_name(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        let Screen::Editor(editor) = &app.screen else {
            panic!("editor not open");
        };
        assert_eq!(
            editor.textarea.wrap_mode(),
            ratatui_textarea::WrapMode::Glyph
        );
        assert_eq!(editor.textarea.line_number_style(), None);
    }

    #[test]
    fn configured_history_size_limits_the_history() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let mut app = App::new(&root).unwrap().with_behavior(Behavior {
            history_size: 2,
            ..Behavior::default()
        });
        assert_eq!(
            history(&app),
            std::slice::from_ref(&root),
            "the start stays"
        );
        app.change_dir(&root.join("beta"), None).unwrap();
        app.change_dir(&root.join("Alpha"), None).unwrap();
        assert_eq!(history(&app), [root.join("Alpha"), root.join("beta")]);
    }

    #[test]
    fn config_warnings_take_the_status_bar_and_count_the_rest() {
        let dir = fixture();
        let warnings = [
            Warning::new("[theme] dir_entry.fg", "unknown color \"blu\""),
            Warning::new("[behavior] tab_width", "must be between 1 and 16, got 0"),
        ];
        let (app, displaced) = App::new(dir.path())
            .unwrap()
            .with_config_warnings(&warnings);
        assert_eq!(displaced, None);
        assert_eq!(
            message(&app),
            "Config (+1 more): [theme] dir_entry.fg: unknown color \"blu\""
        );
        assert_eq!(kind(&app), Some(MessageKind::Error));

        let (app, displaced) = App::new(dir.path())
            .unwrap()
            .with_config_warnings(&warnings[..1]);
        assert_eq!(displaced, None);
        assert_eq!(
            message(&app),
            "Config: [theme] dir_entry.fg: unknown color \"blu\""
        );

        let (app, displaced) = App::new(dir.path()).unwrap().with_config_warnings(&[]);
        assert_eq!((app.status_message, displaced), (None, None));
    }

    #[test]
    fn config_warnings_displace_the_home_fallback_message() {
        let cwd = fixture();
        let app = App::at_start(None, None, || Ok(cwd.path().to_path_buf())).unwrap();
        let (app, displaced) =
            app.with_config_warnings(&[Warning::new("line 2, column 5", "invalid TOML: x")]);
        assert!(
            displaced
                .as_deref()
                .is_some_and(|m| m.starts_with("Home directory unknown, started in ")),
            "{displaced:?}"
        );
        assert_eq!(
            message(&app),
            "Config (+1 more): line 2, column 5: invalid TOML: x"
        );
    }

    #[test]
    fn only_errors_are_red() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, _root, _file) = bookmark_app(&dir, &config);
        // Successful operations and state changes: green.
        app.handle_key(KeyCode::Char('.'));
        assert_eq!(kind(&app), Some(MessageKind::Info), "{}", message(&app));
        app.handle_key(KeyCode::Char('m'));
        app.handle_key(KeyCode::Char('B'));
        app.handle_key(KeyCode::Char('d'));
        assert!(message(&app).starts_with("Bookmark removed: "));
        assert_eq!(kind(&app), Some(MessageKind::Info));
        app.handle_key(KeyCode::Esc);
        // Failures: red.
        select(&mut app, "b.txt");
        fs::remove_file(dir.path().join("b.txt")).unwrap();
        app.handle_key(KeyCode::Enter);
        assert!(message(&app).starts_with("Cannot edit file"));
        assert_eq!(kind(&app), Some(MessageKind::Error));
    }

    #[test]
    fn m_sets_and_removes_the_bookmark_of_cwd_and_saves_it() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, file) = bookmark_app(&dir, &config);
        select(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('m'));
        assert_eq!(bookmarked(&app), std::slice::from_ref(&root));
        assert_eq!(message(&app), format!("Bookmarked {}", shown(&root)));
        assert_eq!(kind(&app), Some(MessageKind::Info), "green, not red");
        // The missing config directory was created.
        assert_eq!(file_paths(&file), std::slice::from_ref(&root));
        assert_eq!(selected_name(&app), Some("b.txt"), "the list is untouched");

        app.handle_key(KeyCode::Char('m'));
        assert!(bookmarked(&app).is_empty());
        assert_eq!(message(&app), format!("Bookmark removed: {}", shown(&root)));
        assert_eq!(kind(&app), Some(MessageKind::Info));
        assert_eq!(fs::read_to_string(&file).unwrap(), "");
        // The message lasts until the next key.
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(app.status_message, None);
    }

    #[test]
    fn bookmarks_are_loaded_at_the_start() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let root = dir.path().canonicalize().unwrap();
        let file = config.path().join("bookmarks");
        let text = format!(
            "# mine\n{}\nrelative\n{}\n",
            root.join("beta").display(),
            root.display()
        );
        fs::write(&file, &text).unwrap();
        let mut app = App::new(&root)
            .unwrap()
            .with_bookmark_file(Some(file.clone()));
        assert_eq!(bookmarked(&app), [root.join("beta"), root.clone()]);
        assert_eq!(message(&app), "Bookmarks: skipped 1 unreadable line");
        // A change keeps the comment and the unreadable line.
        app.handle_key(KeyCode::Char('m'));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!("# mine\n{}\nrelative\n", root.join("beta").display())
        );
    }

    #[test]
    fn capital_b_shows_all_bookmarks_with_the_first_selected() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, _file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta", "Alpha"]);
        app.handle_key(KeyCode::Char('m'));
        app.handle_key(KeyCode::Char('B'));
        assert_eq!(app.places_open(), Some(Places::Bookmarks));
        assert_eq!(app.current_mode(), Mode::Bookmarks);
        // Insertion order, `cwd` included (the renderer marks it).
        assert_eq!(
            visible_names(&app),
            [
                shown(&root.join("beta")),
                shown(&root.join("Alpha")),
                shown(&root)
            ]
        );
        assert_eq!(app.selected, 0);
        assert_eq!(app.preview, dir_preview(&["inner.txt"], 0));
        // 'B' closes it again.
        app.handle_key(KeyCode::Char('B'));
        assert_eq!(app.places_open(), None);
        assert_eq!(visible_names(&app), ALL);
    }

    #[test]
    fn empty_bookmark_view_does_not_panic() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, file) = bookmark_app(&dir, &config);
        app.handle_key(KeyCode::Char('B'));
        assert_eq!(app.visible_len(), 0);
        assert_eq!(app.preview, Preview::Empty);
        for code in [
            KeyCode::Char('j'),
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::Char('d'),
            KeyCode::Enter,
        ] {
            app.handle_key(code);
        }
        assert_eq!(app.places_open(), Some(Places::Bookmarks));
        assert_eq!(app.cwd, root);
        assert!(!file.exists(), "nothing changed, nothing written");
    }

    #[test]
    fn esc_leaves_the_bookmark_view_like_the_history_view() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, _file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta", "Alpha"]);
        // A filter on the files and a selection.
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        select_visible(&mut app, "b.txt");
        let (entries, selected) = (app.entries.clone(), app.selected);

        app.handle_key(KeyCode::Char('B'));
        assert!(app.filter.is_none(), "the view starts without a filter");
        // Esc while typing drops the view's filter only.
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "alp");
        assert_eq!(visible_names(&app), [shown(&root.join("Alpha"))]);
        app.handle_key(KeyCode::Esc);
        assert!(app.filter.is_none());
        assert_eq!(app.places_open(), Some(Places::Bookmarks));
        // An applied filter goes first, then the view.
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "alp");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Esc);
        assert!(app.filter.is_none());
        assert_eq!(app.places_open(), Some(Places::Bookmarks));
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Esc);

        assert_eq!(app.places_open(), None);
        assert_eq!(app.cwd, root);
        assert_eq!(app.entries, entries);
        assert_eq!(app.selected, selected);
        assert_eq!(query(&app), Some("txt"));
        assert_eq!(selected_name(&app), Some("b.txt"));
    }

    #[test]
    fn enter_goes_to_the_bookmark_and_records_it_in_the_history() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, _file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta", "Alpha"]);
        app.handle_key(KeyCode::Char('B'));
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.places_open(), None);
        assert_eq!(app.cwd, root.join("Alpha"));
        assert_eq!(history(&app)[0], root.join("Alpha"));
        assert_eq!(app.current_mode(), Mode::ViewerList);
    }

    #[test]
    fn enter_on_the_current_directory_just_closes_the_view() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, _file) = bookmark_app(&dir, &config);
        app.handle_key(KeyCode::Char('m'));
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        let before = history(&app);
        app.handle_key(KeyCode::Char('B'));
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.places_open(), None);
        assert_eq!(app.cwd, root);
        assert_eq!(query(&app), Some("txt"), "the file filter stays");
        assert_eq!(history(&app), before);
    }

    #[test]
    fn unreachable_bookmark_is_removed_and_saved() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta", "Alpha"]);
        fs::remove_dir_all(root.join("beta")).unwrap();
        app.handle_key(KeyCode::Char('B'));
        app.handle_key(KeyCode::Enter);
        assert_eq!(
            app.places_open(),
            Some(Places::Bookmarks),
            "view stays open"
        );
        assert_eq!(app.cwd, root);
        assert_eq!(
            message(&app),
            format!(
                "Not available, removed from bookmarks: {}",
                shown(&root.join("beta"))
            )
        );
        assert_eq!(visible_names(&app), [shown(&root.join("Alpha"))]);
        assert_eq!(app.selected, 0, "the next neighbor");
        assert_eq!(file_paths(&file), [root.join("Alpha")]);
    }

    #[test]
    fn d_removes_the_selected_bookmark_and_saves() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta", "Alpha"]);
        app.handle_key(KeyCode::Char('m'));
        app.handle_key(KeyCode::Char('B'));
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(
            message(&app),
            format!("Bookmark removed: {}", shown(&root.join("Alpha")))
        );
        assert_eq!(
            visible_names(&app),
            [shown(&root.join("beta")), shown(&root)]
        );
        assert_eq!(
            selected_name(&app),
            Some(shown(&root).as_str()),
            "next neighbor"
        );
        assert_eq!(file_paths(&file), [root.join("beta"), root.clone()]);
        // The last entry: the one before it is selected.
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(
            selected_name(&app),
            Some(shown(&root.join("beta")).as_str())
        );
        // Down to empty: no panic, the empty text, an empty file.
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(app.visible_len(), 0);
        assert_eq!(app.selected, 0);
        assert_eq!(app.preview, Preview::Empty);
        assert_eq!(fs::read_to_string(&file).unwrap(), "");
        // Removing never touches the history.
        assert_eq!(history(&app).len(), 3);
    }

    #[test]
    fn d_keeps_the_view_filter() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, _file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta", "Alpha"]);
        app.handle_key(KeyCode::Char('B'));
        app.handle_key(KeyCode::Char('/'));
        type_text(&mut app, "alpha");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(query(&app), Some("alpha"));
        assert_eq!(app.visible_len(), 0);
        assert_eq!(app.preview, Preview::NoSelection);
        assert_eq!(bookmarked(&app), [root.join("beta")]);
    }

    #[test]
    fn m_and_h_do_nothing_in_the_bookmark_view() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta"]);
        app.handle_key(KeyCode::Char('B'));
        let saved = fs::read(&file).unwrap();
        for c in ['m', 'H'] {
            app.handle_key(KeyCode::Char(c));
            assert_eq!(app.places_open(), Some(Places::Bookmarks), "{c}");
            assert_eq!(app.status_message, None, "{c}");
        }
        assert_eq!(bookmarked(&app), [root.join("beta")]);
        assert_eq!(fs::read(&file).unwrap(), saved);
    }

    #[test]
    fn capital_b_does_nothing_in_the_history_view() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, _root, _file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta"]);
        app.handle_key(KeyCode::Char('H'));
        let names: Vec<String> = visible_names(&app).iter().map(|s| s.to_string()).collect();
        app.handle_key(KeyCode::Char('B'));
        assert_eq!(app.places_open(), Some(Places::History));
        assert_eq!(visible_names(&app), names);
        // 'd' removes nothing from the history either.
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(visible_names(&app), names);
    }

    #[test]
    fn m_in_the_history_view_bookmarks_the_selected_place() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, file) = bookmark_app(&dir, &config);
        for name in ["Alpha", "beta"] {
            select(&mut app, name);
            app.handle_key(KeyCode::Enter);
            app.handle_key(KeyCode::Backspace);
        }
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Char('m'));
        assert_eq!(bookmarked(&app), [root.join("Alpha")]);
        assert_eq!(file_paths(&file), [root.join("Alpha")]);
        assert_eq!(
            message(&app),
            format!("Bookmarked {}", shown(&root.join("Alpha")))
        );
        assert_eq!(app.places_open(), Some(Places::History), "the view stays");
        assert_eq!(app.selected, 1);
        app.handle_key(KeyCode::Char('m'));
        assert!(bookmarked(&app).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn write_errors_keep_the_bookmark_for_the_session() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, file) = bookmark_app(&dir, &config);
        let locked = config.path().join("cfg");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        app.handle_key(KeyCode::Char('m'));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(bookmarked(&app), std::slice::from_ref(&root));
        let text = message(&app);
        assert!(
            text.starts_with(&format!("Bookmarked {} (not saved: ", shown(&root))),
            "{text}"
        );
        assert!(!file.exists());
    }

    #[test]
    fn an_unreadable_bookmark_file_is_never_overwritten() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        // A directory where the file should be.
        let file = config.path().join("bookmarks");
        fs::create_dir(&file).unwrap();
        let mut app = App::new(dir.path())
            .unwrap()
            .with_bookmark_file(Some(file.clone()));
        assert!(
            message(&app).starts_with("Cannot read bookmarks: "),
            "{}",
            message(&app)
        );
        app.handle_key(KeyCode::Char('m'));
        assert_eq!(bookmarked(&app).len(), 1, "works for the session");
        assert!(
            message(&app).ends_with("(not saved: bookmark file could not be read)"),
            "{}",
            message(&app)
        );
        assert!(file.is_dir());
    }

    #[test]
    fn without_a_bookmark_file_nothing_is_written() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('m'));
        assert_eq!(bookmarked(&app).len(), 1);
        assert!(message(&app).ends_with("(not saved: no bookmark file)"));
        assert_eq!(kind(&app), Some(MessageKind::Error), "not saved: red");
        let app = App::new(dir.path()).unwrap().with_bookmark_file(None);
        assert_eq!(
            message(&app),
            "No config directory, bookmarks are not saved"
        );
    }

    #[test]
    fn paths_with_a_line_break_are_not_bookmarked() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, _root, file) = bookmark_app(&dir, &config);
        // Allowed in file names on Unix file systems.
        if fs::create_dir(dir.path().join("two\nlines")).is_err() {
            return;
        }
        app.refresh();
        select(&mut app, "two\nlines");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('m'));
        assert_eq!(message(&app), "Cannot bookmark: path contains a line break");
        assert!(bookmarked(&app).is_empty());
        assert!(!file.exists());
    }

    // --- file management ('n', 'N', 'r', 'd') ---

    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle_key(KeyCode::Char(c));
        }
    }

    fn field_text(app: &App) -> Option<&str> {
        match &app.prompt {
            Some(Prompt::Name(input)) => Some(input.query()),
            _ => None,
        }
    }

    #[test]
    fn n_creates_a_file_and_selects_it() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('n'));
        assert_eq!(app.current_mode(), Mode::NameInput);
        assert_eq!(field_text(&app), Some(""));
        // List keys are name text now.
        type_in(&mut app, "new jq.txt");
        assert_eq!(field_text(&app), Some("new jq.txt"));
        app.handle_key(KeyCode::Enter);
        assert!(app.prompt.is_none());
        assert_eq!(app.current_mode(), Mode::ViewerList);
        assert_eq!(fs::read(dir.path().join("new jq.txt")).unwrap(), b"");
        assert_eq!(selected_name(&app), Some("new jq.txt"));
        assert_eq!(message(&app), "Created file 'new jq.txt'");
        assert_eq!(kind(&app), Some(MessageKind::Info));
        assert!(matches!(app.preview, Preview::Text(ref t) if t.is_empty()));
    }

    #[test]
    fn capital_n_creates_a_directory_and_selects_it() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('N'));
        type_in(&mut app, "Gamma");
        app.handle_key(KeyCode::Enter);
        assert!(dir.path().join("Gamma").is_dir());
        assert_eq!(names(&app), ["Alpha", "beta", "Gamma", "A.txt", "b.txt"]);
        assert_eq!(selected_name(&app), Some("Gamma"));
        assert_eq!(message(&app), "Created directory 'Gamma'");
    }

    #[test]
    fn r_renames_with_the_current_name_and_selects_the_new_one() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('r'));
        assert_eq!(field_text(&app), Some("b.txt"));
        // The cursor is at the end: typing appends.
        type_in(&mut app, "x");
        assert_eq!(field_text(&app), Some("b.txtx"));
        app.handle_key(ctrl('u'));
        assert_eq!(field_text(&app), Some(""));
        type_in(&mut app, "0first.txt");
        app.handle_key(KeyCode::Enter);
        assert_eq!(names(&app), ["Alpha", "beta", "0first.txt", "A.txt"]);
        assert_eq!(selected_name(&app), Some("0first.txt"));
        assert_eq!(message(&app), "Renamed to '0first.txt'");
        assert_eq!(
            fs::read_to_string(dir.path().join("0first.txt")).unwrap(),
            "hello\tworld\r\n"
        );
    }

    #[test]
    fn renaming_to_the_same_name_just_closes_the_field() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(KeyCode::Enter);
        assert!(app.prompt.is_none());
        assert_eq!(app.status_message, None);
        assert_eq!(selected_name(&app), Some("b.txt"));
    }

    #[test]
    fn renaming_only_the_case_works() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(ctrl('u'));
        type_in(&mut app, "a.txt");
        app.handle_key(KeyCode::Enter);
        assert_eq!(names(&app), ["Alpha", "beta", "a.txt", "b.txt"]);
        assert_eq!(selected_name(&app), Some("a.txt"));
        assert_eq!(message(&app), "Renamed to 'a.txt'");
    }

    #[test]
    fn d_asks_and_y_deletes_keeping_the_position() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(app.current_mode(), Mode::ConfirmDelete);
        assert!(dir.path().join("A.txt").exists(), "not before the answer");
        app.handle_key(KeyCode::Char('y'));
        assert!(app.prompt.is_none());
        assert!(!dir.path().join("A.txt").exists());
        assert_eq!(names(&app), ["Alpha", "beta", "b.txt"]);
        // The next entry moved up into the position.
        assert_eq!(selected_name(&app), Some("b.txt"));
        assert_eq!(message(&app), "Deleted file 'A.txt'");
        // The last entry: the one before it is selected.
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::Char('Y'));
        assert_eq!(names(&app), ["Alpha", "beta"]);
        assert_eq!(selected_name(&app), Some("beta"));
        // A directory with contents: the question says how much goes.
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(
            question(&app).as_deref(),
            Some("Delete 'beta' with 1 entry? (y/N)")
        );
        app.handle_key(KeyCode::Char('y'));
        assert!(!dir.path().join("beta").exists());
        assert_eq!(message(&app), "Deleted directory 'beta'");
        assert_eq!(names(&app), ["Alpha"]);
        assert_eq!(selected_name(&app), Some("Alpha"));
        // An empty directory: no count.
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(
            question(&app).as_deref(),
            Some("Delete directory 'Alpha'? (y/N)")
        );
        app.handle_key(KeyCode::Char('y'));
        assert_eq!(message(&app), "Deleted directory 'Alpha'");
        assert!(names(&app).is_empty());
    }

    /// The open delete question as one line.
    fn question(app: &App) -> Option<String> {
        match &app.prompt {
            Some(Prompt::ConfirmDelete(question)) => {
                let (prefix, name, suffix) = question.parts();
                Some(format!("{prefix}{name}{suffix}"))
            }
            _ => None,
        }
    }

    #[test]
    fn the_count_includes_hidden_entries_and_n_keeps_everything() {
        let dir = fixture();
        fs::write(dir.path().join("beta/.hidden"), "x").unwrap();
        fs::create_dir(dir.path().join("beta/sub")).unwrap();
        fs::write(dir.path().join("beta/sub/deep.txt"), "x").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        assert!(!app.show_hidden);
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(
            question(&app).as_deref(),
            Some("Delete 'beta' with 4 entries? (y/N)")
        );
        app.handle_key(KeyCode::Char('n'));
        assert!(app.prompt.is_none());
        assert!(dir.path().join("beta/sub/deep.txt").exists());
        assert!(dir.path().join("beta/.hidden").exists());
    }

    #[test]
    fn a_directory_asked_as_empty_is_not_deleted_with_new_contents() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "Alpha");
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(
            question(&app).as_deref(),
            Some("Delete directory 'Alpha'? (y/N)")
        );
        // Another program puts something in before the answer.
        fs::write(dir.path().join("Alpha/new.txt"), "x").unwrap();
        app.handle_key(KeyCode::Char('y'));
        assert_eq!(message(&app), "Delete failed: directory not empty: Alpha");
        assert_eq!(kind(&app), Some(MessageKind::Error));
        assert!(dir.path().join("Alpha/new.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_delete_that_stops_half_way_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let dir = fixture();
        let locked = dir.path().join("beta/locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("f"), "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::Char('y'));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            message(&app),
            "Delete failed: permission denied: beta (may be partly deleted)"
        );
        assert_eq!(kind(&app), Some(MessageKind::Error));
        assert!(locked.join("f").exists());
        assert_eq!(selected_name(&app), Some("beta"));
    }

    #[test]
    fn only_y_confirms_the_delete() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        let others = [
            KeyEvent::from(KeyCode::Char('n')),
            KeyEvent::from(KeyCode::Char('N')),
            KeyEvent::from(KeyCode::Esc),
            KeyEvent::from(KeyCode::Char('x')),
            KeyEvent::from(KeyCode::Enter),
            KeyEvent::from(KeyCode::Char('d')),
            KeyEvent::from(KeyCode::Char('q')),
            ctrl('y'),
        ];
        for key in others {
            app.handle_key(KeyCode::Char('d'));
            assert_eq!(app.current_mode(), Mode::ConfirmDelete);
            app.handle_key(key);
            assert!(app.prompt.is_none(), "{key:?}");
            assert_eq!(app.current_mode(), Mode::ViewerList, "{key:?}");
            assert!(!app.should_quit, "{key:?} only cancels");
            assert!(dir.path().join("A.txt").exists(), "{key:?}");
            assert_eq!(selected_name(&app), Some("A.txt"), "{key:?}");
            assert_eq!(app.status_message, None, "{key:?}");
        }
    }

    #[test]
    fn help_over_the_delete_question_returns_to_it() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::F(1));
        assert_eq!(help_mode(&app), Some(Mode::ConfirmDelete));
        app.handle_key(KeyCode::Char('y'));
        assert!(dir.path().join("A.txt").exists(), "help takes the keys");
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.current_mode(), Mode::ConfirmDelete);
    }

    #[test]
    fn without_confirm_delete_d_deletes_at_once() {
        let dir = fixture();
        let behavior = Behavior {
            confirm_delete: false,
            ..Behavior::default()
        };
        let mut app = App::new(dir.path()).unwrap().with_behavior(behavior);
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('d'));
        assert!(app.prompt.is_none());
        assert!(!dir.path().join("A.txt").exists());
        assert_eq!(selected_name(&app), Some("b.txt"));
        assert_eq!(message(&app), "Deleted file 'A.txt'");
        // A directory goes with all its contents, also without asking.
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('d'));
        assert!(app.prompt.is_none());
        assert!(!dir.path().join("beta").exists());
        assert_eq!(message(&app), "Deleted directory 'beta'");
        assert_eq!(names(&app), ["Alpha", "b.txt"]);
    }

    #[test]
    fn esc_cancels_the_name_field_without_effect() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        // An applied filter stays applied.
        app.handle_key(KeyCode::Char('/'));
        type_in(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Down);
        for key in ['n', 'N', 'r'] {
            app.handle_key(KeyCode::Char(key));
            type_in(&mut app, "zzz");
            app.handle_key(KeyCode::Esc);
            assert!(app.prompt.is_none(), "{key}");
            assert_eq!(app.current_mode(), Mode::ViewerList, "{key}");
            assert_eq!(selected_name(&app), Some("b.txt"), "{key}");
            assert!(app.filter.as_ref().is_some_and(Filter::is_active), "{key}");
        }
        // A second Esc does nothing in the list.
        app.handle_key(KeyCode::Esc);
        assert!(app.filter.is_some());
        assert_eq!(names(&app), ["Alpha", "beta", "A.txt", "b.txt"]);
        let on_disk = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(on_disk, 4);
    }

    #[test]
    fn a_rejected_name_keeps_the_field_open() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('n'));
        type_in(&mut app, "a/b");
        app.handle_key(KeyCode::Enter);
        assert_eq!(message(&app), "name contains '/'");
        assert_eq!(field_text(&app), Some("a/b"));
        app.handle_key(ctrl('u'));
        app.handle_key(KeyCode::Enter);
        assert_eq!(message(&app), "name is empty");
        type_in(&mut app, "b.txt");
        app.handle_key(KeyCode::Enter);
        assert_eq!(message(&app), "Create failed: already exists: b.txt");
        assert_eq!(kind(&app), Some(MessageKind::Error));
        assert_eq!(field_text(&app), Some("b.txt"), "open to correct it");
        assert_eq!(
            fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "hello\tworld\r\n"
        );
        // Renaming onto an existing name: nothing changes.
        app.handle_key(KeyCode::Esc);
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(ctrl('u'));
        type_in(&mut app, "b.txt");
        app.handle_key(KeyCode::Enter);
        assert_eq!(message(&app), "Rename failed: already exists: b.txt");
        assert_eq!(fs::read_to_string(dir.path().join("A.txt")).unwrap(), "a");
    }

    #[test]
    fn a_new_entry_the_filter_hides_drops_the_filter() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_in(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.visible_len(), 2);
        app.handle_key(KeyCode::Char('n'));
        type_in(&mut app, "zzz");
        app.handle_key(KeyCode::Enter);
        assert!(app.filter.is_none());
        assert_eq!(selected_name(&app), Some("zzz"));
        // A match keeps the filter.
        app.handle_key(KeyCode::Char('/'));
        type_in(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('n'));
        type_in(&mut app, "c.txt");
        app.handle_key(KeyCode::Enter);
        assert!(app.filter.is_some());
        assert_eq!(selected_name(&app), Some("c.txt"));
    }

    #[test]
    fn a_new_hidden_entry_stays_hidden() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('n'));
        type_in(&mut app, ".env");
        app.handle_key(KeyCode::Enter);
        assert!(dir.path().join(".env").is_file());
        assert!(!app.show_hidden);
        assert_eq!(app.hidden, 1);
        assert_eq!(selected_name(&app), Some("A.txt"));
        assert_eq!(message(&app), "Created file '.env' (hidden, '.' shows it)");
        // Renaming into a dotfile: the next entry is selected.
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(ctrl('u'));
        type_in(&mut app, ".a");
        app.handle_key(KeyCode::Enter);
        assert_eq!(selected_name(&app), Some("b.txt"));
        assert_eq!(message(&app), "Renamed to '.a' (hidden, '.' shows it)");
    }

    fn submit(app: &mut App, key: char, text: &str) {
        app.handle_key(KeyCode::Char(key));
        type_in(app, text);
        app.handle_key(KeyCode::Enter);
    }

    #[test]
    fn several_names_create_several_files() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        submit(&mut app, 'n', "x.txt; y.txt ;z.txt;");
        assert!(app.prompt.is_none());
        for name in ["x.txt", "y.txt", "z.txt"] {
            assert!(dir.path().join(name).is_file(), "{name}");
        }
        assert_eq!(message(&app), "Created 3 files");
        assert_eq!(kind(&app), Some(MessageKind::Info));
        assert_eq!(selected_name(&app), Some("z.txt"));
    }

    #[test]
    fn several_names_create_several_directories() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        submit(&mut app, 'N', "src;tests");
        assert!(dir.path().join("src").is_dir());
        assert!(dir.path().join("tests").is_dir());
        assert_eq!(message(&app), "Created 2 directories");
        assert_eq!(selected_name(&app), Some("tests"));
        // One name with a stray separator is one name.
        submit(&mut app, 'N', " docs ;");
        assert!(dir.path().join("docs").is_dir());
        assert_eq!(message(&app), "Created directory 'docs'");
    }

    #[test]
    fn one_invalid_or_repeated_name_creates_nothing() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        let before = fs::read_dir(dir.path()).unwrap().count();
        submit(&mut app, 'n', "a; b/c");
        assert_eq!(message(&app), "name contains '/': b/c");
        assert_eq!(kind(&app), Some(MessageKind::Error));
        assert_eq!(field_text(&app), Some("a; b/c"), "field stays as typed");
        app.handle_key(KeyCode::Esc);
        submit(&mut app, 'n', "a;b;a");
        assert_eq!(message(&app), "name given twice: a");
        app.handle_key(KeyCode::Esc);
        submit(&mut app, 'n', " ; ");
        assert_eq!(message(&app), "name is empty");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before);
    }

    #[test]
    fn names_that_fail_stay_in_the_field() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        submit(&mut app, 'n', "new.txt; A.txt; b.txt; more.txt");
        assert!(dir.path().join("new.txt").is_file());
        assert!(dir.path().join("more.txt").is_file());
        assert_eq!(fs::read_to_string(dir.path().join("A.txt")).unwrap(), "a");
        assert_eq!(
            message(&app),
            "Create failed (2 of 4): already exists: A.txt"
        );
        assert_eq!(kind(&app), Some(MessageKind::Error));
        assert_eq!(field_text(&app), Some("A.txt; b.txt"));
        assert_eq!(selected_name(&app), Some("more.txt"));
        // All failing: the field keeps them all.
        app.handle_key(KeyCode::Enter);
        assert_eq!(
            message(&app),
            "Create failed (2 of 2): already exists: A.txt"
        );
        assert_eq!(field_text(&app), Some("A.txt; b.txt"));
        // A single name keeps the old message.
        app.handle_key(ctrl('u'));
        type_in(&mut app, "A.txt");
        app.handle_key(KeyCode::Enter);
        assert_eq!(message(&app), "Create failed: already exists: A.txt");
        assert_eq!(field_text(&app), Some("A.txt"));
    }

    #[test]
    fn several_new_hidden_entries_are_counted() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        submit(&mut app, 'n', ".env; c.txt; .envrc");
        assert_eq!(message(&app), "Created 3 files (2 hidden, '.' shows it)");
        assert_eq!(selected_name(&app), Some("c.txt"), "last listed one");
    }

    #[test]
    fn several_new_entries_drop_a_filter_that_hides_one() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('/'));
        type_in(&mut app, "txt");
        app.handle_key(KeyCode::Enter);
        submit(&mut app, 'n', "zzz; c.txt");
        assert!(app.filter.is_none());
        assert_eq!(selected_name(&app), Some("c.txt"));
    }

    #[test]
    fn rename_does_not_split_at_the_separator() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(ctrl('u'));
        type_in(&mut app, "a; b.txt");
        app.handle_key(KeyCode::Enter);
        assert!(dir.path().join("a; b.txt").is_file());
        assert_eq!(message(&app), "Renamed to 'a; b.txt'");
    }

    #[test]
    fn file_keys_do_nothing_outside_the_file_list() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        let before = fs::read_dir(dir.path()).unwrap().count();
        // Preview focus.
        app.handle_key(KeyCode::Tab);
        for c in ['n', 'N', 'r', 'd'] {
            app.handle_key(KeyCode::Char(c));
            assert!(app.prompt.is_none(), "preview {c}");
        }
        app.handle_key(KeyCode::Tab);
        // History and bookmark view ('d' there removes a bookmark).
        for view in ['H', 'B'] {
            app.handle_key(KeyCode::Char(view));
            for c in ['n', 'N', 'r', 'd'] {
                app.handle_key(KeyCode::Char(c));
                assert!(app.prompt.is_none(), "{view} {c}");
            }
            app.handle_key(KeyCode::Esc);
        }
        // Direct calls are guarded too.
        app.apply(Action::ToggleHistory);
        app.apply(Action::NewFile);
        app.apply(Action::Delete);
        assert!(app.prompt.is_none());
        app.apply(Action::ToggleHistory);
        // Editor: the keys are text.
        app.handle_key(KeyCode::Enter);
        assert!(is_editing(&app));
        for c in ['n', 'd'] {
            app.handle_key(KeyCode::Char(c));
        }
        assert!(app.prompt.is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before);
    }

    #[test]
    fn empty_directory_only_allows_creating() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(dir.path()).unwrap();
        for c in ['r', 'd'] {
            app.handle_key(KeyCode::Char(c));
            assert!(app.prompt.is_none(), "{c}");
        }
        app.handle_key(KeyCode::Char('n'));
        type_in(&mut app, "first");
        app.handle_key(KeyCode::Enter);
        assert_eq!(names(&app), ["first"]);
        assert_eq!(selected_name(&app), Some("first"));
    }

    #[test]
    fn an_entry_deleted_from_outside_is_reported_and_dropped() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        fs::remove_file(dir.path().join("A.txt")).unwrap();
        app.handle_key(KeyCode::Char('d'));
        assert!(app.prompt.is_none());
        assert_eq!(message(&app), "Delete failed: no longer exists: A.txt");
        assert_eq!(names(&app), ["Alpha", "beta", "b.txt"]);

        // Gone between the question and the answer.
        select(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('d'));
        fs::remove_file(dir.path().join("b.txt")).unwrap();
        app.handle_key(KeyCode::Char('y'));
        assert_eq!(message(&app), "Delete failed: no longer exists: b.txt");
        assert_eq!(names(&app), ["Alpha", "beta"]);

        // Gone while the new name is typed: the field closes.
        select(&mut app, "Alpha");
        app.handle_key(KeyCode::Char('r'));
        fs::remove_dir(dir.path().join("Alpha")).unwrap();
        type_in(&mut app, "2");
        app.handle_key(KeyCode::Enter);
        assert!(app.prompt.is_none());
        assert_eq!(message(&app), "Rename failed: no longer exists: Alpha");
        assert_eq!(names(&app), ["beta"]);
    }

    #[test]
    fn current_directory_gone_moves_up() {
        let dir = fixture();
        let mut app = App::new(dir.path().join("beta")).unwrap();
        fs::remove_dir_all(dir.path().join("beta")).unwrap();
        app.handle_key(KeyCode::Char('n'));
        type_in(&mut app, "x");
        app.handle_key(KeyCode::Enter);
        assert!(app.prompt.is_none());
        assert_eq!(app.cwd, dir.path().canonicalize().unwrap());
        assert!(message(&app).starts_with("Directory unavailable, moved up"));
    }

    #[cfg(unix)]
    #[test]
    fn read_only_directory_reports_permission_denied() {
        use std::os::unix::fs::PermissionsExt;
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        app.handle_key(KeyCode::Char('n'));
        type_in(&mut app, "new");
        app.handle_key(KeyCode::Enter);
        let create = message(&app).to_string();
        app.handle_key(KeyCode::Esc);
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::Char('y'));
        let delete = message(&app).to_string();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(create, "Create failed: permission denied: new");
        assert_eq!(delete, "Delete failed: permission denied: A.txt");
        assert!(dir.path().join("A.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_utf8_can_be_renamed_and_deleted() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join(OsStr::from_bytes(b"caf\xe9"));
        // Some file systems (APFS) only take UTF-8 names.
        if fs::write(&raw, b"x").is_err() {
            return;
        }
        let mut app = App::new(dir.path()).unwrap();
        assert_eq!(names(&app), ["caf\u{fffd}"]);
        app.handle_key(KeyCode::Char('r'));
        assert_eq!(field_text(&app), Some(""), "no lossy name");
        type_in(&mut app, "cafe");
        app.handle_key(KeyCode::Enter);
        assert_eq!(names(&app), ["cafe"]);
        fs::write(&raw, b"x").unwrap();
        app.refresh();
        select(&mut app, "caf\u{fffd}");
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::Char('y'));
        assert_eq!(names(&app), ["cafe"]);
        assert!(fs::symlink_metadata(&raw).is_err());
    }

    #[test]
    fn renaming_a_directory_moves_bookmarks_and_history_along() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        fs::create_dir(dir.path().join("beta/sub")).unwrap();
        let (mut app, root, file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["Alpha", "beta"]);
        // And one below "beta".
        select(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        select(&mut app, "sub");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('m'));
        app.handle_key(KeyCode::Backspace);
        app.handle_key(KeyCode::Backspace);
        assert_eq!(app.cwd, root);

        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(ctrl('u'));
        type_in(&mut app, "gamma");
        app.handle_key(KeyCode::Enter);
        assert_eq!(message(&app), "Renamed to 'gamma' (2 bookmarks updated)");
        let expected = [
            root.join("Alpha"),
            root.join("gamma"),
            root.join("gamma/sub"),
        ];
        assert_eq!(bookmarked(&app), expected);
        assert_eq!(file_paths(&file), expected);
        let visited = history(&app);
        assert!(visited.contains(&root.join("gamma")), "{visited:?}");
        assert!(visited.contains(&root.join("gamma/sub")), "{visited:?}");
        assert!(!visited.iter().any(|p| p.starts_with(root.join("beta"))));

        // A file rename touches no bookmark.
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('r'));
        type_in(&mut app, "2");
        app.handle_key(KeyCode::Enter);
        assert_eq!(message(&app), "Renamed to 'A.txt2'");
        assert_eq!(file_paths(&file), expected);
    }

    #[cfg(unix)]
    #[test]
    fn renaming_a_symlink_to_a_bookmarked_directory_keeps_the_bookmark() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        std::os::unix::fs::symlink(dir.path().join("Alpha"), dir.path().join("link")).unwrap();
        let (mut app, root, _) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["Alpha"]);
        select(&mut app, "link");
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(ctrl('u'));
        type_in(&mut app, "link2");
        app.handle_key(KeyCode::Enter);
        assert_eq!(message(&app), "Renamed to 'link2'");
        assert_eq!(bookmarked(&app), [root.join("Alpha")]);
    }

    // --- clipboard ('c', 'x', 'p', Esc) ---

    fn clipped(app: &App) -> Vec<PathBuf> {
        app.clipboard
            .as_ref()
            .map(|clip| clip.paths().to_vec())
            .unwrap_or_default()
    }

    /// Goes from the fixture root into "Alpha".
    fn into_alpha(app: &mut App) {
        select(app, "Alpha");
        app.handle_key(KeyCode::Enter);
    }

    /// 'p', then waits until the paste in the background has ended.
    fn paste_and_wait(app: &mut App) {
        app.handle_key(KeyCode::Char('p'));
        app.wait_for_paste();
        assert!(!app.paste_running());
    }

    /// A file big enough that a paste of it is still running when the test
    /// looks (the copy is cancelled long before the end).
    fn big_file(dir: &Path) -> PathBuf {
        let path = dir.join("big.bin");
        let file = File::create(&path).unwrap();
        // Sparse where supported: cheap to create, slow enough to copy.
        file.set_len(4 << 30).unwrap();
        path
    }

    /// Marks `big.bin` (in the root) for `key` and starts pasting it into
    /// "Alpha"; the paste is still running afterwards.
    fn start_big_paste(app: &mut App, key: char) {
        big_file(&app.cwd);
        app.refresh();
        select(app, "big.bin");
        app.handle_key(KeyCode::Char(key));
        into_alpha(app);
        app.handle_key(KeyCode::Char('p'));
        assert!(app.paste_running());
    }

    #[test]
    fn a_running_paste_blocks_the_file_operations() {
        let dir = fixture();
        // Something to rename or delete in "Alpha".
        fs::write(dir.path().join("Alpha/x.txt"), "x").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        start_big_paste(&mut app, 'c');
        let before: Vec<String> = names(&app).iter().map(|n| n.to_string()).collect();
        for key in ['n', 'N', 'r', 'd', 'c', 'x', 'p'] {
            app.handle_key(KeyCode::Char(key));
            assert_eq!(message(&app), BUSY, "{key}");
            assert!(app.prompt.is_none(), "{key}");
        }
        assert_eq!(clipped(&app), [app.cwd.parent().unwrap().join("big.bin")]);
        // Moving around still works.
        app.handle_key(KeyCode::Char('H'));
        assert!(app.history_open());
        app.handle_key(KeyCode::Esc);
        app.handle_key(KeyCode::Down);
        assert_eq!(
            names(&app),
            before.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert!(app.deadline().is_some(), "the main loop keeps polling");
        // Esc cancels: the partial copy goes, the clipboard stays.
        app.handle_key(KeyCode::Esc);
        assert!(app.paste_cancelling());
        app.wait_for_paste();
        assert!(!app.paste_running());
        assert_eq!(message(&app), "Paste cancelled (0 of 1 done)");
        assert!(!app.cwd.join("big.bin").exists());
        assert_eq!(clipped(&app).len(), 1);
        assert_eq!(app.deadline(), None);
    }

    #[test]
    fn a_move_on_the_same_file_system_is_a_rename() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        // Done at once, no matter the size.
        start_big_paste(&mut app, 'x');
        app.wait_for_paste();
        assert_eq!(message(&app), "Moved 'big.bin'");
        assert_eq!(selected_name(&app), Some("big.bin"));
    }

    #[test]
    fn quitting_during_a_paste_asks_first() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        start_big_paste(&mut app, 'c');
        app.handle_key(KeyCode::Char('q'));
        assert_eq!(app.current_mode(), Mode::ConfirmQuit);
        assert!(!app.should_quit);
        // Any other key: the paste goes on.
        app.handle_key(KeyCode::Char('x'));
        assert!(app.prompt.is_none());
        assert!(app.paste_running() && !app.paste_cancelling());
        // 'y': cancels and quits once the thread has cleaned up.
        app.handle_key(KeyCode::Char('q'));
        app.handle_key(KeyCode::Char('y'));
        assert!(app.paste_cancelling());
        assert!(!app.should_quit, "waits for the cleanup");
        app.wait_for_paste();
        assert!(app.should_quit);
        assert!(!app.cwd.join("big.bin").exists());
        // Without a paste 'q' quits at once.
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('q'));
        assert!(app.should_quit);
    }

    #[test]
    fn a_paste_that_ends_elsewhere_refreshes_the_list() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        let root = app.cwd.clone();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('x'));
        into_alpha(&mut app);
        app.handle_key(KeyCode::Char('p'));
        // Back in the root before the events are taken in.
        app.handle_key(KeyCode::Backspace);
        app.wait_for_paste();
        assert_eq!(app.cwd, root);
        assert_eq!(message(&app), "Moved 'A.txt'");
        assert!(!names(&app).contains(&"A.txt"));
        // In a place view the file list is read when it closes.
        select(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('c'));
        into_alpha(&mut app);
        app.handle_key(KeyCode::Char('p'));
        app.handle_key(KeyCode::Char('H'));
        app.wait_for_paste();
        assert!(app.history_open());
        app.handle_key(KeyCode::Char('H'));
        assert_eq!(names(&app), ["A.txt", "b.txt"]);
    }

    #[test]
    fn the_progress_shows_after_a_moment() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        assert!(app.paste_progress(Instant::now()).is_none());
        start_big_paste(&mut app, 'c');
        let now = Instant::now();
        assert!(app.paste_progress(now).is_none());
        let progress = app.paste_progress(now + SHOW_PROGRESS_AFTER).unwrap();
        assert_eq!((progress.op, progress.count), (Op::Copy, 1));
        app.handle_key(KeyCode::Esc);
        app.wait_for_paste();
    }

    #[test]
    fn c_and_x_collect_entries_and_take_them_out_again() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        let root = app.cwd.clone();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('c'));
        assert_eq!(message(&app), "Copy: added 'A.txt'");
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('c'));
        assert_eq!(clipped(&app), [root.join("A.txt"), root.join("beta")]);
        assert_eq!(app.clipboard.as_ref().unwrap().op(), Op::Copy);
        // Again: out.
        app.handle_key(KeyCode::Char('c'));
        assert_eq!(message(&app), "Copy: removed 'beta'");
        assert_eq!(clipped(&app), [root.join("A.txt")]);
        // Cut starts over.
        app.handle_key(KeyCode::Char('x'));
        assert_eq!(message(&app), "Cut: added 'beta'");
        assert_eq!(clipped(&app), [root.join("beta")]);
        assert_eq!(app.clipboard.as_ref().unwrap().op(), Op::Cut);
        // The last one out: no clipboard.
        app.handle_key(KeyCode::Char('x'));
        assert_eq!(app.clipboard, None);
    }

    #[test]
    fn esc_clears_the_clipboard_only_in_the_file_list() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('c'));
        // In the history view Esc goes back and the clipboard stays.
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.places_open(), None);
        assert!(app.clipboard.is_some());
        // Not in the preview either.
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Esc);
        assert!(app.clipboard.is_some());
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.clipboard, None);
        assert_eq!(message(&app), "Clipboard cleared");
        // Nothing to clear: no message.
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.status_message, None);
    }

    #[test]
    fn marking_and_pasting_only_work_in_the_file_list() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        app.handle_key(KeyCode::Char('H'));
        app.handle_key(KeyCode::Char('c'));
        app.handle_key(KeyCode::Char('x'));
        assert_eq!(app.clipboard, None);
        app.handle_key(KeyCode::Char('H'));
        // A file marked in the list, 'p' in the history view.
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('c'));
        app.handle_key(KeyCode::Char('H'));
        paste_and_wait(&mut app);
        // Called directly, the guard holds too.
        app.apply(Action::Paste);
        app.apply(Action::CopyMark);
        app.handle_key(KeyCode::Char('H'));
        assert_eq!(names(&app), ["Alpha", "beta", "A.txt", "b.txt"]);
        assert_eq!(clipped(&app), [app.cwd.join("A.txt")]);
    }

    #[test]
    fn copy_and_paste_into_another_directory() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        let root = app.cwd.clone();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('c'));
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('c'));
        into_alpha(&mut app);
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Pasted 2 entries");
        assert_eq!(kind(&app), Some(MessageKind::Info));
        assert_eq!(names(&app), ["beta", "A.txt"]);
        assert_eq!(
            selected_name(&app),
            Some("A.txt"),
            "the last one is selected"
        );
        assert_eq!(
            fs::read_to_string(root.join("Alpha/beta/inner.txt")).unwrap(),
            "inner"
        );
        // The originals stay, and so does the clipboard.
        assert!(root.join("beta/inner.txt").exists());
        assert!(root.join("A.txt").exists());
        assert_eq!(clipped(&app), [root.join("beta"), root.join("A.txt")]);
        // Pasting again: nothing is replaced.
        fs::write(root.join("Alpha/A.txt"), "changed").unwrap();
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Paste failed (2 of 2): already exists: beta");
        assert_eq!(kind(&app), Some(MessageKind::Error));
        assert_eq!(
            fs::read_to_string(root.join("Alpha/A.txt")).unwrap(),
            "changed"
        );
    }

    #[test]
    fn copy_into_the_same_directory_gets_a_free_name() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('c'));
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Copied 'A-copy.txt'");
        assert_eq!(selected_name(&app), Some("A-copy.txt"));
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Copied 'A-copy-2.txt'");
        assert_eq!(
            fs::read_to_string(app.cwd.join("A-copy-2.txt")).unwrap(),
            "a"
        );
    }

    #[test]
    fn cut_and_paste_moves_and_empties_the_clipboard() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        let root = app.cwd.clone();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('x'));
        // Already here: nothing happens, it stays marked.
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Nothing to move: already in this directory");
        assert_eq!(clipped(&app), [root.join("beta")]);
        into_alpha(&mut app);
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Moved 'beta'");
        assert_eq!(names(&app), ["beta"]);
        assert_eq!(app.clipboard, None);
        assert!(!root.join("beta").exists());
        assert_eq!(
            fs::read_to_string(root.join("Alpha/beta/inner.txt")).unwrap(),
            "inner"
        );
    }

    #[test]
    fn a_failed_move_keeps_the_entry_in_the_clipboard() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        let root = app.cwd.clone();
        fs::write(root.join("Alpha/A.txt"), "other").unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('x'));
        select(&mut app, "b.txt");
        app.handle_key(KeyCode::Char('x'));
        into_alpha(&mut app);
        paste_and_wait(&mut app);
        assert_eq!(
            message(&app),
            "Paste failed (1 of 2): already exists: A.txt"
        );
        assert_eq!(clipped(&app), [root.join("A.txt")]);
        assert_eq!(names(&app), ["A.txt", "b.txt"]);
        assert_eq!(fs::read_to_string(root.join("A.txt")).unwrap(), "a");
        assert_eq!(
            fs::read_to_string(root.join("Alpha/A.txt")).unwrap(),
            "other"
        );
    }

    #[test]
    fn a_directory_is_not_pasted_into_itself() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('x'));
        app.handle_key(KeyCode::Enter);
        paste_and_wait(&mut app);
        assert_eq!(
            message(&app),
            "Move failed: cannot move a directory into itself: beta"
        );
        assert_eq!(names(&app), ["inner.txt"]);
    }

    #[test]
    fn vanished_entries_leave_the_clipboard() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('c'));
        fs::remove_file(dir.path().join("A.txt")).unwrap();
        into_alpha(&mut app);
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Copy failed: no longer exists: A.txt");
        assert_eq!(app.clipboard, None);
    }

    #[test]
    fn a_pasted_hidden_entry_is_mentioned() {
        let dir = fixture();
        fs::write(dir.path().join("Alpha/.env"), "x").unwrap();
        let mut app = App::new(dir.path()).unwrap();
        into_alpha(&mut app);
        app.handle_key(KeyCode::Char('.'));
        select(&mut app, ".env");
        app.handle_key(KeyCode::Char('c'));
        app.handle_key(KeyCode::Char('.'));
        app.handle_key(KeyCode::Backspace);
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Copied '.env' (hidden, '.' shows it)");
        assert!(app.cwd.join(".env").exists());
    }

    #[test]
    fn rename_and_delete_keep_the_clipboard_up_to_date() {
        let dir = fixture();
        let mut app = App::new(dir.path()).unwrap();
        let root = app.cwd.clone();
        select(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        app.handle_key(KeyCode::Char('c')); // beta/inner.txt
        app.handle_key(KeyCode::Backspace);
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('c'));
        // Renaming the directory moves the path below it along.
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(ctrl('u'));
        type_in(&mut app, "gamma");
        app.handle_key(KeyCode::Enter);
        assert_eq!(
            clipped(&app),
            [root.join("gamma/inner.txt"), root.join("A.txt")]
        );
        // Deleting it takes it out.
        select(&mut app, "gamma");
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::Char('y'));
        assert_eq!(clipped(&app), [root.join("A.txt")]);
        select(&mut app, "A.txt");
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::Char('y'));
        assert_eq!(app.clipboard, None);
    }

    #[test]
    fn a_moved_directory_takes_its_bookmark_along() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root, file) = bookmark_app(&dir, &config);
        bookmark_dirs(&mut app, &["beta"]);
        select(&mut app, "beta");
        app.handle_key(KeyCode::Char('x'));
        into_alpha(&mut app);
        paste_and_wait(&mut app);
        assert_eq!(message(&app), "Moved 'beta' (1 bookmark updated)");
        assert_eq!(bookmarked(&app), [root.join("Alpha/beta")]);
        assert_eq!(file_paths(&file), [root.join("Alpha/beta")]);
        assert!(history(&app).contains(&root.join("Alpha/beta")));
    }

    // --- git status in the list frame ---

    /// `app` with a git reader that waits for the returned gate and a
    /// listing that does not wait for it. The reader reports every
    /// directory as the root of a clean repository on "main".
    fn gated_git(app: App) -> (App, crate::gitstatus_io::tests::Gate) {
        let gate = crate::gitstatus_io::tests::Gate::default();
        let watch = Watch::new(crate::gitstatus_io::tests::gated_read(&gate));
        (app.with_git(watch, Duration::ZERO), gate)
    }

    /// Ticks until the git status asked for last has come in.
    fn tick_until_git(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.git.as_ref().is_some_and(|git| git.watch.is_waiting()) {
            assert!(Instant::now() < deadline, "the git status never came in");
            app.tick(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn git_root(app: &App) -> Option<PathBuf> {
        match app.git.as_ref()?.info.as_ref()? {
            GitInfo::Repo(status) => Some(status.root.clone()),
            GitInfo::GitDir => None,
        }
    }

    #[test]
    fn no_git_status_unless_switched_on() {
        let dir = fixture();
        let app = App::new(dir.path()).unwrap();
        assert!(app.git.is_none());
        assert_eq!(app.git_label(80), None);
        assert_eq!(app.deadline(), None);
    }

    #[test]
    fn git_status_comes_in_through_tick() {
        let dir = fixture();
        let (mut app, gate) = gated_git(App::new(dir.path()).unwrap());
        assert_eq!(app.git_label(80), None, "not there yet");
        assert!(app.deadline().is_some(), "polls while waiting");
        gate.open(1);
        tick_until_git(&mut app);
        assert_eq!(app.git_label(80), Some((" main ".to_string(), Tone::Clean)));
        assert_eq!(app.git_label(5), None, "too narrow");
        assert_eq!(app.deadline(), None);
    }

    #[test]
    fn git_status_stays_inside_the_repository_and_goes_outside() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let (mut app, gate) = gated_git(App::new(root.join("beta")).unwrap());
        gate.open(1);
        tick_until_git(&mut app);
        assert_eq!(git_root(&app), Some(root.join("beta")));

        // Up to the parent: outside the shown working tree, so nothing is
        // shown until the new status is there.
        app.handle_key(KeyCode::Backspace);
        assert_eq!(app.cwd, root);
        assert_eq!(git_root(&app), None);
        gate.open(1);
        tick_until_git(&mut app);
        assert_eq!(git_root(&app), Some(root.clone()));

        // Down into "beta": still in the working tree of `root`, so the old
        // status stays meanwhile (no flicker).
        select(&mut app, "beta");
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.cwd, root.join("beta"));
        assert_eq!(git_root(&app), Some(root.clone()));
        gate.open(1);
        tick_until_git(&mut app);
        assert_eq!(git_root(&app), Some(root.join("beta")));
    }

    #[test]
    fn refresh_and_file_changes_ask_for_the_git_status_again() {
        let dir = fixture();
        let (mut app, gate) = gated_git(App::new(dir.path()).unwrap());
        gate.open(1);
        tick_until_git(&mut app);
        let asked = |app: &App| app.git.as_ref().unwrap().watch.is_waiting();
        app.handle_key(KeyCode::F(5));
        assert!(asked(&app), "F5");
        gate.open(1);
        tick_until_git(&mut app);
        app.handle_key(KeyCode::Char('n'));
        type_text(&mut app, "new.txt");
        app.handle_key(KeyCode::Enter);
        assert!(dir.path().join("new.txt").exists());
        assert!(asked(&app), "new file");
        gate.open(1);
        tick_until_git(&mut app);
        // Opening a place view reads no listing of `cwd`.
        app.handle_key(KeyCode::Char('H'));
        assert!(!asked(&app), "history view");
    }

    // --- preview read in the background ---

    /// The fixture app with a preview loader that waits for `gate` and a
    /// selection change that does not wait at all.
    fn gated_app(dir: &TempDir) -> (App, crate::loader::tests::Gate) {
        let gate = crate::loader::tests::Gate::new();
        let mut app = App::new(dir.path()).unwrap();
        app.set_loader(Arc::clone(&gate.load), Duration::ZERO);
        (app, gate)
    }

    /// Ticks until the preview read in the background has come in.
    fn tick_until_loaded(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.loader.is_waiting() {
            assert!(Instant::now() < deadline, "the preview never came in");
            app.tick(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The preview the gated loader gives for the entry `name`.
    fn gated_preview(app: &App, name: &str) -> Preview {
        dir_preview(&[&app.cwd.join(name).display().to_string()], 0)
    }

    #[test]
    fn a_slow_preview_shows_loading_until_it_comes_in() {
        let dir = fixture();
        let (mut app, gate) = gated_app(&dir);
        app.handle_key(KeyCode::Down);
        assert_eq!(
            selected_name(&app),
            Some("beta"),
            "the selection moves at once"
        );
        assert_eq!(app.preview, Preview::Loading);
        assert_eq!(app.info, InfoState::Loading);
        assert!(app.deadline().is_some(), "the main loop keeps polling");
        gate.open(1);
        tick_until_loaded(&mut app);
        assert_eq!(app.preview, gated_preview(&app, "beta"));
        assert_eq!(app.info, InfoState::Unavailable);
        assert_eq!(app.deadline(), None);
    }

    #[test]
    fn only_the_preview_of_the_last_selection_is_shown() {
        let dir = fixture();
        let (mut app, gate) = gated_app(&dir);
        app.handle_key(KeyCode::Down);
        app.handle_key(KeyCode::Down);
        assert_eq!(selected_name(&app), Some("A.txt"));
        gate.open(2);
        tick_until_loaded(&mut app);
        assert_eq!(app.preview, gated_preview(&app, "A.txt"));
        // The result for "beta" may come in later: it is dropped.
        std::thread::sleep(Duration::from_millis(20));
        app.tick(Instant::now());
        assert_eq!(app.preview, gated_preview(&app, "A.txt"));
    }

    #[test]
    fn reloading_the_same_entry_keeps_its_preview_meanwhile() {
        let dir = fixture();
        let (mut app, gate) = gated_app(&dir);
        app.handle_key(KeyCode::Down);
        gate.open(1);
        tick_until_loaded(&mut app);
        let shown = app.preview.clone();
        app.handle_key(KeyCode::F(5));
        assert!(app.loader.is_waiting());
        assert_eq!(app.preview, shown, "no \"loading…\" for the same entry");
        gate.open(1);
        tick_until_loaded(&mut app);
        assert_eq!(app.preview, shown);
    }

    #[test]
    fn a_late_preview_never_replaces_an_error() {
        let dir = fixture();
        let (mut app, gate) = gated_app(&dir);
        app.handle_key(KeyCode::Down);
        app.show_preview_error(&anyhow::anyhow!("cannot read"));
        assert!(!app.loader.is_waiting());
        gate.open(1);
        std::thread::sleep(Duration::from_millis(20));
        app.tick(Instant::now());
        assert_eq!(app.preview, Preview::Error("cannot read".into()));
    }

    // --- terminal ('t') ---

    /// The app in `dir` with `command` as the terminal (never the defaults:
    /// they would open real windows).
    fn terminal_app(dir: &TempDir, command: &str) -> App {
        let custom = terminal::Custom::parse(command, terminal::Source::Env).unwrap();
        assert!(custom.is_some());
        App::new(dir.path()).unwrap().with_terminal(custom)
    }

    /// Ticks until the started terminal is no longer watched.
    fn tick_until_settled(app: &mut App) {
        let end = Instant::now() + Duration::from_secs(10);
        while app.terminal_launch.is_some() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            app.tick(Instant::now());
        }
        assert!(app.terminal_launch.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn t_starts_the_terminal_in_the_current_directory() {
        let dir = fixture();
        let mut app = terminal_app(&dir, "sh -c 'pwd -P > started'");
        app.handle_key(KeyCode::Char('t'));
        let message = app.status_text().unwrap().to_string();
        assert!(message.starts_with("Opened terminal in "), "{message}");
        assert!(app.deadline().is_some(), "watched for an early failure");
        tick_until_settled(&mut app);
        assert_eq!(app.status_text(), Some(message.as_str()));
        let written = fs::read_to_string(app.cwd.join("started")).unwrap();
        assert_eq!(Path::new(written.trim()), app.cwd);
        assert_eq!(app.deadline(), None);
    }

    #[cfg(unix)]
    #[test]
    fn t_works_with_the_preview_focused_too() {
        let dir = fixture();
        let mut app = terminal_app(&dir, "true");
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Char('t'));
        assert!(
            app.status_text()
                .unwrap()
                .starts_with("Opened terminal in ")
        );
        tick_until_settled(&mut app);
    }

    #[test]
    fn a_missing_terminal_says_where_to_set_it() {
        let dir = fixture();
        let mut app = terminal_app(&dir, "kiekin-no-such-terminal {dir}");
        app.handle_key(KeyCode::Char('t'));
        assert_eq!(
            app.status_text(),
            Some("Terminal failed: 'kiekin-no-such-terminal' not found – check KIEKIN_TERMINAL")
        );
        assert!(app.terminal_launch.is_none());
        assert_eq!(app.deadline(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_failing_at_once_is_reported() {
        let dir = fixture();
        let mut app = terminal_app(&dir, "false");
        app.handle_key(KeyCode::Char('t'));
        tick_until_settled(&mut app);
        assert_eq!(
            app.status_text(),
            Some("Terminal failed: 'false' exited with code 1 – check KIEKIN_TERMINAL")
        );
    }

    /// `terminal_app` in the canonical root with "Alpha" and "beta" visited
    /// and bookmarked (bookmarks file in `config`), no "~" shortening.
    fn terminal_places_app(dir: &TempDir, config: &TempDir, command: &str) -> (App, PathBuf) {
        let root = dir.path().canonicalize().unwrap();
        let custom = terminal::Custom::parse(command, terminal::Source::Env).unwrap();
        let mut app = App::new(&root)
            .unwrap()
            .with_bookmark_file(Some(config.path().join("bookmarks")))
            .with_terminal(custom);
        app.home = None;
        bookmark_dirs(&mut app, &["Alpha", "beta"]);
        app.status_message = None;
        (app, root)
    }

    #[cfg(unix)]
    #[test]
    fn t_in_the_bookmarks_starts_in_the_selected_bookmark() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root) = terminal_places_app(&dir, &config, "sh -c 'pwd -P > started'");
        app.handle_key(KeyCode::Char('B'));
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Char('t'));
        let target = root.join("beta");
        assert_eq!(
            message(&app),
            format!("Opened terminal in {}", shown(&target))
        );
        tick_until_settled(&mut app);
        assert_eq!(
            app.places_open(),
            Some(Places::Bookmarks),
            "view stays open"
        );
        assert_eq!(app.cwd, root, "no change of directory");
        let written = fs::read_to_string(target.join("started")).unwrap();
        assert_eq!(Path::new(written.trim()), target);
        assert!(!root.join("started").exists());
    }

    #[cfg(unix)]
    #[test]
    fn t_in_the_history_starts_in_the_selected_place() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root) = terminal_places_app(&dir, &config, "sh -c 'pwd -P > started'");
        app.handle_key(KeyCode::Char('H'));
        // The most recent other place comes first.
        let target = root.join("beta");
        assert_eq!(visible_names(&app)[0], shown(&target));
        app.handle_key(KeyCode::Char('t'));
        tick_until_settled(&mut app);
        assert!(app.history_open(), "view stays open");
        assert_eq!(app.cwd, root);
        let written = fs::read_to_string(target.join("started")).unwrap();
        assert_eq!(Path::new(written.trim()), target);
    }

    #[test]
    fn t_on_an_unreachable_place_only_reports_it() {
        let (dir, config) = (fixture(), tempfile::tempdir().unwrap());
        let (mut app, root) = terminal_places_app(&dir, &config, "kiekin-no-such-terminal");
        fs::remove_dir_all(root.join("Alpha")).unwrap();
        app.handle_key(KeyCode::Char('B'));
        app.handle_key(KeyCode::Char('t'));
        assert_eq!(
            message(&app),
            format!("Not available: {}", shown(&root.join("Alpha")))
        );
        assert!(app.terminal_launch.is_none());
        assert_eq!(app.places_open(), Some(Places::Bookmarks));
        assert_eq!(
            bookmarked(&app),
            [root.join("Alpha"), root.join("beta")],
            "nothing removed"
        );
    }

    #[test]
    fn t_in_an_empty_place_view_does_nothing() {
        let dir = fixture();
        let mut app = terminal_app(&dir, "kiekin-no-such-terminal");
        // Only `cwd` was visited: the history view is empty.
        app.handle_key(KeyCode::Char('H'));
        assert!(app.history_open());
        app.handle_key(KeyCode::Char('t'));
        assert_eq!(app.status_text(), None);
        assert!(app.terminal_launch.is_none());
    }

    #[test]
    fn nothing_selected_needs_no_reading() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _gate) = gated_app(&dir);
        app.refresh_preview();
        assert_eq!(app.preview, Preview::Empty);
        assert_eq!(app.info, InfoState::None);
        assert!(!app.loader.is_waiting());
    }
}
