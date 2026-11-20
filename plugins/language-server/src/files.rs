//! The one worker thread that looks at the files search results point into:
//! it resolves each path to the document identity the Editor uses and reads
//! the digest of the file's text, so the UI thread never touches the file
//! system for an answer.
//!
//! At most one job runs and one waits. A new job replaces the waiting one,
//! and [`FileWorker::cancel`], called when a new search starts, drops both,
//! also when the new answer needs no job. A running job checks before each
//! file whether it is still wanted and stops without delivering if not.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
};

use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_platform::document_file::{self, DocumentFile};
use ropey::Rope;

/// What the worker found about one path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Looked {
    /// The path as the Editor identifies its document.
    pub(crate) identity: PathBuf,
    /// The digest of the file's text; `None` if it cannot be read.
    pub(crate) digest: Option<String>,
}

/// Looks at one path.
pub(crate) type Look = Arc<dyn Fn(&Path) -> Looked + Send + Sync>;

/// What a finished job found, by the path it was given.
pub(crate) type Looks = HashMap<PathBuf, Looked>;

/// Receives what a finished job found, on the worker thread.
type Deliver = Box<dyn FnOnce(Looks) + Send>;

struct Job {
    paths: Vec<PathBuf>,
    /// The value of [`Queue::generation`] that keeps this job wanted.
    generation: u64,
    deliver: Deliver,
}

#[derive(Default)]
struct Queue {
    waiting: Option<Job>,
    /// Grows with every submitted or cancelled job.
    generation: u64,
    started: bool,
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    look: Look,
}

/// Looks at the files of one search at a time, off the UI thread.
pub(crate) struct FileWorker(Arc<Shared>);

impl FileWorker {
    /// A worker that looks at paths with `look`. The thread starts with the
    /// first job.
    pub(crate) fn new(look: Look) -> Self {
        Self(Arc::new(Shared {
            queue: Mutex::default(),
            wake: Condvar::new(),
            look,
        }))
    }

    /// The worker that resolves paths on disk and reads at most the
    /// Editor's size limit of each file.
    pub(crate) fn from_disk() -> Self {
        Self::new(Arc::new(look_on_disk))
    }

    /// Looks at each of `paths`, then calls `deliver` with what it found on
    /// the worker thread. Replaces the waiting job and stops the running
    /// one.
    pub(crate) fn submit(
        &self,
        paths: Vec<PathBuf>,
        deliver: impl FnOnce(Looks) + Send + 'static,
    ) -> io::Result<()> {
        let mut queue = lock(&self.0.queue);
        if !queue.started {
            let shared = Arc::clone(&self.0);
            thread::Builder::new()
                .name("navigation-files".into())
                .spawn(move || work(&shared))?;
            queue.started = true;
        }
        queue.generation += 1;
        queue.waiting = Some(Job {
            paths,
            generation: queue.generation,
            deliver: Box::new(deliver),
        });
        self.0.wake.notify_one();
        Ok(())
    }

    /// Drops the waiting job and stops the running one before its next
    /// file. Neither delivers.
    pub(crate) fn cancel(&self) {
        let mut queue = lock(&self.0.queue);
        queue.generation += 1;
        queue.waiting = None;
    }
}

