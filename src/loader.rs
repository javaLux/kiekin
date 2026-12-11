//! Preview and file info of the selected entry, read in the background so
//! the list never waits for a slow file system (a busy network share can
//! keep a `stat` or `read` waiting for seconds).
//!
//! Every selection change is a `Request` with a new number; only the result
//! of the newest one is taken (`latest`), older ones are dropped when they
//! come in. Every request gets its own short thread, so one that hangs on a
//! network share never holds up a local entry. At most `MAX_IN_FLIGHT` run
//! at once; beyond that only the newest request waits (`pending`) and
//! starts as soon as one has ended.
//!
//! The thread only reads; the main thread applies the result
//! (`App::apply_loaded`), first waiting a little (`wait_for`) so a fast
//! local read shows at once, later through `poll` from `App::tick`.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::app::{Preview, Truncated, load_entries, read_preview_with};
use crate::fileinfo::{InfoState, read_info};

/// Most loading threads at once (threads hanging on a network share
/// included).
pub const MAX_IN_FLIGHT: usize = 16;

/// What to load for the entry at `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub path: PathBuf,
    pub is_dir: bool,
    pub show_hidden: bool,
    pub tab_width: u8,
}

/// The preview and file info of one request.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub id: u64,
    pub info: InfoState,
    pub preview: Preview,
    pub truncated: Option<Truncated>,
}

/// How a request is turned into a result; injectable for tests.
pub type LoadFn = Arc<dyn Fn(&Request) -> Loaded + Send + Sync>;

/// Reads the file info and the preview of `request`: the names of a
/// directory's entries (directories with "/"), the start of a file.
pub fn load(request: &Request) -> Loaded {
    let info = match read_info(&request.path) {
        Ok(info) => InfoState::Available(info),
        Err(_) => InfoState::Unavailable,
    };
    let mut truncated = None;
    let preview = if request.is_dir {
        match load_entries(&request.path, request.show_hidden) {
            Ok(children) => Preview::Directory {
                names: children
                    .entries
                    .into_iter()
                    .map(|e| {
                        if e.is_dir {
                            format!("{}/", e.name)
                        } else {
                            e.name
                        }
                    })
                    .collect(),
                hidden: children.hidden,
            },
            Err(err) => Preview::Error(format!("{err:#}")),
        }
    } else {
        match read_preview_with(&request.path, request.tab_width) {
            Ok((preview, cut)) => {
                truncated = cut;
                preview
            }
            Err(err) => Preview::Error(format!("{err:#}")),
        }
    };
    Loaded {
        id: request.id,
        info,
        preview,
        truncated,
    }
}

/// A finished thread: its request number and the result (`None` if the
/// thread could not start or panicked).
type Message = (u64, Option<Loaded>);

/// Sends `None` for its request when the thread ends without a result (a
/// panic), so the slot is freed and the request does not stay open.
struct Reply {
    tx: Sender<Message>,
    id: u64,
    sent: bool,
}

impl Reply {
    fn send(mut self, loaded: Loaded) {
        self.sent = true;
        let _ = self.tx.send((self.id, Some(loaded)));
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send((self.id, None));
        }
    }
}

/// The requests of the app and their threads.
pub struct Loader {
    load: LoadFn,
    tx: Sender<Message>,
    rx: Receiver<Message>,
    /// Number of the newest request; only its result is taken.
    latest: u64,
    /// The result of `latest` has not come in yet.
    waiting: bool,
    /// Threads started and not finished yet.
    in_flight: usize,
    /// The newest request that waits for a free thread.
    pending: Option<Request>,
}

impl fmt::Debug for Loader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loader")
            .field("latest", &self.latest)
            .field("waiting", &self.waiting)
            .field("in_flight", &self.in_flight)
            .finish()
    }
}

impl Default for Loader {
    fn default() -> Self {
        Self::with_load(Arc::new(load))
    }
}

