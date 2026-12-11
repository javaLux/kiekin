//! The paste ('p') in a background thread: copies or moves the clipboard
//! entries into a directory while the UI stays usable, reports its
//! progress as `Event`s over a channel and can be cancelled.
//!
//! The thread only does the file I/O (`fileops`). Everything that changes
//! the app's state (clipboard, bookmarks, history, list, messages) happens
//! in the main thread when it reads the events (`App::tick`).
//!
//! Order of the work:
//! - Copy: first the total size of all sources is counted, then one entry
//!   after the other is copied.
//! - Cut: first every entry is renamed (fast, no counting); only the ones
//!   on another file system are then counted and copied + deleted.
//!
//! After a cancel no further entry is started; the entry in progress is
//! removed again (`fileops`) and not reported. `Finished` always comes
//! last, also if the thread panicked (then as cancelled).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::clipboard::Op;
use crate::fileops::{self, Kind, Observer, Renamed};

/// What to paste where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub op: Op,
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
}

/// A message of the background thread.
#[derive(Debug)]
pub enum Event {
    /// The total size is being counted.
    Counting,
    /// The bytes that will be copied (moves on the same file system not
    /// included).
    Counted { bytes: u64 },
    /// Work on the source with this index (in `Job::sources`) begins.
    Started { index: usize, name: String },
    /// More bytes were copied (sent at most every `BYTES_INTERVAL`).
    Bytes(u64),
    /// One source is done: the new path, or why it failed.
    Done {
        from: PathBuf,
        result: io::Result<(PathBuf, Kind)>,
    },
    /// The thread ends; nothing comes after this.
    Finished { cancelled: bool },
}

/// Least time between two `Event::Bytes`, so a fast copy does not flood
/// the channel.
const BYTES_INTERVAL: Duration = Duration::from_millis(50);

/// A running (or finished) paste.
pub struct Transfer {
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    /// `Finished` was received or made up.
    finished: bool,
}

impl std::fmt::Debug for Transfer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transfer")
            .field("cancelling", &self.is_cancelling())
            .field("finished", &self.finished)
            .finish()
    }
}

impl Transfer {
    /// Starts `job` in a new thread.
    pub fn start(job: Job) -> Self {
        let (tx, events) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut worker = Worker {
            tx,
            cancel: Arc::clone(&cancel),
            pending: 0,
            last_sent: Instant::now(),
        };
        let handle = thread::spawn(move || {
            let cancelled = run(&job, &mut worker);
            worker.send(Event::Finished { cancelled });
        });
        Self {
            events,
            cancel,
            handle: Some(handle),
            finished: false,
        }
    }

    /// The events that came in since the last call, without waiting. If the
    /// thread ended without `Finished` (a panic), one is added as
    /// cancelled, so the paste never stays open.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(event) => {
                    self.finished |= matches!(event, Event::Finished { .. });
                    events.push(event);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.finished {
                        self.finished = true;
                        events.push(Event::Finished { cancelled: true });
                    }
                    break;
                }
            }
        }
        events
    }

    /// Asks the thread to stop after cleaning up the entry in progress.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Whether `cancel` was called.
    pub fn is_cancelling(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Waits for the thread to end and returns the remaining events.
    #[cfg(test)]
    pub fn wait(&mut self) -> Vec<Event> {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.poll()
    }
}