impl Drop for FileWorker {
    /// Ends the worker once it finishes the file it is looking at.
    fn drop(&mut self) {
        lock(&self.0.queue).closed = true;
        self.0.wake.notify_one();
    }
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs jobs until the worker is closed.
fn work(shared: &Shared) {
    loop {
        let job = {
            let mut queue = lock(&shared.queue);
            loop {
                if queue.closed {
                    return;
                }
                if let Some(job) = queue.waiting.take() {
                    break job;
                }
                queue = shared
                    .wake
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let wanted = || {
            let queue = lock(&shared.queue);
            queue.generation == job.generation && !queue.closed
        };
        let mut found = Looks::new();
        let finished = job.paths.iter().all(|path| {
            if !wanted() {
                return false;
            }
            if !found.contains_key(path) {
                found.insert(path.clone(), (shared.look)(path));
            }
            true
        });
        if finished && wanted() {
            (job.deliver)(found);
        }
    }
}

fn look_on_disk(path: &Path) -> Looked {
    let identity = document_file::identity(path);
    let digest = DocumentFile::open(&identity, MAX_SOURCE_BYTES)
        .ok()
        .map(|file| document_file::digest(&Rope::from_str(&file.text())));
    Looked { identity, digest }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::{Duration, Instant},
    };

    use super::*;

    /// A way of looking at files that records what it looks at, counts how
    /// many looks run at once, and returns only when released. It resolves
    /// and reads like [`look_on_disk`].
    pub(crate) struct Controlled {
        looks: Arc<Mutex<Vec<PathBuf>>>,
        running: Arc<AtomicUsize>,
        most: Arc<AtomicUsize>,
        release: mpsc::Sender<()>,
    }

    impl Controlled {
        pub(crate) fn new() -> (Self, Look) {
            let looks = Arc::new(Mutex::new(Vec::new()));
            let (running, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
            let (release, released) = mpsc::channel::<()>();
            let released = Mutex::new(released);
            let look: Look = Arc::new({
                let (looks, running, most) = (looks.clone(), running.clone(), most.clone());
                move |path: &Path| {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    looks.lock().unwrap().push(path.to_path_buf());
                    let _ = released.lock().unwrap().recv();
                    running.fetch_sub(1, Ordering::SeqCst);
                    look_on_disk(path)
                }
            });
            let controlled = Self {
                looks,
                running,
                most,
                release,
            };
            (controlled, look)
        }

        pub(crate) fn looks(&self) -> Vec<PathBuf> {
            self.looks.lock().unwrap().clone()
        }

        /// Waits until `count` looks have started.
        pub(crate) fn wait_for_looks(&self, count: usize) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.looks().len() < count {
                assert!(
                    Instant::now() < deadline,
                    "only {:?} were looked at",
                    self.looks()
                );
                thread::sleep(Duration::from_millis(5));
            }
        }

        /// Lets the look in progress, or the next one, return.
        pub(crate) fn release(&self) {
            self.release.send(()).unwrap();
        }
    }

    type Delivered = mpsc::Receiver<(String, Vec<Option<String>>)>;

    /// Submits `paths` as job `name`; its delivery reports the digests in
    /// the order of `paths`.
    fn submitter(worker: &FileWorker) -> (impl Fn(&str, &[&Path]) + '_, Delivered) {
        let (delivered, deliveries) = mpsc::channel();
        let submit = move |name: &str, paths: &[&Path]| {
            let (delivered, name) = (delivered.clone(), name.to_owned());
            let paths: Vec<PathBuf> = paths.iter().map(|path| path.to_path_buf()).collect();
            let order = paths.clone();
            worker
                .submit(paths, move |found| {
                    let digests = (order.iter())
                        .map(|path| found[path].digest.clone())
                        .collect();
                    delivered.send((name, digests)).unwrap();
                })
                .unwrap();
        };
        (submit, deliveries)
    }

    /// A folder with the files `names`, each holding its own name.
    fn files(names: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
        let directory = tempfile::tempdir().unwrap();
        let folder = std::fs::canonicalize(directory.path()).unwrap();
        let paths = (names.iter())
            .map(|name| {
                let path = folder.join(name);
                std::fs::write(&path, name).unwrap();
                path
            })
            .collect();
        (directory, paths)
    }

    fn digest_of(text: &str) -> Option<String> {
        Some(document_file::digest(&Rope::from_str(text)))
    }

    #[test]
    fn superseded_jobs_stop_and_only_the_newest_is_delivered() {
        let (controlled, look) = Controlled::new();
        let worker = FileWorker::new(look);
        let (submit, deliveries) = submitter(&worker);
        let (_directory, paths) = files(&["a1", "a2", "b", "c", "d1", "d2"]);
        let [a1, a2, b, c, d1, d2] = [0, 1, 2, 3, 4, 5].map(|index| paths[index].as_path());

        submit("first", &[a1, a2]);
        controlled.wait_for_looks(1);
        // Three newer jobs while the first file is looked at.
        submit("second", &[b]);
        submit("third", &[c]);
        submit("newest", &[d1, d1, d2]);
        controlled.release();
        controlled.wait_for_looks(2);
        controlled.release();
        controlled.wait_for_looks(3);
        controlled.release();

        let (name, digests) = deliveries.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(name, "newest");
        assert_eq!(digests, [digest_of("d1"), digest_of("d1"), digest_of("d2")]);
        // The first job stopped after its first file; the replaced jobs
        // never started; a file looked at once serves every result in it.
        assert_eq!(controlled.looks(), [a1, d1, d2]);
        assert_eq!(
            controlled.most.load(Ordering::SeqCst),
            1,
            "one look at a time"
        );
        assert_eq!(controlled.running.load(Ordering::SeqCst), 0);
        assert!(deliveries.try_recv().is_err(), "nothing else was delivered");
    }

    #[test]
    fn a_cancelled_job_stops_without_a_newer_one() {
        let (controlled, look) = Controlled::new();
        let worker = FileWorker::new(look);
        let (submit, deliveries) = submitter(&worker);
        let (_directory, paths) = files(&["one", "two"]);
        submit("cancelled", &[&paths[0], &paths[1]]);
        controlled.wait_for_looks(1);
        worker.cancel();
        controlled.release();
        // The next job shows that the worker went past the cancelled one.
        submit("next", &[&paths[1]]);
        controlled.wait_for_looks(2);
        controlled.release();
        let (name, _) = deliveries.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(name, "next");
        assert_eq!(controlled.looks(), [paths[0].clone(), paths[1].clone()]);
    }

    #[test]
    fn paths_on_disk_are_resolved_and_read_within_the_editor_limit() {
        let (directory, paths) = files(&["lib.rs"]);
        let link = paths[0].with_file_name("link.rs");
        std::os::unix::fs::symlink(&paths[0], &link).unwrap();
        assert_eq!(
            look_on_disk(&link),
            Looked {
                identity: paths[0].clone(),
                digest: digest_of("lib.rs"),
            }
        );
        let missing = directory.path().join("missing.rs");
        assert_eq!(look_on_disk(&missing).digest, None);
    }
}