impl Loader {
    /// A loader that turns requests into results with `load`.
    pub fn with_load(load: LoadFn) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            load,
            tx,
            rx,
            latest: 0,
            waiting: false,
            in_flight: 0,
            pending: None,
        }
    }

    /// Starts loading `path`; the result of any earlier request is dropped
    /// from now on. Returns the number of the request.
    pub fn request(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        show_hidden: bool,
        tab_width: u8,
    ) -> u64 {
        self.latest += 1;
        self.waiting = true;
        let request = Request {
            id: self.latest,
            path,
            is_dir,
            show_hidden,
            tab_width,
        };
        if self.in_flight < MAX_IN_FLIGHT {
            self.spawn(request);
        } else {
            // An older waiting request is not needed any more.
            self.pending = Some(request);
        }
        self.latest
    }

    /// Runs `request` in a new thread.
    fn spawn(&mut self, request: Request) {
        self.in_flight += 1;
        let reply = Reply {
            tx: self.tx.clone(),
            id: request.id,
            sent: false,
        };
        let load = Arc::clone(&self.load);
        // If the thread cannot start, `reply` is dropped with the closure
        // and reports the request as failed.
        let _ = thread::Builder::new()
            .name("preview".into())
            .spawn(move || reply.send(load(&request)));
    }

    /// Takes in one finished thread: frees its slot (starting the pending
    /// request) and returns the result if it belongs to the newest request.
    fn take(&mut self, (id, loaded): Message) -> Option<Loaded> {
        self.in_flight = self.in_flight.saturating_sub(1);
        if let Some(request) = self.pending.take() {
            self.spawn(request);
        }
        if id != self.latest || !self.waiting {
            return None;
        }
        self.waiting = false;
        Some(loaded.unwrap_or_else(|| Loaded {
            id,
            info: InfoState::Unavailable,
            preview: Preview::Error("the preview could not be read".into()),
            truncated: None,
        }))
    }

    /// Waits up to `timeout` for the result of the newest request.
    pub fn wait_for_latest(&mut self, timeout: Duration) -> Option<Loaded> {
        let deadline = Instant::now() + timeout;
        while self.waiting {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(message) => {
                    if let Some(loaded) = self.take(message) {
                        return Some(loaded);
                    }
                }
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
            }
        }
        None
    }

    /// The result of the newest request if it has come in, without waiting.
    pub fn poll(&mut self) -> Option<Loaded> {
        let mut newest = None;
        while let Ok(message) = self.rx.try_recv() {
            if let Some(loaded) = self.take(message) {
                newest = Some(loaded);
            }
        }
        newest
    }

    /// Drops the result of the running request (something else is shown
    /// now).
    pub fn invalidate(&mut self) {
        self.latest += 1;
        self.waiting = false;
        self.pending = None;
    }

    /// Whether the result of the newest request is still to come.
    pub fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// Threads running now.
    #[cfg(test)]
    pub fn in_flight(&self) -> usize {
        self.in_flight
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;

    /// A load function that blocks until the test opens the gate: every
    /// `open` lets one waiting load go on. Each load returns a directory
    /// preview with the request's path as its only name.
    pub struct Gate {
        pub load: LoadFn,
        open: Sender<()>,
    }

    impl Gate {
        pub fn new() -> Self {
            let (open, wait) = mpsc::channel::<()>();
            let wait = Arc::new(Mutex::new(wait));
            let load: LoadFn = Arc::new(move |request: &Request| {
                let _ = wait.lock().unwrap().recv();
                Loaded {
                    id: request.id,
                    info: InfoState::Unavailable,
                    preview: Preview::Directory {
                        names: vec![request.path.display().to_string()],
                        hidden: 0,
                    },
                    truncated: None,
                }
            });
            Self { load, open }
        }

        /// Lets `n` loads finish.
        pub fn open(&self, n: usize) {
            for _ in 0..n {
                self.open.send(()).unwrap();
            }
        }
    }

    fn names(loaded: &Loaded) -> Vec<String> {
        match &loaded.preview {
            Preview::Directory { names, .. } => names.clone(),
            other => panic!("{other:?}"),
        }
    }

    /// Waits until the next result of the newest request comes in.
    fn next(loader: &mut Loader) -> Option<Loaded> {
        loader.wait_for_latest(Duration::from_secs(5))
    }

    #[test]
    fn only_the_newest_result_counts() {
        let gate = Gate::new();
        let mut loader = Loader::with_load(Arc::clone(&gate.load));
        loader.request(PathBuf::from("a"), true, false, 4);
        assert_eq!(loader.wait_for_latest(Duration::from_millis(20)), None);
        assert!(loader.is_waiting());
        let b = loader.request(PathBuf::from("b"), true, false, 4);
        gate.open(2);
        let loaded = next(&mut loader).unwrap();
        assert_eq!((loaded.id, names(&loaded)), (b, vec!["b".to_string()]));
        assert!(!loader.is_waiting());
        // "a" came in too, but was dropped.
        assert_eq!(loader.poll(), None);
        assert_eq!(loader.in_flight(), 0);
    }

    #[test]
    fn a_late_result_comes_in_through_poll() {
        let gate = Gate::new();
        let mut loader = Loader::with_load(Arc::clone(&gate.load));
        loader.request(PathBuf::from("a"), true, false, 4);
        assert_eq!(loader.poll(), None);
        gate.open(1);
        let deadline = Instant::now() + Duration::from_secs(5);
        let loaded = loop {
            if let Some(loaded) = loader.poll() {
                break loaded;
            }
            assert!(Instant::now() < deadline, "no result");
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(names(&loaded), ["a"]);
    }

    #[test]
    fn at_most_16_threads_and_only_the_newest_waits() {
        let gate = Gate::new();
        let mut loader = Loader::with_load(Arc::clone(&gate.load));
        for i in 0..MAX_IN_FLIGHT + 2 {
            loader.request(PathBuf::from(format!("p{i}")), true, false, 4);
        }
        assert_eq!(loader.in_flight(), MAX_IN_FLIGHT);
        // One thread ends: the newest request starts, the other one waiting
        // before it was replaced.
        gate.open(1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while loader.pending.is_some() {
            assert!(
                Instant::now() < deadline,
                "the pending request never started"
            );
            // Takes in the finished thread and starts the pending request.
            assert_eq!(loader.poll(), None, "an old result is dropped");
            thread::sleep(Duration::from_millis(1));
        }
        // The count stays at the maximum.
        assert_eq!(loader.in_flight(), MAX_IN_FLIGHT);
        gate.open(MAX_IN_FLIGHT);
        let loaded = next(&mut loader).unwrap();
        assert_eq!(names(&loaded), [format!("p{}", MAX_IN_FLIGHT + 1)]);
    }

    #[test]
    fn invalidate_drops_the_running_result() {
        let gate = Gate::new();
        let mut loader = Loader::with_load(Arc::clone(&gate.load));
        loader.request(PathBuf::from("a"), true, false, 4);
        loader.invalidate();
        assert!(!loader.is_waiting());
        gate.open(1);
        assert_eq!(next(&mut loader), None);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(loader.poll(), None);
    }

    #[test]
    fn a_panicking_load_reports_an_error() {
        let load: LoadFn = Arc::new(|_: &Request| panic!("broken"));
        let mut loader = Loader::with_load(load);
        loader.request(PathBuf::from("a"), false, false, 4);
        let loaded = next(&mut loader).unwrap();
        assert_eq!(loaded.info, InfoState::Unavailable);
        assert!(matches!(loaded.preview, Preview::Error(_)));
        assert_eq!(loader.in_flight(), 0);
    }

    #[test]
    fn load_reads_files_directories_and_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hello").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/x"), "").unwrap();
        fs::create_dir(dir.path().join("sub/inner")).unwrap();
        let request = |name: &str, is_dir| Request {
            id: 7,
            path: dir.path().join(name),
            is_dir,
            show_hidden: false,
            tab_width: 4,
        };
        let file = load(&request("a.txt", false));
        assert_eq!(file.id, 7);
        assert_eq!(file.preview, Preview::Text("hello".into()));
        assert!(matches!(file.info, InfoState::Available(_)));
        let sub = load(&request("sub", true));
        assert_eq!(
            sub.preview,
            Preview::Directory {
                names: vec!["inner/".into(), "x".into()],
                hidden: 0
            }
        );
        let gone = load(&request("gone", false));
        assert_eq!(gone.info, InfoState::Unavailable);
        assert!(matches!(gone.preview, Preview::Error(_)));
    }
}