impl Drop for Transfer {
    /// A transfer dropped while running (e.g. a panic in the main thread)
    /// is cancelled and waited for, so no partial copy is left behind.
    fn drop(&mut self) {
        self.cancel();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// The thread's side: sends events and is the `Observer` of `fileops`.
struct Worker {
    tx: Sender<Event>,
    cancel: Arc<AtomicBool>,
    /// Bytes not sent yet.
    pending: u64,
    last_sent: Instant,
}

impl Worker {
    /// Sends `event`; if nobody listens any more, the work stops.
    fn send(&self, event: Event) {
        if self.tx.send(event).is_err() {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Sends the bytes not sent yet.
    fn flush(&mut self) {
        if self.pending > 0 {
            self.send(Event::Bytes(self.pending));
            self.pending = 0;
        }
        self.last_sent = Instant::now();
    }

    fn started(&self, index: usize, from: &Path) {
        let name = from
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.send(Event::Started { index, name });
    }

    fn done(&self, from: &Path, result: io::Result<(PathBuf, Kind)>) {
        self.send(Event::Done {
            from: from.to_path_buf(),
            result,
        });
    }
}

impl Observer for Worker {
    fn bytes(&mut self, n: u64) {
        self.pending += n;
        if self.last_sent.elapsed() >= BYTES_INTERVAL {
            self.flush();
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Does the work of `job`; returns whether it was cancelled.
fn run(job: &Job, worker: &mut Worker) -> bool {
    let todo: Vec<(usize, &PathBuf)> = match job.op {
        Op::Copy => job.sources.iter().enumerate().collect(),
        Op::Cut => {
            let mut rest = Vec::new();
            for (index, from) in job.sources.iter().enumerate() {
                if worker.cancelled() {
                    return true;
                }
                worker.started(index, from);
                match fileops::rename_into(from, &job.dest) {
                    Ok(Renamed::Done(to, kind)) => worker.done(from, Ok((to, kind))),
                    Ok(Renamed::CrossesDevices) => rest.push((index, from)),
                    Err(err) => worker.done(from, Err(err)),
                }
            }
            rest
        }
    };
    if todo.is_empty() {
        return worker.cancelled();
    }
    worker.send(Event::Counting);
    let mut total = 0;
    for (_, from) in &todo {
        // A source that cannot be read fails below with its own reason.
        match fileops::size_of(from, worker) {
            Ok(size) => total += size,
            Err(_) if worker.cancelled() => return true,
            Err(_) => {}
        }
    }
    worker.send(Event::Counted { bytes: total });
    for (index, from) in todo {
        if worker.cancelled() {
            return true;
        }
        worker.started(index, from);
        let result = match job.op {
            Op::Copy => copy_one(from, &job.dest, worker),
            Op::Cut => fileops::move_by_copy(from, &job.dest, worker),
        };
        worker.flush();
        if result.is_err() && worker.cancelled() {
            // Cleaned up by `fileops`; not a failure of its own.
            return true;
        }
        worker.done(from, result);
    }
    worker.cancelled()
}

/// Copies `from` into `dest`; next to itself under a free name if it is
/// already there.
fn copy_one(from: &Path, dest: &Path, worker: &mut Worker) -> io::Result<(PathBuf, Kind)> {
    if from.parent() == Some(dest) {
        return fileops::copy_beside_with(from, worker);
    }
    match from.file_name() {
        Some(name) => fileops::copy_with(from, dest, name, worker),
        None => Err(io::Error::new(io::ErrorKind::InvalidInput, "no name")),
    }
}

/// The progress of a paste for the status bar, built from the events.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub op: Op,
    /// Number of sources.
    pub count: usize,
    /// Index and name of the source in progress.
    pub current: Option<(usize, String)>,
    /// The total size is being counted.
    pub counting: bool,
    /// The bytes to copy, once counted.
    pub total: Option<u64>,
    /// The bytes copied so far.
    pub done: u64,
}

impl Progress {
    pub fn new(op: Op, count: usize) -> Self {
        Self {
            op,
            count,
            current: None,
            counting: false,
            total: None,
            done: 0,
        }
    }

    /// Takes in one event of the thread.
    pub fn apply(&mut self, event: &Event) {
        match event {
            Event::Counting => self.counting = true,
            Event::Counted { bytes } => {
                self.counting = false;
                self.total = Some(*bytes);
            }
            Event::Started { index, name } => self.current = Some((*index, name.clone())),
            Event::Bytes(n) => self.done += n,
            Event::Done { .. } | Event::Finished { .. } => {}
        }
    }

    /// The share of the bytes copied, 0.0 to 1.0 (a file that grows while
    /// it is copied never makes it more than 1.0); `None` before counting.
    pub fn ratio(&self) -> Option<f64> {
        let total = self.total?;
        if total == 0 {
            return Some(0.0);
        }
        Some(self.done.min(total) as f64 / total as f64)
    }

    /// "Copying" or "Moving".
    pub fn verb(&self) -> &'static str {
        match self.op {
            Op::Copy => "Copying",
            Op::Cut => "Moving",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn job(op: Op, sources: &[&Path], dest: &Path) -> Job {
        Job {
            op,
            sources: sources.iter().map(|p| p.to_path_buf()).collect(),
            dest: dest.to_path_buf(),
        }
    }

    /// All events of a finished transfer.
    fn events_of(job: Job) -> Vec<Event> {
        let mut transfer = Transfer::start(job);
        let mut events = transfer.wait();
        events.extend(transfer.poll());
        events
    }

    fn done_paths(events: &[Event]) -> Vec<PathBuf> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Done {
                    result: Ok((to, _)),
                    ..
                } => Some(to.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn progress_follows_the_events() {
        let mut progress = Progress::new(Op::Copy, 2);
        assert_eq!(progress.ratio(), None);
        progress.apply(&Event::Counting);
        assert!(progress.counting);
        progress.apply(&Event::Counted { bytes: 200 });
        assert!(!progress.counting);
        progress.apply(&Event::Started {
            index: 1,
            name: "b".into(),
        });
        progress.apply(&Event::Bytes(50));
        assert_eq!(progress.current, Some((1, "b".to_string())));
        assert_eq!(progress.ratio(), Some(0.25));
        // A file that grew: never more than all.
        progress.apply(&Event::Bytes(500));
        assert_eq!(progress.ratio(), Some(1.0));
        assert_eq!(progress.verb(), "Copying");
        let mut empty = Progress::new(Op::Cut, 1);
        empty.apply(&Event::Counted { bytes: 0 });
        assert_eq!(empty.ratio(), Some(0.0));
        assert_eq!(empty.verb(), "Moving");
    }

    #[test]
    fn copies_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        fs::write(&a, b"hello").unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        let events = events_of(job(Op::Copy, &[&a, &a], &target));
        assert!(matches!(events[0], Event::Counting));
        assert!(matches!(events[1], Event::Counted { bytes: 10 }));
        assert!(matches!(
            events.last(),
            Some(Event::Finished { cancelled: false })
        ));
        // The second copy of the same file finds the name taken.
        assert_eq!(done_paths(&events), [target.join("a.txt")]);
        let failures = events
            .iter()
            .filter(|e| matches!(e, Event::Done { result: Err(_), .. }))
            .count();
        assert_eq!(failures, 1);
        // Next to the source: a free name.
        let events = events_of(job(Op::Copy, &[&a], dir.path()));
        assert_eq!(done_paths(&events), [dir.path().join("a-copy.txt")]);
        let copied: u64 = events
            .iter()
            .filter_map(|e| match e {
                Event::Bytes(n) => Some(*n),
                _ => None,
            })
            .sum();
        assert_eq!(copied, 5);
    }

    #[test]
    fn moves_without_counting() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        fs::write(&a, b"hello").unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        let events = events_of(job(Op::Cut, &[&a], &target));
        assert!(matches!(events[0], Event::Started { index: 0, .. }));
        assert!(!events.iter().any(|e| matches!(e, Event::Counting)));
        assert_eq!(done_paths(&events), [target.join("a.txt")]);
        assert!(!a.exists());
    }

    #[test]
    fn a_cancel_before_the_start_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        fs::write(&a, b"hello").unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        for op in [Op::Copy, Op::Cut] {
            let (tx, rx) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(true));
            let mut worker = Worker {
                tx,
                cancel,
                pending: 0,
                last_sent: Instant::now(),
            };
            assert!(run(&job(op, &[&a], &target), &mut worker), "{op:?}");
            drop(worker);
            assert!(
                !rx.iter().any(|e| matches!(e, Event::Done { .. })),
                "{op:?}"
            );
        }
        assert!(a.exists());
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn a_lost_thread_still_finishes() {
        let (tx, events) = mpsc::channel::<Event>();
        drop(tx);
        let mut transfer = Transfer {
            events,
            cancel: Arc::new(AtomicBool::new(false)),
            handle: None,
            finished: false,
        };
        let events = transfer.poll();
        assert!(matches!(
            events.as_slice(),
            [Event::Finished { cancelled: true }]
        ));
        assert!(transfer.poll().is_empty());
    }
}
