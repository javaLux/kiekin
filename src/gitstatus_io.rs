//! Runs git for the status in the file list frame (`gitstatus.rs`), in the
//! background, so a large repository or a slow network share never holds
//! up the list.
//!
//! Every request (a new listing of `cwd`) gets a number; only the result of
//! the newest one counts. One git run at a time: a request while one runs
//! waits (only the newest), since every run ends within `timeout` anyway.
//!
//! git runs without a shell, with stdin and stderr closed, with
//! `GIT_OPTIONAL_LOCKS=0` (no `index.lock` that could get in the way of the
//! user's own git commands) and without `GIT_DIR`/`GIT_WORK_TREE`/
//! `GIT_INDEX_FILE` from kiekin's environment, so the repository is always
//! the one of the directory shown.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::gitstatus::{self, GitInfo, GitStatus, Head};

/// How long `git status` may take before only the branch is shown.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a new listing waits for its git status: a small repository is
/// done by then, so the label does not flicker; a larger one comes later
/// through `App::tick`.
pub const LISTING_WAIT: Duration = Duration::from_millis(30);

/// The settings of a git run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Count untracked files (`git status -uno` when off: faster in large
    /// working trees).
    pub untracked: bool,
    pub timeout: Duration,
}

/// The git state of a directory; `None` outside a repository, without git
/// or when git fails.
pub fn read(dir: &Path, settings: Settings) -> Option<GitInfo> {
    let deadline = Instant::now() + settings.timeout;
    let output = run(
        dir,
        &[
            "rev-parse",
            "--is-inside-git-dir",
            "--absolute-git-dir",
            "--show-toplevel",
        ],
        deadline,
    );
    let Ok(Some(output)) = output else {
        // `--show-toplevel` fails inside `.git` and in a bare repository.
        let inside = run(dir, &["rev-parse", "--is-inside-git-dir"], deadline);
        return match inside {
            Ok(Some(out)) if out.trim_ascii() == b"true" => Some(GitInfo::GitDir),
            _ => None,
        };
    };
    let text = String::from_utf8(output).ok()?;
    let mut lines = text.lines();
    let (Some(inside), Some(git_dir), Some(root), None) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        return None;
    };
    if inside == "true" {
        return Some(GitInfo::GitDir);
    }
    let git_dir = PathBuf::from(git_dir);
    let operation = gitstatus::operation(|name| git_dir.join(name).exists());
    let mut args = vec!["status", "--porcelain=v2", "--branch", "-z"];
    if !settings.untracked {
        args.push("--untracked-files=no");
    }
    let (head, counts) = match run(dir, &args, deadline) {
        Ok(Some(output)) => {
            let (head, counts) = gitstatus::parse_porcelain(&output).ok()?;
            (head, Some(counts))
        }
        Ok(None) => return None,
        Err(TimedOut) => (head_from_file(&git_dir)?, None),
    };
    Some(GitInfo::Repo(GitStatus {
        root: PathBuf::from(root),
        head,
        operation,
        counts,
    }))
}

/// The branch from the `HEAD` file, when `git status` is too slow.
fn head_from_file(git_dir: &Path) -> Option<Head> {
    let text = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    gitstatus::parse_head_file(&text)
}

/// git did not finish before the deadline (and was stopped).
#[derive(Debug)]
struct TimedOut;

/// Runs git with `args` in `dir`: its output if it succeeded, `None` if it
/// could not start or failed.
fn run(dir: &Path, args: &[&str], deadline: Instant) -> Result<Option<Vec<u8>>, TimedOut> {
    let child = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(child) = child else {
        return Ok(None);
    };
    wait_with_deadline(child, deadline)
}

/// Reads the output of `child` until it ends or `deadline` passes (then it
/// is killed). The output is read in its own thread: a large one would fill
/// the pipe and keep the child waiting.
fn wait_with_deadline(mut child: Child, deadline: Instant) -> Result<Option<Vec<u8>>, TimedOut> {
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(None);
    };
    let (tx, rx) = mpsc::channel();
    let reader = thread::Builder::new()
        .name("git-output".to_string())
        .spawn(move || {
            let mut output = Vec::new();
            let result = stdout.read_to_end(&mut output).map(|_| output);
            let _ = tx.send(result);
        });
    if reader.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(None);
    }
    let timeout = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(timeout) {
        Ok(Ok(output)) => match child.wait() {
            Ok(status) if status.success() => Ok(Some(output)),
            _ => Ok(None),
        },
        Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
            let _ = child.kill();
            let _ = child.wait();
            Ok(None)
        }
        Err(RecvTimeoutError::Timeout) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(TimedOut)
        }
    }
}

/// How a directory is turned into its git state; injectable for tests.
pub type ReadFn = Arc<dyn Fn(&Path) -> Option<GitInfo> + Send + Sync>;

/// A finished run: its number, the directory and the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    pub id: u64,
    pub dir: PathBuf,
    pub info: Option<GitInfo>,
}

/// The requests of the app and the one git run at a time.
pub struct Watch {
    read: ReadFn,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    /// Number of the newest request; only its result is taken.
    latest: u64,
    /// The result of `latest` has not come in yet.
    waiting: bool,
    /// A run is going on.
    running: bool,
    /// The newest request that waits for the running one.
    pending: Option<(u64, PathBuf)>,
}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Watch")
            .field("latest", &self.latest)
            .field("waiting", &self.waiting)
            .field("running", &self.running)
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

impl Watch {
    pub fn new(read: ReadFn) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            read,
            tx,
            rx,
            latest: 0,
            waiting: false,
            running: false,
            pending: None,
        }
    }

    /// Runs git with `settings` in the background.
    pub fn with_settings(settings: Settings) -> Self {
        Self::new(Arc::new(move |dir: &Path| read(dir, settings)))
    }

    /// Asks for the state of `dir`; older requests no longer count.
    pub fn request(&mut self, dir: &Path) {
        self.latest += 1;
        self.waiting = true;
        if self.running {
            self.pending = Some((self.latest, dir.to_path_buf()));
        } else {
            self.start(self.latest, dir.to_path_buf());
        }
    }

    fn start(&mut self, id: u64, dir: PathBuf) {
        let read = Arc::clone(&self.read);
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("git-status".to_string())
            .spawn(move || {
                // Sent also after a panic in `read` (as "no repository"), so
                // the watch never waits forever.
                let reply = Reply {
                    tx,
                    done: Some(Done {
                        id,
                        dir: dir.clone(),
                        info: None,
                    }),
                };
                let info = read(&dir);
                reply.send(Done { id, dir, info });
            });
        if spawned.is_ok() {
            self.running = true;
        } else if id == self.latest {
            self.waiting = false;
        }
    }

    /// The result of the newest request once it is there. Takes in every
    /// finished run and starts the waiting request.
    pub fn poll(&mut self) -> Option<Done> {
        let mut newest = None;
        while let Ok(done) = self.rx.try_recv() {
            newest = self.finish(done).or(newest);
        }
        newest
    }

    /// Waits up to `timeout` for the result of the newest request.
    pub fn wait_for_latest(&mut self, timeout: Duration) -> Option<Done> {
        let deadline = Instant::now() + timeout;
        while self.waiting {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(done) => {
                    if let Some(done) = self.finish(done) {
                        return Some(done);
                    }
                }
                Err(_) => return None,
            }
        }
        None
    }

    /// One run has ended: starts the waiting request; the result counts
    /// only if it is the newest.
    fn finish(&mut self, done: Done) -> Option<Done> {
        self.running = false;
        if let Some((id, dir)) = self.pending.take() {
            self.start(id, dir);
        }
        (done.id == self.latest && self.waiting).then(|| {
            self.waiting = false;
            done
        })
    }

    /// The result of the newest request has not come in yet.
    pub fn is_waiting(&self) -> bool {
        self.waiting
    }
}

/// Sends its result once, or the "no repository" fallback when dropped
/// without (a panic in the reading function).
struct Reply {
    tx: Sender<Done>,
    done: Option<Done>,
}

impl Reply {
    fn send(mut self, done: Done) {
        self.done = None;
        let _ = self.tx.send(done);
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = self.tx.send(done);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::gitstatus::{Counts, Operation};
    use std::sync::{Condvar, Mutex};

    const LONG: Duration = Duration::from_secs(10);

    fn settings() -> Settings {
        Settings {
            untracked: true,
            timeout: LONG,
        }
    }

    /// Runs git in `dir` for test setup; `false` if git is not there (the
    /// test is then skipped).
    fn git(dir: &Path, args: &[&str]) -> bool {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match status {
            Ok(status) => {
                assert!(status.success(), "git {args:?} failed");
                true
            }
            Err(_) => false,
        }
    }

    fn status_of(info: Option<GitInfo>) -> GitStatus {
        match info {
            Some(GitInfo::Repo(status)) => status,
            other => panic!("expected a repository, got {other:?}"),
        }
    }

    #[test]
    fn reads_a_real_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap();
        if !git(&repo, &["init", "-q", "-b", "trunk"]) {
            eprintln!("git not found, test skipped");
            return;
        }
        fs::write(repo.join("a.txt"), "a").unwrap();
        fs::create_dir(repo.join("sub")).unwrap();

        let status = status_of(read(&repo.join("sub"), settings()));
        assert_eq!(status.root, repo);
        assert_eq!(status.head, Head::Branch("trunk".to_string()));
        assert_eq!(status.operation, None);
        assert_eq!(
            status.counts,
            Some(Counts {
                untracked: 1,
                ..Counts::default()
            })
        );

        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        fs::write(repo.join("a.txt"), "changed").unwrap();
        fs::write(repo.join("b.txt"), "b").unwrap();
        git(&repo, &["add", "b.txt"]);
        let counts = status_of(read(&repo, settings())).counts.unwrap();
        assert_eq!((counts.staged, counts.changed), (1, 1));

        fs::write(repo.join("c.txt"), "c").unwrap();
        let quiet = Settings {
            untracked: false,
            ..settings()
        };
        let counts = status_of(read(&repo, quiet)).counts.unwrap();
        assert_eq!(counts.untracked, 0, "untracked off");

        fs::write(repo.join(".git").join("MERGE_HEAD"), "x").unwrap();
        let status = status_of(read(&repo, settings()));
        assert_eq!(status.operation, Some(Operation::Merge));
    }

    #[test]
    fn git_dir_and_no_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap();
        // A temp directory is not inside a repository (unless the system's
        // temp directory itself is in one; then there is nothing to check).
        if read(&repo, settings()).is_some() {
            return;
        }
        if !git(&repo, &["init", "-q"]) {
            return;
        }
        assert_eq!(read(&repo.join(".git"), settings()), Some(GitInfo::GitDir));
        assert_eq!(
            read(&repo.join(".git").join("refs"), settings()),
            Some(GitInfo::GitDir)
        );
    }

    #[test]
    fn a_missing_directory_gives_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(read(&tmp.path().join("gone"), settings()), None);
    }

    /// Lets the reading function of a test go on only when told to.
    #[derive(Clone, Default)]
    pub struct Gate {
        open: Arc<(Mutex<usize>, Condvar)>,
    }

    impl Gate {
        /// Lets `n` more reads finish.
        pub fn open(&self, n: usize) {
            let (count, changed) = &*self.open;
            *count.lock().unwrap() += n;
            changed.notify_all();
        }

        fn pass(&self) {
            let (count, changed) = &*self.open;
            let mut count = changed
                .wait_while(count.lock().unwrap(), |count| *count == 0)
                .unwrap();
            *count -= 1;
        }
    }

    /// A reading function that waits for `gate` and reports the directory
    /// as a clean repository on branch "main".
    pub fn gated_read(gate: &Gate) -> ReadFn {
        let gate = gate.clone();
        Arc::new(move |dir: &Path| {
            gate.pass();
            Some(GitInfo::Repo(GitStatus {
                root: dir.to_path_buf(),
                head: Head::Branch("main".to_string()),
                operation: None,
                counts: Some(Counts::default()),
            }))
        })
    }

    #[test]
    fn only_the_newest_request_counts_and_one_runs_at_a_time() {
        let gate = Gate::default();
        let mut watch = Watch::new(gated_read(&gate));
        watch.request(Path::new("/a"));
        watch.request(Path::new("/b"));
        watch.request(Path::new("/c"));
        assert!(watch.is_waiting());
        assert_eq!(watch.pending, Some((3, PathBuf::from("/c"))), "only newest");
        // "/a" ends: not the newest, "/c" starts.
        gate.open(1);
        assert_eq!(watch.wait_for_latest(Duration::from_millis(200)), None);
        gate.open(1);
        let done = watch.wait_for_latest(LONG).unwrap();
        assert_eq!((done.id, done.dir), (3, PathBuf::from("/c")));
        assert!(!watch.is_waiting());
        assert!(!watch.running);
        assert_eq!(watch.poll(), None);
    }

    #[test]
    fn poll_takes_the_result_later() {
        let gate = Gate::default();
        let mut watch = Watch::new(gated_read(&gate));
        watch.request(Path::new("/a"));
        assert_eq!(watch.poll(), None);
        gate.open(1);
        let deadline = Instant::now() + LONG;
        let done = loop {
            if let Some(done) = watch.poll() {
                break done;
            }
            assert!(Instant::now() < deadline, "no result");
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(done.dir, PathBuf::from("/a"));
    }

    #[test]
    fn a_panic_in_the_reader_ends_the_request() {
        let mut watch = Watch::new(Arc::new(|_: &Path| panic!("test panic")));
        watch.request(Path::new("/a"));
        let done = watch.wait_for_latest(LONG).unwrap();
        assert_eq!(done.info, None);
        assert!(!watch.running);
    }
}
